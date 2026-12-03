//! Code shared by the OBS plugin (the writer) and the DirectShow camera (the reader).
//!
//! The two halves live in different processes and may even have different bitness, so everything
//! that crosses between them is defined here: the names and layout of the shared-memory queues,
//! and the pixel routines that turn an NV12 frame into whatever the consuming application asked for.

#![cfg(windows)]

pub mod audio;
pub mod clock;
pub mod convert;
pub mod placeholder;
pub mod shm;
pub mod video;

/// Number of independent virtual cameras the plugin can feed.
pub const MAX_CAMERAS: usize = 4;

/// Friendly device names, as applications see them in their camera list.
pub const CAMERA_NAMES: [&str; MAX_CAMERAS] = ["OBS-Camera", "OBS-Camera2", "OBS-Camera3", "OBS-Camera4"];

/// Friendly name of the audio capture device.
pub const AUDIO_NAME: &str = "OBS-Audio";

/// State of a queue as published by its writer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum QueueState {
    /// The writer is gone or shutting down.
    Stopped = 0,
    /// The queue exists but nothing has been written yet.
    Starting = 1,
    /// At least one frame is available.
    Ready = 2,
}

impl QueueState {
    pub(crate) fn from_raw(value: u32) -> Self {
        match value {
            1 => QueueState::Starting,
            2 => QueueState::Ready,
            _ => QueueState::Stopped,
        }
    }
}
