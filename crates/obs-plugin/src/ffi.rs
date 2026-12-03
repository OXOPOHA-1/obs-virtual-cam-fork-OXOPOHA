//! Hand-written bindings for the part of libobs and the frontend API this plugin uses.
//!
//! They are linked as `raw-dylib`, so building needs neither OBS headers nor import libraries.
//! Every structure that OBS takes together with its size (`obs_source_info`, `obs_output_info`)
//! is declared only up to the last field we set: OBS zero-fills the rest.

#![allow(non_camel_case_types, dead_code)]

use std::ffi::{c_char, c_int, c_longlong, c_void};

macro_rules! opaque {
    ($($name:ident),* $(,)?) => {
        $(#[repr(C)] pub struct $name { _private: [u8; 0] })*
    };
}
opaque!(
    obs_module_t,
    obs_source_t,
    obs_output_t,
    obs_data_t,
    obs_properties_t,
    obs_property_t,
    video_t,
    audio_t,
    signal_handler_t,
    calldata_t,
    lookup_t,
    gs_texrender_t,
    gs_stagesurf_t,
    gs_texture_t,
    gs_effect_t,
);

pub const LOG_ERROR: c_int = 100;
pub const LOG_WARNING: c_int = 200;
pub const LOG_INFO: c_int = 300;

pub const MAX_AV_PLANES: usize = 8;

pub const VIDEO_FORMAT_NV12: c_int = 2;
pub const VIDEO_RANGE_PARTIAL: c_int = 1;
pub const VIDEO_CS_DEFAULT: c_int = 0;
pub const AUDIO_FORMAT_16BIT: c_int = 2;
pub const SPEAKERS_STEREO: c_int = 2;

pub const OBS_OUTPUT_VIDEO: u32 = 1 << 0;
pub const OBS_OUTPUT_AUDIO: u32 = 1 << 1;

pub const OBS_SOURCE_TYPE_INPUT: c_int = 0;
pub const OBS_SOURCE_TYPE_FILTER: c_int = 1;
pub const OBS_SOURCE_VIDEO: u32 = 1 << 0;
pub const OBS_SOURCE_CAP_DISABLED: u32 = 1 << 10;

pub const OBS_COMBO_TYPE_LIST: c_int = 2;
pub const OBS_COMBO_FORMAT_INT: c_int = 1;
pub const OBS_TEXT_INFO: c_int = 3;
pub const OBS_TEXT_INFO_NORMAL: c_int = 0;
pub const OBS_TEXT_INFO_WARNING: c_int = 1;
pub const OBS_TEXT_INFO_ERROR: c_int = 2;

pub const GS_BGRA: c_int = 5;
pub const GS_ZS_NONE: c_int = 0;
pub const GS_CLEAR_COLOR: u32 = 1 << 0;
pub const GS_BLEND_ZERO: c_int = 0;
pub const GS_BLEND_ONE: c_int = 1;

pub const OBS_FRONTEND_EVENT_EXIT: c_int = 17;
pub const OBS_FRONTEND_EVENT_FINISHED_LOADING: c_int = 26;
pub const OBS_FRONTEND_EVENT_VIRTUALCAM_STARTED: c_int = 31;
pub const OBS_FRONTEND_EVENT_VIRTUALCAM_STOPPED: c_int = 32;

#[repr(C)]
pub struct video_data {
    pub data: [*mut u8; MAX_AV_PLANES],
    pub linesize: [u32; MAX_AV_PLANES],
    pub timestamp: u64,
}

#[repr(C)]
pub struct audio_data {
    pub data: [*mut u8; MAX_AV_PLANES],
    pub frames: u32,
    pub timestamp: u64,
}

#[repr(C)]
pub struct video_scale_info {
    pub format: c_int,
    pub width: u32,
    pub height: u32,
    pub range: c_int,
    pub colorspace: c_int,
}

#[repr(C)]
pub struct audio_convert_info {
    pub samples_per_sec: u32,
    pub format: c_int,
    pub speakers: c_int,
    pub allow_clipping: bool,
}

#[repr(C)]
pub struct obs_video_info {
    pub graphics_module: *const c_char,
    pub fps_num: u32,
    pub fps_den: u32,
    pub base_width: u32,
    pub base_height: u32,
    pub output_width: u32,
    pub output_height: u32,
    pub output_format: c_int,
    pub adapter: u32,
    pub gpu_conversion: bool,
    pub colorspace: c_int,
    pub range: c_int,
    pub scale_type: c_int,
}

#[repr(C, align(16))]
pub struct vec4 {
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub w: f32,
}

/// Leading part of `struct obs_output_info`.
#[repr(C)]
pub struct obs_output_info {
    pub id: *const c_char,
    pub flags: u32,
    pub get_name: Option<unsafe extern "C" fn(*mut c_void) -> *const c_char>,
    pub create: Option<unsafe extern "C" fn(*mut obs_data_t, *mut obs_output_t) -> *mut c_void>,
    pub destroy: Option<unsafe extern "C" fn(*mut c_void)>,
    pub start: Option<unsafe extern "C" fn(*mut c_void) -> bool>,
    pub stop: Option<unsafe extern "C" fn(*mut c_void, u64)>,
    pub raw_video: Option<unsafe extern "C" fn(*mut c_void, *mut video_data)>,
    pub raw_audio: Option<unsafe extern "C" fn(*mut c_void, *mut audio_data)>,
    pub encoded_packet: Option<unsafe extern "C" fn(*mut c_void, *mut c_void)>,
    pub update: Option<unsafe extern "C" fn(*mut c_void, *mut obs_data_t)>,
    pub get_defaults: Option<unsafe extern "C" fn(*mut obs_data_t)>,
}

/// Leading part of `struct obs_source_info`.
#[repr(C)]
pub struct obs_source_info {
    pub id: *const c_char,
    pub type_: c_int,
    pub output_flags: u32,
    pub get_name: Option<unsafe extern "C" fn(*mut c_void) -> *const c_char>,
    pub create: Option<unsafe extern "C" fn(*mut obs_data_t, *mut obs_source_t) -> *mut c_void>,
    pub destroy: Option<unsafe extern "C" fn(*mut c_void)>,
    pub get_width: Option<unsafe extern "C" fn(*mut c_void) -> u32>,
    pub get_height: Option<unsafe extern "C" fn(*mut c_void) -> u32>,
    pub get_defaults: Option<unsafe extern "C" fn(*mut obs_data_t)>,
    pub get_properties: Option<unsafe extern "C" fn(*mut c_void) -> *mut obs_properties_t>,
    pub update: Option<unsafe extern "C" fn(*mut c_void, *mut obs_data_t)>,
    pub activate: Option<unsafe extern "C" fn(*mut c_void)>,
    pub deactivate: Option<unsafe extern "C" fn(*mut c_void)>,
    pub show: Option<unsafe extern "C" fn(*mut c_void)>,
    pub hide: Option<unsafe extern "C" fn(*mut c_void)>,
    pub video_tick: Option<unsafe extern "C" fn(*mut c_void, f32)>,
    pub video_render: Option<unsafe extern "C" fn(*mut c_void, *mut gs_effect_t)>,
}

pub type obs_property_clicked_t = unsafe extern "C" fn(*mut obs_properties_t, *mut obs_property_t, *mut c_void) -> bool;
pub type signal_callback_t = unsafe extern "C" fn(*mut c_void, *mut calldata_t);
pub type obs_frontend_cb = unsafe extern "C" fn(*mut c_void);
pub type obs_frontend_event_cb = unsafe extern "C" fn(c_int, *mut c_void);
pub type tick_callback_t = unsafe extern "C" fn(*mut c_void, f32);

#[link(name = "obs", kind = "raw-dylib")]
extern "C" {
    pub fn blog(level: c_int, format: *const c_char, ...);
    pub fn bfree(pointer: *mut c_void);
    pub fn os_gettime_ns() -> u64;

    pub fn obs_module_load_locale(module: *mut obs_module_t, default_locale: *const c_char, locale: *const c_char) -> *mut lookup_t;
    pub fn obs_module_get_config_path(module: *mut obs_module_t, file: *const c_char) -> *mut c_char;
    pub fn text_lookup_getstr(lookup: *mut lookup_t, key: *const c_char, out: *mut *const c_char) -> bool;
    pub fn text_lookup_destroy(lookup: *mut lookup_t);

    pub fn obs_register_output_s(info: *const obs_output_info, size: usize);
    pub fn obs_register_source_s(info: *const obs_source_info, size: usize);

    pub fn obs_output_create(
        id: *const c_char,
        name: *const c_char,
        settings: *mut obs_data_t,
        hotkeys: *mut obs_data_t,
    ) -> *mut obs_output_t;
    pub fn obs_output_release(output: *mut obs_output_t);
    pub fn obs_output_start(output: *mut obs_output_t) -> bool;
    pub fn obs_output_stop(output: *mut obs_output_t);
    pub fn obs_output_active(output: *const obs_output_t) -> bool;
    pub fn obs_output_update(output: *mut obs_output_t, settings: *mut obs_data_t);
    pub fn obs_output_video(output: *const obs_output_t) -> *mut video_t;
    pub fn obs_output_get_width(output: *const obs_output_t) -> u32;
    pub fn obs_output_get_height(output: *const obs_output_t) -> u32;
    pub fn obs_output_set_video_conversion(output: *mut obs_output_t, conversion: *const video_scale_info);
    pub fn obs_output_set_audio_conversion(output: *mut obs_output_t, conversion: *const audio_convert_info);
    pub fn obs_output_can_begin_data_capture(output: *const obs_output_t, flags: u32) -> bool;
    pub fn obs_output_begin_data_capture(output: *mut obs_output_t, flags: u32) -> bool;
    pub fn obs_output_end_data_capture(output: *mut obs_output_t);
    pub fn obs_output_get_signal_handler(output: *const obs_output_t) -> *mut signal_handler_t;
    pub fn obs_output_set_last_error(output: *mut obs_output_t, message: *const c_char);
    pub fn obs_output_get_last_error(output: *mut obs_output_t) -> *const c_char;
    pub fn video_output_get_frame_time(video: *const video_t) -> u64;

    pub fn signal_handler_connect(handler: *mut signal_handler_t, signal: *const c_char, callback: signal_callback_t, data: *mut c_void);
    pub fn signal_handler_disconnect(handler: *mut signal_handler_t, signal: *const c_char, callback: signal_callback_t, data: *mut c_void);

    pub fn obs_data_create() -> *mut obs_data_t;
    pub fn obs_data_create_from_json_file_safe(file: *const c_char, backup_ext: *const c_char) -> *mut obs_data_t;
    pub fn obs_data_save_json_safe(data: *mut obs_data_t, file: *const c_char, temp_ext: *const c_char, backup_ext: *const c_char) -> bool;
    pub fn obs_data_release(data: *mut obs_data_t);
    pub fn obs_data_get_int(data: *mut obs_data_t, name: *const c_char) -> c_longlong;
    pub fn obs_data_get_bool(data: *mut obs_data_t, name: *const c_char) -> bool;
    pub fn obs_data_set_default_int(data: *mut obs_data_t, name: *const c_char, value: c_longlong);
    pub fn obs_data_set_default_bool(data: *mut obs_data_t, name: *const c_char, value: bool);

    pub fn obs_properties_create() -> *mut obs_properties_t;
    pub fn obs_properties_get(props: *mut obs_properties_t, name: *const c_char) -> *mut obs_property_t;
    pub fn obs_properties_add_bool(props: *mut obs_properties_t, name: *const c_char, description: *const c_char) -> *mut obs_property_t;
    pub fn obs_properties_add_int_slider(
        props: *mut obs_properties_t,
        name: *const c_char,
        description: *const c_char,
        min: c_int,
        max: c_int,
        step: c_int,
    ) -> *mut obs_property_t;
    pub fn obs_properties_add_text(
        props: *mut obs_properties_t,
        name: *const c_char,
        description: *const c_char,
        kind: c_int,
    ) -> *mut obs_property_t;
    pub fn obs_properties_add_list(
        props: *mut obs_properties_t,
        name: *const c_char,
        description: *const c_char,
        kind: c_int,
        format: c_int,
    ) -> *mut obs_property_t;
    pub fn obs_properties_add_button2(
        props: *mut obs_properties_t,
        name: *const c_char,
        text: *const c_char,
        callback: obs_property_clicked_t,
        private: *mut c_void,
    ) -> *mut obs_property_t;
    pub fn obs_property_list_add_int(property: *mut obs_property_t, name: *const c_char, value: c_longlong) -> usize;
    pub fn obs_property_list_item_disable(property: *mut obs_property_t, index: usize, disabled: bool);
    pub fn obs_property_set_visible(property: *mut obs_property_t, visible: bool);
    pub fn obs_property_set_enabled(property: *mut obs_property_t, enabled: bool);
    pub fn obs_property_set_description(property: *mut obs_property_t, description: *const c_char);
    pub fn obs_property_set_long_description(property: *mut obs_property_t, description: *const c_char);
    pub fn obs_property_text_set_info_type(property: *mut obs_property_t, kind: c_int);

    pub fn obs_source_create_private(id: *const c_char, name: *const c_char, settings: *mut obs_data_t) -> *mut obs_source_t;
    pub fn obs_source_release(source: *mut obs_source_t);
    pub fn obs_source_update(source: *mut obs_source_t, settings: *mut obs_data_t);
    pub fn obs_source_update_properties(source: *mut obs_source_t);
    pub fn obs_source_get_settings(source: *const obs_source_t) -> *mut obs_data_t;
    pub fn obs_source_get_width(source: *mut obs_source_t) -> u32;
    pub fn obs_source_get_height(source: *mut obs_source_t) -> u32;
    pub fn obs_source_get_base_width(source: *mut obs_source_t) -> u32;
    pub fn obs_source_get_base_height(source: *mut obs_source_t) -> u32;
    pub fn obs_source_video_render(source: *mut obs_source_t);
    pub fn obs_source_skip_video_filter(filter: *mut obs_source_t);
    pub fn obs_filter_get_target(filter: *const obs_source_t) -> *mut obs_source_t;
    pub fn obs_filter_get_parent(filter: *const obs_source_t) -> *mut obs_source_t;

    pub fn obs_get_video_info(info: *mut obs_video_info) -> bool;
    pub fn obs_enter_graphics();
    pub fn obs_leave_graphics();
    pub fn obs_add_tick_callback(tick: tick_callback_t, param: *mut c_void);
    pub fn obs_remove_tick_callback(tick: tick_callback_t, param: *mut c_void);

    pub fn gs_texrender_create(format: c_int, zs_format: c_int) -> *mut gs_texrender_t;
    pub fn gs_texrender_destroy(texrender: *mut gs_texrender_t);
    pub fn gs_texrender_begin(texrender: *mut gs_texrender_t, cx: u32, cy: u32) -> bool;
    pub fn gs_texrender_end(texrender: *mut gs_texrender_t);
    pub fn gs_texrender_reset(texrender: *mut gs_texrender_t);
    pub fn gs_texrender_get_texture(texrender: *const gs_texrender_t) -> *mut gs_texture_t;
    pub fn gs_stagesurface_create(width: u32, height: u32, format: c_int) -> *mut gs_stagesurf_t;
    pub fn gs_stagesurface_destroy(surface: *mut gs_stagesurf_t);
    pub fn gs_stage_texture(dst: *mut gs_stagesurf_t, src: *mut gs_texture_t);
    pub fn gs_stagesurface_map(surface: *mut gs_stagesurf_t, data: *mut *mut u8, linesize: *mut u32) -> bool;
    pub fn gs_stagesurface_unmap(surface: *mut gs_stagesurf_t);
    pub fn gs_clear(flags: u32, color: *const vec4, depth: f32, stencil: u8);
    pub fn gs_ortho(left: f32, right: f32, top: f32, bottom: f32, near: f32, far: f32);
    pub fn gs_blend_state_push();
    pub fn gs_blend_state_pop();
    pub fn gs_blend_function(src: c_int, dest: c_int);
    pub fn gs_matrix_scale3f(x: f32, y: f32, z: f32);
    pub fn gs_matrix_translate3f(x: f32, y: f32, z: f32);
}

#[link(name = "obs-frontend-api", kind = "raw-dylib")]
extern "C" {
    pub fn obs_frontend_add_tools_menu_item(name: *const c_char, callback: obs_frontend_cb, private: *mut c_void);
    pub fn obs_frontend_open_source_properties(source: *mut obs_source_t);
    pub fn obs_frontend_add_event_callback(callback: obs_frontend_event_cb, private: *mut c_void);
    pub fn obs_frontend_remove_event_callback(callback: obs_frontend_event_cb, private: *mut c_void);
}
