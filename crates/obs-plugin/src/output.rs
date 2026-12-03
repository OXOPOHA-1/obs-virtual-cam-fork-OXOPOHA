//! The `virtual_output` output: program video and audio into the shared-memory queues.

use std::ffi::c_void;
use std::sync::Mutex;

use vcam_core::audio::{self, AudioWriter};
use vcam_core::convert::copy_plane;
use vcam_core::shm::CreateError;
use vcam_core::video::{VideoWriter, MAX_DELAY_FRAMES};
use vcam_core::{CAMERA_NAMES, MAX_CAMERAS};

use crate::ffi::*;
use crate::{guard, info, keys, text, warning};

pub const OUTPUT_ID: &std::ffi::CStr = c"virtual_output";

struct State {
    video: Option<VideoWriter>,
    audio: Option<AudioWriter>,
    width: u32,
    height: u32,
    camera: usize,
    delay: u32,
    flip: bool,
    keep_aspect: bool,
}

struct Output {
    handle: *mut obs_output_t,
    state: Mutex<State>,
}

impl Output {
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

unsafe fn read_settings(state: &mut State, settings: *mut obs_data_t) {
    state.camera = (obs_data_get_int(settings, keys::TARGET.as_ptr()).max(0) as usize).min(MAX_CAMERAS - 1);
    state.delay = (obs_data_get_int(settings, keys::DELAY.as_ptr()).max(0) as u32).min(MAX_DELAY_FRAMES);
    state.flip = obs_data_get_bool(settings, keys::FLIP.as_ptr());
    state.keep_aspect = obs_data_get_bool(settings, keys::KEEP_RATIO.as_ptr());
}

unsafe extern "C" fn get_name(_type_data: *mut c_void) -> *const std::ffi::c_char {
    text(c"VirtualOutput")
}

unsafe extern "C" fn create(settings: *mut obs_data_t, handle: *mut obs_output_t) -> *mut c_void {
    guard(std::ptr::null_mut(), || {
        let mut state = State { video: None, audio: None, width: 0, height: 0, camera: 0, delay: 0, flip: false, keep_aspect: false };
        read_settings(&mut state, settings);
        Box::into_raw(Box::new(Output { handle, state: Mutex::new(state) })) as *mut c_void
    })
}

unsafe extern "C" fn destroy(data: *mut c_void) {
    guard((), || {
        if !data.is_null() {
            drop(Box::from_raw(data as *mut Output));
        }
    });
}

unsafe extern "C" fn start(data: *mut c_void) -> bool {
    guard(false, || {
        let output = &*(data as *const Output);
        let mut state = output.state();

        // NV12 needs even dimensions; OBS scales by the missing pixel if the canvas is odd.
        let width = obs_output_get_width(output.handle) & !1;
        let height = obs_output_get_height(output.handle) & !1;
        let interval = video_output_get_frame_time(obs_output_video(output.handle));

        let video = match VideoWriter::create(state.camera, width, height, interval, state.delay) {
            Ok(video) => video,
            Err(error) => {
                let message = match error {
                    CreateError::InUse => text(c"Error.InUse"),
                    _ => text(c"Error.StartFailed"),
                };
                obs_output_set_last_error(output.handle, message);
                warning!("cannot start on {}: {error}", CAMERA_NAMES[state.camera]);
                return false;
            }
        };
        video.set_keep_aspect(state.keep_aspect);

        // Ask OBS for exactly what the queue stores. When the canvas is already NV12 (the
        // default) this costs nothing; otherwise libobs converts once for all consumers.
        let conversion =
            video_scale_info { format: VIDEO_FORMAT_NV12, width, height, range: VIDEO_RANGE_PARTIAL, colorspace: VIDEO_CS_DEFAULT };
        obs_output_set_video_conversion(output.handle, &conversion);
        let audio_conversion = audio_convert_info {
            samples_per_sec: audio::SAMPLE_RATE,
            format: AUDIO_FORMAT_16BIT,
            speakers: SPEAKERS_STEREO,
            allow_clipping: false,
        };
        obs_output_set_audio_conversion(output.handle, &audio_conversion);

        if !obs_output_can_begin_data_capture(output.handle, 0) {
            obs_output_set_last_error(output.handle, text(c"Error.StartFailed"));
            return false;
        }

        // The audio device is shared by all cameras; whoever starts first feeds it.
        state.audio = AudioWriter::create().ok();
        state.video = Some(video);
        state.width = width;
        state.height = height;
        let camera = state.camera;
        let with_audio = state.audio.is_some();
        drop(state);

        if !obs_output_begin_data_capture(output.handle, 0) {
            let mut state = output.state();
            state.video = None;
            state.audio = None;
            return false;
        }
        info!("output started on {} ({width}x{height}, audio: {with_audio})", CAMERA_NAMES[camera]);
        true
    })
}

unsafe extern "C" fn stop(data: *mut c_void, _timestamp: u64) {
    guard((), || {
        let output = &*(data as *const Output);
        obs_output_end_data_capture(output.handle);
        let mut state = output.state();
        state.video = None;
        state.audio = None;
        info!("output stopped");
    });
}

unsafe extern "C" fn raw_video(data: *mut c_void, frame: *mut video_data) {
    guard((), || {
        let output = &*(data as *const Output);
        let frame = &*frame;
        let mut state = output.state();
        let (width, height, flip) = (state.width as usize, state.height as usize, state.flip);
        let Some(video) = state.video.as_mut() else {
            return;
        };
        let (luma_stride, chroma_stride) = (frame.linesize[0] as usize, frame.linesize[1] as usize);
        if frame.data[0].is_null() || frame.data[1].is_null() || luma_stride < width || chroma_stride < width {
            return;
        }
        let luma_src = std::slice::from_raw_parts(frame.data[0], luma_stride * (height - 1) + width);
        let chroma_src = std::slice::from_raw_parts(frame.data[1], chroma_stride * (height / 2 - 1) + width);
        video.write(width as u32, height as u32, frame.timestamp, |luma, chroma| {
            copy_plane(luma_src, luma_stride, luma, width, height, flip.then_some(1));
            copy_plane(chroma_src, chroma_stride, chroma, width, height / 2, flip.then_some(2));
        });
    });
}

unsafe extern "C" fn raw_audio(data: *mut c_void, frames: *mut audio_data) {
    guard((), || {
        let output = &*(data as *const Output);
        let frames = &*frames;
        if frames.data[0].is_null() {
            return;
        }
        if let Some(audio) = output.state().audio.as_mut() {
            let bytes = frames.frames as usize * audio::BLOCK_ALIGN as usize;
            audio.push(std::slice::from_raw_parts(frames.data[0], bytes));
        }
    });
}

unsafe extern "C" fn update(data: *mut c_void, settings: *mut obs_data_t) {
    guard((), || {
        let output = &*(data as *const Output);
        let mut state = output.state();
        let (camera, running) = (state.camera, state.video.is_some());
        read_settings(&mut state, settings);
        if running {
            // Flip and aspect apply immediately. The camera cannot change mid-stream, and the
            // delay only within what the running queue was sized for.
            state.camera = camera;
            let (keep_aspect, delay) = (state.keep_aspect, state.delay);
            if let Some(video) = &state.video {
                video.set_keep_aspect(keep_aspect);
                video.set_delay(delay);
            }
        }
    });
}

pub fn register() {
    let info = obs_output_info {
        id: OUTPUT_ID.as_ptr(),
        flags: OBS_OUTPUT_VIDEO | OBS_OUTPUT_AUDIO,
        get_name: Some(get_name),
        create: Some(create),
        destroy: Some(destroy),
        start: Some(start),
        stop: Some(stop),
        raw_video: Some(raw_video),
        raw_audio: Some(raw_audio),
        encoded_packet: None,
        update: Some(update),
        get_defaults: None,
    };
    unsafe { obs_register_output_s(&info, std::mem::size_of::<obs_output_info>()) };
}
