// SPDX-License-Identifier: Apache-2.0

//! Safe `wl_shm` memory-mapped double-buffered slot management via `memfd_create`.

use std::ffi::CString;
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};

use wayland_client::protocol::{wl_buffer, wl_shm, wl_shm_pool};
use wayland_client::{Dispatch, QueueHandle};

#[must_use]
pub fn create_shm_memfd(size: usize) -> Option<OwnedFd> {
    if size == 0 {
        return None;
    }
    let name = CString::new("onix-ios-window-wl-shm").ok()?;
    let mut fd = unsafe { libc::memfd_create(name.as_ptr(), libc::MFD_CLOEXEC) };
    if fd < 0 {
        let mut tmpl = *b"/tmp/onix-ios-wl-shm-XXXXXX\0";
        fd = unsafe { libc::mkostemp(tmpl.as_mut_ptr().cast::<libc::c_char>(), libc::O_CLOEXEC) };
        if fd < 0 {
            return None;
        }
        unsafe {
            libc::unlink(tmpl.as_ptr().cast::<libc::c_char>());
        }
    }
    let owned = unsafe { OwnedFd::from_raw_fd(fd) };
    if unsafe { libc::ftruncate(owned.as_raw_fd(), size as libc::off_t) } < 0 {
        return None;
    }
    Some(owned)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BufferTag {
    ShmSlot(usize),
    Icon,
    Dmabuf,
}

pub struct ShmSlot {
    fd: Option<OwnedFd>,
    ptr: *mut u8,
    size: usize,
    pub width: u32,
    pub height: u32,
    pool: Option<wl_shm_pool::WlShmPool>,
    pub buffer: Option<wl_buffer::WlBuffer>,
    pub busy: bool,
}

impl Default for ShmSlot {
    fn default() -> Self {
        Self {
            fd: None,
            ptr: std::ptr::null_mut(),
            size: 0,
            width: 0,
            height: 0,
            pool: None,
            buffer: None,
            busy: false,
        }
    }
}

impl Drop for ShmSlot {
    fn drop(&mut self) {
        self.destroy();
    }
}

impl ShmSlot {
    pub fn destroy(&mut self) {
        if let Some(buf) = self.buffer.take() {
            buf.destroy();
        }
        if let Some(pool) = self.pool.take() {
            pool.destroy();
        }
        if !self.ptr.is_null() && self.size > 0 {
            unsafe {
                libc::munmap(self.ptr.cast::<libc::c_void>(), self.size);
            }
        }
        self.ptr = std::ptr::null_mut();
        self.size = 0;
        self.fd = None;
        self.width = 0;
        self.height = 0;
        self.busy = false;
    }

    pub fn ensure<D>(
        &mut self,
        shm: &wl_shm::WlShm,
        qh: &QueueHandle<D>,
        w: u32,
        h: u32,
        format: wl_shm::Format,
        tag: BufferTag,
    ) -> bool
    where
        D: Dispatch<wl_shm_pool::WlShmPool, ()> + Dispatch<wl_buffer::WlBuffer, BufferTag> + 'static,
    {
        if w == 0 || h == 0 {
            return false;
        }
        let Some(stride) = (w as usize).checked_mul(4) else {
            return false;
        };
        let Some(need) = stride.checked_mul(h as usize) else {
            return false;
        };
        if self.buffer.is_some() && self.width == w && self.height == h && self.size >= need {
            return true;
        }
        self.destroy();

        let Some(fd) = create_shm_memfd(need) else {
            return false;
        };
        let mapped = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                need,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd.as_raw_fd(),
                0,
            )
        };
        if mapped == libc::MAP_FAILED {
            return false;
        }
        let Ok(need_i32) = i32::try_from(need) else {
            unsafe {
                libc::munmap(mapped, need);
            }
            return false;
        };
        let pool = shm.create_pool(fd.as_fd(), need_i32, qh, ());
        let buffer = pool.create_buffer(0, w as i32, h as i32, stride as i32, format, qh, tag);

        self.fd = Some(fd);
        self.ptr = mapped.cast::<u8>();
        self.size = need;
        self.width = w;
        self.height = h;
        self.pool = Some(pool);
        self.buffer = Some(buffer);
        self.busy = false;
        true
    }

    #[must_use]
    pub fn as_mut_slice(&mut self) -> Option<&mut [u8]> {
        if self.ptr.is_null() || self.size == 0 {
            return None;
        }
        Some(unsafe { std::slice::from_raw_parts_mut(self.ptr, self.size) })
    }
}
