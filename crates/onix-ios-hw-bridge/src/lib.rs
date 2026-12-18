// SPDX-License-Identifier: Apache-2.0

//! Native Linux hardware pass-through bridge (`onix-ios-hw-bridge`) and
//! zero-copy `ONIXCAM1` camera ring producer (`onix-ios-cam-ring`) for
//! OnixOS iOS/iPadOS.

pub mod audio;
pub mod audio_control;
pub mod audio_live;
pub mod cam_ring_core;
pub mod camera;
pub mod cli;
pub mod gamepad;
pub mod mpris;
pub mod probe;
pub mod util;

#[cfg(test)]
mod tests;

pub const VERSION: &str = "0.2.0";

pub const PROBE_SCHEMA: &str = "onix-ios-hw-probe-v1";
pub const PIPEWIRE_ENV_SCHEMA: &str = "onix-ios-hw-pipewire-env-v1";
pub const MPRIS_SCHEMA: &str = "onix-ios-hw-mpris-v1";
pub const GAMEPAD_SCHEMA: &str = "onix-ios-hw-gamepad-v1";
pub const AUDIO_BRIDGE_SCHEMA: &str = "onix-ios-hw-audio-bridge-v1";
pub const AUDIO_CONTROL_SCHEMA: &str = "onix-ios-hw-audio-control-v1";
pub const CAMERA_BRIDGE_SCHEMA: &str = "onix-ios-hw-camera-bridge-v1";
pub const MEDIA_STATUS_SCHEMA: &str = "onix-ios-hw-media-status-v1";
pub const CAM_RING_SCHEMA: &str = "onix-ios-cam-ring-v1";

pub const FNV1A64_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
pub const FNV1A64_PRIME: u64 = 0x0100_0000_01b3;

#[must_use]
pub fn fnv1a_64(data: &[u8]) -> u64 {
    let mut hash = FNV1A64_OFFSET_BASIS;
    for &b in data {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(FNV1A64_PRIME);
    }
    hash
}

#[must_use]
pub fn crc32_ieee(data: &[u8]) -> u32 {
    let mut crc = flate2::Crc::new();
    crc.update(data);
    crc.sum()
}
