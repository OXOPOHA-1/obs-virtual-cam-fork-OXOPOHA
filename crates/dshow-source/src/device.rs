//! The devices this DLL implements and their COM class identifiers.

use windows::core::GUID;

use vcam_core::{AUDIO_NAME, CAMERA_NAMES, MAX_CAMERAS};

/// CLSIDs of the four cameras. They are the ones the original C++ plugin used, so applications
/// that already have "OBS-Camera" selected keep working after the upgrade.
const CAMERA_CLSIDS: [GUID; MAX_CAMERAS] = [
    GUID::from_u128(0x27b05c2d_93dc_474a_a5da_9bba34cb2a9c),
    GUID::from_u128(0x27b05c2d_93dc_474a_a5da_9bba34cb2a9d),
    GUID::from_u128(0x27b05c2d_93dc_474a_a5da_9bba34cb2a9e),
    GUID::from_u128(0x27b05c2d_93dc_474a_a5da_9bba34cb2a9f),
];

const AUDIO_CLSID: GUID = GUID::from_u128(0xb750e5cd_5e7e_4ed3_b675_a5003c439997);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Device {
    /// Camera with a zero-based index.
    Camera(usize),
    Audio,
}

impl Device {
    pub fn from_clsid(clsid: &GUID) -> Option<Self> {
        if *clsid == AUDIO_CLSID {
            return Some(Device::Audio);
        }
        CAMERA_CLSIDS.iter().position(|candidate| candidate == clsid).map(Device::Camera)
    }

    pub fn clsid(self) -> GUID {
        match self {
            Device::Camera(index) => CAMERA_CLSIDS[index],
            Device::Audio => AUDIO_CLSID,
        }
    }

    /// Name shown in applications' device lists.
    pub fn name(self) -> &'static str {
        match self {
            Device::Camera(index) => CAMERA_NAMES[index],
            Device::Audio => AUDIO_NAME,
        }
    }

    pub fn pin_name(self) -> &'static str {
        match self {
            Device::Camera(_) => "Video",
            Device::Audio => "Audio",
        }
    }

    pub fn is_video(self) -> bool {
        matches!(self, Device::Camera(_))
    }
}
