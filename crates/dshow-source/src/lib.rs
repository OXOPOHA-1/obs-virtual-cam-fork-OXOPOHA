//! `obs-virtualsource.dll`: the DirectShow side of OBS Virtual Camera.
//!
//! Applications see up to four capture devices ("OBS-Camera" ... "OBS-Camera4") and one audio
//! device ("OBS-Audio"). Each is an in-process COM source filter with a single output pin that
//! reads frames from the shared-memory queues filled by the OBS plugin.

#![cfg(windows)]
#![allow(non_snake_case)]

mod device;
mod filter;
mod media_type;
mod pin;
mod register;
mod stream;

use std::ffi::c_void;
use std::sync::atomic::{AtomicIsize, AtomicPtr, Ordering};

use windows::core::{implement, IUnknown, Interface, Ref, BOOL, GUID, HRESULT, PCWSTR};
use windows::Win32::Foundation::{CLASS_E_CLASSNOTAVAILABLE, CLASS_E_NOAGGREGATION, E_POINTER, HMODULE, S_FALSE, S_OK};
use windows::Win32::System::Com::{IClassFactory, IClassFactory_Impl};
use windows::Win32::System::LibraryLoader::DisableThreadLibraryCalls;
use windows::Win32::System::SystemServices::DLL_PROCESS_ATTACH;

pub use device::Device;
pub use filter::create_filter;

/// Live COM objects plus `LockServer` locks; the DLL may unload only when this is zero.
static REFERENCES: AtomicIsize = AtomicIsize::new(0);
static MODULE: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());

/// Embedded in every COM object so [`DllCanUnloadNow`] knows when the DLL is idle.
pub(crate) struct ObjectCount;

impl ObjectCount {
    pub(crate) fn new() -> Self {
        REFERENCES.fetch_add(1, Ordering::SeqCst);
        ObjectCount
    }
}

impl Drop for ObjectCount {
    fn drop(&mut self) {
        REFERENCES.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Lets COM interface pointers live inside objects that other threads may touch.
/// DirectShow filters are free-threaded, so this is the contract we already have to honour.
pub(crate) struct ComSend<T>(pub T);
unsafe impl<T> Send for ComSend<T> {}
unsafe impl<T> Sync for ComSend<T> {}

pub(crate) fn module() -> HMODULE {
    HMODULE(MODULE.load(Ordering::Relaxed))
}

#[implement(IClassFactory)]
struct Factory {
    device: Device,
    _count: ObjectCount,
}

impl IClassFactory_Impl for Factory_Impl {
    fn CreateInstance(&self, outer: Ref<IUnknown>, iid: *const GUID, object: *mut *mut c_void) -> windows::core::Result<()> {
        if object.is_null() || iid.is_null() {
            return Err(E_POINTER.into());
        }
        unsafe { *object = std::ptr::null_mut() };
        if outer.is_some() {
            return Err(CLASS_E_NOAGGREGATION.into());
        }
        let filter = create_filter(self.device);
        unsafe { filter.query(iid, object).ok() }
    }

    fn LockServer(&self, lock: BOOL) -> windows::core::Result<()> {
        if lock.as_bool() {
            REFERENCES.fetch_add(1, Ordering::SeqCst);
        } else {
            REFERENCES.fetch_sub(1, Ordering::SeqCst);
        }
        Ok(())
    }
}

#[no_mangle]
extern "system" fn DllMain(instance: HMODULE, reason: u32, _reserved: *mut c_void) -> BOOL {
    if reason == DLL_PROCESS_ATTACH {
        MODULE.store(instance.0, Ordering::Relaxed);
        unsafe {
            let _ = DisableThreadLibraryCalls(instance);
        }
    }
    BOOL(1)
}

#[no_mangle]
extern "system" fn DllGetClassObject(clsid: *const GUID, iid: *const GUID, object: *mut *mut c_void) -> HRESULT {
    if clsid.is_null() || iid.is_null() || object.is_null() {
        return E_POINTER;
    }
    unsafe {
        *object = std::ptr::null_mut();
        let Some(device) = Device::from_clsid(&*clsid) else {
            return CLASS_E_CLASSNOTAVAILABLE;
        };
        let factory: IClassFactory = Factory { device, _count: ObjectCount::new() }.into();
        factory.query(iid, object)
    }
}

#[no_mangle]
extern "system" fn DllCanUnloadNow() -> HRESULT {
    if REFERENCES.load(Ordering::SeqCst) == 0 {
        S_OK
    } else {
        S_FALSE
    }
}

/// `regsvr32 obs-virtualsource.dll`: registers all four cameras and the audio device.
#[no_mangle]
extern "system" fn DllRegisterServer() -> HRESULT {
    register::install(vcam_core::MAX_CAMERAS, true).into()
}

/// `regsvr32 /u obs-virtualsource.dll`: removes every device.
#[no_mangle]
extern "system" fn DllUnregisterServer() -> HRESULT {
    register::uninstall().into()
}

/// `regsvr32 /n /i:"2" obs-virtualsource.dll`: registers exactly that many cameras (1 to 4).
/// Add `noaudio` (`/i:"1 noaudio"`) to leave the audio device out.
#[no_mangle]
extern "system" fn DllInstall(install: BOOL, command_line: PCWSTR) -> HRESULT {
    if !install.as_bool() {
        return register::uninstall().into();
    }
    let arguments = if command_line.is_null() { String::new() } else { unsafe { command_line.to_string().unwrap_or_default() } };
    let (cameras, audio) = register::parse_arguments(&arguments);
    register::install(cameras, audio).into()
}
