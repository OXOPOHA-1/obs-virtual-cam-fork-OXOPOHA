//! Owns the program output and the settings window behind *Tools -> VirtualCam*.
//!
//! OBS can only show its native properties dialog for a source, so the settings live in a
//! private, never-rendered source. That gives us a window that looks and behaves like every
//! other OBS dialog (theme, translation, OK/Cancel) without linking against Qt.

use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
use std::sync::Mutex;

use vcam_core::video::MAX_DELAY_FRAMES;
use vcam_core::{CAMERA_NAMES, MAX_CAMERAS};

use crate::ffi::*;
use crate::output::OUTPUT_ID;
use crate::{guard, keys, module, text, text_string, warning};

const SETTINGS_ID: &CStr = c"obs-virtualcam-settings";
const SETTINGS_FILE: &CStr = c"settings.json";
const BUTTON_START: &CStr = c"start";
const BUTTON_STOP: &CStr = c"stop";
const STATUS: &CStr = c"status";

struct Control {
    output: *mut obs_output_t,
    source: *mut obs_source_t,
    auto_start: AtomicBool,
    follow_start: AtomicBool,
    /// Why the last start attempt failed, shown in the settings window.
    error: Mutex<Option<String>>,
}

static CONTROL: AtomicPtr<Control> = AtomicPtr::new(std::ptr::null_mut());
static FINISHED_LOADING: AtomicBool = AtomicBool::new(false);
static EXITING: AtomicBool = AtomicBool::new(false);

/// `true` once OBS has announced that it is shutting down.
pub fn exiting() -> bool {
    EXITING.load(Ordering::Acquire)
}

/// `true` once OBS has loaded its scene collection for the first time.
pub fn finished_loading() -> bool {
    FINISHED_LOADING.load(Ordering::Acquire)
}

fn control() -> Option<&'static Control> {
    unsafe { CONTROL.load(Ordering::Acquire).as_ref() }
}

impl Control {
    fn active(&self) -> bool {
        unsafe { obs_output_active(self.output) }
    }

    fn set_error(&self, error: Option<String>) {
        *self.error.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = error;
    }

    unsafe fn start(&self) -> bool {
        if self.active() {
            return true;
        }
        self.set_error(None);
        // The output reads the camera and delay when it starts, so hand it the current settings.
        let settings = obs_source_get_settings(self.source);
        obs_output_update(self.output, settings);
        obs_data_release(settings);

        let started = obs_output_start(self.output);
        if !started {
            let reason = obs_output_get_last_error(self.output);
            let reason =
                if reason.is_null() { text_string(c"Error.StartFailed") } else { CStr::from_ptr(reason).to_string_lossy().into_owned() };
            warning!("start failed: {reason}");
            self.set_error(Some(reason));
        }
        started
    }

    unsafe fn stop(&self) {
        if self.active() {
            obs_output_stop(self.output);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Properties shared by the settings window and the source filter
// ---------------------------------------------------------------------------------------------

/// Adds camera, buffering and behaviour settings to a properties object.
pub unsafe fn add_common_properties(props: *mut obs_properties_t) {
    let target = obs_properties_add_list(props, keys::TARGET.as_ptr(), text(c"Target"), OBS_COMBO_TYPE_LIST, OBS_COMBO_FORMAT_INT);
    for (index, name) in CAMERA_NAMES.iter().enumerate() {
        if let Ok(name) = CString::new(*name) {
            obs_property_list_add_int(target, name.as_ptr(), index as i64);
        }
    }
    let _ = MAX_CAMERAS;
    let delay = obs_properties_add_int_slider(props, keys::DELAY.as_ptr(), text(c"DelayFrame"), 0, MAX_DELAY_FRAMES as c_int, 1);
    obs_property_set_long_description(delay, text(c"DelayFrame.Tip"));
    obs_properties_add_bool(props, keys::FLIP.as_ptr(), text(c"HorizontalFlip"));
    let ratio = obs_properties_add_bool(props, keys::KEEP_RATIO.as_ptr(), text(c"KeepAspectRatio"));
    obs_property_set_long_description(ratio, text(c"KeepAspectRatio.Tip"));
    obs_properties_add_bool(props, keys::AUTO_START.as_ptr(), text(c"AutoStart"));
    obs_properties_add_bool(props, keys::FOLLOW_START.as_ptr(), text(c"FollowStart"));
}

pub unsafe fn set_common_defaults(settings: *mut obs_data_t) {
    obs_data_set_default_int(settings, keys::TARGET.as_ptr(), 0);
    obs_data_set_default_int(settings, keys::DELAY.as_ptr(), 0);
    obs_data_set_default_bool(settings, keys::FLIP.as_ptr(), false);
    obs_data_set_default_bool(settings, keys::KEEP_RATIO.as_ptr(), false);
    obs_data_set_default_bool(settings, keys::AUTO_START.as_ptr(), false);
    obs_data_set_default_bool(settings, keys::FOLLOW_START.as_ptr(), false);
}

// ---------------------------------------------------------------------------------------------
// The settings source
// ---------------------------------------------------------------------------------------------

unsafe extern "C" fn settings_name(_type_data: *mut c_void) -> *const c_char {
    text(c"VirtualCam")
}

unsafe extern "C" fn settings_create(_settings: *mut obs_data_t, source: *mut obs_source_t) -> *mut c_void {
    // The source carries no state of its own; any non-null pointer tells OBS creation worked.
    source as *mut c_void
}

unsafe extern "C" fn settings_destroy(_data: *mut c_void) {}

unsafe extern "C" fn settings_defaults(settings: *mut obs_data_t) {
    set_common_defaults(settings);
}

/// Path of the file the settings are kept in, creating its folder if needed.
unsafe fn settings_path() -> Option<CString> {
    let raw = obs_module_get_config_path(module(), SETTINGS_FILE.as_ptr());
    if raw.is_null() {
        return None;
    }
    let path = CStr::from_ptr(raw).to_owned();
    bfree(raw as *mut c_void);
    if let Some(parent) = std::path::Path::new(&*path.to_string_lossy()).parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    Some(path)
}

unsafe extern "C" fn settings_update(_data: *mut c_void, settings: *mut obs_data_t) {
    guard((), || {
        let Some(control) = control() else {
            return;
        };
        control.auto_start.store(obs_data_get_bool(settings, keys::AUTO_START.as_ptr()), Ordering::Release);
        control.follow_start.store(obs_data_get_bool(settings, keys::FOLLOW_START.as_ptr()), Ordering::Release);
        // Flip and aspect take effect on a running output immediately.
        obs_output_update(control.output, settings);
        if let Some(path) = settings_path() {
            if !obs_data_save_json_safe(settings, path.as_ptr(), c"tmp".as_ptr(), c"bak".as_ptr()) {
                warning!("could not save settings to {}", path.to_string_lossy());
            }
        }
    });
}

thread_local! {
    /// Set while one of our buttons is being handled on this thread.
    static IN_BUTTON: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Runs a button handler with [`IN_BUTTON`] set, then brings the window's status line and
/// buttons up to date. OBS redraws the *existing* properties after a click (it does not ask for
/// new ones), so they have to be changed in place.
unsafe fn button(props: *mut obs_properties_t, action: impl FnOnce(&Control)) -> bool {
    guard(false, || {
        IN_BUTTON.with(|flag| flag.set(true));
        if let Some(control) = control() {
            action(control);
            unsafe { apply_state(control, props) };
        }
        IN_BUTTON.with(|flag| flag.set(false));
        true
    })
}

unsafe extern "C" fn clicked_start(props: *mut obs_properties_t, _property: *mut obs_property_t, _data: *mut c_void) -> bool {
    button(props, |control| {
        unsafe { control.start() };
    })
}

unsafe extern "C" fn clicked_stop(props: *mut obs_properties_t, _property: *mut obs_property_t, _data: *mut c_void) -> bool {
    button(props, |control| unsafe { control.stop() })
}

/// Sets everything in the window that depends on whether the output is running.
unsafe fn apply_state(control: &Control, props: *mut obs_properties_t) {
    let active = control.active();
    let error = control.error.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone();
    let (message, kind) = if active {
        let settings = obs_source_get_settings(control.source);
        let camera = (obs_data_get_int(settings, keys::TARGET.as_ptr()).max(0) as usize).min(MAX_CAMERAS - 1);
        obs_data_release(settings);
        (text_string(c"Status.Running").replace("%1", CAMERA_NAMES[camera]), OBS_TEXT_INFO_NORMAL)
    } else if let Some(error) = error {
        (error, OBS_TEXT_INFO_ERROR)
    } else {
        (text_string(c"Status.Stopped"), OBS_TEXT_INFO_NORMAL)
    };
    // The status line is an info text whose description is the message itself.
    let status = obs_properties_get(props, STATUS.as_ptr());
    if let Ok(message) = CString::new(message) {
        obs_property_set_description(status, message.as_ptr());
    }
    obs_property_text_set_info_type(status, kind);

    // Camera and delay are read when the output starts; greying them out says so.
    obs_property_set_enabled(obs_properties_get(props, keys::TARGET.as_ptr()), !active);
    obs_property_set_enabled(obs_properties_get(props, keys::DELAY.as_ptr()), !active);
    obs_property_set_visible(obs_properties_get(props, BUTTON_START.as_ptr()), !active);
    obs_property_set_visible(obs_properties_get(props, BUTTON_STOP.as_ptr()), active);
}

unsafe extern "C" fn settings_properties(_data: *mut c_void) -> *mut obs_properties_t {
    guard(std::ptr::null_mut(), || {
        let props = obs_properties_create();
        let Some(control) = control() else {
            return props;
        };
        obs_properties_add_text(props, STATUS.as_ptr(), c"".as_ptr(), OBS_TEXT_INFO);
        add_common_properties(props);
        obs_properties_add_button2(props, BUTTON_START.as_ptr(), text(c"StartOutput"), clicked_start, std::ptr::null_mut());
        obs_properties_add_button2(props, BUTTON_STOP.as_ptr(), text(c"StopOutput"), clicked_stop, std::ptr::null_mut());
        apply_state(control, props);
        props
    })
}

// ---------------------------------------------------------------------------------------------
// Frontend glue
// ---------------------------------------------------------------------------------------------

unsafe extern "C" fn menu_clicked(_data: *mut c_void) {
    guard((), || {
        if let Some(control) = control() {
            obs_frontend_open_source_properties(control.source);
        }
    });
}

/// The output started or stopped on its own (or failed): refresh an open settings window.
unsafe extern "C" fn output_changed(_data: *mut c_void, _call: *mut calldata_t) {
    guard((), || {
        // OBS rebuilds the window synchronously when asked from the UI thread, destroying the
        // very button whose click is still being handled further up the stack. In that case the
        // button's return value already asks for a rebuild, safely, after the click is done.
        if IN_BUTTON.with(|flag| flag.get()) {
            return;
        }
        if let Some(control) = control() {
            obs_source_update_properties(control.source);
        }
    });
}

unsafe extern "C" fn frontend_event(event: c_int, _data: *mut c_void) {
    guard((), || {
        if event == OBS_FRONTEND_EVENT_FINISHED_LOADING {
            FINISHED_LOADING.store(true, Ordering::Release);
        }
        if event == OBS_FRONTEND_EVENT_EXIT {
            EXITING.store(true, Ordering::Release);
        }
        let Some(control) = control() else {
            return;
        };
        match event {
            OBS_FRONTEND_EVENT_FINISHED_LOADING if control.auto_start.load(Ordering::Acquire) => {
                control.start();
            }
            OBS_FRONTEND_EVENT_VIRTUALCAM_STARTED if control.follow_start.load(Ordering::Acquire) => {
                control.start();
            }
            OBS_FRONTEND_EVENT_VIRTUALCAM_STOPPED if control.follow_start.load(Ordering::Acquire) => control.stop(),
            // Sources and outputs must be gone before OBS tears libobs down.
            OBS_FRONTEND_EVENT_EXIT => shutdown(),
            _ => {}
        }
    });
}

pub fn init() {
    unsafe {
        let info = obs_source_info {
            id: SETTINGS_ID.as_ptr(),
            type_: OBS_SOURCE_TYPE_INPUT,
            // Hidden from the "add source" menu; it only exists to carry the settings window.
            output_flags: OBS_SOURCE_CAP_DISABLED,
            get_name: Some(settings_name),
            create: Some(settings_create),
            destroy: Some(settings_destroy),
            get_width: None,
            get_height: None,
            get_defaults: Some(settings_defaults),
            get_properties: Some(settings_properties),
            update: Some(settings_update),
            activate: None,
            deactivate: None,
            show: None,
            hide: None,
            video_tick: None,
            video_render: None,
        };
        obs_register_source_s(&info, std::mem::size_of::<obs_source_info>());

        let mut settings = match settings_path() {
            Some(path) => obs_data_create_from_json_file_safe(path.as_ptr(), c"bak".as_ptr()),
            None => std::ptr::null_mut(),
        };
        if settings.is_null() {
            settings = obs_data_create();
        }

        let output = obs_output_create(OUTPUT_ID.as_ptr(), c"VirtualOutput".as_ptr(), settings, std::ptr::null_mut());
        let source = obs_source_create_private(SETTINGS_ID.as_ptr(), text(c"VirtualCam"), settings);
        if output.is_null() || source.is_null() {
            warning!("could not create the output or its settings; the Tools menu entry is unavailable");
            if !output.is_null() {
                obs_output_release(output);
            }
            if !source.is_null() {
                obs_source_release(source);
            }
            obs_data_release(settings);
            return;
        }

        // Read through the source so defaults apply to values the file does not mention.
        let effective = obs_source_get_settings(source);
        let control = Box::new(Control {
            output,
            source,
            auto_start: AtomicBool::new(obs_data_get_bool(effective, keys::AUTO_START.as_ptr())),
            follow_start: AtomicBool::new(obs_data_get_bool(effective, keys::FOLLOW_START.as_ptr())),
            error: Mutex::new(None),
        });
        obs_data_release(effective);
        obs_data_release(settings);
        crate::info!(
            "settings: {} (auto-start: {}, follow built-in: {})",
            settings_path().map(|path| path.to_string_lossy().into_owned()).unwrap_or_default(),
            control.auto_start.load(Ordering::Acquire),
            control.follow_start.load(Ordering::Acquire),
        );
        CONTROL.store(Box::into_raw(control), Ordering::Release);

        let signals = obs_output_get_signal_handler(output);
        signal_handler_connect(signals, c"start".as_ptr(), output_changed, std::ptr::null_mut());
        signal_handler_connect(signals, c"stop".as_ptr(), output_changed, std::ptr::null_mut());

        obs_frontend_add_tools_menu_item(text(c"VirtualCam"), menu_clicked, std::ptr::null_mut());
        obs_frontend_add_event_callback(frontend_event, std::ptr::null_mut());
    }
}

/// Stops and releases everything. Safe to call more than once.
pub fn shutdown() {
    let raw = CONTROL.swap(std::ptr::null_mut(), Ordering::AcqRel);
    if raw.is_null() {
        return;
    }
    unsafe {
        let control = Box::from_raw(raw);
        if !exiting() {
            obs_frontend_remove_event_callback(frontend_event, std::ptr::null_mut());
        }
        let signals = obs_output_get_signal_handler(control.output);
        signal_handler_disconnect(signals, c"start".as_ptr(), output_changed, std::ptr::null_mut());
        signal_handler_disconnect(signals, c"stop".as_ptr(), output_changed, std::ptr::null_mut());
        control.stop();
        obs_output_release(control.output);
        obs_source_release(control.source);
    }
}
