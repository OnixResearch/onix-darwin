// SPDX-License-Identifier: Apache-2.0

//! Safe Rust wrapper around `libxkbcommon.so` (zero C bindgen or clang deps).

use std::ffi::{CStr, c_char, c_int, c_uint};
use std::os::fd::RawFd;
use std::ptr::NonNull;

use onix_darwin_core::{MOD_ALT, MOD_CTRL, MOD_META, MOD_SHIFT};

#[repr(C)]
struct XkbContextOpaque {
    _private: [u8; 0],
}

#[repr(C)]
struct XkbKeymapOpaque {
    _private: [u8; 0],
}

#[repr(C)]
struct XkbStateOpaque {
    _private: [u8; 0],
}

const XKB_CONTEXT_NO_FLAGS: c_uint = 0;
const XKB_KEYMAP_FORMAT_TEXT_V1: c_uint = 1;
const XKB_KEYMAP_COMPILE_NO_FLAGS: c_uint = 0;
const XKB_STATE_MODS_EFFECTIVE: c_uint = 1 << 3;

const XKB_MOD_NAME_SHIFT: &CStr = c"Shift";
const XKB_MOD_NAME_CTRL: &CStr = c"Control";
const XKB_MOD_NAME_ALT: &CStr = c"Mod1";
const XKB_MOD_NAME_LOGO: &CStr = c"Mod4";

#[link(name = "xkbcommon")]
unsafe extern "C" {
    fn xkb_context_new(flags: c_uint) -> *mut XkbContextOpaque;
    fn xkb_context_unref(ctx: *mut XkbContextOpaque);
    fn xkb_keymap_new_from_buffer(
        ctx: *mut XkbContextOpaque,
        buffer: *const c_char,
        length: usize,
        format: c_uint,
        flags: c_uint,
    ) -> *mut XkbKeymapOpaque;
    fn xkb_keymap_unref(keymap: *mut XkbKeymapOpaque);
    fn xkb_state_new(keymap: *mut XkbKeymapOpaque) -> *mut XkbStateOpaque;
    fn xkb_state_unref(state: *mut XkbStateOpaque);
    fn xkb_state_update_mask(
        state: *mut XkbStateOpaque,
        depressed_mods: u32,
        latched_mods: u32,
        locked_mods: u32,
        depressed_layout: u32,
        latched_layout: u32,
        locked_layout: u32,
    ) -> c_uint;
    fn xkb_state_key_get_utf8(
        state: *mut XkbStateOpaque,
        key: u32,
        buffer: *mut c_char,
        size: usize,
    ) -> c_int;
    fn xkb_state_mod_name_is_active(
        state: *mut XkbStateOpaque,
        name: *const c_char,
        type_mask: c_uint,
    ) -> c_int;
}

pub struct XkbTracker {
    ctx: Option<NonNull<XkbContextOpaque>>,
    keymap: Option<NonNull<XkbKeymapOpaque>>,
    state: Option<NonNull<XkbStateOpaque>>,
}

impl XkbTracker {
    #[must_use]
    pub fn new() -> Self {
        let ctx = NonNull::new(unsafe { xkb_context_new(XKB_CONTEXT_NO_FLAGS) });
        Self {
            ctx,
            keymap: None,
            state: None,
        }
    }

    pub fn load_keymap_fd(&mut self, fd: RawFd, size: u32) {
        let Some(ctx) = self.ctx else {
            return;
        };
        if fd < 0 || size == 0 {
            return;
        }
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstat(fd, &mut st) } != 0 || st.st_size <= 0 {
            return;
        }
        let Ok(file_size) = usize::try_from(st.st_size) else {
            return;
        };
        let map_len = size as usize;
        if map_len > file_size {
            return;
        }
        let mapped = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                map_len,
                libc::PROT_READ,
                libc::MAP_PRIVATE,
                fd,
                0,
            )
        };
        if mapped == libc::MAP_FAILED {
            return;
        }
        let raw = unsafe { std::slice::from_raw_parts(mapped.cast::<u8>(), map_len) };
        let eff_len = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
        let keymap = NonNull::new(unsafe {
            xkb_keymap_new_from_buffer(
                ctx.as_ptr(),
                mapped.cast::<c_char>(),
                eff_len,
                XKB_KEYMAP_FORMAT_TEXT_V1,
                XKB_KEYMAP_COMPILE_NO_FLAGS,
            )
        });
        unsafe {
            libc::munmap(mapped, map_len);
        }
        let Some(keymap) = keymap else {
            return;
        };
        let Some(state) = NonNull::new(unsafe { xkb_state_new(keymap.as_ptr()) }) else {
            unsafe {
                xkb_keymap_unref(keymap.as_ptr());
            }
            return;
        };
        if let Some(old_state) = self.state.replace(state) {
            unsafe {
                xkb_state_unref(old_state.as_ptr());
            }
        }
        if let Some(old_km) = self.keymap.replace(keymap) {
            unsafe {
                xkb_keymap_unref(old_km.as_ptr());
            }
        }
    }

    #[must_use]
    pub fn update_modifiers(
        &mut self,
        depressed: u32,
        latched: u32,
        locked: u32,
        group: u32,
    ) -> u32 {
        let Some(state) = self.state else {
            return 0;
        };
        unsafe {
            xkb_state_update_mask(state.as_ptr(), depressed, latched, locked, 0, 0, group);
        }
        let mut mods = 0u32;
        unsafe {
            if xkb_state_mod_name_is_active(
                state.as_ptr(),
                XKB_MOD_NAME_SHIFT.as_ptr(),
                XKB_STATE_MODS_EFFECTIVE,
            ) > 0
            {
                mods |= MOD_SHIFT;
            }
            if xkb_state_mod_name_is_active(
                state.as_ptr(),
                XKB_MOD_NAME_CTRL.as_ptr(),
                XKB_STATE_MODS_EFFECTIVE,
            ) > 0
            {
                mods |= MOD_CTRL;
            }
            if xkb_state_mod_name_is_active(
                state.as_ptr(),
                XKB_MOD_NAME_ALT.as_ptr(),
                XKB_STATE_MODS_EFFECTIVE,
            ) > 0
            {
                mods |= MOD_ALT;
            }
            if xkb_state_mod_name_is_active(
                state.as_ptr(),
                XKB_MOD_NAME_LOGO.as_ptr(),
                XKB_STATE_MODS_EFFECTIVE,
            ) > 0
            {
                mods |= MOD_META;
            }
        }
        mods
    }

    #[must_use]
    pub fn key_utf8(&self, evdev_key: u32) -> String {
        let Some(state) = self.state else {
            return String::new();
        };
        let mut buf = [0u8; 64];
        let n = unsafe {
            xkb_state_key_get_utf8(
                state.as_ptr(),
                evdev_key.saturating_add(8),
                buf.as_mut_ptr().cast::<c_char>(),
                buf.len(),
            )
        };
        if n <= 0 {
            return String::new();
        }
        let len = (n as usize).min(buf.len().saturating_sub(1));
        String::from_utf8_lossy(&buf[..len]).into_owned()
    }
}

impl Drop for XkbTracker {
    fn drop(&mut self) {
        if let Some(state) = self.state.take() {
            unsafe {
                xkb_state_unref(state.as_ptr());
            }
        }
        if let Some(km) = self.keymap.take() {
            unsafe {
                xkb_keymap_unref(km.as_ptr());
            }
        }
        if let Some(ctx) = self.ctx.take() {
            unsafe {
                xkb_context_unref(ctx.as_ptr());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::os::fd::AsRawFd;

    #[test]
    fn load_keymap_fd_rejects_oversized_and_handles_non_nul_buffer() {
        let mut tracker = XkbTracker::new();
        let path = std::env::temp_dir().join(format!(
            "onix-xkb-test-{}.keymap",
            std::process::id()
        ));
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .read(true)
            .write(true)
            .open(&path)
            .expect("create keymap tmp");
        // Write non-NUL-terminated invalid/short data to verify fstat bounds check & no OOB read.
        f.write_all(b"not a valid xkb keymap without nul").expect("write");
        let len = f.metadata().unwrap().len() as u32;

        // Oversized size > fstat size must be rejected safely without SIGBUS.
        tracker.load_keymap_fd(f.as_raw_fd(), len + 4096);
        assert!(tracker.keymap.is_none());

        // Exact size without trailing NUL must not crash or read past buffer.
        tracker.load_keymap_fd(f.as_raw_fd(), len);
        assert!(tracker.keymap.is_none());

        drop(f);
        let _ = std::fs::remove_file(&path);
    }
}
