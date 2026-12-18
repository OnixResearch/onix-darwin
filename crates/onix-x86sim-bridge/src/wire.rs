// SPDX-License-Identifier: Apache-2.0

//! `onix-ios-window-v1` binary wire framing, Linux `memfd_create` + `SCM_RIGHTS`
//! DMA-BUF frame emission, and AF_UNIX NDJSON control socket helper.

use std::io::{self, Read, Write};
use std::net::Shutdown;
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

use onix_darwin_core::proto::{MsgType, OnixHeader};
use onix_darwin_core::{MSG_FRAME_BGRA, MSG_FRAME_DMABUF_FD, MSG_META_JSON, ONIX_PROTO_VERSION};
use serde_json::{Value, json};

pub const DEFAULT_DMABUF_FORMAT: &str = "XR24";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameMode {
    Bgra,
    Dmabuf,
}

impl FrameMode {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Bgra => "bgra",
            Self::Dmabuf => "dmabuf",
        }
    }

    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "bgra" => Some(Self::Bgra),
            "dmabuf" => Some(Self::Dmabuf),
            _ => None,
        }
    }
}

#[must_use]
pub fn resolve_frame_mode(dmabuf_mode: bool, frame_mode: FrameMode) -> FrameMode {
    if dmabuf_mode {
        FrameMode::Dmabuf
    } else {
        frame_mode
    }
}

#[must_use]
pub fn pack_frame(msg_type: u16, width: u32, height: u32, payload: &[u8]) -> Vec<u8> {
    let hdr = OnixHeader {
        version: ONIX_PROTO_VERSION,
        msg_type: MsgType::from_u16(msg_type),
        width,
        height,
        payload_len: payload.len() as u32,
    };
    let mut out = Vec::with_capacity(20 + payload.len());
    out.extend_from_slice(&hdr.encode());
    out.extend_from_slice(payload);
    out
}

#[must_use]
pub fn pack_bgra_frame(width: u32, height: u32, bgra: &[u8]) -> Vec<u8> {
    pack_frame(MSG_FRAME_BGRA, width, height, bgra)
}

#[must_use]
pub fn pack_meta(obj: &Value) -> Vec<u8> {
    let raw = serde_json::to_vec(obj).unwrap_or_else(|_| b"{}".to_vec());
    pack_frame(MSG_META_JSON, 0, 0, &raw)
}

/// Emit one `onix-ios-window-v1` `MSG_FRAME_DMABUF_FD` frame with an `SCM_RIGHTS`
/// Linux memfd carrying tightly packed BGRA8888 pixels.
pub fn send_dmabuf_frame(
    conn: &mut UnixStream,
    width: u32,
    height: u32,
    bgra: &[u8],
    fourcc: &str,
    modifier: u64,
) -> io::Result<()> {
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (conn, width, height, bgra, fourcc, modifier);
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "memfd_create DMA-BUF transport requires Linux",
        ));
    }

    #[cfg(target_os = "linux")]
    {
        let stride = width.saturating_mul(4);
        let name = b"onix-x86sim-dmabuf\0";
        let mfd = unsafe {
            libc::memfd_create(name.as_ptr().cast::<libc::c_char>(), libc::MFD_CLOEXEC)
        };
        if mfd < 0 {
            return Err(io::Error::last_os_error());
        }

        let res = (|| -> io::Result<()> {
            let mut written = 0usize;
            while written < bgra.len() {
                let n = unsafe {
                    libc::write(
                        mfd,
                        bgra[written..].as_ptr().cast::<libc::c_void>(),
                        bgra.len() - written,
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
                        "short write to dmabuf memfd",
                    ));
                }
                written += n as usize;
            }
            if unsafe { libc::lseek(mfd, 0, libc::SEEK_SET) } < 0 {
                return Err(io::Error::last_os_error());
            }

            let meta_bytes = serde_json::to_vec(&json!({
                "stride": stride,
                "format": fourcc,
                "offset": 0,
                "modifier": modifier,
            }))
            .unwrap_or_else(|_| b"{}".to_vec());
            let pkt = pack_frame(MSG_FRAME_DMABUF_FD, width, height, &meta_bytes);

            let sent = sendmsg_with_fd(conn.as_raw_fd(), &pkt, mfd)?;
            if sent == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "sendmsg returned 0 for MSG_FRAME_DMABUF_FD",
                ));
            }
            if sent < pkt.len() {
                conn.write_all(&pkt[sent..])?;
            }
            Ok(())
        })();

        unsafe {
            libc::close(mfd);
        }
        res
    }
}

#[cfg(target_os = "linux")]
fn sendmsg_with_fd(sock_fd: i32, payload: &[u8], attach_fd: i32) -> io::Result<usize> {
    let mut iov = libc::iovec {
        iov_base: payload.as_ptr() as *mut libc::c_void,
        iov_len: payload.len(),
    };

    #[repr(C)]
    union CtrlBuf {
        buf: [u8; 64],
        _align: libc::cmsghdr,
    }
    let cmsg_space = unsafe { libc::CMSG_SPACE(std::mem::size_of::<i32>() as u32) } as usize;
    let cmsg_len = unsafe { libc::CMSG_LEN(std::mem::size_of::<i32>() as u32) };
    let mut ctrl = CtrlBuf { buf: [0u8; 64] };

    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = unsafe { ctrl.buf.as_mut_ptr().cast::<libc::c_void>() };
    msg.msg_controllen = cmsg_space as _;

    unsafe {
        let cmsg = libc::CMSG_FIRSTHDR(&msg);
        if cmsg.is_null() {
            return Err(io::Error::other("CMSG_FIRSTHDR returned null"));
        }
        (*cmsg).cmsg_level = libc::SOL_SOCKET;
        (*cmsg).cmsg_type = libc::SCM_RIGHTS;
        (*cmsg).cmsg_len = cmsg_len as _;
        std::ptr::copy_nonoverlapping(
            (&attach_fd as *const i32).cast::<u8>(),
            libc::CMSG_DATA(cmsg),
            std::mem::size_of::<i32>(),
        );
    }

    loop {
        let rc = unsafe { libc::sendmsg(sock_fd, &msg, libc::MSG_NOSIGNAL) };
        if rc < 0 {
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            return Err(err);
        }
        return Ok(rc as usize);
    }
}

/// Send a single newline-delimited JSON object over an `AF_UNIX` stream socket.
pub fn send_unix_ndjson(
    sock_path: &str,
    payload: &Value,
    timeout: Duration,
    expect_reply: bool,
) -> (bool, Option<Value>) {
    if sock_path.is_empty() {
        return (false, None);
    }
    let real_path = std::fs::canonicalize(Path::new(sock_path))
        .unwrap_or_else(|_| Path::new(sock_path).to_path_buf());
    let mut raw = serde_json::to_vec(payload).unwrap_or_else(|_| b"{}".to_vec());
    raw.push(b'\n');

    let mut stream = match UnixStream::connect(&real_path) {
        Ok(s) => s,
        Err(exc) => {
            eprintln!("[x86sim-bridge] control socket send failed ({sock_path}): {exc}");
            return (false, None);
        }
    };
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));

    if let Err(exc) = stream.write_all(&raw) {
        eprintln!("[x86sim-bridge] control socket send failed ({sock_path}): {exc}");
        return (false, None);
    }

    if !expect_reply {
        let _ = stream.shutdown(Shutdown::Write);
        return (true, None);
    }

    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    while !buf.contains(&b'\n') && buf.len() < 65536 {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(e)
                if e.kind() == io::ErrorKind::WouldBlock
                    || e.kind() == io::ErrorKind::TimedOut =>
            {
                break;
            }
            Err(_) => break,
        }
    }

    if !buf.is_empty() {
        let first_line = match buf.iter().position(|&b| b == b'\n') {
            Some(idx) => &buf[..idx],
            None => &buf[..],
        };
        let text = String::from_utf8_lossy(first_line);
        let trimmed = text.trim();
        if !trimmed.is_empty()
            && let Ok(parsed) = serde_json::from_str::<Value>(trimmed)
            && parsed.is_object()
        {
            return (true, Some(parsed));
        }
    }
    (true, None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use onix_darwin_core::proto::{fnv1a_64, hash_dmabuf_fd_pixels, parse_dmabuf_meta};
    use std::os::fd::FromRawFd;

    #[test]
    fn pack_meta_and_bgra_headers() {
        let meta = pack_meta(&json!({"event": "ready", "ok": true}));
        let raw_hdr: [u8; 20] = meta[..20].try_into().expect("20-byte header");
        let hdr = OnixHeader::decode(&raw_hdr).expect("decode meta header");
        assert_eq!(hdr.msg_type, MsgType::MetaJson);
        assert_eq!(hdr.width, 0);
        assert_eq!(hdr.height, 0);
        assert_eq!(hdr.payload_len as usize, meta.len() - 20);

        let bgra = vec![1u8, 2, 3, 255, 4, 5, 6, 255];
        let pkt = pack_bgra_frame(2, 1, &bgra);
        let raw_hdr2: [u8; 20] = pkt[..20].try_into().expect("20-byte header");
        let hdr2 = OnixHeader::decode(&raw_hdr2).expect("decode bgra header");
        assert_eq!(hdr2.msg_type, MsgType::FrameBgra);
        assert_eq!((hdr2.width, hdr2.height, hdr2.payload_len), (2, 1, 8));
        assert_eq!(&pkt[20..], bgra.as_slice());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn dmabuf_scm_rights_roundtrip_pixel_checksum() {
        let (mut tx, rx) = UnixStream::pair().expect("unix pair");
        let bgra: Vec<u8> = (0..(16 * 8 * 4)).map(|i| (i * 17) as u8).collect();
        let expected_hash = fnv1a_64(&bgra);

        send_dmabuf_frame(&mut tx, 16, 8, &bgra, DEFAULT_DMABUF_FORMAT, 0)
            .expect("send dmabuf frame");

        // Receive header + SCM_RIGHTS fd via recvmsg
        let mut hdr_buf = [0u8; 20];
        let mut iov = libc::iovec {
            iov_base: hdr_buf.as_mut_ptr().cast::<libc::c_void>(),
            iov_len: hdr_buf.len(),
        };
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

        let n = unsafe { libc::recvmsg(rx.as_raw_fd(), &mut msg, libc::MSG_CMSG_CLOEXEC) };
        assert_eq!(n, 20);
        let mut got_fd = -1i32;
        unsafe {
            let cmsg = libc::CMSG_FIRSTHDR(&msg);
            assert!(!cmsg.is_null());
            assert_eq!((*cmsg).cmsg_level, libc::SOL_SOCKET);
            assert_eq!((*cmsg).cmsg_type, libc::SCM_RIGHTS);
            std::ptr::copy_nonoverlapping(
                libc::CMSG_DATA(cmsg),
                (&mut got_fd as *mut i32).cast::<u8>(),
                std::mem::size_of::<i32>(),
            );
        }
        assert!(got_fd >= 0);
        let owned = unsafe { std::os::fd::OwnedFd::from_raw_fd(got_fd) };

        let hdr = OnixHeader::decode(&hdr_buf).expect("header");
        assert_eq!(hdr.msg_type, MsgType::FrameDmabufFd);
        assert_eq!((hdr.width, hdr.height), (16, 8));

        let mut meta_buf = vec![0u8; hdr.payload_len as usize];
        let mut rx_reader = rx;
        rx_reader.read_exact(&mut meta_buf).expect("read meta");
        let meta_str = std::str::from_utf8(&meta_buf).expect("utf8");
        let dmabuf_meta = parse_dmabuf_meta(meta_str, hdr.width);
        assert_eq!(dmabuf_meta.stride, 16 * 4);
        assert_eq!(dmabuf_meta.offset, 0);
        assert_eq!(dmabuf_meta.modifier, 0);

        let mut copied = Vec::new();
        let got_hash = hash_dmabuf_fd_pixels(
            owned.as_raw_fd(),
            hdr.width,
            hdr.height,
            &dmabuf_meta,
            Some(&mut copied),
        )
        .expect("hash dmabuf");
        assert_eq!(got_hash, expected_hash);
        assert_eq!(copied, bgra);
    }
}
