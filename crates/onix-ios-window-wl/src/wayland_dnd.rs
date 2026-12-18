// SPDX-License-Identifier: Apache-2.0

//! Wayland Drag-and-Drop & in-process clipboard (`wl_data_device` /
//! `wl_data_offer`), file/payload staging into `--drop-dir`, and
//! `zwp-primary-selection-v1` middle-click paste.

use std::fs;
use std::io::Read;
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};
use std::path::Path;
use std::sync::{Arc, Mutex};

use onix_darwin_core::MAX_DND_PAYLOAD_BYTES;
use onix_darwin_core::proto::spawn_hook_cmd;
use serde_json::json;
use wayland_client::protocol::{wl_data_device, wl_data_device_manager, wl_data_offer};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, event_created_child};
use wayland_protocols::wp::primary_selection::zv1::client::{
    zwp_primary_selection_device_v1, zwp_primary_selection_offer_v1,
};

use crate::state::{OfferMimeFlags, WlApp};

fn pick_dnd_mime(flags: &OfferMimeFlags) -> Option<&'static str> {
    if flags.has_uri_list {
        Some("text/uri-list")
    } else if flags.has_image_png {
        Some("image/png")
    } else if flags.has_text_utf8 {
        Some("text/plain;charset=utf-8")
    } else if flags.has_text_plain {
        Some("text/plain")
    } else {
        None
    }
}

fn create_pipe() -> Option<(OwnedFd, OwnedFd)> {
    let mut fds = [-1i32; 2];
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        return None;
    }
    unsafe { Some((OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1]))) }
}

fn read_pipe_bytes_timeout(fd: &OwnedFd, max_bytes: usize) -> Vec<u8> {
    let mut out = Vec::new();
    let mut buf = [0u8; 4096];
    let mut pfd = libc::pollfd {
        fd: fd.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    while out.len() < max_bytes {
        pfd.revents = 0;
        let prc = unsafe { libc::poll(&mut pfd, 1, 500) };
        if prc < 0 {
            if std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            break;
        }
        if prc == 0 {
            break;
        }
        let want = buf.len().min(max_bytes - out.len());
        let n = unsafe { libc::read(fd.as_raw_fd(), buf.as_mut_ptr().cast::<libc::c_void>(), want) };
        if n < 0 {
            if std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            break;
        }
        if n == 0 {
            break;
        }
        out.extend_from_slice(&buf[..n as usize]);
    }
    out
}

fn emit_dnd_drop_event(app: &WlApp, mime: &str, staged_path: &str, bytes: usize) {
    let line = format!(
        "{}\n",
        json!({"type": "dnd_drop", "mime": mime, "path": staged_path, "bytes": bytes})
    );
    if let Some(ref t) = app.transport {
        let _ = t.write_line(&line);
    } else if app.opts.verbose {
        eprint!("{line}");
    }
}

fn stage_bytes_to_drop_dir(app: &mut WlApp, ext: &str, data: &[u8]) -> Option<String> {
    let dir = app.opts.drop_dir.as_deref().filter(|s| !s.is_empty())?;
    let _ = fs::create_dir_all(dir);
    app.drop_counter += 1;
    let out_path = format!("{dir}/drop-{}-{}.{ext}", std::process::id(), app.drop_counter);
    fs::write(&out_path, data).ok()?;
    Some(out_path)
}

fn stage_file_to_dir(dir: &str, src_path: &str, max_bytes: usize) -> Option<(String, usize)> {
    if dir.is_empty() || src_path.is_empty() {
        return None;
    }
    let base = Path::new(src_path)
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("dropped-file");
    let _ = fs::create_dir_all(dir);
    let out_path = format!("{dir}/{base}");
    if src_path == out_path {
        let bytes = fs::metadata(src_path).map_or(0, |m| m.len().min(max_bytes as u64) as usize);
        return Some((out_path, bytes));
    }
    let src_file = fs::File::open(src_path).ok()?;
    let mut dst_file = fs::File::create(&out_path).ok()?;
    let mut limited = src_file.take(max_bytes as u64);
    let copied = std::io::copy(&mut limited, &mut dst_file).ok()?;
    Some((out_path, copied as usize))
}

fn stage_file_to_drop_dir(app: &WlApp, src_path: &str) -> Option<(String, usize)> {
    let dir = app.opts.drop_dir.as_deref().filter(|s| !s.is_empty())?;
    stage_file_to_dir(dir, src_path, MAX_DND_PAYLOAD_BYTES)
}

fn decode_percent_uri(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex_str) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(val) = u8::from_str_radix(hex_str, 16)
        {
            out.push(val);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn handle_dropped_uri_list(app: &WlApp, data: &str) {
    for raw_line in data.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut s = trimmed.strip_prefix("file://").unwrap_or(trimmed);
        if let Some(rest) = s.strip_prefix("localhost/") {
            s = &s[s.len() - rest.len() - 1..];
        }
        let path = decode_percent_uri(s);
        if path.is_empty() {
            continue;
        }
        let (eff_path, staged_bytes) = match stage_file_to_drop_dir(app, &path) {
            Some((staged, sz)) => (staged, sz),
            None => (path, 0),
        };
        emit_dnd_drop_event(app, "text/uri-list", &eff_path, staged_bytes);
        if let Some(ref t) = app.transport {
            let line = format!("{}\n", json!({"type": "drop_file", "path": eff_path}));
            let _ = t.write_line(&line);
        }
        if let Some(ref cmd) = app.opts.on_drop_cmd {
            spawn_hook_cmd(cmd, Some(&eff_path), "drop", app.opts.verbose);
        }
    }
}

pub fn paste_primary_selection(app: &WlApp, conn: &Connection) -> bool {
    if !app.opts.primary_selection {
        return false;
    }
    let Some((ref offer, ref flags_arc)) = app.primary_offer else {
        return false;
    };
    let mime = {
        let f = flags_arc.lock().unwrap_or_else(|e| e.into_inner());
        if f.has_text_utf8 {
            Some("text/plain;charset=utf-8")
        } else if f.has_text_plain {
            Some("text/plain")
        } else {
            None
        }
    };
    let Some(mime) = mime else {
        return false;
    };
    let Some((read_fd, write_fd)) = create_pipe() else {
        return false;
    };
    offer.receive(mime.to_string(), write_fd.as_fd());
    drop(write_fd);
    let _ = conn.flush();

    let buf = read_pipe_bytes_timeout(&read_fd, 65536);
    if buf.is_empty() {
        return false;
    }
    if app.transport.is_some() {
        let text = String::from_utf8_lossy(&buf);
        app.emit_text_commit(&text);
    } else if let Some(ref hid) = app.simhid {
        const ALPHA_KVK: [i32; 26] = [
            0x00, 0x0B, 0x08, 0x02, 0x0E, 0x03, 0x05, 0x04, 0x22, 0x26, 0x28, 0x25, 0x2E, 0x2D,
            0x1F, 0x23, 0x0C, 0x0F, 0x01, 0x11, 0x20, 0x09, 0x0D, 0x07, 0x10, 0x06,
        ];
        const DIGIT_KVK: [i32; 10] = [0x1D, 0x12, 0x13, 0x14, 0x15, 0x17, 0x16, 0x1A, 0x1C, 0x19];

        for &c in buf.iter().take(1024) {
            match c {
                b'\r' | b'\n' => {
                    hid.send_key(0x24, true);
                    hid.send_key(0x24, false);
                }
                b' ' => {
                    hid.send_key(0x31, true);
                    hid.send_key(0x31, false);
                }
                b'a'..=b'z' => {
                    let kvk = ALPHA_KVK[(c - b'a') as usize];
                    hid.send_key(kvk, true);
                    hid.send_key(kvk, false);
                }
                b'A'..=b'Z' => {
                    let kvk = ALPHA_KVK[(c - b'A') as usize];
                    hid.send_key(0x38, true);
                    hid.send_key(kvk, true);
                    hid.send_key(kvk, false);
                    hid.send_key(0x38, false);
                }
                b'0'..=b'9' => {
                    let kvk = DIGIT_KVK[(c - b'0') as usize];
                    hid.send_key(kvk, true);
                    hid.send_key(kvk, false);
                }
                _ => {}
            }
        }
    }
    true
}

impl Dispatch<wl_data_offer::WlDataOffer, Arc<Mutex<OfferMimeFlags>>> for WlApp {
    fn event(
        _state: &mut Self,
        _proxy: &wl_data_offer::WlDataOffer,
        event: wl_data_offer::Event,
        data: &Arc<Mutex<OfferMimeFlags>>,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let wl_data_offer::Event::Offer { mime_type } = event {
            let mut flags = data.lock().unwrap_or_else(|e| e.into_inner());
            match mime_type.as_str() {
                "text/uri-list" => flags.has_uri_list = true,
                "text/plain;charset=utf-8" => flags.has_text_utf8 = true,
                "text/plain" => flags.has_text_plain = true,
                "image/png" => flags.has_image_png = true,
                _ => {}
            }
        }
    }
}

impl Dispatch<wl_data_device::WlDataDevice, ()> for WlApp {
    fn event(
        state: &mut Self,
        _proxy: &wl_data_device::WlDataDevice,
        event: wl_data_device::Event,
        _data: &(),
        conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_data_device::Event::DataOffer { .. } => {}
            wl_data_device::Event::Enter {
                serial,
                id: offer_opt,
                ..
            } => {
                if let Some((old, _)) = state.dnd_offer.take() {
                    old.destroy();
                }
                state.dnd_serial = serial;
                if let Some(offer) = offer_opt {
                    let flags = offer
                        .data::<Arc<Mutex<OfferMimeFlags>>>()
                        .cloned()
                        .unwrap_or_default();
                    let mime = {
                        let f = flags.lock().unwrap_or_else(|e| e.into_inner());
                        pick_dnd_mime(&f)
                    };
                    if let Some(m) = mime {
                        offer.accept(serial, Some(m.to_string()));
                        if state.data_device_mgr_version >= 3 {
                            offer.set_actions(
                                wl_data_device_manager::DndAction::Copy,
                                wl_data_device_manager::DndAction::Copy,
                            );
                        }
                    }
                    state.dnd_offer = Some((offer, flags));
                }
            }
            wl_data_device::Event::Leave => {
                if let Some((old, _)) = state.dnd_offer.take() {
                    old.destroy();
                }
            }
            wl_data_device::Event::Motion { .. } => {
                if let Some((ref offer, ref flags)) = state.dnd_offer {
                    let mime = {
                        let f = flags.lock().unwrap_or_else(|e| e.into_inner());
                        pick_dnd_mime(&f)
                    };
                    if let Some(m) = mime {
                        offer.accept(state.dnd_serial, Some(m.to_string()));
                    }
                }
            }
            wl_data_device::Event::Drop => {
                let Some((offer, flags)) = state.dnd_offer.take() else {
                    return;
                };
                let mime = {
                    let f = flags.lock().unwrap_or_else(|e| e.into_inner());
                    pick_dnd_mime(&f)
                };
                if let Some(m) = mime
                    && let Some((read_fd, write_fd)) = create_pipe()
                {
                    offer.receive(m.to_string(), write_fd.as_fd());
                    drop(write_fd);
                    let _ = conn.flush();
                    let data = read_pipe_bytes_timeout(&read_fd, MAX_DND_PAYLOAD_BYTES);
                    if m == "text/uri-list" {
                        handle_dropped_uri_list(state, &String::from_utf8_lossy(&data));
                    } else if m == "image/png" {
                        if let Some(staged) = stage_bytes_to_drop_dir(state, "png", &data) {
                            emit_dnd_drop_event(state, "image/png", &staged, data.len());
                            if let Some(ref cmd) = state.opts.on_drop_cmd {
                                spawn_hook_cmd(cmd, Some(&staged), "drop", state.opts.verbose);
                            }
                        } else {
                            emit_dnd_drop_event(state, "image/png", "", data.len());
                        }
                    } else if let Some(staged) = stage_bytes_to_drop_dir(state, "txt", &data) {
                        emit_dnd_drop_event(state, "text/plain", &staged, data.len());
                        if let Some(ref cmd) = state.opts.on_drop_cmd {
                            spawn_hook_cmd(cmd, Some(&staged), "drop", state.opts.verbose);
                        }
                    } else {
                        emit_dnd_drop_event(state, "text/plain", "", data.len());
                        if !data.is_empty() {
                            state.emit_text_commit(&String::from_utf8_lossy(&data));
                        }
                    }
                    if state.data_device_mgr_version >= 3 {
                        offer.finish();
                    }
                }
                offer.destroy();
            }
            wl_data_device::Event::Selection { id: offer_opt } => {
                if let Some((old, _)) = state.clipboard_offer.take() {
                    old.destroy();
                }
                if let Some(offer) = offer_opt {
                    let flags = offer
                        .data::<Arc<Mutex<OfferMimeFlags>>>()
                        .cloned()
                        .unwrap_or_default();
                    state.clipboard_offer = Some((offer, flags));
                }
            }
            _ => {}
        }
    }

    event_created_child!(WlApp, wl_data_device::WlDataDevice, [
        wl_data_device::EVT_DATA_OFFER_OPCODE => (wl_data_offer::WlDataOffer, Arc::new(Mutex::new(OfferMimeFlags::default())))
    ]);
}

impl Dispatch<zwp_primary_selection_offer_v1::ZwpPrimarySelectionOfferV1, Arc<Mutex<OfferMimeFlags>>>
    for WlApp
{
    fn event(
        _state: &mut Self,
        _proxy: &zwp_primary_selection_offer_v1::ZwpPrimarySelectionOfferV1,
        event: zwp_primary_selection_offer_v1::Event,
        data: &Arc<Mutex<OfferMimeFlags>>,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let zwp_primary_selection_offer_v1::Event::Offer { mime_type } = event {
            let mut flags = data.lock().unwrap_or_else(|e| e.into_inner());
            match mime_type.as_str() {
                "text/plain;charset=utf-8" => flags.has_text_utf8 = true,
                "text/plain" => flags.has_text_plain = true,
                _ => {}
            }
        }
    }
}

impl Dispatch<zwp_primary_selection_device_v1::ZwpPrimarySelectionDeviceV1, ()> for WlApp {
    fn event(
        state: &mut Self,
        _proxy: &zwp_primary_selection_device_v1::ZwpPrimarySelectionDeviceV1,
        event: zwp_primary_selection_device_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        match event {
            zwp_primary_selection_device_v1::Event::DataOffer { .. } => {}
            zwp_primary_selection_device_v1::Event::Selection { id: offer_opt } => {
                if let Some((old, _)) = state.primary_offer.take() {
                    old.destroy();
                }
                if let Some(offer) = offer_opt {
                    let flags = offer
                        .data::<Arc<Mutex<OfferMimeFlags>>>()
                        .cloned()
                        .unwrap_or_default();
                    state.primary_offer = Some((offer, flags));
                }
            }
            _ => {}
        }
    }

    event_created_child!(WlApp, zwp_primary_selection_device_v1::ZwpPrimarySelectionDeviceV1, [
        zwp_primary_selection_device_v1::EVT_DATA_OFFER_OPCODE => (
            zwp_primary_selection_offer_v1::ZwpPrimarySelectionOfferV1,
            Arc::new(Mutex::new(OfferMimeFlags::default()))
        )
    ]);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stage_file_to_dir_streams_bounded_bytes() {
        let base = std::env::temp_dir().join(format!(
            "onix-dnd-stage-{}",
            std::process::id()
        ));
        let drop_dir = base.join("drop");
        let _ = fs::create_dir_all(&base);
        let src = base.join("large.bin");
        fs::write(&src, vec![0xABu8; 4096]).expect("write src");

        let (staged, copied) =
            stage_file_to_dir(drop_dir.to_str().unwrap(), src.to_str().unwrap(), 1024)
                .expect("stage bounded");
        assert_eq!(copied, 1024);
        assert_eq!(fs::metadata(&staged).unwrap().len(), 1024);

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn read_pipe_bytes_timeout_reads_full_payload_and_caps() {
        let (rfd, wfd) = create_pipe().expect("pipe");
        let payload = b"hello wayland dnd payload";
        let written = unsafe {
            libc::write(
                wfd.as_raw_fd(),
                payload.as_ptr().cast::<libc::c_void>(),
                payload.len(),
            )
        };
        assert_eq!(written as usize, payload.len());
        drop(wfd);

        let got = read_pipe_bytes_timeout(&rfd, 10);
        assert_eq!(got, &payload[..10]);
    }
}
