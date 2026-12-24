// SPDX-License-Identifier: Apache-2.0

//! Shared pure-core types, wire protocols, SFBR v3 framebuffer ring reader,
//! PNG/icon/curtain codecs, display-ctl client, and simhid protocol helpers
//! for `onix-darwin`.

pub mod apple_amx;
pub mod apple_amx_int8;
pub mod apple_amx_quant;
pub mod apple_ane;
pub mod apple_compute;
pub mod display_ctl;
pub mod image;
pub mod noble_npkg_amx;
pub mod proto;
pub mod sfbr;
pub mod simhid;
pub mod time;

pub const ONIX_MAGIC: [u8; 4] = *b"ONIX";
pub const ONIX_PROTO_VERSION: u16 = 1;
pub const ONIX_HEADER_SIZE: usize = 20;

pub const MSG_FRAME_BGRA: u16 = 1;
pub const MSG_FRAME_JPEG: u16 = 2;
pub const MSG_META_JSON: u16 = 3;
pub const MSG_FRAME_DMABUF_FD: u16 = 4;

pub const MAX_DIMENSION: u32 = 16384;
pub const MAX_BGRA_PAYLOAD: usize = 128 * 1024 * 1024;
pub const MAX_META_PAYLOAD: usize = 1024 * 1024;

pub const MOD_SHIFT: u32 = 1;
pub const MOD_CTRL: u32 = 2;
pub const MOD_ALT: u32 = 4;
pub const MOD_META: u32 = 8;

pub const fn drm_fourcc(a: u8, b: u8, c: u8, d: u8) -> u32 {
    (a as u32) | ((b as u32) << 8) | ((c as u32) << 16) | ((d as u32) << 24)
}

pub const DRM_FORMAT_XRGB8888: u32 = drm_fourcc(b'X', b'R', b'2', b'4');
pub const DRM_FORMAT_ARGB8888: u32 = drm_fourcc(b'A', b'R', b'2', b'4');
pub const DRM_FORMAT_XBGR8888: u32 = drm_fourcc(b'X', b'B', b'2', b'4');
pub const DRM_FORMAT_ABGR8888: u32 = drm_fourcc(b'A', b'B', b'2', b'4');

pub const DRM_FORMAT_MOD_LINEAR: u64 = 0;
pub const DRM_FORMAT_MOD_INVALID: u64 = (1u64 << 56) - 1;

pub const MAX_DISPLAY_ID: i32 = 7;
pub const DEFAULT_RESIZE_DEBOUNCE_MS: i32 = 75;
pub const MAX_DMABUF_MODIFIERS: usize = 256;
pub const DUO_UNFOLD_ASPECT: f64 = 1.0;
pub const DUO_FOLD_ASPECT: f64 = 0.85;

pub const SFBR_HEADER_SIZE: usize = 4096;
pub const SFBR_WANT_VERSION: u32 = 3;
pub const SFBR_WANT_HORIZON_NS: u64 = 3_000_000_000;
pub const SFBR_WANT_RENEW_NS: u64 = 250_000_000;

pub const SFBR_OFF_VERSION: usize = 4;
pub const SFBR_OFF_SLOTS: usize = 8;
pub const SFBR_OFF_SLOT_BYTES: usize = 12;
pub const SFBR_OFF_SEQ: usize = 32;
pub const SFBR_OFF_LATEST: usize = 40;
pub const SFBR_OFF_WANT_NS: usize = 48;
pub const SFBR_OFF_HELD: usize = 56;
pub const SFBR_OFF_SLOT_DESCS: usize = 64;
pub const SFBR_SLOT_DESC_SIZE: usize = 32;

pub const DEFAULT_TRIM_TOP_PCT_PORTRAIT: f64 = 6.3;
pub const DEFAULT_TRIM_BOT_PCT_PORTRAIT: f64 = 3.5;
pub const DEFAULT_TRIM_TOP_PCT_TABLET: f64 = 2.4;
pub const DEFAULT_TRIM_BOT_PCT_TABLET: f64 = 2.2;
pub const DEFAULT_TRIM_TOP_PCT_LANDSCAPE: f64 = 2.5;
pub const DEFAULT_TRIM_BOT_PCT_LANDSCAPE: f64 = 2.5;

pub const MAX_ICON_FILE_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_ICON_DIM: u32 = 2048;
pub const AUTO_CLOSE_GRACE_NS: u64 = 500_000_000;
pub const VSYNC_FALLBACK_NS: u64 = 50_000_000;
pub const MAX_DND_PAYLOAD_BYTES: usize = 16 * 1024 * 1024;
pub mod vein_shared;
