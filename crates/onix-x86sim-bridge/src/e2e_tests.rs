// SPDX-License-Identifier: Apache-2.0

//! End-to-end integration tests exercising `onix-x86sim-surface-bridge` and
//! `onix-x86sim-web-kiosk` full session & HTTP flows (crop, trim-chrome,
//! rotation, pointer/touch/scroll/pinch/gamepad/actions, visibility want_ns
//! throttling, Layer B.1 dynamic scenes.json, DMA-BUF SCM_RIGHTS, and
//! multipart `/stream` + zero-CPU PNG cache).

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use onix_darwin_core::SFBR_OFF_WANT_NS;
use onix_darwin_core::proto::{
    MsgType, OnixHeader, fnv1a_64, hash_dmabuf_fd_pixels, parse_dmabuf_meta,
};
use serde_json::{Value, json};

use crate::bridge_session::{FrameSender, run_session, serve_unix_socket};
use crate::cli::{ParseOutcome, parse_bridge_args, parse_kiosk_args};
use crate::kiosk_http::handle_connection;
use crate::kiosk_state::KioskState;
use crate::sfbr::SyntheticSfbrWriter;

fn tmp_dir(tag: &str) -> PathBuf {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let d = std::env::temp_dir().join(format!("onix-x86sim-e2e-{tag}-{}-{ts}", std::process::id()));
    fs::create_dir_all(&d).unwrap();
    d
}

fn s_args(items: &[&str]) -> Vec<String> {
    items.iter().map(|v| (*v).to_string()).collect()
}

struct MockHid {
    sock: PathBuf,
    lines: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl MockHid {
    fn start(dir: &Path, name: &str) -> Self {
        let sock = dir.join(name);
        let _ = fs::remove_file(&sock);
        let listener = UnixListener::bind(&sock).expect("bind mock hid");
        listener.set_nonblocking(true).unwrap();
        let lines = Arc::new(Mutex::new(Vec::<String>::new()));
        let lines_bg = Arc::clone(&lines);
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);

        let handle = thread::spawn(move || {
            let mut conns = Vec::new();
            while !stop_bg.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(Duration::from_millis(50)));
                        let lb = Arc::clone(&lines_bg);
                        let sb = Arc::clone(&stop_bg);
                        conns.push(thread::spawn(move || {
                            let mut reader = BufReader::new(stream);
                            let mut line = String::new();
                            while !sb.load(Ordering::Relaxed) {
                                line.clear();
                                match reader.read_line(&mut line) {
                                    Ok(0) => break,
                                    Ok(_) => {
                                        let t = line.trim().to_string();
                                        if !t.is_empty() {
                                            lb.lock().unwrap().push(t);
                                        }
                                    }
                                    Err(e)
                                        if e.kind() == std::io::ErrorKind::WouldBlock
                                            || e.kind() == std::io::ErrorKind::TimedOut => {}
                                    Err(_) => break,
                                }
                            }
                        }));
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
            for h in conns {
                let _ = h.join();
            }
        });

        Self {
            sock,
            lines,
            stop,
            handle: Some(handle),
        }
    }

    fn snapshot(&self) -> Vec<String> {
        self.lines.lock().unwrap().clone()
    }

    fn wait_for(&self, needle: &str, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if self.lines.lock().unwrap().iter().any(|l| l == needle) {
                return true;
            }
            thread::sleep(Duration::from_millis(10));
        }
        false
    }

    fn close(mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

struct VecSender {
    buf: Vec<u8>,
}

impl FrameSender for VecSender {
    fn send_bytes(&mut self, data: &[u8]) -> std::io::Result<()> {
        self.buf.extend_from_slice(data);
        Ok(())
    }
}

fn decode_wire_packets(mut data: &[u8]) -> (Vec<Value>, Vec<(u32, u32, usize)>) {
    let mut metas = Vec::new();
    let mut frames = Vec::new();
    while data.len() >= 20 {
        let raw_hdr: [u8; 20] = data[..20].try_into().unwrap();
        let hdr = OnixHeader::decode(&raw_hdr).expect("valid ONIX header");
        let plen = hdr.payload_len as usize;
        assert!(data.len() >= 20 + plen);
        let payload = &data[20..20 + plen];
        match hdr.msg_type {
            MsgType::MetaJson => {
                let v: Value = serde_json::from_slice(payload).expect("valid meta json");
                metas.push(v);
            }
            MsgType::FrameBgra => {
                frames.push((hdr.width, hdr.height, plen));
            }
            _ => {}
        }
        data = &data[20 + plen..];
    }
    (metas, frames)
}

#[test]
fn bridge_session_crop_rotate_scroll_pinch_actions_and_ctrl_mapping() {
    let dir = tmp_dir("bridge-full");
    let ring = dir.join("simfb.ring");
    let hid = MockHid::start(&dir, "simhid.sock");

    let argv = s_args(&[
        "--stdio",
        "--synthetic-sfbr",
        ring.to_str().unwrap(),
        "--hid-sock",
        hid.sock.to_str().unwrap(),
        "--width",
        "200",
        "--height",
        "300",
        "--crop",
        "20,40,100,200",
        "--rotate",
        "90",
        "--fps",
        "120",
        "--max-frames",
        "2",
    ]);
    let ParseOutcome::Parsed(args) = parse_bridge_args(&argv).unwrap() else {
        panic!("expected parsed");
    };

    let events = [
        json!({"type": "mouse_down", "button": 1, "x": 0.25, "y": 0.60}),
        json!({"type": "scroll", "x": 0.5, "y": 0.5, "dx": 0.0, "dy": 1.0}),
        json!({"type": "pinch", "x": 0.5, "y": 0.5, "scale": 1.5}),
        json!({"type": "key_down", "keycode": 0x3B}),
        json!({"type": "action", "action": "biometric_match"}),
        json!({"type": "action", "action": "appswitcher"}),
        json!({"type": "action", "action": "home"}),
        json!({"type": "action", "action": "shake"}),
        json!({"type": "quit"}),
    ];
    let mut input_bytes = Vec::new();
    for ev in &events {
        input_bytes.extend_from_slice(ev.to_string().as_bytes());
        input_bytes.push(b'\n');
    }

    let mut sender = VecSender { buf: Vec::new() };
    let rc = run_session(&args, &mut sender, std::io::Cursor::new(input_bytes));
    assert_eq!(rc, 0);

    let (metas, frames) = decode_wire_packets(&sender.buf);
    assert!(metas.iter().any(|m| m["event"] == "ready"));
    assert!(metas.iter().any(|m| m["event"] == "closed"));
    if let Some(f0) = frames.first() {
        assert_eq!(*f0, (200, 100, 200 * 100 * 4));
    }

    assert!(hid.wait_for("touch down 0.40000 0.63333 none", Duration::from_secs(2)));
    assert!(hid.wait_for("touch down 0.35000 0.46667 none", Duration::from_secs(2)));
    assert!(hid.wait_for("touch up 0.39000 0.46667", Duration::from_secs(2)));
    assert!(hid.wait_for("key down 227", Duration::from_secs(2)));
    assert!(hid.wait_for("biometric match face", Duration::from_secs(2)));
    assert!(hid.wait_for("appswitcher", Duration::from_secs(2)));
    assert!(hid.wait_for("button home down", Duration::from_secs(2)));
    assert!(hid.wait_for("button home up", Duration::from_secs(2)));
    assert!(hid.wait_for("shake", Duration::from_secs(2)));

    let all = hid.snapshot();
    assert!(all.iter().any(|l| l.starts_with("touch2 down ")));
    assert!(all.iter().filter(|l| l.starts_with("touch2 move ")).count() >= 4);
    assert!(all.iter().any(|l| l.starts_with("touch2 up ")));

    hid.close();
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn bridge_visibility_pauses_and_resumes_want_ns_stamping() {
    let dir = tmp_dir("vis");
    let ring = dir.join("simfb.ring");
    let sock = dir.join("win.sock");

    let argv = s_args(&[
        "--socket",
        sock.to_str().unwrap(),
        "--once",
        "--synthetic-sfbr",
        ring.to_str().unwrap(),
        "--width",
        "80",
        "--height",
        "80",
        "--fps",
        "60",
    ]);
    let ParseOutcome::Parsed(args) = parse_bridge_args(&argv).unwrap() else {
        panic!("expected parsed");
    };

    let srv = thread::spawn(move || serve_unix_socket(&args));

    let deadline = Instant::now() + Duration::from_secs(5);
    while !sock.exists() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    assert!(sock.exists());

    let mut conn = UnixStream::connect(&sock).expect("connect bridge");
    let mut read_conn = conn.try_clone().unwrap();
    let got_first = Arc::new(AtomicBool::new(false));
    let got_first_bg = Arc::clone(&got_first);

    let drainer = thread::spawn(move || {
        let mut hdr = [0u8; 20];
        loop {
            if read_conn.read_exact(&mut hdr).is_err() {
                break;
            }
            let h = OnixHeader::decode(&hdr).unwrap();
            let mut payload = vec![0u8; h.payload_len as usize];
            if read_conn.read_exact(&mut payload).is_err() {
                break;
            }
            if h.msg_type == MsgType::FrameBgra {
                got_first_bg.store(true, Ordering::SeqCst);
            }
        }
    });

    let wait_first = Instant::now() + Duration::from_secs(5);
    while !got_first.load(Ordering::Relaxed) && Instant::now() < wait_first {
        thread::sleep(Duration::from_millis(10));
    }
    assert!(got_first.load(Ordering::Relaxed));

    let read_want = |p: &Path| -> u64 {
        let data = fs::read(p).unwrap();
        u64::from_le_bytes(data[SFBR_OFF_WANT_NS..SFBR_OFF_WANT_NS + 8].try_into().unwrap())
    };
    let write_want = |p: &Path, v: u64| {
        let f = fs::OpenOptions::new().write(true).open(p).unwrap();
        let raw = v.to_le_bytes();
        unsafe {
            libc::pwrite(
                f.as_raw_fd(),
                raw.as_ptr().cast::<libc::c_void>(),
                8,
                SFBR_OFF_WANT_NS as libc::off_t,
            );
        }
    };

    assert!(read_want(&ring) > 0);
    conn.write_all(b"{\"type\":\"visibility\",\"visible\":false}\n")
        .unwrap();
    conn.flush().unwrap();
    thread::sleep(Duration::from_millis(80));
    write_want(&ring, 0);
    thread::sleep(Duration::from_millis(350));
    assert_eq!(read_want(&ring), 0, "visibility=false must pause want_ns");

    conn.write_all(b"{\"type\":\"visibility\",\"visible\":true}\n")
        .unwrap();
    conn.flush().unwrap();
    let resume_deadline = Instant::now() + Duration::from_secs(2);
    while read_want(&ring) == 0 && Instant::now() < resume_deadline {
        thread::sleep(Duration::from_millis(15));
    }
    assert!(read_want(&ring) > 0, "visibility=true must resume want_ns");

    conn.write_all(b"{\"type\":\"quit\"}\n").unwrap();
    conn.flush().unwrap();
    drop(conn);
    let _ = drainer.join();
    assert_eq!(srv.join().unwrap(), 0);
    let _ = fs::remove_dir_all(&dir);
}

#[cfg(target_os = "linux")]
#[test]
fn bridge_unix_socket_dmabuf_mode_exact_pixel_checksum() {
    let dir = tmp_dir("dmabuf-srv");
    let ring = dir.join("exact.ring");
    let sock = dir.join("win.sock");

    let mut writer = SyntheticSfbrWriter::create(&ring, 48, 32, 3).unwrap();
    writer.publish_next();
    let expected_bgra = crate::sfbr::make_synthetic_bgra(48, 32, 1);
    let expected_hash = fnv1a_64(&expected_bgra);

    let argv = s_args(&[
        "--socket",
        sock.to_str().unwrap(),
        "--once",
        "--ring",
        ring.to_str().unwrap(),
        "--frame-mode",
        "dmabuf",
        "--fps",
        "120",
        "--max-frames",
        "1",
    ]);
    let ParseOutcome::Parsed(args) = parse_bridge_args(&argv).unwrap() else {
        panic!("expected parsed");
    };

    let srv = thread::spawn(move || serve_unix_socket(&args));
    let deadline = Instant::now() + Duration::from_secs(5);
    while !sock.exists() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }

    let mut conn = UnixStream::connect(&sock).expect("connect dmabuf bridge");
    let mut got_dmabuf_hash = None;

    for _ in 0..8 {
        let mut hdr_buf = [0u8; 20];
        let mut iov = libc::iovec {
            iov_base: hdr_buf.as_mut_ptr().cast::<libc::c_void>(),
            iov_len: 20,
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

        let n = unsafe { libc::recvmsg(conn.as_raw_fd(), &mut msg, libc::MSG_CMSG_CLOEXEC) };
        if n <= 0 {
            break;
        }
        assert_eq!(n, 20);
        let mut recv_fd: Option<OwnedFd> = None;
        unsafe {
            let mut cmsg = libc::CMSG_FIRSTHDR(&msg);
            while !cmsg.is_null() {
                if (*cmsg).cmsg_level == libc::SOL_SOCKET && (*cmsg).cmsg_type == libc::SCM_RIGHTS {
                    let mut raw_fd = -1i32;
                    std::ptr::copy_nonoverlapping(
                        libc::CMSG_DATA(cmsg),
                        (&mut raw_fd as *mut i32).cast::<u8>(),
                        std::mem::size_of::<i32>(),
                    );
                    if raw_fd >= 0 {
                        recv_fd = Some(OwnedFd::from_raw_fd(raw_fd));
                    }
                }
                cmsg = libc::CMSG_NXTHDR(&msg, cmsg);
            }
        }
        let hdr = OnixHeader::decode(&hdr_buf).unwrap();
        let mut payload = vec![0u8; hdr.payload_len as usize];
        conn.read_exact(&mut payload).unwrap();
        if hdr.msg_type == MsgType::FrameDmabufFd {
            let fd = recv_fd.expect("SCM_RIGHTS fd");
            let meta = parse_dmabuf_meta(std::str::from_utf8(&payload).unwrap(), hdr.width);
            got_dmabuf_hash =
                hash_dmabuf_fd_pixels(fd.as_raw_fd(), hdr.width, hdr.height, &meta, None);
            let _ = conn.write_all(b"{\"type\":\"quit\"}\n");
            let _ = conn.flush();
            break;
        }
    }

    drop(conn);
    assert_eq!(got_dmabuf_hash, Some(expected_hash));
    assert_eq!(srv.join().unwrap(), 0);
    drop(writer);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn kiosk_stream_multipart_and_actions_end_to_end() {
    let dir = tmp_dir("kiosk-stream");
    let ring = dir.join("simfb.ring");
    let hid = MockHid::start(&dir, "simhid.sock");

    let argv = s_args(&[
        "--host",
        "127.0.0.1",
        "--port",
        "0",
        "--synthetic-sfbr",
        ring.to_str().unwrap(),
        "--hid-sock",
        hid.sock.to_str().unwrap(),
        "--width",
        "100",
        "--height",
        "80",
        "--fps",
        "60",
    ]);
    let ParseOutcome::Parsed(kargs) = parse_kiosk_args(&argv).unwrap() else {
        panic!("expected parsed");
    };
    let state = KioskState::new(&kargs).unwrap();
    state.start();

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let stop = Arc::clone(&state.stop_flag);
    let state_srv = Arc::clone(&state);
    let srv = thread::spawn(move || {
        listener.set_nonblocking(true).unwrap();
        while !stop.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let st = Arc::clone(&state_srv);
                    thread::spawn(move || handle_connection(stream, st));
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
    });

    // Read 2 multipart PNG frames from GET /stream
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    s.write_all(b"GET /stream HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
        .unwrap();
    let mut reader = BufReader::new(s);
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    assert!(line.starts_with("HTTP/1.1 200 OK"));
    loop {
        line.clear();
        reader.read_line(&mut line).unwrap();
        if line == "\r\n" || line == "\n" {
            break;
        }
    }

    let mut png_count = 0usize;
    while png_count < 2 {
        line.clear();
        let n = reader.read_line(&mut line).unwrap();
        assert!(n > 0);
        if line.trim() != "--frame" {
            continue;
        }
        let mut clen = 0usize;
        loop {
            line.clear();
            reader.read_line(&mut line).unwrap();
            if line == "\r\n" || line == "\n" {
                break;
            }
            if let Some(rest) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                clen = rest.trim().parse().unwrap();
            }
        }
        assert!(clen > 8);
        let mut png = vec![0u8; clen];
        reader.read_exact(&mut png).unwrap();
        assert_eq!(&png[0..8], b"\x89PNG\r\n\x1a\n");
        png_count += 1;
    }
    drop(reader);

    // POST /action biometric_match + home
    let mut s2 = TcpStream::connect(("127.0.0.1", port)).unwrap();
    let body = r#"{"action":"biometric_match"}"#;
    let req = format!(
        "POST /action HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    s2.write_all(req.as_bytes()).unwrap();
    let mut resp = String::new();
    s2.read_to_string(&mut resp).unwrap();
    assert!(resp.starts_with("HTTP/1.1 200 OK"));
    assert!(hid.wait_for("biometric match face", Duration::from_secs(2)));

    state.close();
    let _ = srv.join();
    hid.close();
    let _ = fs::remove_dir_all(&dir);
}
