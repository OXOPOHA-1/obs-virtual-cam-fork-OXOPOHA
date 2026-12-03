//! `obs-virtualcam.dll`: the OBS Studio side of OBS Virtual Camera.
//!
//! It adds three things to OBS:
//! * an output that sends the program picture and sound to one of the virtual cameras,
//!   controlled from *Tools -> VirtualCam*;
//! * a filter that sends a single source to a camera of its own;
//! * the settings window behind that menu entry.

#![cfg(all(windows, target_arch = "x86_64"))]
// The exported functions follow the C signatures libobs expects, raw pointers included.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

mod control;
mod ffi;
mod filter;
mod output;

use std::ffi::{c_char, CStr, CString};
use std::sync::atomic::{AtomicPtr, Ordering};

use ffi::{lookup_t, obs_module_t};

/// Setting names. The filter's are the ones the original plugin used, so existing scene
/// collections keep their configuration.
pub(crate) mod keys {
    use std::ffi::CStr;
    pub const TARGET: &CStr = c"target";
    pub const DELAY: &CStr = c"delay";
    pub const FLIP: &CStr = c"flip";
    pub const KEEP_RATIO: &CStr = c"keep-ratio";
    pub const AUTO_START: &CStr = c"auto-start";
    pub const FOLLOW_START: &CStr = c"follow-start";
}

/// Oldest libobs this build claims compatibility with: 30.0.0.
const LIBOBS_API_VERSION: u32 = 30 << 24;

static MODULE: AtomicPtr<obs_module_t> = AtomicPtr::new(std::ptr::null_mut());
static LOOKUP: AtomicPtr<lookup_t> = AtomicPtr::new(std::ptr::null_mut());

pub(crate) fn module() -> *mut obs_module_t {
    MODULE.load(Ordering::Acquire)
}

/// Translated text for `key`, or the key itself if the locale has no entry.
/// The pointer stays valid until OBS changes the locale.
pub(crate) fn text(key: &CStr) -> *const c_char {
    let lookup = LOOKUP.load(Ordering::Acquire);
    let mut out = key.as_ptr();
    if !lookup.is_null() {
        unsafe { ffi::text_lookup_getstr(lookup, key.as_ptr(), &mut out) };
    }
    out
}

/// Like [`text`], as an owned Rust string.
pub(crate) fn text_string(key: &CStr) -> String {
    unsafe { CStr::from_ptr(text(key)) }.to_string_lossy().into_owned()
}

pub(crate) fn log(level: i32, message: &str) {
    if let Ok(message) = CString::new(message) {
        unsafe { ffi::blog(level, c"[obs-virtualcam] %s".as_ptr(), message.as_ptr()) };
    }
}

macro_rules! info {
    ($($arg:tt)*) => { $crate::log($crate::ffi::LOG_INFO, &format!($($arg)*)) };
}
macro_rules! warning {
    ($($arg:tt)*) => { $crate::log($crate::ffi::LOG_WARNING, &format!($($arg)*)) };
}
pub(crate) use {info, warning};

/// Runs `body`, turning a panic into a log line. A panic must never unwind into OBS.
pub(crate) fn guard<T>(fallback: T, body: impl FnOnce() -> T) -> T {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(body)) {
        Ok(value) => value,
        Err(_) => {
            log(ffi::LOG_ERROR, "internal error (panic) caught at the plugin boundary");
            fallback
        }
    }
}

#[no_mangle]
pub extern "C" fn obs_module_set_pointer(module: *mut obs_module_t) {
    MODULE.store(module, Ordering::Release);
}

#[no_mangle]
pub extern "C" fn obs_module_ver() -> u32 {
    LIBOBS_API_VERSION
}

#[no_mangle]
pub extern "C" fn obs_module_load() -> bool {
    guard(false, || {
        output::register();
        filter::register();
        control::init();
        info!("version {} loaded", env!("CARGO_PKG_VERSION"));
        true
    })
}

#[no_mangle]
pub extern "C" fn obs_module_unload() {
    guard((), || {
        control::shutdown();
        info!("unloaded");
    });
}

#[no_mangle]
pub extern "C" fn obs_module_set_locale(locale: *const c_char) {
    let fresh = unsafe { ffi::obs_module_load_locale(module(), c"en-US".as_ptr(), locale) };
    let old = LOOKUP.swap(fresh, Ordering::AcqRel);
    if !old.is_null() {
        unsafe { ffi::text_lookup_destroy(old) };
    }
}

#[no_mangle]
pub extern "C" fn obs_module_free_locale() {
    let old = LOOKUP.swap(std::ptr::null_mut(), Ordering::AcqRel);
    if !old.is_null() {
        unsafe { ffi::text_lookup_destroy(old) };
    }
}

#[no_mangle]
pub extern "C" fn obs_module_get_string(key: *const c_char, out: *mut *const c_char) -> bool {
    let lookup = LOOKUP.load(Ordering::Acquire);
    if lookup.is_null() || key.is_null() || out.is_null() {
        return false;
    }
    unsafe { ffi::text_lookup_getstr(lookup, key, out) }
}

#[no_mangle]
pub extern "C" fn obs_module_name() -> *const c_char {
    c"OBS Virtual Camera".as_ptr()
}

#[no_mangle]
pub extern "C" fn obs_module_description() -> *const c_char {
    c"Sends the program output or a single source to DirectShow virtual cameras (OBS-Camera 1-4).".as_ptr()
}

#[no_mangle]
pub extern "C" fn obs_module_author() -> *const c_char {
    c"OXOPOHA; based on obs-virtual-cam by CatxFish and contributors".as_ptr()
}
