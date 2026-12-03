//! The `virtualcam-filter` source filter: sends one source to a virtual camera of its own.
//!
//! The filter does not change the picture of the source it is attached to. While active it
//! renders that source into a texture once per frame and reads it back *asynchronously*: the
//! texture is copied into a staging surface now and mapped on the next frame, when the GPU has
//! long finished the copy. Mapping straight away, as the original plugin did, stalls the whole
//! render pipeline on every frame.

use std::ffi::{c_char, c_int, c_void};
use std::sync::Mutex;

use vcam_core::convert::bgra_to_nv12;
use vcam_core::video::{self, VideoWriter, MAX_DELAY_FRAMES, MAX_DIMENSION, MIN_DIMENSION};
use vcam_core::{CAMERA_NAMES, MAX_CAMERAS};

use crate::ffi::*;
use crate::{control, guard, info, keys, text, warning};

const FILTER_ID: &std::ffi::CStr = c"virtualcam-filter";
const BUTTON_START: &std::ffi::CStr = c"start";
const BUTTON_STOP: &std::ffi::CStr = c"stop";

struct Staged {
    width: u32,
    height: u32,
    timestamp: u64,
}

struct State {
    active: bool,
    camera: usize,
    delay: u32,
    flip: bool,
    keep_aspect: bool,
    auto_start: bool,
    follow_start: bool,

    writer: Option<VideoWriter>,
    /// Set when the queue could not be created; cleared by the next explicit start.
    failed: bool,
    texrender: *mut gs_texrender_t,
    surfaces: [*mut gs_stagesurf_t; 2],
    surface_size: (u32, u32),
    staged: [Option<Staged>; 2],
    current: usize,
}

struct Filter {
    source: *mut obs_source_t,
    state: Mutex<State>,
}

impl Filter {
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Starts sending. The queue itself is created on the first frame, when the size of the
    /// source is known; that also makes auto-start work before the filter is attached.
    unsafe fn start(&self) -> bool {
        let mut state = self.state();
        if state.active {
            return true;
        }
        if video::in_use(state.camera) {
            warning!("filter cannot start: {} is already in use", CAMERA_NAMES[state.camera]);
            return false;
        }
        state.active = true;
        state.failed = false;
        drop(state);
        obs_add_tick_callback(tick, self as *const Filter as *mut c_void);
        info!("filter started");
        true
    }

    unsafe fn stop(&self) {
        {
            let state = self.state();
            if !state.active {
                return;
            }
        }
        // Not under the lock: OBS waits for a running tick to finish, and the tick takes the lock.
        obs_remove_tick_callback(tick, self as *const Filter as *mut c_void);
        let mut state = self.state();
        state.active = false;
        state.writer = None;
        state.staged = [None, None];
        info!("filter stopped");
    }
}

unsafe fn release_graphics(state: &mut State) {
    obs_enter_graphics();
    for surface in &mut state.surfaces {
        if !surface.is_null() {
            gs_stagesurface_destroy(*surface);
            *surface = std::ptr::null_mut();
        }
    }
    if !state.texrender.is_null() {
        gs_texrender_destroy(state.texrender);
        state.texrender = std::ptr::null_mut();
    }
    obs_leave_graphics();
    state.staged = [None, None];
    state.surface_size = (0, 0);
}

/// Called by OBS once per rendered frame while the filter is active.
unsafe extern "C" fn tick(data: *mut c_void, _seconds: f32) {
    guard((), || {
        let filter = &*(data as *const Filter);
        let mut locked = filter.state();
        let state = &mut *locked;
        if !state.active || state.failed {
            return;
        }
        let target = obs_filter_get_target(filter.source);
        if target.is_null() {
            return;
        }
        let width = (obs_source_get_width(target) & !1).min(MAX_DIMENSION);
        let height = (obs_source_get_height(target) & !1).min(MAX_DIMENSION);
        if width < MIN_DIMENSION || height < MIN_DIMENSION {
            return; // The source has no picture yet.
        }

        // (Re)create the queue if there is none or the source outgrew it. Sizing it for the
        // canvas as well lets a source change size without interrupting the camera.
        let fits = state.writer.as_ref().is_some_and(|writer| width <= writer.max_size().0 && height <= writer.max_size().1);
        if !fits {
            state.writer = None;
            let mut canvas = std::mem::zeroed::<obs_video_info>();
            let have_canvas = obs_get_video_info(&mut canvas);
            let (canvas_width, canvas_height, interval) = if have_canvas && canvas.fps_num > 0 {
                (canvas.base_width & !1, canvas.base_height & !1, canvas.fps_den as u64 * 1_000_000_000 / canvas.fps_num as u64)
            } else {
                (0, 0, 33_333_333)
            };
            let max_width = width.max(canvas_width).min(MAX_DIMENSION);
            let max_height = height.max(canvas_height).min(MAX_DIMENSION);
            match VideoWriter::create(state.camera, max_width, max_height, interval, state.delay) {
                Ok(writer) => {
                    writer.set_keep_aspect(state.keep_aspect);
                    state.writer = Some(writer);
                }
                Err(error) => {
                    warning!("filter cannot send to {}: {error}", CAMERA_NAMES[state.camera]);
                    state.failed = true;
                    return;
                }
            }
        }

        let timestamp = os_gettime_ns();
        obs_enter_graphics();

        if state.texrender.is_null() {
            state.texrender = gs_texrender_create(GS_BGRA, GS_ZS_NONE);
        }
        if state.surface_size != (width, height) {
            for surface in &mut state.surfaces {
                if !surface.is_null() {
                    gs_stagesurface_destroy(*surface);
                }
                *surface = gs_stagesurface_create(width, height, GS_BGRA);
            }
            state.surface_size = (width, height);
            state.staged = [None, None];
        }

        gs_texrender_reset(state.texrender);
        let rendered = gs_texrender_begin(state.texrender, width, height);
        if rendered {
            let clear = vec4 { x: 0.0, y: 0.0, z: 0.0, w: 0.0 };
            gs_clear(GS_CLEAR_COLOR, &clear, 0.0, 0);
            gs_ortho(0.0, width as f32, 0.0, height as f32, -100.0, 100.0);
            if state.flip {
                gs_matrix_scale3f(-1.0, 1.0, 1.0);
                gs_matrix_translate3f(-(width as f32), 0.0, 0.0);
            }
            gs_blend_state_push();
            gs_blend_function(GS_BLEND_ONE, GS_BLEND_ZERO);
            obs_source_video_render(target);
            gs_blend_state_pop();
            gs_texrender_end(state.texrender);
        }

        let (current, previous) = (state.current, 1 - state.current);

        // Collect the frame staged on the previous tick: its copy has finished by now.
        if let (Some(staged), false) = (state.staged[previous].take(), state.surfaces[previous].is_null()) {
            let mut pixels: *mut u8 = std::ptr::null_mut();
            let mut stride = 0u32;
            if gs_stagesurface_map(state.surfaces[previous], &mut pixels, &mut stride) {
                let (w, h, stride) = (staged.width as usize, staged.height as usize, stride as usize);
                if !pixels.is_null() && stride >= w * 4 {
                    let source = std::slice::from_raw_parts(pixels, stride * (h - 1) + w * 4);
                    if let Some(writer) = state.writer.as_mut() {
                        writer.write(staged.width, staged.height, staged.timestamp, |luma, chroma| {
                            bgra_to_nv12(source, stride, w, h, luma, chroma);
                        });
                    }
                }
                gs_stagesurface_unmap(state.surfaces[previous]);
            }
        }

        // Queue this frame's copy; it is picked up on the next tick.
        if rendered && !state.surfaces[current].is_null() {
            gs_stage_texture(state.surfaces[current], gs_texrender_get_texture(state.texrender));
            state.staged[current] = Some(Staged { width, height, timestamp });
        }
        state.current = previous;

        obs_leave_graphics();
    });
}

unsafe fn read_settings(state: &mut State, settings: *mut obs_data_t) {
    let camera = (obs_data_get_int(settings, keys::TARGET.as_ptr()).max(0) as usize).min(MAX_CAMERAS - 1);
    let delay = (obs_data_get_int(settings, keys::DELAY.as_ptr()).max(0) as u32).min(MAX_DELAY_FRAMES);
    if !state.active {
        state.camera = camera; // The camera cannot change while frames are flowing.
        state.delay = delay;
    }
    state.flip = obs_data_get_bool(settings, keys::FLIP.as_ptr());
    state.keep_aspect = obs_data_get_bool(settings, keys::KEEP_RATIO.as_ptr());
    state.auto_start = obs_data_get_bool(settings, keys::AUTO_START.as_ptr());
    state.follow_start = obs_data_get_bool(settings, keys::FOLLOW_START.as_ptr());
    if let Some(writer) = &state.writer {
        writer.set_keep_aspect(state.keep_aspect);
        writer.set_delay(delay);
    }
}

unsafe extern "C" fn frontend_event(event: c_int, data: *mut c_void) {
    guard((), || {
        let filter = &*(data as *const Filter);
        let (auto_start, follow_start) = {
            let state = filter.state();
            (state.auto_start, state.follow_start)
        };
        match event {
            OBS_FRONTEND_EVENT_FINISHED_LOADING if auto_start => {
                filter.start();
            }
            OBS_FRONTEND_EVENT_VIRTUALCAM_STARTED if follow_start => {
                filter.start();
            }
            OBS_FRONTEND_EVENT_VIRTUALCAM_STOPPED if follow_start => filter.stop(),
            OBS_FRONTEND_EVENT_EXIT => filter.stop(),
            _ => {}
        }
    });
}

unsafe extern "C" fn get_name(_type_data: *mut c_void) -> *const c_char {
    text(c"VirtualCam")
}

unsafe extern "C" fn create(settings: *mut obs_data_t, source: *mut obs_source_t) -> *mut c_void {
    guard(std::ptr::null_mut(), || {
        let mut state = State {
            active: false,
            camera: 0,
            delay: 0,
            flip: false,
            keep_aspect: false,
            auto_start: false,
            follow_start: false,
            writer: None,
            failed: false,
            texrender: std::ptr::null_mut(),
            surfaces: [std::ptr::null_mut(); 2],
            surface_size: (0, 0),
            staged: [None, None],
            current: 0,
        };
        read_settings(&mut state, settings);
        let auto_start = state.auto_start;
        let filter = Box::into_raw(Box::new(Filter { source, state: Mutex::new(state) }));
        obs_frontend_add_event_callback(frontend_event, filter as *mut c_void);
        // Filters created after OBS finished loading (a scene collection switch, a new filter
        // loaded with saved settings) never see the "finished loading" event, so start here.
        if auto_start && control::finished_loading() {
            (*filter).start();
        }
        filter as *mut c_void
    })
}

unsafe extern "C" fn destroy(data: *mut c_void) {
    guard((), || {
        if data.is_null() {
            return;
        }
        let filter = Box::from_raw(data as *mut Filter);
        // Sources can outlive the frontend during shutdown; by then its callback list is gone.
        if !control::exiting() {
            obs_frontend_remove_event_callback(frontend_event, data);
        }
        filter.stop();
        release_graphics(&mut filter.state());
    });
}

unsafe extern "C" fn update(data: *mut c_void, settings: *mut obs_data_t) {
    guard((), || {
        let filter = &*(data as *const Filter);
        read_settings(&mut filter.state(), settings);
    });
}

unsafe extern "C" fn video_render(data: *mut c_void, _effect: *mut gs_effect_t) {
    // The filter is invisible in the source's own picture: just pass it through.
    //
    // OBS can still call this for a moment after the filter was removed from its source, and
    // `obs_source_skip_video_filter` dereferences the parent without checking.
    let source = (*(data as *const Filter)).source;
    if !obs_filter_get_parent(source).is_null() {
        obs_source_skip_video_filter(source);
    }
}

unsafe extern "C" fn clicked_start(props: *mut obs_properties_t, _property: *mut obs_property_t, data: *mut c_void) -> bool {
    guard(false, || {
        let filter = &*(data as *const Filter);
        let started = filter.start();
        obs_property_set_visible(obs_properties_get(props, BUTTON_START.as_ptr()), !started);
        obs_property_set_visible(obs_properties_get(props, BUTTON_STOP.as_ptr()), started);
        true
    })
}

unsafe extern "C" fn clicked_stop(props: *mut obs_properties_t, _property: *mut obs_property_t, data: *mut c_void) -> bool {
    guard(false, || {
        let filter = &*(data as *const Filter);
        filter.stop();
        obs_property_set_visible(obs_properties_get(props, BUTTON_START.as_ptr()), true);
        obs_property_set_visible(obs_properties_get(props, BUTTON_STOP.as_ptr()), false);
        true
    })
}

unsafe extern "C" fn get_properties(data: *mut c_void) -> *mut obs_properties_t {
    guard(std::ptr::null_mut(), || {
        let props = obs_properties_create();
        control::add_common_properties(props);
        let active = !data.is_null() && (*(data as *const Filter)).state().active;
        let start = obs_properties_add_button2(props, BUTTON_START.as_ptr(), text(c"StartOutput"), clicked_start, data);
        let stop = obs_properties_add_button2(props, BUTTON_STOP.as_ptr(), text(c"StopOutput"), clicked_stop, data);
        obs_property_set_visible(start, !active);
        obs_property_set_visible(stop, active);
        props
    })
}

unsafe extern "C" fn get_defaults(settings: *mut obs_data_t) {
    control::set_common_defaults(settings);
}

pub fn register() {
    let info = obs_source_info {
        id: FILTER_ID.as_ptr(),
        type_: OBS_SOURCE_TYPE_FILTER,
        output_flags: OBS_SOURCE_VIDEO,
        get_name: Some(get_name),
        create: Some(create),
        destroy: Some(destroy),
        get_width: None,
        get_height: None,
        get_defaults: Some(get_defaults),
        get_properties: Some(get_properties),
        update: Some(update),
        activate: None,
        deactivate: None,
        show: None,
        hide: None,
        video_tick: None,
        video_render: Some(video_render),
    };
    unsafe { obs_register_source_s(&info, std::mem::size_of::<obs_source_info>()) };
}
