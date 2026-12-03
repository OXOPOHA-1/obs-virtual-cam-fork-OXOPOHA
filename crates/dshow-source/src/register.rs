//! Registering the devices: COM class keys plus an entry in DirectShow's device categories.

use windows::core::{w, Error, Result, GUID, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, E_FAIL, MAX_PATH};
use windows::Win32::Media::DirectShow::{
    IFilterMapper2, MERIT_DO_NOT_USE, REGFILTER2, REGFILTER2_0, REGFILTER2_0_0, REGFILTERPINS, REGPINTYPES,
};
use windows::Win32::Media::MediaFoundation::{
    CLSID_AudioInputDeviceCategory, CLSID_FilterMapper2, CLSID_VideoInputDeviceCategory, MEDIATYPE_Audio, MEDIATYPE_Video,
    MEDIASUBTYPE_NV12, MEDIASUBTYPE_PCM,
};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED};
use windows::Win32::System::LibraryLoader::GetModuleFileNameW;
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegSetValueExW, HKEY, HKEY_LOCAL_MACHINE, KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SZ,
};

use vcam_core::MAX_CAMERAS;

use crate::device::Device;

const GUID_NULL: GUID = GUID::zeroed();

/// Parses the `/i:"..."` argument of regsvr32: a camera count and an optional `noaudio`.
pub fn parse_arguments(arguments: &str) -> (usize, bool) {
    let mut cameras = MAX_CAMERAS;
    let mut audio = true;
    for token in arguments.split(|c: char| !c.is_ascii_alphanumeric()).filter(|token| !token.is_empty()) {
        if let Ok(count) = token.parse::<usize>() {
            cameras = count.clamp(1, MAX_CAMERAS);
        } else if token.eq_ignore_ascii_case("noaudio") {
            audio = false;
        }
    }
    (cameras, audio)
}

fn class_key(device: Device) -> String {
    format!("SOFTWARE\\Classes\\CLSID\\{{{:?}}}", device.clsid())
}

fn module_path() -> Result<Vec<u16>> {
    let mut buffer = vec![0u16; MAX_PATH as usize];
    loop {
        let length = unsafe { GetModuleFileNameW(Some(crate::module()), &mut buffer) } as usize;
        if length == 0 {
            return Err(Error::from_thread());
        }
        if length < buffer.len() {
            buffer.truncate(length + 1); // keep the terminating zero
            return Ok(buffer);
        }
        buffer.resize(buffer.len() * 2, 0); // long path: try again with more room
    }
}

fn set_string(key: HKEY, name: PCWSTR, value: &[u16]) -> Result<()> {
    let bytes = unsafe { std::slice::from_raw_parts(value.as_ptr() as *const u8, std::mem::size_of_val(value)) };
    unsafe { RegSetValueExW(key, name, None, REG_SZ, Some(bytes)).ok() }
}

fn create_key(path: &str) -> Result<HKEY> {
    let path = HSTRING::from(path);
    let mut key = HKEY::default();
    unsafe {
        RegCreateKeyExW(HKEY_LOCAL_MACHINE, &path, None, PCWSTR::null(), REG_OPTION_NON_VOLATILE, KEY_WRITE, None, &mut key, None).ok()?;
    }
    Ok(key)
}

/// Writes `HKLM\SOFTWARE\Classes\CLSID\{...}` so COM can find this DLL.
/// (A 32-bit build lands under `WOW6432Node` automatically.)
fn register_class(device: Device, dll: &[u16]) -> Result<()> {
    let wide = |text: &str| -> Vec<u16> { text.encode_utf16().chain(std::iter::once(0)).collect() };
    let base = class_key(device);

    let key = create_key(&base)?;
    let result = set_string(key, PCWSTR::null(), &wide(device.name()));
    unsafe {
        let _ = RegCloseKey(key);
    }
    result?;

    let key = create_key(&format!("{base}\\InprocServer32"))?;
    let result = set_string(key, PCWSTR::null(), dll).and_then(|_| set_string(key, w!("ThreadingModel"), &wide("Both")));
    unsafe {
        let _ = RegCloseKey(key);
    }
    result
}

fn unregister_class(device: Device) -> Result<()> {
    let status = unsafe { RegDeleteTreeW(HKEY_LOCAL_MACHINE, &HSTRING::from(class_key(device))) };
    if status == ERROR_FILE_NOT_FOUND {
        return Ok(());
    }
    status.ok()
}

fn category(device: Device) -> GUID {
    match device {
        Device::Camera(_) => CLSID_VideoInputDeviceCategory,
        Device::Audio => CLSID_AudioInputDeviceCategory,
    }
}

/// Lists the device in its DirectShow category, which is where applications look for cameras.
fn register_filter(mapper: &IFilterMapper2, device: Device) -> Result<()> {
    let (major, minor) = match device {
        Device::Camera(_) => (MEDIATYPE_Video, MEDIASUBTYPE_NV12),
        Device::Audio => (MEDIATYPE_Audio, MEDIASUBTYPE_PCM),
    };
    let types = REGPINTYPES { clsMajorType: &major, clsMinorType: &minor };
    let mut pin_name: Vec<u16> = "Output".encode_utf16().chain(std::iter::once(0)).collect();
    let pins = REGFILTERPINS {
        strName: PWSTR(pin_name.as_mut_ptr()),
        bRendered: false.into(),
        bOutput: true.into(),
        bZero: false.into(),
        bMany: false.into(),
        clsConnectsToFilter: &GUID_NULL,
        strConnectsToPin: PCWSTR::null(),
        nMediaTypes: 1,
        lpMediaType: &types,
    };
    let filter = REGFILTER2 {
        dwVersion: 1,
        dwMerit: MERIT_DO_NOT_USE.0 as u32,
        Anonymous: REGFILTER2_0 { Anonymous1: REGFILTER2_0_0 { cPins: 1, rgPins: &pins } },
    };
    unsafe { mapper.RegisterFilter(&device.clsid(), &HSTRING::from(device.name()), None, &category(device), PCWSTR::null(), &filter) }
}

fn unregister_filter(mapper: &IFilterMapper2, device: Device) {
    // Not being registered is not an error, so the result is ignored.
    unsafe {
        let _ = mapper.UnregisterFilter(&category(device), PCWSTR::null(), &device.clsid());
    }
}

fn with_mapper<T>(action: impl FnOnce(&IFilterMapper2) -> Result<T>) -> Result<T> {
    unsafe {
        let initialised = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
        let result =
            CoCreateInstance::<_, IFilterMapper2>(&CLSID_FilterMapper2, None, CLSCTX_INPROC_SERVER).and_then(|mapper| action(&mapper));
        if initialised {
            CoUninitialize();
        }
        result
    }
}

fn all_devices() -> impl Iterator<Item = Device> {
    (0..MAX_CAMERAS).map(Device::Camera).chain(std::iter::once(Device::Audio))
}

/// Registers the first `cameras` cameras (and the audio device if asked) and removes the rest,
/// so running it again with a smaller number really reduces the number of devices.
pub fn install(cameras: usize, audio: bool) -> Result<()> {
    let cameras = cameras.clamp(1, MAX_CAMERAS);
    let dll = module_path()?;
    with_mapper(|mapper| {
        for device in all_devices() {
            let wanted = match device {
                Device::Camera(index) => index < cameras,
                Device::Audio => audio,
            };
            // Always clear the old entry first: its path may point at a previous install.
            unregister_filter(mapper, device);
            if wanted {
                register_class(device, &dll)?;
                register_filter(mapper, device)?;
            } else {
                unregister_class(device)?;
            }
        }
        Ok(())
    })
}

/// Removes every device this DLL can register.
pub fn uninstall() -> Result<()> {
    with_mapper(|mapper| {
        let mut first_error = None;
        for device in all_devices() {
            unregister_filter(mapper, device);
            if let Err(error) = unregister_class(device) {
                first_error.get_or_insert(error);
            }
        }
        match first_error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    })
    .map_err(|error| if error.code().is_ok() { Error::from(E_FAIL) } else { error })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments() {
        assert_eq!(parse_arguments(""), (4, true));
        assert_eq!(parse_arguments("1"), (1, true));
        assert_eq!(parse_arguments("\"2\""), (2, true));
        assert_eq!(parse_arguments("9"), (4, true));
        assert_eq!(parse_arguments("0"), (1, true));
        assert_eq!(parse_arguments("3 noaudio"), (3, false));
        assert_eq!(parse_arguments("NoAudio,2"), (2, false));
    }

    #[test]
    fn class_key_format() {
        assert_eq!(class_key(Device::Camera(0)), "SOFTWARE\\Classes\\CLSID\\{27B05C2D-93DC-474A-A5DA-9BBA34CB2A9C}");
        assert_eq!(class_key(Device::Audio), "SOFTWARE\\Classes\\CLSID\\{B750E5CD-5E7E-4ED3-B675-A5003C439997}");
    }
}
