// SPDX-License-Identifier: Apache-2.0

//! Low-level `AF_UNIX` + `SCM_RIGHTS` transport, shared `memfd` backing stores,
//! `mmap` RAII guard, and SFBR v3 3-slot shared-memory ring writer for
//! `onix-ios-direct-surface`.

use std::ffi::CString;
use std::fs::{self, OpenOptions};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd, RawFd};
use std::os::unix::fs::OpenOptionsExt;
use std::sync::atomic::{AtomicBool, Ordering, fence};

use onix_darwin_core::time::{now_monotonic_ns, now_realtime_ns};
use onix_darwin_core::{
    SFBR_HEADER_SIZE, SFBR_OFF_HELD, SFBR_OFF_LATEST, SFBR_OFF_SEQ, SFBR_OFF_SLOT_BYTES,
    SFBR_OFF_SLOT_DESCS, SFBR_OFF_SLOTS, SFBR_OFF_VERSION, SFBR_OFF_WANT_NS, SFBR_SLOT_DESC_SIZE,
    SFBR_WANT_VERSION,
};

pub const SFBR_SLOTS: u32 = 3;
pub const SFBR_OFF_WIDTH: usize = 16;
pub const SFBR_OFF_HEIGHT: usize = 20;
pub const SFBR_OFF_STRIDE: usize = 24;
pub const MAX_SURFACE_BYTES: usize = 128 * 1024 * 1024;
pub const MAX_LINE_BYTES: usize = 65536;

static G_SIG_STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn handle_signal(_sig: libc::c_int) {
    G_SIG_STOP.store(true, Ordering::Relaxed);
}

pub fn install_signal_handlers() {
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_IGN);
        let mut sa: libc::sigaction = std::mem::zeroed();
        sa.sa_sigaction = handle_signal as *const () as usize;
        libc::sigemptyset(&mut sa.sa_mask);
        sa.sa_flags = 0;
        libc::sigaction(libc::SIGINT, &sa, std::ptr::null_mut());
        libc::sigaction(libc::SIGTERM, &sa, std::ptr::null_mut());
    }
}

#[must_use]
pub fn sig_stop() -> bool {
    G_SIG_STOP.load(Ordering::Relaxed)
}

pub fn request_sig_stop() {
    G_SIG_STOP.store(true, Ordering::Relaxed);
}

#[must_use]
pub fn now_monotonic_ms() -> u64 {
    now_monotonic_ns() / 1_000_000
}

pub fn sleep_ms_interruptible(ms: u32) {
    let mut ts = libc::timespec {
        tv_sec: (ms / 1000) as libc::time_t,
        tv_nsec: ((ms % 1000) as libc::c_long) * 1_000_000,
    };
    while unsafe { libc::nanosleep(&ts, &mut ts) } == -1 {
        if io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) || sig_stop() {
            break;
        }
    }
}

/// RAII `mmap` region with `PROT_READ | PROT_WRITE`, `MAP_SHARED`.
pub struct MmapRegion {
    ptr: *mut u8,
    len: usize,
}

unsafe impl Send for MmapRegion {}
unsafe impl Sync for MmapRegion {}

impl MmapRegion {
    pub fn map_rw_shared(fd: RawFd, len: usize) -> Option<Self> {
        if len == 0 {
            return None;
        }
        let mapped = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd,
                0,
            )
        };
        if mapped == libc::MAP_FAILED {
            return None;
        }
        Some(Self {
            ptr: mapped.cast::<u8>(),
            len,
        })
    }

    #[must_use]
    pub fn as_slice(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
    }

    #[must_use]
    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        unsafe { std::slice::from_raw_parts_mut(self.ptr, self.len) }
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.len
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
}

impl Drop for MmapRegion {
    fn drop(&mut self) {
        if !self.ptr.is_null() && self.len > 0 {
            unsafe {
                libc::munmap(self.ptr.cast::<libc::c_void>(), self.len);
            }
            self.ptr = std::ptr::null_mut();
            self.len = 0;
        }
    }
}

/// Send all bytes over an `AF_UNIX` stream socket, optionally attaching one
/// `SCM_RIGHTS` file descriptor to the first `sendmsg`.
pub fn send_all_with_optional_fd(fd: RawFd, buf: &[u8], pass_fd: Option<RawFd>) -> bool {
    let mut sent = 0usize;
    let mut fd_sent = pass_fd.is_none();

    while sent < buf.len() {
        let mut iov = libc::iovec {
            iov_base: buf[sent..].as_ptr() as *mut libc::c_void,
            iov_len: buf.len() - sent,
        };
        let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;

        let mut ctrl = [0usize; 16];
        if !fd_sent && let Some(pfd) = pass_fd {
            let space = unsafe { libc::CMSG_SPACE(std::mem::size_of::<RawFd>() as u32) } as usize;
            let len = unsafe { libc::CMSG_LEN(std::mem::size_of::<RawFd>() as u32) };
            msg.msg_control = ctrl.as_mut_ptr().cast::<libc::c_void>();
            msg.msg_controllen = space as _;
            unsafe {
                let cmsg = libc::CMSG_FIRSTHDR(&msg);
                if cmsg.is_null() {
                    return false;
                }
                (*cmsg).cmsg_level = libc::SOL_SOCKET;
                (*cmsg).cmsg_type = libc::SCM_RIGHTS;
                (*cmsg).cmsg_len = len as _;
                std::ptr::copy_nonoverlapping(
                    (&pfd as *const RawFd).cast::<u8>(),
                    libc::CMSG_DATA(cmsg),
                    std::mem::size_of::<RawFd>(),
                );
            }
        }

        let n = unsafe { libc::sendmsg(fd, &msg, libc::MSG_NOSIGNAL) };
        if n < 0 {
            if io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            return false;
        }
        if n == 0 {
            return false;
        }
        if !fd_sent {
            fd_sent = true;
        }
        sent += n as usize;
    }
    true
}

#[derive(Debug)]
pub enum RecvLine {
    Line(String, Option<OwnedFd>),
    Eof,
    Timeout,
    Error,
}

/// Persistent per-connection line accumulation state so partial bytes and
/// ancillary `SCM_RIGHTS` file descriptors survive poll timeouts.
#[derive(Debug, Default)]
pub struct LineReaderState {
    buf: Vec<u8>,
    pending_fd: Option<OwnedFd>,
}

/// Read a single newline-delimited UTF-8 line 1 byte at a time so `SCM_RIGHTS`
/// descriptors stay paired with their exact JSON control line, preserving partial
/// bytes in `state` across poll timeouts.
pub fn recv_line_with_fd_buffered(
    sock_fd: RawFd,
    max_cap: usize,
    timeout_ms: Option<i32>,
    state: &mut LineReaderState,
) -> RecvLine {
    if max_cap < 2 {
        return RecvLine::Error;
    }

    let deadline = timeout_ms.map(|ms| now_monotonic_ms().saturating_add(ms.max(0) as u64));

    loop {
        if let Some(dl) = deadline {
            let now = now_monotonic_ms();
            let rem = dl.saturating_sub(now).min(i32::MAX as u64) as i32;
            let mut pfd = libc::pollfd {
                fd: sock_fd,
                events: libc::POLLIN,
                revents: 0,
            };
            let prc = unsafe { libc::poll(&mut pfd, 1, rem) };
            if prc == 0 {
                // Preserve accumulated partial bytes + fd in `state` across timeout!
                return RecvLine::Timeout;
            }
            if prc < 0 {
                if io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                    if sig_stop() {
                        return RecvLine::Eof;
                    }
                    continue;
                }
                return RecvLine::Error;
            }
        }

        let mut ch: u8 = 0;
        let mut iov = libc::iovec {
            iov_base: (&mut ch as *mut u8).cast::<libc::c_void>(),
            iov_len: 1,
        };
        let mut ctrl = [0usize; 16];
        let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = ctrl.as_mut_ptr().cast::<libc::c_void>();
        msg.msg_controllen = std::mem::size_of_val(&ctrl) as _;

        let n = unsafe { libc::recvmsg(sock_fd, &mut msg, libc::MSG_CMSG_CLOEXEC) };
        if n < 0 {
            if io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                if sig_stop() {
                    return RecvLine::Eof;
                }
                continue;
            }
            return RecvLine::Error;
        }

        unsafe {
            let mut c = libc::CMSG_FIRSTHDR(&msg);
            while !c.is_null() {
                let hdr_len = libc::CMSG_LEN(0) as usize;
                let cmsg_len = (*c).cmsg_len;
                if (*c).cmsg_level == libc::SOL_SOCKET
                    && (*c).cmsg_type == libc::SCM_RIGHTS
                    && cmsg_len >= hdr_len
                {
                    let data_len = cmsg_len.saturating_sub(hdr_len);
                    let nfds = data_len / std::mem::size_of::<RawFd>();
                    let base = libc::CMSG_DATA(c);
                    for i in 0..nfds {
                        let mut rfd: RawFd = -1;
                        std::ptr::copy_nonoverlapping(
                            base.add(i * std::mem::size_of::<RawFd>()),
                            (&mut rfd as *mut RawFd).cast::<u8>(),
                            std::mem::size_of::<RawFd>(),
                        );
                        if rfd >= 0 {
                            let owned = OwnedFd::from_raw_fd(rfd);
                            if state.pending_fd.is_none() {
                                state.pending_fd = Some(owned);
                            }
                        }
                    }
                }
                c = libc::CMSG_NXTHDR(&msg, c);
            }
        }

        if n == 0 {
            if state.buf.is_empty() {
                state.pending_fd = None;
                return RecvLine::Eof;
            }
            break;
        }

        if ch == b'\n' {
            break;
        }
        if ch == b'\r' {
            continue;
        }
        if state.buf.len() + 1 >= max_cap {
            state.buf.clear();
            state.pending_fd = None;
            return RecvLine::Error;
        }
        state.buf.push(ch);
    }

    let raw = std::mem::take(&mut state.buf);
    let fd = state.pending_fd.take();
    let line = String::from_utf8_lossy(&raw).into_owned();
    RecvLine::Line(line, fd)
}

/// Convenience one-shot wrapper around [`recv_line_with_fd_buffered`].
pub fn recv_line_with_fd(sock_fd: RawFd, max_cap: usize, timeout_ms: Option<i32>) -> RecvLine {
    let mut state = LineReaderState::default();
    recv_line_with_fd_buffered(sock_fd, max_cap, timeout_ms, &mut state)
}

pub fn set_socket_sndtimeo(fd: RawFd, secs: i64) {
    let tv = libc::timeval {
        tv_sec: secs as libc::time_t,
        tv_usec: 0,
    };
    unsafe {
        let _ = libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_SNDTIMEO,
            (&raw const tv).cast::<libc::c_void>(),
            std::mem::size_of::<libc::timeval>() as libc::socklen_t,
        );
    }
}

pub fn listen_unix_socket(path: &str) -> Option<OwnedFd> {
    if path.is_empty() {
        return None;
    }
    let mut addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
    let bytes = path.as_bytes();
    if bytes.len() >= addr.sun_path.len() {
        eprintln!("onix-ios-direct-surface: socket path too long: {path}");
        return None;
    }
    for (i, &b) in bytes.iter().enumerate() {
        addr.sun_path[i] = b as libc::c_char;
    }

    let _ = fs::remove_file(path);

    let fd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0) };
    if fd < 0 {
        eprintln!(
            "onix-ios-direct-surface: socket failed: {}",
            io::Error::last_os_error()
        );
        return None;
    }
    let owned = unsafe { OwnedFd::from_raw_fd(fd) };

    let bind_rc = unsafe {
        libc::bind(
            owned.as_raw_fd(),
            (&addr as *const libc::sockaddr_un).cast::<libc::sockaddr>(),
            std::mem::size_of::<libc::sockaddr_un>() as libc::socklen_t,
        )
    };
    if bind_rc < 0 {
        eprintln!(
            "onix-ios-direct-surface: bind({path}) failed: {}",
            io::Error::last_os_error()
        );
        return None;
    }

    if unsafe { libc::listen(owned.as_raw_fd(), 8) } < 0 {
        eprintln!(
            "onix-ios-direct-surface: listen({path}) failed: {}",
            io::Error::last_os_error()
        );
        let _ = fs::remove_file(path);
        return None;
    }
    Some(owned)
}

pub fn connect_unix_socket(path: &str, max_attempts: usize) -> Option<OwnedFd> {
    if path.is_empty() {
        return None;
    }
    let mut addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
    let bytes = path.as_bytes();
    if bytes.len() >= addr.sun_path.len() {
        return None;
    }
    for (i, &b) in bytes.iter().enumerate() {
        addr.sun_path[i] = b as libc::c_char;
    }

    for attempt in 0..max_attempts {
        let fd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0) };
        if fd < 0 {
            return None;
        }
        let owned = unsafe { OwnedFd::from_raw_fd(fd) };
        let rc = unsafe {
            libc::connect(
                owned.as_raw_fd(),
                (&addr as *const libc::sockaddr_un).cast::<libc::sockaddr>(),
                std::mem::size_of::<libc::sockaddr_un>() as libc::socklen_t,
            )
        };
        if rc == 0 {
            return Some(owned);
        }
        drop(owned);
        if attempt + 1 < max_attempts {
            sleep_ms_interruptible(20);
        }
    }
    None
}

pub fn create_backing_memfd(name: &str, size_bytes: usize) -> Option<OwnedFd> {
    let c_name = CString::new(name).ok()?;
    let raw_fd = unsafe {
        libc::syscall(
            libc::SYS_memfd_create,
            c_name.as_ptr(),
            (libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING) as libc::c_uint,
        ) as RawFd
    };

    let is_memfd = raw_fd >= 0;
    let owned = if is_memfd {
        unsafe { OwnedFd::from_raw_fd(raw_fd) }
    } else {
        let base = if unsafe { libc::access(c"/dev/shm".as_ptr(), libc::W_OK) } == 0 {
            "/dev/shm"
        } else {
            "/tmp"
        };
        let tmpl_str = format!("{base}/onix-iosurface-XXXXXX");
        let mut tmpl_bytes = tmpl_str.into_bytes();
        tmpl_bytes.push(0);
        let fd = unsafe { libc::mkstemp(tmpl_bytes.as_mut_ptr().cast::<libc::c_char>()) };
        if fd < 0 {
            return None;
        }
        unsafe {
            libc::unlink(tmpl_bytes.as_ptr().cast::<libc::c_char>());
            let flags = libc::fcntl(fd, libc::F_GETFD);
            if flags >= 0 {
                libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC);
            }
            OwnedFd::from_raw_fd(fd)
        }
    };

    if unsafe { libc::ftruncate(owned.as_raw_fd(), size_bytes as libc::off_t) } != 0 {
        return None;
    }
    if is_memfd {
        let seals = libc::F_SEAL_SHRINK | libc::F_SEAL_GROW | libc::F_SEAL_SEAL;
        if unsafe { libc::fcntl(owned.as_raw_fd(), libc::F_ADD_SEALS, seals) } != 0 {
            return None;
        }
    }
    Some(owned)
}

pub fn dup_fd(fd: RawFd) -> Option<OwnedFd> {
    let d = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 0) };
    if d < 0 {
        None
    } else {
        Some(unsafe { OwnedFd::from_raw_fd(d) })
    }
}

pub fn fstat_size(fd: RawFd) -> Option<u64> {
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstat(fd, &mut st) } != 0 || st.st_size < 0 {
        return None;
    }
    Some(st.st_size as u64)
}

/// SFBR v3 3-slot shared-memory ring writer.
pub struct SfbrWriter {
    path: Option<String>,
    fd: Option<OwnedFd>,
    mm: Option<MmapRegion>,
    slot_bytes: u32,
    seq: u64,
    generation: u64,
}

impl SfbrWriter {
    #[must_use]
    pub fn new(path: Option<String>) -> Self {
        Self {
            path,
            fd: None,
            mm: None,
            slot_bytes: 0,
            seq: 0,
            generation: 0,
        }
    }

    pub fn close(&mut self) {
        self.mm = None;
        self.fd = None;
        self.slot_bytes = 0;
    }

    fn ensure_capacity(&mut self, width: u32, height: u32) -> Option<u32> {
        let path = self.path.as_deref().filter(|s| !s.is_empty())?.to_owned();
        let tight = width.checked_mul(4)?;
        let aligned_stride = tight.div_ceil(64).checked_mul(64)?;
        let need64 = (aligned_stride as u64).checked_mul(height as u64)?;
        if need64 == 0 || need64 > MAX_SURFACE_BYTES as u64 {
            return None;
        }
        let need_slot = need64 as u32;

        if self.mm.is_some() && self.slot_bytes >= need_slot {
            return Some(aligned_stride);
        }

        let total_size = SFBR_HEADER_SIZE + (SFBR_SLOTS as usize) * (need_slot as usize);
        self.generation += 1;
        let pid = std::process::id();
        let tmp_path = format!("{path}.tmp.{pid}.{}", self.generation);

        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp_path)
            .ok()?;
        let owned_fd = unsafe { OwnedFd::from_raw_fd(file.into_raw_fd()) };
        if unsafe { libc::ftruncate(owned_fd.as_raw_fd(), total_size as libc::off_t) } != 0 {
            let _ = fs::remove_file(&tmp_path);
            return None;
        }
        let Some(mut mapped) = MmapRegion::map_rw_shared(owned_fd.as_raw_fd(), total_size) else {
            let _ = fs::remove_file(&tmp_path);
            return None;
        };

        {
            let mm = mapped.as_mut_slice();
            mm[..SFBR_HEADER_SIZE].fill(0);
            mm[0..4].copy_from_slice(b"SFBR");
            mm[SFBR_OFF_VERSION..SFBR_OFF_VERSION + 4]
                .copy_from_slice(&SFBR_WANT_VERSION.to_le_bytes());
            mm[SFBR_OFF_SLOTS..SFBR_OFF_SLOTS + 4].copy_from_slice(&SFBR_SLOTS.to_le_bytes());
            mm[SFBR_OFF_SLOT_BYTES..SFBR_OFF_SLOT_BYTES + 4]
                .copy_from_slice(&need_slot.to_le_bytes());
            mm[SFBR_OFF_WIDTH..SFBR_OFF_WIDTH + 4].copy_from_slice(&width.to_le_bytes());
            mm[SFBR_OFF_HEIGHT..SFBR_OFF_HEIGHT + 4].copy_from_slice(&height.to_le_bytes());
            mm[SFBR_OFF_STRIDE..SFBR_OFF_STRIDE + 4].copy_from_slice(&aligned_stride.to_le_bytes());
            mm[SFBR_OFF_SEQ..SFBR_OFF_SEQ + 8].copy_from_slice(&0u64.to_le_bytes());
            mm[SFBR_OFF_LATEST..SFBR_OFF_LATEST + 4].copy_from_slice(&0u32.to_le_bytes());
            mm[SFBR_OFF_WANT_NS..SFBR_OFF_WANT_NS + 8].copy_from_slice(&0u64.to_le_bytes());
            mm[SFBR_OFF_HELD..SFBR_OFF_HELD + 8].copy_from_slice(&0u64.to_le_bytes());
        }
        fence(Ordering::Release);

        if fs::rename(&tmp_path, &path).is_err() {
            drop(mapped);
            drop(owned_fd);
            let _ = fs::remove_file(&tmp_path);
            return None;
        }

        self.close();
        self.fd = Some(owned_fd);
        self.mm = Some(mapped);
        self.slot_bytes = need_slot;
        Some(aligned_stride)
    }

    pub fn publish(
        &mut self,
        src_pixels: &[u8],
        width: u32,
        height: u32,
        src_stride: u32,
    ) -> bool {
        let Some(dst_stride) = self.ensure_capacity(width, height) else {
            return false;
        };
        let Some(mapped) = self.mm.as_mut() else {
            return false;
        };

        let next_seq = self.seq + 1;
        let slot_idx = ((next_seq - 1) % (SFBR_SLOTS as u64)) as u32;
        let base = SFBR_HEADER_SIZE + (slot_idx as usize) * (self.slot_bytes as usize);
        let row_bytes = (width as usize) * 4;
        let dst_stride_usize = dst_stride as usize;
        let src_stride_usize = src_stride as usize;

        let mm = mapped.as_mut_slice();
        let desc_off = SFBR_OFF_SLOT_DESCS + SFBR_SLOT_DESC_SIZE * (slot_idx as usize);
        // Zero slot seq and publish release fence before overwriting slot pixels.
        mm[desc_off..desc_off + 8].copy_from_slice(&0u64.to_le_bytes());
        fence(Ordering::Release);

        for y in 0..(height as usize) {
            let src_start = y * src_stride_usize;
            let dst_start = base + y * dst_stride_usize;
            if src_start + row_bytes > src_pixels.len() || dst_start + row_bytes > mm.len() {
                return false;
            }
            mm[dst_start..dst_start + row_bytes]
                .copy_from_slice(&src_pixels[src_start..src_start + row_bytes]);
        }

        mm[desc_off..desc_off + 8].copy_from_slice(&next_seq.to_le_bytes());
        mm[desc_off + 8..desc_off + 16].copy_from_slice(&now_realtime_ns().to_le_bytes());
        mm[desc_off + 16..desc_off + 20].copy_from_slice(&width.to_le_bytes());
        mm[desc_off + 20..desc_off + 24].copy_from_slice(&height.to_le_bytes());
        mm[desc_off + 24..desc_off + 28].copy_from_slice(&dst_stride.to_le_bytes());
        mm[desc_off + 28..desc_off + 32].copy_from_slice(&0u32.to_le_bytes());

        fence(Ordering::Release);
        mm[SFBR_OFF_WIDTH..SFBR_OFF_WIDTH + 4].copy_from_slice(&width.to_le_bytes());
        mm[SFBR_OFF_HEIGHT..SFBR_OFF_HEIGHT + 4].copy_from_slice(&height.to_le_bytes());
        mm[SFBR_OFF_STRIDE..SFBR_OFF_STRIDE + 4].copy_from_slice(&dst_stride.to_le_bytes());
        mm[SFBR_OFF_LATEST..SFBR_OFF_LATEST + 4].copy_from_slice(&slot_idx.to_le_bytes());
        fence(Ordering::Release);
        mm[SFBR_OFF_SEQ..SFBR_OFF_SEQ + 8].copy_from_slice(&next_seq.to_le_bytes());
        fence(Ordering::Release);

        self.seq = next_seq;
        true
    }
}
