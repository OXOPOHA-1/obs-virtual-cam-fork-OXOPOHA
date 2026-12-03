//! The install and uninstall procedures, independent of any user interface.

use std::path::{Path, PathBuf};

use crate::system;

/// The camera DLLs, relative to the OBS folder: (path, is 32-bit).
const CAMERA_DLLS: [(&str, bool); 2] = [("bin/64bit/obs-virtualsource.dll", false), ("bin/32bit/obs-virtualsource.dll", true)];

/// Leftovers of the original C++ plugin that nothing uses any more.
const LEGACY_FILES: [&str; 2] = ["obs-plugins/64bit/obs-virtualcam.pdb", "bin/64bit/obs-virtualsource.pdb"];
const LEGACY_DIRS: [&str; 1] = ["data/obs-plugins/obs-virtualoutput"];

pub struct Options {
    pub obs_dir: PathBuf,
    pub cameras: u32,
    pub audio: bool,
    /// `false` in tests: only touch files under `obs_dir`, never the registry or regsvr32.
    pub system: bool,
}

/// What happened, one line per action, for the result window and the log file.
#[derive(Default)]
pub struct Report {
    pub lines: Vec<String>,
    /// Old files that are open in another program and will go away at the next restart.
    pub in_use: bool,
}

fn target(obs_dir: &Path, relative: &str) -> PathBuf {
    obs_dir.join(relative.replace('/', "\\"))
}

/// Writes `bytes` to `path`. A DLL that some application has loaded cannot be overwritten, but
/// it can be renamed, so in that case the old file is moved aside and removed later.
fn replace_file(path: &Path, bytes: &[u8], system: bool, report: &mut Report) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| format!("cannot create {}: {error}", parent.display()))?;
    }
    if std::fs::write(path, bytes).is_ok() {
        return Ok(());
    }
    if !path.exists() {
        return Err(format!("cannot write {}", path.display()));
    }
    let mut aside = None;
    for attempt in 0..100 {
        let candidate = path.with_extension(format!("old{attempt}"));
        if !candidate.exists() && std::fs::rename(path, &candidate).is_ok() {
            aside = Some(candidate);
            break;
        }
    }
    let aside = aside.ok_or_else(|| format!("{} is in use and cannot be replaced", path.display()))?;
    std::fs::write(path, bytes).map_err(|error| format!("cannot write {}: {error}", path.display()))?;
    if std::fs::remove_file(&aside).is_err() {
        report.in_use = true;
        if system {
            system::delete_on_reboot(&aside);
        }
        report.lines.push(format!("{} was in use; the old copy will be removed at the next restart", path.display()));
    }
    Ok(())
}

fn registration_arguments(cameras: u32, audio: bool) -> String {
    if audio {
        cameras.to_string()
    } else {
        format!("{cameras},noaudio")
    }
}

pub fn install(options: &Options, files: &[(&str, &[u8])], setup_exe: Option<&Path>) -> Result<Report, String> {
    let mut report = Report::default();
    let obs_dir = &options.obs_dir;
    if options.system && !system::is_obs_dir(obs_dir) {
        return Err(format!("{} is not an OBS Studio folder", obs_dir.display()));
    }
    if files.is_empty() {
        return Err("the setup program contains no files".into());
    }

    // 1. Older versions: drop their registration records and dead files. The DLLs themselves
    //    have the same names as ours and are simply overwritten below.
    if options.system {
        for legacy in system::legacy_installs() {
            system::remove_legacy(&legacy, &mut report.lines);
        }
    }
    for relative in LEGACY_FILES {
        let path = target(obs_dir, relative);
        if path.is_file() && std::fs::remove_file(&path).is_ok() {
            report.lines.push(format!("removed {}", path.display()));
        }
    }
    for relative in LEGACY_DIRS {
        let path = target(obs_dir, relative);
        if path.is_dir() && std::fs::remove_dir_all(&path).is_ok() {
            report.lines.push(format!("removed {}", path.display()));
        }
    }

    // 2. Files.
    let mut total = 0usize;
    for (relative, bytes) in files {
        replace_file(&target(obs_dir, relative), bytes, options.system, &mut report)?;
        total += bytes.len();
    }
    report.lines.push(format!("copied {} files into {}", files.len(), obs_dir.display()));

    if !options.system {
        return Ok(report);
    }

    // 3. Register the cameras with DirectShow, for 64-bit and 32-bit applications.
    let arguments = registration_arguments(options.cameras.clamp(1, 4), options.audio);
    for (relative, x86) in CAMERA_DLLS {
        let dll = target(obs_dir, relative);
        if dll.is_file() {
            system::regsvr32(&dll, Some(&arguments), x86)?;
        }
    }
    report.lines.push(format!(
        "registered {} camera(s){} for 64-bit and 32-bit applications",
        options.cameras,
        if options.audio { " and the audio device" } else { "" }
    ));

    // 4. Make it removable from "Apps & features".
    if let Some(setup_exe) = setup_exe {
        let uninstaller = obs_dir.join(system::UNINSTALLER_NAME);
        if setup_exe != uninstaller {
            let bytes = std::fs::read(setup_exe).map_err(|error| format!("cannot read {}: {error}", setup_exe.display()))?;
            replace_file(&uninstaller, &bytes, true, &mut report)?;
            total += bytes.len();
        }
    }
    system::write_uninstall_entry(obs_dir, options.cameras, options.audio, (total / 1024) as u32)?;
    report.lines.push("added an entry to Apps & features".into());
    Ok(report)
}

/// Removes a directory if it is empty, then its parent if that became empty, up to `stop`.
fn prune_empty(mut dir: PathBuf, stop: &Path) {
    while dir != stop && dir.starts_with(stop) && std::fs::remove_dir(&dir).is_ok() {
        if !dir.pop() {
            break;
        }
    }
}

pub fn uninstall(options: &Options, files: &[&str]) -> Result<Report, String> {
    let mut report = Report::default();
    let obs_dir = &options.obs_dir;

    // Unregister first, while the DLLs that know how to do it still exist.
    if options.system {
        for (relative, x86) in CAMERA_DLLS {
            let dll = target(obs_dir, relative);
            if dll.is_file() {
                if let Err(error) = system::regsvr32(&dll, None, x86) {
                    report.lines.push(error);
                }
            }
        }
        report.lines.push("unregistered the cameras".into());
    }

    let mut failed = Vec::new();
    for relative in files {
        let path = target(obs_dir, relative);
        if !path.exists() {
            continue;
        }
        if std::fs::remove_file(&path).is_err() {
            // Loaded by some application right now: get it out of the way and finish later.
            let aside = path.with_extension("removed");
            if std::fs::rename(&path, &aside).is_ok() {
                report.in_use = true;
                if options.system {
                    system::delete_on_reboot(&aside);
                }
            } else {
                failed.push(path.display().to_string());
                continue;
            }
        }
        if let Some(parent) = path.parent() {
            prune_empty(parent.to_path_buf(), obs_dir);
        }
    }
    report.lines.push(format!("removed the plugin files from {}", obs_dir.display()));

    if options.system {
        system::delete_uninstall_entry();
        // The uninstaller is this very program, so it cannot delete itself directly.
        let uninstaller = obs_dir.join(system::UNINSTALLER_NAME);
        if uninstaller.is_file() && std::fs::remove_file(&uninstaller).is_err() {
            system::delete_on_reboot(&uninstaller);
        }
        report.lines.push("removed the entry from Apps & features".into());
    }
    if failed.is_empty() {
        Ok(report)
    } else {
        Err(format!("could not remove: {}", failed.join(", ")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("vcam-setup-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    const FILES: [(&str, &[u8]); 3] = [
        ("obs-plugins/64bit/obs-virtualcam.dll", b"plugin"),
        ("bin/32bit/obs-virtualsource.dll", b"camera32"),
        ("data/obs-plugins/obs-virtualcam/locale/en-US.ini", b"text"),
    ];

    #[test]
    fn installs_cleans_legacy_and_uninstalls() {
        let obs = temp_dir("roundtrip");
        // A previous install of the C++ plugin, plus a file that belongs to OBS itself.
        std::fs::create_dir_all(obs.join("obs-plugins\\64bit")).unwrap();
        std::fs::create_dir_all(obs.join("data\\obs-plugins\\obs-virtualoutput\\locale")).unwrap();
        std::fs::write(obs.join("obs-plugins\\64bit\\obs-virtualcam.dll"), b"old").unwrap();
        std::fs::write(obs.join("obs-plugins\\64bit\\obs-virtualcam.pdb"), b"old").unwrap();
        std::fs::write(obs.join("obs-plugins\\64bit\\obs-other.dll"), b"keep").unwrap();
        std::fs::write(obs.join("data\\obs-plugins\\obs-virtualoutput\\locale\\en-US.ini"), b"old").unwrap();

        let options = Options { obs_dir: obs.clone(), cameras: 2, audio: true, system: false };
        let report = install(&options, &FILES, None).expect("install");
        assert!(!report.in_use);
        assert_eq!(std::fs::read(obs.join("obs-plugins\\64bit\\obs-virtualcam.dll")).unwrap(), b"plugin");
        assert_eq!(std::fs::read(obs.join("bin\\32bit\\obs-virtualsource.dll")).unwrap(), b"camera32");
        assert!(obs.join("data\\obs-plugins\\obs-virtualcam\\locale\\en-US.ini").is_file());
        assert!(!obs.join("obs-plugins\\64bit\\obs-virtualcam.pdb").exists(), "legacy debug file removed");
        assert!(!obs.join("data\\obs-plugins\\obs-virtualoutput").exists(), "legacy data folder removed");

        let names: Vec<&str> = FILES.iter().map(|(name, _)| *name).collect();
        uninstall(&options, &names).expect("uninstall");
        assert!(!obs.join("obs-plugins\\64bit\\obs-virtualcam.dll").exists());
        assert!(!obs.join("bin\\32bit").exists(), "emptied folders are removed");
        assert!(!obs.join("data\\obs-plugins\\obs-virtualcam").exists());
        assert_eq!(std::fs::read(obs.join("obs-plugins\\64bit\\obs-other.dll")).unwrap(), b"keep", "other plugins are untouched");
        assert!(obs.is_dir());
        let _ = std::fs::remove_dir_all(&obs);
    }

    #[test]
    fn replaces_a_file_that_is_in_use() {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_SHARE_READ: u32 = 1;
        const FILE_SHARE_DELETE: u32 = 4;

        let obs = temp_dir("locked");
        let dll = obs.join("bin\\32bit\\obs-virtualsource.dll");
        std::fs::create_dir_all(dll.parent().unwrap()).unwrap();
        std::fs::write(&dll, b"loaded").unwrap();
        // Hold it the way the loader holds a DLL: readable and renamable, but not writable.
        let held = std::fs::OpenOptions::new().read(true).share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE).open(&dll).unwrap();

        let options = Options { obs_dir: obs.clone(), cameras: 1, audio: false, system: false };
        install(&options, &FILES, None).expect("install over a locked file");
        assert_eq!(std::fs::read(&dll).unwrap(), b"camera32", "the new file is in place");
        drop(held);
        let _ = std::fs::remove_dir_all(&obs);
    }

    #[test]
    fn registration_argument_format() {
        assert_eq!(registration_arguments(1, true), "1");
        assert_eq!(registration_arguments(3, false), "3,noaudio");
    }

    #[test]
    fn refuses_an_empty_payload() {
        let obs = temp_dir("empty");
        let options = Options { obs_dir: obs.clone(), cameras: 1, audio: true, system: false };
        assert!(install(&options, &[], None).is_err());
        let _ = std::fs::remove_dir_all(&obs);
    }
}
