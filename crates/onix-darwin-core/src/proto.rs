// SPDX-License-Identifier: Apache-2.0

//! `onix-ios-window-v1` 20-byte LE binary wire framing, `AF_UNIX` `SCM_RIGHTS`
//! file-descriptor transport, DMA-BUF metadata parsing & FNV-1a pixel hashing.

use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::{
    DRM_FORMAT_XRGB8888, MAX_BGRA_PAYLOAD, MAX_DIMENSION, MSG_FRAME_BGRA, MSG_FRAME_DMABUF_FD,
    MSG_FRAME_JPEG, MSG_META_JSON, ONIX_HEADER_SIZE, ONIX_MAGIC, ONIX_PROTO_VERSION, drm_fourcc,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MsgType {
    FrameBgra,
    FrameJpeg,
    MetaJson,
    FrameDmabufFd,
    Unknown(u16),
}

impl MsgType {
    #[must_use]
    pub const fn from_u16(raw: u16) -> Self {
        match raw {
            MSG_FRAME_BGRA => Self::FrameBgra,
            MSG_FRAME_JPEG => Self::FrameJpeg,
            MSG_META_JSON => Self::MetaJson,
            MSG_FRAME_DMABUF_FD => Self::FrameDmabufFd,
            other => Self::Unknown(other),
        }
    }

    #[must_use]
    pub const fn as_u16(self) -> u16 {
        match self {
            Self::FrameBgra => MSG_FRAME_BGRA,
            Self::FrameJpeg => MSG_FRAME_JPEG,
            Self::MetaJson => MSG_META_JSON,
            Self::FrameDmabufFd => MSG_FRAME_DMABUF_FD,
            Self::Unknown(v) => v,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OnixHeader {
    pub version: u16,
    pub msg_type: MsgType,
    pub width: u32,
    pub height: u32,
    pub payload_len: u32,
}

impl OnixHeader {
    pub fn decode(raw: &[u8; ONIX_HEADER_SIZE]) -> Result<Self, String> {
        if raw[0..4] != ONIX_MAGIC {
            return Err(format!(
                "invalid magic bytes: 0x{:02x} 0x{:02x} 0x{:02x} 0x{:02x}",
                raw[0], raw[1], raw[2], raw[3]
            ));
        }
        let version = u16::from_le_bytes([raw[4], raw[5]]);
        if version != ONIX_PROTO_VERSION {
            return Err(format!("unsupported protocol version {version}"));
        }
        let msg_type = MsgType::from_u16(u16::from_le_bytes([raw[6], raw[7]]));
        let width = u32::from_le_bytes([raw[8], raw[9], raw[10], raw[11]]);
        let height = u32::from_le_bytes([raw[12], raw[13], raw[14], raw[15]]);
        let payload_len = u32::from_le_bytes([raw[16], raw[17], raw[18], raw[19]]);
        Ok(Self {
            version,
            msg_type,
            width,
            height,
            payload_len,
        })
    }

    #[must_use]
    pub fn encode(&self) -> [u8; ONIX_HEADER_SIZE] {
        let mut out = [0u8; ONIX_HEADER_SIZE];
        out[0..4].copy_from_slice(&ONIX_MAGIC);
        out[4..6].copy_from_slice(&self.version.to_le_bytes());
        out[6..8].copy_from_slice(&self.msg_type.as_u16().to_le_bytes());
        out[8..12].copy_from_slice(&self.width.to_le_bytes());
        out[12..16].copy_from_slice(&self.height.to_le_bytes());
        out[16..20].copy_from_slice(&self.payload_len.to_le_bytes());
        out
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DmabufMeta {
    pub stride: u32,
    pub offset: u32,
    pub fourcc: u32,
    pub modifier: u64,
}

impl DmabufMeta {
    #[must_use]
    pub const fn default_for_width(width: u32) -> Self {
        Self {
            stride: width.saturating_mul(4),
            offset: 0,
            fourcc: DRM_FORMAT_XRGB8888,
            modifier: 0,
        }
    }
}

#[must_use]
pub fn clamp01(v: f64) -> f64 {
    v.clamp(0.0, 1.0)
}

#[must_use]
pub fn clamp_range(v: f64, lo: f64, hi: f64) -> f64 {
    if v < lo {
        lo
    } else if v > hi {
        hi
    } else {
        v
    }
}

/// Round non-negative float with half-to-even ties (matching C `round_nonneg_double`).
#[must_use]
pub fn round_nonneg_double(v: f64) -> i32 {
    if !v.is_finite() || v <= 0.0 {
        return 0;
    }
    let iv = v as i64;
    let frac = v - (iv as f64);
    let rounded = if frac > 0.5 {
        iv + 1
    } else if frac < 0.5 {
        iv
    } else if (iv & 1) != 0 {
        iv + 1
    } else {
        iv
    };
    rounded.clamp(0, i32::MAX as i64) as i32
}

#[must_use]
pub fn fnv1a_64_update(mut h: u64, data: &[u8]) -> u64 {
    for &b in data {
        h ^= b as u64;
        h = h.wrapping_mul(1_099_511_628_211);
    }
    h
}

#[must_use]
pub fn fnv1a_64(data: &[u8]) -> u64 {
    fnv1a_64_update(14_695_981_039_346_656_037, data)
}

#[must_use]
pub fn parse_dmabuf_meta(json_str: &str, width: u32) -> DmabufMeta {
    let mut meta = DmabufMeta::default_for_width(width);
    if json_str.trim().is_empty() {
        return meta;
    }
    let Ok(val) = serde_json::from_str::<serde_json::Value>(json_str) else {
        return meta;
    };
    let Some(obj) = val.as_object() else {
        return meta;
    };

    if let Some(v) = obj.get("stride").and_then(serde_json::Value::as_u64)
        && v >= (width as u64) * 4
        && v <= u32::MAX as u64
    {
        meta.stride = v as u32;
    }
    if let Some(v) = obj.get("offset").and_then(serde_json::Value::as_u64)
        && v <= u32::MAX as u64
    {
        meta.offset = v as u32;
    }
    if let Some(v) = obj.get("modifier").and_then(serde_json::Value::as_u64) {
        meta.modifier = v;
    }
    if let Some(fmt) = obj.get("format") {
        if let Some(s) = fmt.as_str() {
            let b = s.as_bytes();
            if b.len() == 4 {
                meta.fourcc = drm_fourcc(b[0], b[1], b[2], b[3]);
            }
        } else if let Some(v) = fmt.as_u64()
            && v > 0
            && v <= u32::MAX as u64
        {
            meta.fourcc = v as u32;
        }
    }
    meta
}

#[must_use]
pub fn parse_resize_test_spec(spec: &str) -> Option<(u32, u32, f64)> {
    if spec.is_empty() {
        return None;
    }
    let (dims, scale_part) = match spec.split_once('@') {
        Some((d, s)) => (d, Some(s)),
        None => (spec, None),
    };
    let x_idx = dims.find(['x', 'X'])?;
    let w_str = &dims[..x_idx];
    let h_str = &dims[x_idx + 1..];
    let w: u32 = w_str.parse().ok()?;
    let h: u32 = h_str.parse().ok()?;
    let scale: f64 = match scale_part {
        Some(s) => s.parse().ok()?,
        None => 1.0,
    };
    if !(16..=MAX_DIMENSION).contains(&w) || !(16..=MAX_DIMENSION).contains(&h) {
        return None;
    }
    if !scale.is_finite() || !(0.5..=4.0).contains(&scale) {
        return None;
    }
    Some((w, h, scale))
}

#[must_use]
pub fn format_scale_json(scale: f64) -> String {
    let clamped = clamp_range(scale, 0.5, 4.0);
    let rounded = round_nonneg_double(clamped);
    if (clamped - (rounded as f64)).abs() < 0.0005 && (1..=4).contains(&rounded) {
        rounded.to_string()
    } else {
        let mut s = format!("{clamped:.3}");
        while s.len() > 1 && s.ends_with('0') {
            s.pop();
        }
        if s.len() > 1 && s.ends_with('.') {
            s.pop();
        }
        s
    }
}

/// Hash (and optionally copy tightly packed) BGRA pixels from a mappable
/// DMA-BUF / memfd file descriptor. Returns `Some(fnv1a_64)` if mappable.
#[must_use]
pub fn hash_dmabuf_fd_pixels(
    fd: RawFd,
    width: u32,
    height: u32,
    meta: &DmabufMeta,
    copy_bgra: Option<&mut Vec<u8>>,
) -> Option<u64> {
    if fd < 0 || width == 0 || height == 0 {
        return None;
    }
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstat(fd, &mut st) } != 0 || st.st_size <= 0 {
        return None;
    }

    let row_bytes = (width as u64).checked_mul(4)?;
    let stride = (meta.stride as u64).max(row_bytes);
    let need = (meta.offset as u64).checked_add(stride.checked_mul(height as u64)?)?;
    if need > st.st_size as u64 || need > (MAX_BGRA_PAYLOAD as u64) * 2 {
        return None;
    }

    let map_len = usize::try_from(need).ok()?;
    let mapped = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            map_len,
            libc::PROT_READ,
            libc::MAP_SHARED,
            fd,
            0,
        )
    };
    if mapped == libc::MAP_FAILED {
        return None;
    }

    let slice = unsafe { std::slice::from_raw_parts(mapped as *const u8, map_len) };
    let base_off = meta.offset as usize;
    let row_len = row_bytes as usize;
    let stride_usize = stride as usize;
    let tight_total = row_len.checked_mul(height as usize)?;

    let mut out_vec = copy_bgra;
    if let Some(buf) = out_vec.as_deref_mut() {
        buf.clear();
        buf.reserve(tight_total);
    }

    let mut h = 14_695_981_039_346_656_037u64;
    for y in 0..(height as usize) {
        let start = base_off + y * stride_usize;
        let row = &slice[start..start + row_len];
        h = fnv1a_64_update(h, row);
        if let Some(buf) = out_vec.as_deref_mut() {
            buf.extend_from_slice(row);
        }
    }

    unsafe {
        libc::munmap(mapped, map_len);
    }
    Some(h)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadStatus {
    Ok,
    Eof,
}

/// Wire transport over either stdin/stdout or a connected `AF_UNIX` stream socket
/// supporting `SCM_RIGHTS` file-descriptor ancillary messages.
pub struct Transport {
    in_fd: RawFd,
    out_fd: RawFd,
    _owned_sock: Option<UnixStream>,
    is_socket: bool,
    write_mu: Mutex<()>,
}

impl Transport {
    pub fn open(socket_path: Option<&Path>) -> io::Result<Self> {
        match socket_path {
            None => Ok(Self {
                in_fd: libc::STDIN_FILENO,
                out_fd: libc::STDOUT_FILENO,
                _owned_sock: None,
                is_socket: false,
                write_mu: Mutex::new(()),
            }),
            Some(path) => {
                let sock = UnixStream::connect(path)?;
                let fd = sock.as_raw_fd();
                Ok(Self {
                    in_fd: fd,
                    out_fd: fd,
                    _owned_sock: Some(sock),
                    is_socket: true,
                    write_mu: Mutex::new(()),
                })
            }
        }
    }

    #[must_use]
    pub fn is_socket(&self) -> bool {
        self.is_socket
    }

    pub fn shutdown_read(&self) {
        if self.is_socket && self.in_fd >= 0 {
            unsafe {
                libc::shutdown(self.in_fd, libc::SHUT_RD);
            }
        }
    }

    pub fn read_exact(
        &self,
        buf: &mut [u8],
        stop_flag: Option<&AtomicBool>,
    ) -> Result<(ReadStatus, Option<OwnedFd>), io::Error> {
        let mut received_fd: Option<OwnedFd> = None;
        let mut got = 0usize;

        while got < buf.len() {
            let n: isize = if self.is_socket {
                let mut iov = libc::iovec {
                    iov_base: buf[got..].as_mut_ptr().cast::<libc::c_void>(),
                    iov_len: buf.len() - got,
                };
                // Enough aligned control buffer space for 4 file descriptors.
                #[repr(C)]
                union CtrlBuf {
                    buf: [u8; 64],
                    _align: libc::cmsghdr,
                }
                let mut ctrl = CtrlBuf { buf: [0u8; 64] };
                let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
                msg.msg_iov = &mut iov;
                msg.msg_iovlen = 1;
                msg.msg_control = unsafe { ctrl.buf.as_mut_ptr().cast::<libc::c_void>() };
                msg.msg_controllen = std::mem::size_of::<CtrlBuf>() as _;

                #[cfg(target_os = "linux")]
                let recv_flags = libc::MSG_CMSG_CLOEXEC;
                #[cfg(not(target_os = "linux"))]
                let recv_flags = 0;
                let r = unsafe { libc::recvmsg(self.in_fd, &mut msg, recv_flags) };
                if r > 0 {
                    unsafe {
                        let mut cmsg = libc::CMSG_FIRSTHDR(&msg);
                        while !cmsg.is_null() {
                            let hdr_len = usize::try_from(libc::CMSG_LEN(0)).unwrap_or(0);
                            #[cfg(target_os = "linux")]
                            let cmsg_len: usize = (*cmsg).cmsg_len;
                            #[cfg(not(target_os = "linux"))]
                            let cmsg_len: usize = (*cmsg).cmsg_len as usize;
                            if (*cmsg).cmsg_level == libc::SOL_SOCKET
                                && (*cmsg).cmsg_type == libc::SCM_RIGHTS
                                && cmsg_len >= hdr_len
                            {
                                let data_len = cmsg_len.saturating_sub(hdr_len);
                                let nfds = data_len / std::mem::size_of::<RawFd>();
                                let raw_fds = libc::CMSG_DATA(cmsg);
                                for i in 0..nfds {
                                    let mut fd_val: RawFd = -1;
                                    std::ptr::copy_nonoverlapping(
                                        raw_fds.add(i * std::mem::size_of::<RawFd>()),
                                        (&mut fd_val as *mut RawFd).cast::<u8>(),
                                        std::mem::size_of::<RawFd>(),
                                    );
                                    if fd_val >= 0 {
                                        #[cfg(not(target_os = "linux"))]
                                        {
                                            let _ = libc::fcntl(
                                                fd_val,
                                                libc::F_SETFD,
                                                libc::FD_CLOEXEC,
                                            );
                                        }
                                        let owned = OwnedFd::from_raw_fd(fd_val);
                                        if received_fd.is_none() {
                                            received_fd = Some(owned);
                                        }
                                    }
                                }
                            }
                            cmsg = libc::CMSG_NXTHDR(&msg, cmsg);
                        }
                    }
                }
                r
            } else {
                unsafe {
                    libc::read(
                        self.in_fd,
                        buf[got..].as_mut_ptr().cast::<libc::c_void>(),
                        buf.len() - got,
                    )
                }
            };

            if n < 0 {
                let err = io::Error::last_os_error();
                if err.raw_os_error() == Some(libc::EINTR) {
                    if let Some(flag) = stop_flag
                        && flag.load(Ordering::Relaxed)
                    {
                        return Ok((ReadStatus::Eof, None));
                    }
                    continue;
                }
                return Err(err);
            }
            if n == 0 {
                if got == 0 {
                    return Ok((ReadStatus::Eof, None));
                }
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "truncated read on wire transport",
                ));
            }
            got += n as usize;
        }
        Ok((ReadStatus::Ok, received_fd))
    }

    pub fn read_header(
        &self,
        stop_flag: Option<&AtomicBool>,
    ) -> Result<Option<(OnixHeader, Option<OwnedFd>)>, String> {
        let mut raw = [0u8; ONIX_HEADER_SIZE];
        match self.read_exact(&mut raw, stop_flag) {
            Ok((ReadStatus::Eof, _)) => Ok(None),
            Ok((ReadStatus::Ok, fd)) => {
                let hdr = OnixHeader::decode(&raw)?;
                Ok(Some((hdr, fd)))
            }
            Err(e) => Err(format!("failed reading 20-byte ONIX header ({e})")),
        }
    }

    pub fn write_line(&self, line: &str) -> io::Result<()> {
        let bytes = line.as_bytes();
        let _guard = self.write_mu.lock().unwrap_or_else(|e| e.into_inner());
        let mut sent = 0usize;
        while sent < bytes.len() {
            let n = unsafe {
                libc::write(
                    self.out_fd,
                    bytes[sent..].as_ptr().cast::<libc::c_void>(),
                    bytes.len() - sent,
                )
            };
            if n < 0 {
                let err = io::Error::last_os_error();
                if err.raw_os_error() == Some(libc::EINTR) {
                    continue;
                }
                return Err(err);
            }
            if n == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "write returned 0 bytes",
                ));
            }
            sent += n as usize;
        }
        Ok(())
    }
}

/// Splits a hook command string into argv tokens respecting POSIX single/double
/// quotes and backslash escapes without invoking `/bin/sh` (prevents shell injection).
#[must_use]
pub fn tokenize_hook_cmd(cmd: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let bytes = cmd.as_bytes();
    let mut i = 0usize;

    while i < bytes.len() && tokens.len() < 61 {
        while i < bytes.len() && matches!(bytes[i], b' ' | b'\t' | b'\n' | b'\r') {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }

        let mut tok = Vec::new();
        let mut quote: Option<u8> = None;
        while i < bytes.len() {
            let b = bytes[i];
            if let Some(q) = quote {
                if b == q {
                    quote = None;
                    i += 1;
                } else if q == b'"' && b == b'\\' && i + 1 < bytes.len() {
                    let next = bytes[i + 1];
                    if matches!(next, b'"' | b'\\' | b'$' | b'`' | b'\n') {
                        tok.push(next);
                        i += 2;
                    } else {
                        tok.push(b);
                        i += 1;
                    }
                } else {
                    tok.push(b);
                    i += 1;
                }
            } else if matches!(b, b' ' | b'\t' | b'\n' | b'\r') {
                break;
            } else if b == b'\'' || b == b'"' {
                quote = Some(b);
                i += 1;
            } else if b == b'\\' && i + 1 < bytes.len() {
                i += 1;
                tok.push(bytes[i]);
                i += 1;
            } else {
                tok.push(b);
                i += 1;
            }
        }
        tokens.push(String::from_utf8_lossy(&tok).into_owned());
    }

    tokens
}

/// Safe shell-free hook command spawner that tokenizes `cmd` into argv without
/// `/bin/sh` and reaps the child in a lightweight detached thread so zero zombies leak.
pub fn spawn_hook_cmd(cmd: &str, arg: Option<&str>, label: &str, verbose: bool) {
    let tokens = tokenize_hook_cmd(cmd);
    if tokens.is_empty() {
        return;
    }
    let mut command = std::process::Command::new(&tokens[0]);
    if tokens.len() > 1 {
        command.args(&tokens[1..]);
    }
    if let Some(a) = arg.filter(|s| !s.is_empty()) {
        command.arg(a);
    }
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    match command.spawn() {
        Ok(mut child) => {
            let _ = std::thread::Builder::new()
                .name("hook-reaper".to_string())
                .spawn(move || {
                    let _ = child.wait();
                });
        }
        Err(e) if verbose => {
            eprintln!(
                "onix-ios-window-wl: spawn failed for {label} hook '{}': {e}",
                tokens[0]
            );
        }
        Err(_) => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_roundtrip() {
        let hdr = OnixHeader {
            version: ONIX_PROTO_VERSION,
            msg_type: MsgType::FrameDmabufFd,
            width: 1280,
            height: 800,
            payload_len: 64,
        };
        let enc = hdr.encode();
        let dec = OnixHeader::decode(&enc).expect("valid header");
        assert_eq!(hdr, dec);
    }

    #[test]
    fn fnv1a_known_vector() {
        assert_eq!(fnv1a_64(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fnv1a_64(b"foobar"), 0x8594_4171_f739_67e8);
    }

    #[test]
    fn parse_dmabuf_meta_fields() {
        let m = parse_dmabuf_meta(
            r#"{"stride": 512, "offset": 128, "format": "AR24", "modifier": 42}"#,
            64,
        );
        assert_eq!(m.stride, 512);
        assert_eq!(m.offset, 128);
        assert_eq!(m.fourcc, drm_fourcc(b'A', b'R', b'2', b'4'));
        assert_eq!(m.modifier, 42);
    }

    #[test]
    fn resize_spec_and_scale_formatting() {
        assert_eq!(parse_resize_test_spec("1280x800@2"), Some((1280, 800, 2.0)));
        assert_eq!(
            parse_resize_test_spec("1024X768@1.5"),
            Some((1024, 768, 1.5))
        );
        assert_eq!(parse_resize_test_spec("800x600"), Some((800, 600, 1.0)));
        assert_eq!(parse_resize_test_spec("8x8"), None);
        assert_eq!(format_scale_json(2.0), "2");
        assert_eq!(format_scale_json(1.5), "1.5");
        assert_eq!(format_scale_json(1.25), "1.25");
    }

    #[test]
    fn tokenize_hook_cmd_posix_quotes_and_escapes() {
        assert_eq!(
            tokenize_hook_cmd(r#"/usr/bin/env foo "bar \"baz\"" 'single $HOME' a\ b"#),
            vec!["/usr/bin/env", "foo", r#"bar "baz""#, "single $HOME", "a b"]
        );
        assert_eq!(tokenize_hook_cmd("   \t\n  "), Vec::<String>::new());
        assert_eq!(
            tokenize_hook_cmd(r#"rofi -dmenu -p "iOS Actions""#),
            vec!["rofi", "-dmenu", "-p", "iOS Actions"]
        );
    }

    #[test]
    fn spawn_hook_cmd_runs_multi_arg_and_reaps() {
        let marker = std::env::temp_dir().join(format!(
            "onix-hook-reap-{}-{}.txt",
            std::process::id(),
            crate::time::now_monotonic_ns()
        ));
        let tmp_marker = marker.with_extension("tmp");
        let cmd = format!(
            "/bin/sh -c \"printf '%s' \\\"\\$1\\\" > '{}' && mv '{}' '{}'\" _",
            tmp_marker.display(),
            tmp_marker.display(),
            marker.display(),
        );
        spawn_hook_cmd(&cmd, Some("hello;no-shell"), "test", false);
        for _ in 0..100 {
            if marker.exists() {
                break;
            }
            crate::time::sleep_ms(20);
        }
        let body = std::fs::read_to_string(&marker).unwrap_or_default();
        let _ = std::fs::remove_file(&tmp_marker);
        let _ = std::fs::remove_file(&marker);
        assert_eq!(body, "hello;no-shell");
    }
}
