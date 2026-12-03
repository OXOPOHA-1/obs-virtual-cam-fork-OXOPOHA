//! Everything that touches the machine outside the OBS folder: registry, processes, regsvr32.

use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};

use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, MAX_PATH};
use windows::Win32::Storage::FileSystem::{
    GetFileVersionInfoSizeW, GetFileVersionInfoW, MoveFileExW, VerQueryValueW, MOVEFILE_DELAY_UNTIL_REBOOT, VS_FIXEDFILEINFO,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteKeyExW, RegEnumKeyExW, RegGetValueW, RegOpenKeyExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER,
    HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_32KEY, KEY_WOW64_64KEY, KEY_WRITE, REG_DWORD, REG_OPTION_NON_VOLATILE, REG_SAM_FLAGS, REG_SZ,
    RRF_RT_REG_DWORD, RRF_RT_REG_SZ,
};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const UNINSTALL_ROOT: &str = "SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Uninstall";
/// Our own entry in "Apps & features".
pub const UNINSTALL_KEY: &str = "obs-virtualcam-oxopoha";
pub const UNINSTALLER_NAME: &str = "obs-virtualcam-uninstall.exe";

/// Which registry view a key lives in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum View {
    Machine64,
    Machine32,
    User,
}

impl View {
    fn root(self) -> HKEY {
        match self {
            View::User => HKEY_CURRENT_USER,
            _ => HKEY_LOCAL_MACHINE,
        }
    }

    fn flag(self) -> REG_SAM_FLAGS {
        match self {
            View::Machine32 => KEY_WOW64_32KEY,
            _ => KEY_WOW64_64KEY,
        }
    }
}

struct Key(HKEY);

impl Key {
    fn open(view: View, path: &str) -> Option<Key> {
        let mut key = HKEY::default();
        let status = unsafe { RegOpenKeyExW(view.root(), &HSTRING::from(path), None, KEY_READ | view.flag(), &mut key) };
        (status == ERROR_SUCCESS).then_some(Key(key))
    }

    fn create(view: View, path: &str) -> Result<Key, String> {
        let mut key = HKEY::default();
        let status = unsafe {
            RegCreateKeyExW(
                view.root(),
                &HSTRING::from(path),
                None,
                PCWSTR::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_WRITE | view.flag(),
                None,
                &mut key,
                None,
            )
        };
        if status == ERROR_SUCCESS {
            Ok(Key(key))
        } else {
            Err(format!("cannot create registry key {path}: error {}", status.0))
        }
    }

    /// Reads a string value; an empty `name` means the key's default value.
    fn string(&self, name: &str) -> Option<String> {
        let mut buffer = vec![0u16; 1024];
        let mut size = (buffer.len() * 2) as u32;
        let status = unsafe {
            RegGetValueW(
                self.0,
                PCWSTR::null(),
                &HSTRING::from(name),
                RRF_RT_REG_SZ,
                None,
                Some(buffer.as_mut_ptr() as *mut _),
                Some(&mut size),
            )
        };
        if status != ERROR_SUCCESS {
            return None;
        }
        let length = buffer.iter().position(|&unit| unit == 0).unwrap_or(buffer.len());
        Some(String::from_utf16_lossy(&buffer[..length]))
    }

    fn number(&self, name: &str) -> Option<u32> {
        let mut value = 0u32;
        let mut size = 4u32;
        let status = unsafe {
            RegGetValueW(
                self.0,
                PCWSTR::null(),
                &HSTRING::from(name),
                RRF_RT_REG_DWORD,
                None,
                Some(&mut value as *mut u32 as *mut _),
                Some(&mut size),
            )
        };
        (status == ERROR_SUCCESS).then_some(value)
    }

    fn set_string(&self, name: &str, value: &str) -> Result<(), String> {
        let wide: Vec<u16> = value.encode_utf16().chain(std::iter::once(0)).collect();
        let bytes = unsafe { std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2) };
        let status = unsafe { RegSetValueExW(self.0, &HSTRING::from(name), None, REG_SZ, Some(bytes)) };
        if status == ERROR_SUCCESS {
            Ok(())
        } else {
            Err(format!("cannot write registry value {name}: error {}", status.0))
        }
    }

    fn set_number(&self, name: &str, value: u32) -> Result<(), String> {
        let status = unsafe { RegSetValueExW(self.0, &HSTRING::from(name), None, REG_DWORD, Some(&value.to_le_bytes())) };
        if status == ERROR_SUCCESS {
            Ok(())
        } else {
            Err(format!("cannot write registry value {name}: error {}", status.0))
        }
    }

    fn subkeys(&self) -> Vec<String> {
        let mut names = Vec::new();
        for index in 0.. {
            let mut buffer = [0u16; 256];
            let mut length = buffer.len() as u32;
            let status = unsafe {
                RegEnumKeyExW(self.0, index, Some(windows::core::PWSTR(buffer.as_mut_ptr())), &mut length, None, None, None, None)
            };
            if status != ERROR_SUCCESS {
                break;
            }
            names.push(String::from_utf16_lossy(&buffer[..length as usize]));
        }
        names
    }
}

impl Drop for Key {
    fn drop(&mut self) {
        unsafe {
            let _ = RegCloseKey(self.0);
        }
    }
}

fn delete_key(view: View, path: &str) -> bool {
    let status = unsafe { RegDeleteKeyExW(view.root(), &HSTRING::from(path), view.flag().0, None) };
    status == ERROR_SUCCESS || status == ERROR_FILE_NOT_FOUND
}

/// `true` if `dir` looks like an OBS Studio installation.
pub fn is_obs_dir(dir: &Path) -> bool {
    dir.join("bin\\64bit\\obs64.exe").is_file()
}

/// Finds OBS Studio the way its own installer records it, with a couple of fallbacks.
pub fn find_obs() -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    for view in [View::Machine32, View::Machine64] {
        if let Some(path) = Key::open(view, "SOFTWARE\\OBS Studio").and_then(|key| key.string("")) {
            candidates.push(PathBuf::from(path));
        }
        if let Some(key) = Key::open(view, &format!("{UNINSTALL_ROOT}\\OBS Studio")) {
            if let Some(path) = key.string("InstallLocation").filter(|path| !path.is_empty()) {
                candidates.push(PathBuf::from(path));
            }
            if let Some(parent) =
                key.string("UninstallString").and_then(|value| PathBuf::from(value.trim_matches('"')).parent().map(Path::to_path_buf))
            {
                candidates.push(parent);
            }
        }
    }
    for variable in ["ProgramFiles", "ProgramFiles(x86)"] {
        if let Some(base) = std::env::var_os(variable) {
            candidates.push(PathBuf::from(base).join("obs-studio"));
        }
    }
    candidates.into_iter().find(|candidate| is_obs_dir(candidate))
}

/// Product version of the OBS executable in `dir`, for example `(33, 0, 3)`.
pub fn obs_version(dir: &Path) -> Option<(u16, u16, u16)> {
    let exe = HSTRING::from(dir.join("bin\\64bit\\obs64.exe").as_os_str());
    unsafe {
        let size = GetFileVersionInfoSizeW(&exe, None);
        if size == 0 {
            return None;
        }
        let mut data = vec![0u8; size as usize];
        GetFileVersionInfoW(&exe, None, size, data.as_mut_ptr() as *mut _).ok()?;
        let mut info: *mut VS_FIXEDFILEINFO = std::ptr::null_mut();
        let mut length = 0u32;
        if !VerQueryValueW(data.as_ptr() as *const _, windows::core::w!("\\"), &mut info as *mut _ as *mut _, &mut length).as_bool()
            || info.is_null()
        {
            return None;
        }
        let info = &*info;
        Some(((info.dwProductVersionMS >> 16) as u16, info.dwProductVersionMS as u16, (info.dwProductVersionLS >> 16) as u16))
    }
}

/// `true` while an `obs64.exe` process exists.
pub fn obs_running() -> bool {
    unsafe {
        let Ok(snapshot) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return false;
        };
        let mut entry = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut found = false;
        if Process32FirstW(snapshot, &mut entry).is_ok() {
            loop {
                let length = entry.szExeFile.iter().position(|&unit| unit == 0).unwrap_or(MAX_PATH as usize);
                if String::from_utf16_lossy(&entry.szExeFile[..length]).eq_ignore_ascii_case("obs64.exe") {
                    found = true;
                    break;
                }
                if Process32NextW(snapshot, &mut entry).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snapshot);
        found
    }
}

/// An installation made by the original plugin's Inno Setup installer.
#[derive(Debug, Clone)]
pub struct Legacy {
    pub view: View,
    pub key: String,
    pub name: String,
    pub uninstaller: Option<PathBuf>,
}

/// Lists older `obs-virtualcam` installations registered in "Apps & features".
pub fn legacy_installs() -> Vec<Legacy> {
    let mut found = Vec::new();
    for view in [View::Machine64, View::Machine32, View::User] {
        let Some(root) = Key::open(view, UNINSTALL_ROOT) else {
            continue;
        };
        for key in root.subkeys() {
            if key.eq_ignore_ascii_case(UNINSTALL_KEY) {
                continue;
            }
            let Some(entry) = Key::open(view, &format!("{UNINSTALL_ROOT}\\{key}")) else {
                continue;
            };
            let Some(name) = entry.string("DisplayName") else {
                continue;
            };
            let lower = name.to_ascii_lowercase();
            if !(lower.starts_with("obs-virtualcam") || lower.starts_with("obs virtualcam") || lower.starts_with("obs-virtual-cam")) {
                continue;
            }
            let uninstaller = entry.string("UninstallString").map(|value| PathBuf::from(value.trim().trim_matches('"')));
            found.push(Legacy { view, key, name, uninstaller });
        }
    }
    found
}

/// Forgets a legacy installation: its "Apps & features" entry and its uninstaller files.
///
/// The old uninstaller is deliberately *not* run. It would also delete the FFmpeg libraries the
/// old plugin dropped next to OBS's own, and there is no telling which copy is which by now.
pub fn remove_legacy(legacy: &Legacy, log: &mut Vec<String>) {
    if let Some(uninstaller) = &legacy.uninstaller {
        // Inno Setup keeps unins000.exe together with .dat and .msg files of the same name.
        let is_inno =
            uninstaller.file_name().and_then(|name| name.to_str()).is_some_and(|name| name.to_ascii_lowercase().starts_with("unins"));
        if is_inno {
            for extension in ["exe", "dat", "msg"] {
                let file = uninstaller.with_extension(extension);
                if file.is_file() && std::fs::remove_file(&file).is_ok() {
                    log.push(format!("removed {}", file.display()));
                }
            }
        }
    }
    if delete_key(legacy.view, &format!("{UNINSTALL_ROOT}\\{}", legacy.key)) {
        log.push(format!("removed the old \"{}\" entry from Apps & features", legacy.name));
    }
}

/// What our own previous run recorded.
#[derive(Debug, Clone)]
pub struct Previous {
    pub version: String,
    pub obs_dir: PathBuf,
    pub cameras: u32,
    pub audio: bool,
}

pub fn previous_install() -> Option<Previous> {
    let key = Key::open(View::Machine64, &format!("{UNINSTALL_ROOT}\\{UNINSTALL_KEY}"))?;
    Some(Previous {
        version: key.string("DisplayVersion").unwrap_or_default(),
        obs_dir: PathBuf::from(key.string("InstallLocation")?),
        cameras: key.number("Cameras").unwrap_or(1).clamp(1, 4),
        audio: key.number("Audio").unwrap_or(1) != 0,
    })
}

pub fn write_uninstall_entry(obs_dir: &Path, cameras: u32, audio: bool, size_kb: u32) -> Result<(), String> {
    let key = Key::create(View::Machine64, &format!("{UNINSTALL_ROOT}\\{UNINSTALL_KEY}"))?;
    let uninstaller = obs_dir.join(UNINSTALLER_NAME);
    key.set_string("DisplayName", "OBS Virtual Camera")?;
    key.set_string("DisplayVersion", env!("CARGO_PKG_VERSION"))?;
    key.set_string("Publisher", "OXOPOHA")?;
    key.set_string("URLInfoAbout", env!("CARGO_PKG_REPOSITORY"))?;
    key.set_string("InstallLocation", &obs_dir.to_string_lossy())?;
    key.set_string("DisplayIcon", &obs_dir.join("bin\\64bit\\obs64.exe").to_string_lossy())?;
    key.set_string("UninstallString", &format!("\"{}\" --uninstall", uninstaller.display()))?;
    key.set_string("QuietUninstallString", &format!("\"{}\" --uninstall --silent", uninstaller.display()))?;
    key.set_number("NoModify", 1)?;
    key.set_number("NoRepair", 1)?;
    key.set_number("EstimatedSize", size_kb)?;
    key.set_number("Cameras", cameras)?;
    key.set_number("Audio", audio as u32)
}

pub fn delete_uninstall_entry() -> bool {
    delete_key(View::Machine64, &format!("{UNINSTALL_ROOT}\\{UNINSTALL_KEY}"))
}

fn windows_dir() -> PathBuf {
    PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into()))
}

/// Runs the regsvr32 of the right bitness on `dll`. `arguments` goes into `/i:`; `None` unregisters.
pub fn regsvr32(dll: &Path, arguments: Option<&str>, x86: bool) -> Result<(), String> {
    let tool = windows_dir().join(if x86 { "SysWOW64" } else { "System32" }).join("regsvr32.exe");
    let mut command = std::process::Command::new(&tool);
    command.arg("/s");
    match arguments {
        Some(arguments) => command.arg("/n").arg(format!("/i:{arguments}")),
        None => command.arg("/u"),
    };
    let status =
        command.arg(dll).creation_flags(CREATE_NO_WINDOW).status().map_err(|error| format!("cannot run {}: {error}", tool.display()))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("regsvr32 failed for {} (exit code {})", dll.display(), status.code().unwrap_or(-1)))
    }
}

/// Asks Windows to delete `path` at the next restart (used for files that are open right now).
pub fn delete_on_reboot(path: &Path) -> bool {
    unsafe { MoveFileExW(&HSTRING::from(path.as_os_str()), PCWSTR::null(), MOVEFILE_DELAY_UNTIL_REBOOT).is_ok() }
}
