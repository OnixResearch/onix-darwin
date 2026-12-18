// SPDX-License-Identifier: Apache-2.0

//! `onix-x86sim-surface-bridge` session runner, UNIX domain socket server
//! (`--socket`, supporting `BGRA` and `SCM_RIGHTS` DMA-BUF), and `--stdio` mode.

use std::fs;
use std::io::{self, BufRead, BufReader, Write};
use std::net::Shutdown;
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};

use crate::cli::BridgeArgs;
use crate::input::{
    DEFAULT_SCROLL_STEP_DELAY_MS, SimHidSink, SimHidSinkConfig, resolve_hwkb_flag,
};
use crate::resize::{DebouncedResizeHandler, ResizeConfig, resolve_dynamic_resize_flag};
use crate::sfbr::{
    CropRect, RegionFileWatcher, SfbrRingReader, SyntheticSfbrWriter, resolve_rotation,
    rotate_bgra, rotated_dimensions,
};
use crate::wire::{
    DEFAULT_DMABUF_FORMAT, FrameMode, pack_bgra_frame, pack_meta, resolve_frame_mode,
    send_dmabuf_frame,
};

pub const IDLE_VISIBILITY_POLL_SEC: f64 = 0.5;

static SERVER_STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn handle_stop_signal(_sig: libc::c_int) {
    SERVER_STOP.store(true, Ordering::SeqCst);
}

fn install_signal_handlers() {
    SERVER_STOP.store(false, Ordering::SeqCst);
    unsafe {
        libc::signal(libc::SIGTERM, handle_stop_signal as *const () as libc::sighandler_t);
        libc::signal(libc::SIGINT, handle_stop_signal as *const () as libc::sighandler_t);
    }
}

struct SessionSync {
    stop: bool,
    is_visible: bool,
}

impl SessionSync {
    fn new() -> Arc<(Mutex<Self>, Condvar)> {
        Arc::new((
            Mutex::new(Self {
                stop: false,
                is_visible: true,
            }),
            Condvar::new(),
        ))
    }
}

fn wait_stop(sync: &(Mutex<SessionSync>, Condvar), dur: Duration) -> bool {
    let deadline = Instant::now() + dur;
    let mut g = sync.0.lock().unwrap_or_else(|e| e.into_inner());
    while !g.stop && !SERVER_STOP.load(Ordering::Relaxed) {
        let now = Instant::now();
        if now >= deadline {
            return false;
        }
        let (next, _) = sync
            .1
            .wait_timeout(g, deadline.saturating_duration_since(now))
            .unwrap_or_else(|e| e.into_inner());
        g = next;
    }
    true
}

fn is_stopped(sync: &(Mutex<SessionSync>, Condvar)) -> bool {
    SERVER_STOP.load(Ordering::Relaxed)
        || sync.0.lock().unwrap_or_else(|e| e.into_inner()).stop
}

fn set_stopped(sync: &(Mutex<SessionSync>, Condvar)) {
    let mut g = sync.0.lock().unwrap_or_else(|e| e.into_inner());
    g.stop = true;
    sync.1.notify_all();
}

pub trait FrameSender {
    fn send_bytes(&mut self, data: &[u8]) -> io::Result<()>;

    fn supports_dmabuf(&self) -> bool {
        false
    }

    fn send_dmabuf(&mut self, _width: u32, _height: u32, _bgra: &[u8]) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "dmabuf requires Unix socket transport",
        ))
    }

    fn shutdown_read(&mut self) -> bool {
        false
    }

    fn set_write_timeout(&mut self, _timeout: Option<Duration>) {}
}

struct UnixSender {
    stream: UnixStream,
}

impl FrameSender for UnixSender {
    fn send_bytes(&mut self, data: &[u8]) -> io::Result<()> {
        self.stream.write_all(data)
    }

    fn supports_dmabuf(&self) -> bool {
        true
    }

    fn send_dmabuf(&mut self, width: u32, height: u32, bgra: &[u8]) -> io::Result<()> {
        send_dmabuf_frame(&mut self.stream, width, height, bgra, DEFAULT_DMABUF_FORMAT, 0)
    }

    fn shutdown_read(&mut self) -> bool {
        let _ = self.stream.shutdown(Shutdown::Read);
        true
    }

    fn set_write_timeout(&mut self, timeout: Option<Duration>) {
        let _ = self.stream.set_write_timeout(timeout);
    }
}

struct StdoutSender {
    out: io::Stdout,
}

impl FrameSender for StdoutSender {
    fn send_bytes(&mut self, data: &[u8]) -> io::Result<()> {
        self.out.write_all(data)?;
        self.out.flush()
    }
}

type SharedLatestFrame = Arc<Mutex<Option<(u32, u32, Vec<u8>)>>>;

pub fn run_session<S, R>(args: &BridgeArgs, sender: &mut S, recv_reader: R) -> i32
where
    S: FrameSender,
    R: BufRead + Send + 'static,
{
    let ring_path = args.common.ring_path().to_string();
    let mut crop_config = match args.common.build_crop_config() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("[x86sim-bridge] invalid crop config: {e}");
            return 2;
        }
    };

    let requested_frame_mode = resolve_frame_mode(args.dmabuf_mode, args.frame_mode);
    let effective_frame_mode =
        if requested_frame_mode == FrameMode::Dmabuf && !sender.supports_dmabuf() {
            eprintln!(
                "[x86sim-bridge] --dmabuf-mode/--frame-mode dmabuf requires --socket (AF_UNIX SCM_RIGHTS); falling back to bgra"
            );
            FrameMode::Bgra
        } else {
            requested_frame_mode
        };

    let rotate_opt = args.common.rotate;
    let landscape = args.common.landscape;
    let ctrl_as_cmd = args.common.ctrl_as_cmd;
    let scroll_steps = args.common.scroll_steps.max(1);
    let input_mode = args.common.input_mode;
    let hwkb = resolve_hwkb_flag(args.common.hwkb, input_mode);
    let region_file = args.common.region_file.clone();
    let scene_id = args.common.scene_id.clone();
    let simfb_ctrl_sock = args.common.simfb_ctrl_sock.clone();
    let scene_ctrl_sock = args.common.scene_ctrl_sock.clone();
    let resize_debounce_ms = args.common.resize_debounce_ms.max(0.0);
    let auto_orientation = args.common.auto_orientation;
    let dynamic_resize = resolve_dynamic_resize_flag(
        args.common.dynamic_resize,
        simfb_ctrl_sock.as_deref(),
        scene_ctrl_sock.as_deref(),
        auto_orientation,
    );

    let mut region_watcher = match (region_file.as_deref(), scene_id.as_deref()) {
        (Some(rf), Some(sid)) => {
            let mut w = RegionFileWatcher::new(rf, sid);
            let (_changed, init_region) = w.poll(true);
            if let Some(rect) = init_region {
                crop_config.crop = Some(rect);
            }
            Some(w)
        }
        _ => None,
    };

    let sync = SessionSync::new();
    let latest_frame: SharedLatestFrame = Arc::new(Mutex::new(None));

    let synth_writer = if let Some(ref synth_path) = args.common.synthetic_sfbr {
        match SyntheticSfbrWriter::create(synth_path, args.common.width, args.common.height, 3) {
            Ok(mut w) => {
                w.publish_next();
                Some(w)
            }
            Err(e) => {
                eprintln!("[x86sim-bridge] failed creating synthetic SFBR: {e}");
                return 1;
            }
        }
    } else {
        None
    };

    let mut reader = SfbrRingReader::new(&ring_path);
    let init_orientation = if landscape || matches!(rotate_opt, Some(90 | 270)) {
        "landscapeLeft"
    } else {
        "portrait"
    };

    let resize_handler = DebouncedResizeHandler::new(ResizeConfig {
        enabled: dynamic_resize,
        debounce_ms: resize_debounce_ms,
        simfb_ctrl_sock: simfb_ctrl_sock.clone(),
        scene_ctrl_sock: scene_ctrl_sock.clone(),
        scene_id: scene_id.clone(),
        auto_orientation,
    });

    let latest_frame_cb = {
        let lf = Arc::clone(&latest_frame);
        Arc::new(move || lf.lock().unwrap_or_else(|e| e.into_inner()).clone())
    };
    let on_visibility_cb = {
        let s = Arc::clone(&sync);
        Arc::new(move |vis: bool| {
            let mut g = s.0.lock().unwrap_or_else(|e| e.into_inner());
            g.is_visible = vis;
            if vis {
                s.1.notify_all();
            }
        })
    };

    let sink = SimHidSink::new(SimHidSinkConfig {
        hid_sock_path: args.common.hid_sock.clone(),
        input_log_path: args.common.input_log.clone(),
        key_delay_ms: args.common.key_delay_ms,
        ctrl_as_cmd,
        scroll_steps,
        scroll_step_delay_ms: DEFAULT_SCROLL_STEP_DELAY_MS,
        on_drop_cmd: args.common.on_drop_cmd.clone(),
        on_screenshot_cmd: args.on_screenshot_cmd.clone(),
        on_palette_cmd: args.on_palette_cmd.clone(),
        get_latest_frame: Some(latest_frame_cb),
        on_visibility: Some(on_visibility_cb),
        input_mode,
        hwkb: Some(hwkb),
        initial_orientation: init_orientation.to_string(),
        on_orientation: None,
        resize_handler: Some(Arc::clone(&resize_handler)),
    });
    sink.connect_init();

    // Pre-seed crop + rotation transform (and latest frame for early screenshot hooks)
    let mut source_w: Option<u32> = None;
    let mut source_h: Option<u32> = None;
    let mut out_w: Option<u32> = None;
    let mut out_h: Option<u32> = None;
    let mut active_rect: Option<CropRect> = None;
    let mut active_rotate: i32 = rotate_opt.unwrap_or(0);

    if let Some(init_frame) = reader.read_latest_cropped(Some(&crop_config)) {
        source_w = Some(init_frame.src_w);
        source_h = Some(init_frame.src_h);
        active_rect = Some(init_frame.rect);
        active_rotate = resolve_rotation(rotate_opt, landscape, init_frame.rect.w, init_frame.rect.h)
            .unwrap_or(0);
        if let Ok((rw, rh, init_out_bgra)) = rotate_bgra(
            &init_frame.bgra,
            init_frame.rect.w,
            init_frame.rect.h,
            active_rotate,
        ) {
            out_w = Some(rw);
            out_h = Some(rh);
            sink.set_crop_transform(
                init_frame.src_w,
                init_frame.src_h,
                init_frame.rect,
                Some(active_rotate),
            );
            *latest_frame.lock().unwrap_or_else(|e| e.into_inner()) = Some((rw, rh, init_out_bgra));
        }
    } else if let Some((sw, sh)) = reader.peek_dimensions() {
        source_w = Some(sw);
        source_h = Some(sh);
        let rect = crop_config.resolve(sw, sh);
        active_rect = Some(rect);
        active_rotate = resolve_rotation(rotate_opt, landscape, rect.w, rect.h).unwrap_or(0);
        if let Ok((rw, rh)) = rotated_dimensions(rect.w, rect.h, active_rotate) {
            out_w = Some(rw);
            out_h = Some(rh);
        }
        sink.set_crop_transform(sw, sh, rect, Some(active_rotate));
    } else if let Some(c) = crop_config.crop {
        active_rotate = resolve_rotation(rotate_opt, landscape, c.w, c.h).unwrap_or(0);
        if let Ok((rw, rh)) = rotated_dimensions(c.w, c.h, active_rotate) {
            out_w = Some(rw);
            out_h = Some(rh);
        }
        sink.set_rotation(active_rotate);
    } else if rotate_opt.is_some() {
        sink.set_rotation(active_rotate);
    }

    // Spawn NDJSON input reader thread
    let reader_done = Arc::new((Mutex::new(false), Condvar::new()));
    {
        let sink_r = Arc::clone(&sink);
        let sync_r = Arc::clone(&sync);
        let done_r = Arc::clone(&reader_done);
        thread::spawn(move || {
            let mut r = recv_reader;
            let mut line = String::new();
            loop {
                if SERVER_STOP.load(Ordering::Relaxed) {
                    break;
                }
                line.clear();
                match r.read_line(&mut line) {
                    Ok(0) => break,
                    Ok(_) => {
                        let trimmed = line.trim();
                        if trimmed.is_empty() {
                            continue;
                        }
                        match serde_json::from_str::<Value>(trimmed) {
                            Ok(ev) if ev.is_object() => {
                                if !sink_r.handle_event(&ev) {
                                    set_stopped(&sync_r);
                                    break;
                                }
                            }
                            Ok(_) => {}
                            Err(exc) => {
                                eprintln!("[x86sim-bridge] bad JSON event: {exc}");
                            }
                        }
                    }
                    Err(e)
                        if matches!(
                            e.kind(),
                            io::ErrorKind::WouldBlock
                                | io::ErrorKind::TimedOut
                                | io::ErrorKind::Interrupted
                        ) =>
                    {
                        if is_stopped(&sync_r) {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
            set_stopped(&sync_r);
            let mut d = done_r.0.lock().unwrap_or_else(|e| e.into_inner());
            *d = true;
            done_r.1.notify_all();
        });
    }

    let interval = Duration::from_secs_f64(1.0 / args.common.fps.max(1.0));

    let synth_thread = synth_writer.map(|mut writer| {
        let sync_s = Arc::clone(&sync);
        thread::spawn(move || {
            while !wait_stop(&sync_s, interval) {
                writer.publish_next();
            }
        })
    });

    let mut frames_sent = 0u64;
    let mut bgra_frames_sent = 0u64;
    let mut dmabuf_frames_sent = 0u64;
    let mut last_seq = 0u64;
    let mut observed_geometry: Option<(u32, u32, CropRect, i32)> = None;
    let mut was_hidden = false;
    let mut force_emit = false;
    let mut warned_missing = false;

    let ready_meta = json!({
        "event": "ready",
        "backend": "x86sim",
        "protocol": "onix-ios-window-v1",
        "frame_mode": effective_frame_mode.as_str(),
        "title": args.common.title,
        "ring": ring_path,
        "hid_sock": args.common.hid_sock,
        "synthetic_sfbr": args.common.synthetic_sfbr.is_some(),
        "input_mode": input_mode.as_str(),
        "hwkb": hwkb,
        "dynamic_resize": dynamic_resize,
        "auto_orientation": auto_orientation,
        "resize_debounce_ms": resize_debounce_ms,
        "simfb_ctrl_sock": simfb_ctrl_sock,
        "scene_ctrl_sock": scene_ctrl_sock,
        "region_file": region_file,
        "scene_id": scene_id,
        "crop": crop_config.format_crop_json(active_rect),
        "trim_chrome": crop_config.trim_chrome,
        "rotate": active_rotate,
        "ctrl_as_cmd": ctrl_as_cmd,
        "source_width": source_w,
        "source_height": source_h,
        "output_width": out_w,
        "output_height": out_h,
    });

    if sender.send_bytes(&pack_meta(&ready_meta)).is_ok() {
        while !is_stopped(&sync) {
            // Visibility idle GPU throttling pause/resume
            let visible_now = {
                let g = sync.0.lock().unwrap_or_else(|e| e.into_inner());
                g.is_visible
            };
            if !visible_now {
                was_hidden = true;
                let g = sync.0.lock().unwrap_or_else(|e| e.into_inner());
                if !g.is_visible && !g.stop && !SERVER_STOP.load(Ordering::Relaxed) {
                    let _ = sync
                        .1
                        .wait_timeout(g, Duration::from_secs_f64(IDLE_VISIBILITY_POLL_SEC));
                    continue;
                }
            }
            if was_hidden {
                was_hidden = false;
                reader.stamp_want(true);
            }

            if let Some(ref mut watcher) = region_watcher {
                let (reg_changed, new_rect) = watcher.poll(false);
                if reg_changed && let Some(r) = new_rect {
                    crop_config.crop = Some(r);
                    force_emit = true;
                }
            }

            let seq = reader.current_seq();
            if seq == 0 {
                if !warned_missing {
                    let warn = json!({
                        "event": "warning",
                        "code": "sfbr_ring_missing",
                        "message": format!("Waiting for x86Sim SFBR ring at {ring_path}"),
                    });
                    if sender.send_bytes(&pack_meta(&warn)).is_err() {
                        break;
                    }
                    warned_missing = true;
                }
                wait_stop(&sync, interval.min(Duration::from_millis(100)));
                continue;
            }

            if seq == last_seq && !force_emit {
                wait_stop(&sync, (interval / 2).min(Duration::from_millis(5)));
                continue;
            }

            let Some(frame) = reader.read_latest_cropped(Some(&crop_config)) else {
                wait_stop(&sync, (interval / 2).min(Duration::from_millis(5)));
                continue;
            };
            if frame.seq == last_seq && !force_emit {
                wait_stop(&sync, (interval / 2).min(Duration::from_millis(5)));
                continue;
            }

            let rot = resolve_rotation(rotate_opt, landscape, frame.rect.w, frame.rect.h)
                .unwrap_or(0);
            let Ok((rw, rh, out_bgra)) =
                rotate_bgra(&frame.bgra, frame.rect.w, frame.rect.h, rot)
            else {
                continue;
            };
            *latest_frame.lock().unwrap_or_else(|e| e.into_inner()) =
                Some((rw, rh, out_bgra.clone()));

            let geom = (frame.src_w, frame.src_h, frame.rect, rot);
            if observed_geometry != Some(geom) {
                observed_geometry = Some(geom);
                source_w = Some(frame.src_w);
                source_h = Some(frame.src_h);
                out_w = Some(rw);
                out_h = Some(rh);
                active_rect = Some(frame.rect);
                active_rotate = rot;
                sink.set_crop_transform(frame.src_w, frame.src_h, frame.rect, Some(rot));
                let mut geom_map = Map::new();
                geom_map.insert("event".to_string(), json!("geometry"));
                geom_map.insert("scene_id".to_string(), json!(scene_id));
                geom_map.insert(
                    "crop".to_string(),
                    crop_config.format_crop_json(Some(frame.rect)),
                );
                geom_map.insert("trim_chrome".to_string(), json!(crop_config.trim_chrome));
                geom_map.insert("rotate".to_string(), json!(rot));
                geom_map.insert("source_width".to_string(), json!(frame.src_w));
                geom_map.insert("source_height".to_string(), json!(frame.src_h));
                geom_map.insert("output_width".to_string(), json!(rw));
                geom_map.insert("output_height".to_string(), json!(rh));
                if let Some(ref w) = region_watcher
                    && let Some(ref title) = w.scene_title
                {
                    geom_map.insert("scene_title".to_string(), json!(title));
                }
                if sender.send_bytes(&pack_meta(&Value::Object(geom_map))).is_err() {
                    break;
                }
            }

            let send_res = if effective_frame_mode == FrameMode::Dmabuf && sender.supports_dmabuf() {
                let r = sender.send_dmabuf(rw, rh, &out_bgra);
                if r.is_ok() {
                    dmabuf_frames_sent += 1;
                }
                r
            } else {
                let r = sender.send_bytes(&pack_bgra_frame(rw, rh, &out_bgra));
                if r.is_ok() {
                    bgra_frames_sent += 1;
                }
                r
            };
            if send_res.is_err() {
                break;
            }
            last_seq = frame.seq;
            force_emit = false;
            frames_sent += 1;

            if args.max_frames > 0 && frames_sent >= args.max_frames {
                break;
            }
        }
    }

    // Signal stop and shut down socket read side BEFORE waiting for reader_done so
    // --max-frames and SIGTERM exit immediately without a 500ms stall.
    set_stopped(&sync);
    let shut_read = sender.shutdown_read();
    if shut_read || !SERVER_STOP.load(Ordering::Relaxed) {
        let deadline = Instant::now() + Duration::from_millis(500);
        let mut d = reader_done.0.lock().unwrap_or_else(|e| e.into_inner());
        while !*d {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            let (next, _) = reader_done
                .1
                .wait_timeout(d, deadline.saturating_duration_since(now))
                .unwrap_or_else(|e| e.into_inner());
            d = next;
        }
    }

    if let Some(handle) = synth_thread {
        let _ = handle.join();
    }
    resize_handler.close(true);

    let counters = sink.counters();
    let mut summary_map = Map::new();
    summary_map.insert("event".to_string(), json!("closed"));
    summary_map.insert("frame_mode".to_string(), json!(effective_frame_mode.as_str()));
    summary_map.insert("frames_sent".to_string(), json!(frames_sent));
    summary_map.insert("bgra_frames_sent".to_string(), json!(bgra_frames_sent));
    summary_map.insert("dmabuf_frames_sent".to_string(), json!(dmabuf_frames_sent));
    summary_map.insert("last_seq".to_string(), json!(last_seq));
    summary_map.insert("want_stamps".to_string(), json!(reader.want_stamps));
    summary_map.insert(
        "input_events_received".to_string(),
        json!(counters.events_received),
    );
    summary_map.insert(
        "simhid_commands_sent".to_string(),
        json!(counters.commands_sent),
    );
    summary_map.insert(
        "drop_events_handled".to_string(),
        json!(counters.drop_events_handled),
    );
    summary_map.insert(
        "action_events_handled".to_string(),
        json!(counters.action_events_handled),
    );
    summary_map.insert(
        "screenshot_events_handled".to_string(),
        json!(counters.screenshot_events_handled),
    );
    summary_map.insert(
        "palette_events_handled".to_string(),
        json!(counters.palette_events_handled),
    );
    summary_map.insert(
        "gamepad_events_handled".to_string(),
        json!(counters.gamepad_events_handled),
    );
    summary_map.insert(
        "resize_events_handled".to_string(),
        json!(counters.resize_events_handled),
    );
    for (k, v) in resize_handler.stats_map() {
        summary_map.insert(k, v);
    }
    summary_map.insert("input_mode".to_string(), json!(input_mode.as_str()));
    summary_map.insert("hwkb".to_string(), json!(hwkb));
    summary_map.insert("region_file".to_string(), json!(region_file));
    summary_map.insert("scene_id".to_string(), json!(scene_id));
    summary_map.insert("crop".to_string(), crop_config.format_crop_json(active_rect));
    summary_map.insert("trim_chrome".to_string(), json!(crop_config.trim_chrome));
    summary_map.insert("rotate".to_string(), json!(active_rotate));
    summary_map.insert("ctrl_as_cmd".to_string(), json!(ctrl_as_cmd));
    summary_map.insert("source_width".to_string(), json!(source_w));
    summary_map.insert("source_height".to_string(), json!(source_h));
    summary_map.insert("output_width".to_string(), json!(out_w));
    summary_map.insert("output_height".to_string(), json!(out_h));

    let summary_val = Value::Object(summary_map);
    sender.set_write_timeout(Some(Duration::from_millis(500)));
    let _ = sender.send_bytes(&pack_meta(&summary_val));
    sink.close();
    reader.close();
    eprintln!("[x86sim-bridge] session summary: {summary_val}");
    0
}

pub fn serve_unix_socket(args: &BridgeArgs) -> i32 {
    let Some(ref sock_path) = args.socket else {
        eprintln!("[x86sim-bridge] --socket path missing");
        return 2;
    };
    let path = Path::new(sock_path);
    if path.exists() {
        let _ = fs::remove_file(path);
    }
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
        && let Err(e) = fs::create_dir_all(parent)
    {
        eprintln!("[x86sim-bridge] failed to create socket dir: {e}");
        return 1;
    }

    let listener = match UnixListener::bind(path) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("[x86sim-bridge] bind({sock_path}) failed: {e}");
            return 1;
        }
    };
    if let Err(e) = listener.set_nonblocking(true) {
        eprintln!("[x86sim-bridge] set_nonblocking({sock_path}) failed: {e}");
        let _ = fs::remove_file(path);
        return 1;
    }
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    eprintln!("[x86sim-bridge] listening on unix://{sock_path}");
    install_signal_handlers();

    let listen_fd = listener.as_raw_fd();
    while !SERVER_STOP.load(Ordering::Relaxed) {
        let mut pfd = libc::pollfd {
            fd: listen_fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let rc = unsafe { libc::poll(&mut pfd, 1, 100) };
        if rc < 0 {
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            break;
        }
        if rc == 0 {
            continue;
        }
        let conn = match listener.accept() {
            Ok((c, _)) => c,
            Err(e)
                if e.kind() == io::ErrorKind::WouldBlock
                    || e.kind() == io::ErrorKind::Interrupted =>
            {
                continue;
            }
            Err(_) => break,
        };
        let _ = conn.set_nonblocking(false);
        let Ok(read_conn) = conn.try_clone() else {
            continue;
        };
        let _ = read_conn.set_read_timeout(Some(Duration::from_millis(50)));
        let mut sender = UnixSender { stream: conn };
        let recv_reader = BufReader::new(read_conn);
        let _ = run_session(args, &mut sender, recv_reader);
        let _ = sender.stream.shutdown(Shutdown::Both);
        if args.once {
            break;
        }
    }

    drop(listener);
    if path.exists() {
        let _ = fs::remove_file(path);
    }
    0
}

pub fn serve_stdio(args: &BridgeArgs) -> i32 {
    install_signal_handlers();
    let mut sender = StdoutSender { out: io::stdout() };
    let stdin_reader = BufReader::new(io::stdin());
    run_session(args, &mut sender, stdin_reader)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::{ParseOutcome, parse_bridge_args};
    use std::io::Read;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn max_frames_unix_session_exits_without_500ms_stall() {
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "onix-bridge-fast-exit-{}-{ts}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        let ring = dir.join("simfb.ring");
        let sock = dir.join("win.sock");

        let argv: Vec<String> = [
            "--socket",
            sock.to_str().unwrap(),
            "--once",
            "--synthetic-sfbr",
            ring.to_str().unwrap(),
            "--width",
            "32",
            "--height",
            "24",
            "--fps",
            "120",
            "--max-frames",
            "1",
        ]
        .iter()
        .map(|s| (*s).to_string())
        .collect();
        let ParseOutcome::Parsed(args) = parse_bridge_args(&argv).unwrap() else {
            panic!("expected parsed");
        };

        let srv = thread::spawn(move || serve_unix_socket(&args));
        let deadline = Instant::now() + Duration::from_secs(5);
        while !sock.exists() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }

        // Client connects, drains frames, but NEVER sends quit or closes its write half until
        // after checking server exit time!
        let mut client = UnixStream::connect(&sock).expect("connect");
        client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let t0 = Instant::now();
        let mut buf = Vec::new();
        let _ = client.read_to_end(&mut buf);
        let rc = srv.join().expect("server join");
        let elapsed = t0.elapsed();
        assert_eq!(rc, 0);
        assert!(
            elapsed < Duration::from_millis(400),
            "expected fast exit on --max-frames without 500ms stall, took {elapsed:?}"
        );
        drop(client);
        let _ = fs::remove_dir_all(&dir);
    }
}
