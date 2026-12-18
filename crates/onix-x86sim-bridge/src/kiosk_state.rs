// SPDX-License-Identifier: Apache-2.0

//! Thread-safe `KioskState`: SFBR frame polling, lazy zero-CPU `(seq, rect, rotate)`
//! PNG cache, live rotation, file upload sanitization + `--on-drop-cmd`, and
//! `SimHidSink` input/action/resize forwarding.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value, json};

use crate::cli::KioskArgs;
use crate::hooks::{reap_finished_children, spawn_drop_cmd};
use crate::input::{
    BridgeInputMode, DEFAULT_SCROLL_STEP_DELAY_MS, SimHidSink, SimHidSinkConfig,
    resolve_hwkb_flag, simhid_action_commands, valid_simhid_action_names,
};
use crate::kiosk_html::{render_kiosk_html, sanitize_upload_filename, split_ext};
use crate::resize::{
    DebouncedResizeHandler, ResizeConfig, parse_resize_event, resolve_dynamic_resize_flag,
};
use crate::sfbr::{
    CropConfig, CropRect, RegionFileWatcher, SfbrRingReader, SyntheticSfbrWriter, bgra_to_png,
    is_valid_rotation, resolve_rotation, rotate_bgra, rotated_dimensions,
};

pub const MAX_UPLOAD_BYTES: usize = 64 * 1024 * 1024;

type PngCacheKey = (u64, Option<CropRect>, i32);

struct FrameState {
    crop_config: CropConfig,
    rotate_override: Option<i32>,
    active_rotate: i32,
    source_width: Option<u32>,
    source_height: Option<u32>,
    output_width: Option<u32>,
    output_height: Option<u32>,
    active_rect: Option<CropRect>,
    scene_title: Option<String>,
    seq: u64,
    frame_version: u64,
    last_cropped_bgra: Option<Vec<u8>>,
    last_output_bgra: Option<Vec<u8>>,
    png_cache: Vec<(PngCacheKey, Arc<Vec<u8>>)>,
    png_encodes: u64,
    png_cache_hits: u64,
    frames_served: u64,
    input_events: u64,
}

struct UploadState {
    upload_dir: Option<String>,
    temp_upload_dir: Option<PathBuf>,
    drop_procs: Vec<Child>,
}

struct BackgroundThreads {
    poll_thread: Option<JoinHandle<()>>,
    synth_thread: Option<JoinHandle<()>>,
}

pub struct KioskState {
    pub ring_path: String,
    pub hid_sock: Option<String>,
    pub title: String,
    pub app_id: String,
    pub fps: f64,
    pub interval: Duration,
    pub landscape: bool,
    pub ctrl_as_cmd: bool,
    pub input_mode: BridgeInputMode,
    pub hwkb: bool,
    pub region_file: Option<String>,
    pub scene_id: Option<String>,
    pub on_drop_cmd: Option<String>,
    pub html_page: Vec<u8>,
    pub stop_flag: Arc<AtomicBool>,
    cond_pair: Arc<(Mutex<FrameState>, Condvar)>,
    encode_lock: Mutex<()>,
    upload_state: Mutex<UploadState>,
    reader: Mutex<SfbrRingReader>,
    region_watcher: Mutex<Option<RegionFileWatcher>>,
    synth_writer: Mutex<Option<SyntheticSfbrWriter>>,
    pub resize_handler: Arc<DebouncedResizeHandler>,
    pub sink: Arc<SimHidSink>,
    threads: Mutex<BackgroundThreads>,
}

impl KioskState {
    pub fn new(args: &KioskArgs) -> Result<Arc<Self>, String> {
        let ring_path = args.common.ring_path().to_string();
        let fps = args.common.fps.max(1.0);
        let interval = Duration::from_secs_f64(1.0 / fps);
        let mut crop_config = args.common.build_crop_config()?;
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
        let init_scene_title = region_watcher
            .as_mut()
            .and_then(|w| w.scene_title.clone());

        let html_page = render_kiosk_html(
            &args.common.title,
            &args.app_id,
            ctrl_as_cmd,
            input_mode,
            hwkb,
            dynamic_resize,
            resize_debounce_ms,
        );

        let synth_writer = if let Some(ref synth_path) = args.common.synthetic_sfbr {
            let mut w = SyntheticSfbrWriter::create(
                synth_path,
                args.common.width,
                args.common.height,
                3,
            )?;
            w.publish_next();
            Some(w)
        } else {
            None
        };

        let init_orientation = if landscape || matches!(rotate_opt, Some(90 | 270)) {
            "landscapeLeft"
        } else {
            "portrait"
        };

        let resize_handler = DebouncedResizeHandler::new(ResizeConfig {
            enabled: dynamic_resize,
            debounce_ms: resize_debounce_ms,
            simfb_ctrl_sock,
            scene_ctrl_sock,
            scene_id: scene_id.clone(),
            auto_orientation,
        });

        let sink = SimHidSink::new(SimHidSinkConfig {
            hid_sock_path: args.common.hid_sock.clone(),
            input_log_path: args.common.input_log.clone(),
            key_delay_ms: args.common.key_delay_ms,
            ctrl_as_cmd,
            scroll_steps,
            scroll_step_delay_ms: DEFAULT_SCROLL_STEP_DELAY_MS,
            on_drop_cmd: args.common.on_drop_cmd.clone(),
            on_screenshot_cmd: None,
            on_palette_cmd: None,
            get_latest_frame: None,
            on_visibility: None,
            input_mode,
            hwkb: Some(hwkb),
            initial_orientation: init_orientation.to_string(),
            on_orientation: None,
            resize_handler: Some(Arc::clone(&resize_handler)),
        });
        sink.connect_init();

        let mut active_rotate = rotate_opt.unwrap_or(0);
        let mut output_width: Option<u32> = None;
        let mut output_height: Option<u32> = None;
        if let Some(c) = crop_config.crop {
            active_rotate = resolve_rotation(rotate_opt, landscape, c.w, c.h).unwrap_or(0);
            if let Ok((rw, rh)) = rotated_dimensions(c.w, c.h, active_rotate) {
                output_width = Some(rw);
                output_height = Some(rh);
            }
            sink.set_rotation(active_rotate);
        } else if rotate_opt.is_some() {
            sink.set_rotation(active_rotate);
        }

        let state = Arc::new(Self {
            ring_path: ring_path.clone(),
            hid_sock: args.common.hid_sock.clone(),
            title: args.common.title.clone(),
            app_id: args.app_id.clone(),
            fps,
            interval,
            landscape,
            ctrl_as_cmd,
            input_mode,
            hwkb,
            region_file,
            scene_id,
            on_drop_cmd: args.common.on_drop_cmd.clone(),
            html_page,
            stop_flag: Arc::new(AtomicBool::new(false)),
            cond_pair: Arc::new((
                Mutex::new(FrameState {
                    crop_config,
                    rotate_override: rotate_opt,
                    active_rotate,
                    source_width: None,
                    source_height: None,
                    output_width,
                    output_height,
                    active_rect: None,
                    scene_title: init_scene_title,
                    seq: 0,
                    frame_version: 0,
                    last_cropped_bgra: None,
                    last_output_bgra: None,
                    png_cache: Vec::new(),
                    png_encodes: 0,
                    png_cache_hits: 0,
                    frames_served: 0,
                    input_events: 0,
                }),
                Condvar::new(),
            )),
            encode_lock: Mutex::new(()),
            upload_state: Mutex::new(UploadState {
                upload_dir: args.upload_dir.clone(),
                temp_upload_dir: None,
                drop_procs: Vec::new(),
            }),
            reader: Mutex::new(SfbrRingReader::new(ring_path)),
            region_watcher: Mutex::new(region_watcher),
            synth_writer: Mutex::new(synth_writer),
            resize_handler,
            sink,
            threads: Mutex::new(BackgroundThreads {
                poll_thread: None,
                synth_thread: None,
            }),
        });

        // Pre-read frame 1 synchronously so /health, /frame.png, /input are immediately ready.
        state.refresh_once();
        Ok(state)
    }

    pub fn refresh_once(&self) -> bool {
        let mut region_changed = false;
        let mut new_scene_title: Option<String> = None;
        {
            let mut wg = self.region_watcher.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(ref mut watcher) = *wg {
                let (reg_changed, new_rect) = watcher.poll(false);
                if reg_changed && let Some(rect) = new_rect {
                    let mut fs = self.cond_pair.0.lock().unwrap_or_else(|e| e.into_inner());
                    fs.crop_config.crop = Some(rect);
                    region_changed = true;
                }
                new_scene_title = watcher.scene_title.clone();
            }
        }

        let (cur_seq, crop_cfg) = {
            let fs = self.cond_pair.0.lock().unwrap_or_else(|e| e.into_inner());
            (fs.seq, fs.crop_config)
        };

        let frame = {
            let mut r = self.reader.lock().unwrap_or_else(|e| e.into_inner());
            let seq = r.current_seq();
            if seq == 0 || (seq == cur_seq && !region_changed) {
                return false;
            }
            r.read_latest_cropped(Some(&crop_cfg))
        };
        let Some(frame) = frame else {
            return false;
        };
        if frame.seq == cur_seq && !region_changed {
            return false;
        }

        let rot_override = self
            .cond_pair
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .rotate_override;
        let mut rot =
            resolve_rotation(rot_override, self.landscape, frame.rect.w, frame.rect.h).unwrap_or(0);
        let Ok((mut rw, mut rh, mut out_bgra)) =
            rotate_bgra(&frame.bgra, frame.rect.w, frame.rect.h, rot)
        else {
            return false;
        };
        self.sink
            .set_crop_transform(frame.src_w, frame.src_h, frame.rect, Some(rot));

        let mut sink_update: Option<(u32, u32, CropRect, i32)> = None;
        {
            let mut fs = self.cond_pair.0.lock().unwrap_or_else(|e| e.into_inner());
            if fs.rotate_override != rot_override {
                rot =
                    resolve_rotation(fs.rotate_override, self.landscape, frame.rect.w, frame.rect.h)
                        .unwrap_or(0);
                if let Ok((nrw, nrh, nbgra)) =
                    rotate_bgra(&frame.bgra, frame.rect.w, frame.rect.h, rot)
                {
                    rw = nrw;
                    rh = nrh;
                    out_bgra = nbgra;
                    sink_update = Some((frame.src_w, frame.src_h, frame.rect, rot));
                }
            }
            if frame.seq != fs.seq {
                fs.png_cache.retain(|(k, _)| k.0 == frame.seq);
            }
            fs.source_width = Some(frame.src_w);
            fs.source_height = Some(frame.src_h);
            fs.active_rect = Some(frame.rect);
            fs.active_rotate = rot;
            fs.output_width = Some(rw);
            fs.output_height = Some(rh);
            if new_scene_title.is_some() {
                fs.scene_title = new_scene_title;
            }
            fs.seq = frame.seq;
            fs.last_cropped_bgra = Some(frame.bgra);
            fs.last_output_bgra = Some(out_bgra);
            fs.frame_version += 1;
            self.cond_pair.1.notify_all();
        }
        if let Some((sw, sh, rect, new_rot)) = sink_update {
            self.sink.set_crop_transform(sw, sh, rect, Some(new_rot));
        }
        true
    }

    pub fn set_live_rotation(
        &self,
        rotate: Option<&Value>,
        step: Option<&Value>,
    ) -> Result<Value, String> {
        enum SinkRotationUpdate {
            CropTransform(u32, u32, CropRect, i32),
            Rotation(i32),
        }

        let (sink_update, resp) = {
            let mut fs = self.cond_pair.0.lock().unwrap_or_else(|e| e.into_inner());
            let new_deg = if let Some(rot_v) = rotate.filter(|v| !v.is_null()) {
                if rot_v.is_boolean() {
                    return Err(format!("rotate must be one of 0, 90, 180, 270 (got {rot_v})"));
                }
                let deg_i64 = rot_v
                    .as_i64()
                    .ok_or_else(|| format!("rotate must be one of 0, 90, 180, 270 (got {rot_v})"))?;
                if !(i32::MIN as i64..=i32::MAX as i64).contains(&deg_i64)
                    || !is_valid_rotation(deg_i64 as i32)
                {
                    return Err(format!("rotate must be one of 0, 90, 180, 270 (got {deg_i64})"));
                }
                deg_i64 as i32
            } else if let Some(step_v) = step.filter(|v| !v.is_null()) {
                if step_v.is_boolean() {
                    return Err(format!("step must be integer (got {step_v})"));
                }
                let step_i = step_v
                    .as_i64()
                    .ok_or_else(|| format!("step must be integer (got {step_v})"))?;
                let cand = ((fs.active_rotate as i64 + step_i).rem_euclid(360)) as i32;
                if !is_valid_rotation(cand) {
                    return Err(format!(
                        "step produced unsupported angle {cand} (must be multiple of 90)"
                    ));
                }
                cand
            } else if matches!(fs.active_rotate, 0 | 180) {
                90
            } else {
                0
            };

            fs.rotate_override = Some(new_deg);
            fs.active_rotate = new_deg;

            let sink_update = if let (Some(cropped), Some(rect), Some(sw), Some(sh)) = (
                fs.last_cropped_bgra.as_ref(),
                fs.active_rect,
                fs.source_width,
                fs.source_height,
            ) {
                let (rw, rh, out_bgra) = rotate_bgra(cropped, rect.w, rect.h, new_deg)?;
                fs.output_width = Some(rw);
                fs.output_height = Some(rh);
                fs.last_output_bgra = Some(out_bgra);
                fs.frame_version += 1;
                self.cond_pair.1.notify_all();
                SinkRotationUpdate::CropTransform(sw, sh, rect, new_deg)
            } else {
                if let Some(rect) = fs.active_rect {
                    let (rw, rh) = rotated_dimensions(rect.w, rect.h, new_deg)?;
                    fs.output_width = Some(rw);
                    fs.output_height = Some(rh);
                }
                SinkRotationUpdate::Rotation(new_deg)
            };

            let resp = json!({
                "ok": true,
                "rotate": fs.active_rotate,
                "output_width": fs.output_width,
                "output_height": fs.output_height,
            });
            (sink_update, resp)
        };

        match sink_update {
            SinkRotationUpdate::CropTransform(sw, sh, rect, deg) => {
                self.sink.set_crop_transform(sw, sh, rect, Some(deg));
            }
            SinkRotationUpdate::Rotation(deg) => {
                self.sink.set_rotation(deg);
            }
        }

        Ok(resp)
    }

    pub fn save_uploaded_file(
        &self,
        raw_filename: Option<&str>,
        data: &[u8],
    ) -> Result<Value, String> {
        let safe_name = sanitize_upload_filename(raw_filename);
        let mut ug = self.upload_state.lock().unwrap_or_else(|e| e.into_inner());

        let target_dir = if let Some(ref ud) = ug.upload_dir {
            let p = PathBuf::from(ud);
            let abs = if p.is_absolute() {
                p
            } else {
                std::env::current_dir()
                    .unwrap_or_else(|_| PathBuf::from("/"))
                    .join(p)
            };
            fs::create_dir_all(&abs).map_err(|e| format!("mkdir upload dir failed: {e}"))?;
            abs
        } else {
            if ug.temp_upload_dir.is_none() {
                let ts = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or(0);
                let td = std::env::temp_dir().join(format!(
                    "onix-x86sim-upload-{}-{ts}",
                    std::process::id()
                ));
                fs::create_dir_all(&td)
                    .map_err(|e| format!("create temp upload dir failed: {e}"))?;
                ug.temp_upload_dir = Some(td);
            }
            ug.temp_upload_dir.clone().unwrap()
        };

        let real_dir = fs::canonicalize(&target_dir).unwrap_or(target_dir);
        let (stem, ext) = split_ext(&safe_name);
        let mut candidate = real_dir.join(&safe_name);
        let mut counter = 1u64;
        while candidate.exists() {
            candidate = real_dir.join(format!("{stem}-{counter}{ext}"));
            counter += 1;
        }

        if candidate.parent() != Some(real_dir.as_path()) {
            return Err("refusing upload path outside upload directory".to_string());
        }

        fs::write(&candidate, data).map_err(|e| format!("write upload failed: {e}"))?;
        let real_dest = fs::canonicalize(&candidate).unwrap_or(candidate);
        if !real_dest.starts_with(&real_dir) {
            let _ = fs::remove_file(&real_dest);
            return Err("refusing upload path outside upload directory".to_string());
        }

        let dest_str = real_dest.to_string_lossy().into_owned();
        if let Some(ref cmd) = self.on_drop_cmd
            && let Some(proc) = spawn_drop_cmd(Some(cmd), &dest_str)
        {
            reap_finished_children(&mut ug.drop_procs);
            ug.drop_procs.push(proc);
        }

        let filename = real_dest
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(&safe_name)
            .to_string();
        Ok(json!({
            "ok": true,
            "path": dest_str,
            "filename": filename,
            "bytes": data.len(),
        }))
    }

    pub fn start(self: &Arc<Self>) {
        let mut tg = self.threads.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(mut writer) = self
            .synth_writer
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            let stop = Arc::clone(&self.stop_flag);
            let interval = self.interval;
            let cond = Arc::clone(&self.cond_pair);
            tg.synth_thread = Some(thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    wait_flag_timeout(&stop, &cond, interval);
                    if stop.load(Ordering::Relaxed) {
                        break;
                    }
                    writer.publish_next();
                }
            }));
        }

        let state_bg = Arc::clone(self);
        tg.poll_thread = Some(thread::spawn(move || {
            while !state_bg.stop_flag.load(Ordering::Relaxed) {
                let t0 = Instant::now();
                let updated = state_bg.refresh_once();
                let wait = if updated {
                    state_bg
                        .interval
                        .saturating_sub(t0.elapsed())
                } else {
                    (state_bg.interval / 2).min(Duration::from_millis(15))
                };
                if !wait.is_zero() {
                    wait_flag_timeout(&state_bg.stop_flag, &state_bg.cond_pair, wait);
                }
            }
        }));
    }

    pub fn signal_stop(&self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        let _g = self.cond_pair.0.lock().unwrap_or_else(|e| e.into_inner());
        self.cond_pair.1.notify_all();
    }

    pub fn close(&self) {
        self.signal_stop();
        {
            let mut tg = self.threads.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(h) = tg.poll_thread.take() {
                let _ = h.join();
            }
            if let Some(h) = tg.synth_thread.take() {
                let _ = h.join();
            }
        }
        self.sink.close();
        self.reader
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .close();
        *self.synth_writer.lock().unwrap_or_else(|e| e.into_inner()) = None;

        let mut ug = self.upload_state.lock().unwrap_or_else(|e| e.into_inner());
        for proc in &mut ug.drop_procs {
            let deadline = Instant::now() + Duration::from_millis(500);
            while Instant::now() < deadline {
                if !matches!(proc.try_wait(), Ok(None)) {
                    break;
                }
                thread::sleep(Duration::from_millis(10));
            }
        }
        ug.drop_procs.clear();
        if let Some(td) = ug.temp_upload_dir.take()
            && Path::new(&td).is_dir()
        {
            let _ = fs::remove_dir_all(&td);
        }
    }

    #[must_use]
    pub fn get_health(&self) -> Value {
        let resize_stats = self.resize_handler.stats_map();
        let gamepad_handled = self.sink.counters().gamepad_events_handled;
        let fs = self.cond_pair.0.lock().unwrap_or_else(|e| e.into_inner());
        let mut m = Map::new();
        m.insert("ok".to_string(), json!(true));
        m.insert("title".to_string(), json!(self.title));
        m.insert("app_id".to_string(), json!(self.app_id));
        m.insert("ring".to_string(), json!(self.ring_path));
        m.insert("hid_sock".to_string(), json!(self.hid_sock));
        m.insert("fps".to_string(), json!(self.fps));
        m.insert("source_width".to_string(), json!(fs.source_width));
        m.insert("source_height".to_string(), json!(fs.source_height));
        m.insert(
            "crop".to_string(),
            fs.crop_config.format_crop_json(fs.active_rect),
        );
        m.insert("trim_chrome".to_string(), json!(fs.crop_config.trim_chrome));
        m.insert("rotate".to_string(), json!(fs.active_rotate));
        m.insert("landscape".to_string(), json!(self.landscape));
        m.insert("ctrl_as_cmd".to_string(), json!(self.ctrl_as_cmd));
        m.insert("input_mode".to_string(), json!(self.input_mode.as_str()));
        m.insert("hwkb".to_string(), json!(self.hwkb));
        m.insert("region_file".to_string(), json!(self.region_file));
        m.insert("scene_id".to_string(), json!(self.scene_id));
        m.insert("scene_title".to_string(), json!(fs.scene_title));
        m.insert("output_width".to_string(), json!(fs.output_width));
        m.insert("output_height".to_string(), json!(fs.output_height));
        m.insert("seq".to_string(), json!(fs.seq));
        m.insert("frames_served".to_string(), json!(fs.frames_served));
        m.insert("png_encodes".to_string(), json!(fs.png_encodes));
        m.insert("png_cache_hits".to_string(), json!(fs.png_cache_hits));
        m.insert("input_events".to_string(), json!(fs.input_events));
        m.insert("gamepad_events_handled".to_string(), json!(gamepad_handled));
        for (k, v) in resize_stats {
            m.insert(k, v);
        }
        Value::Object(m)
    }

    fn get_or_encode_current_png(&self) -> Option<(u64, Arc<Vec<u8>>)> {
        {
            let mut fs = self.cond_pair.0.lock().unwrap_or_else(|e| e.into_inner());
            if fs.last_output_bgra.is_none()
                || fs.output_width.unwrap_or(0) == 0
                || fs.output_height.unwrap_or(0) == 0
            {
                return None;
            }
            let ver = fs.frame_version;
            let cache_key = (fs.seq, fs.active_rect, fs.active_rotate);
            if let Some((_, cached)) = fs.png_cache.iter().find(|(k, _)| *k == cache_key) {
                let png = Arc::clone(cached);
                fs.png_cache_hits += 1;
                fs.frames_served += 1;
                return Some((ver, png));
            }
        }

        let _enc_guard = self.encode_lock.lock().unwrap_or_else(|e| e.into_inner());
        let (ver, cache_key, rw, rh, bgra) = {
            let mut fs = self.cond_pair.0.lock().unwrap_or_else(|e| e.into_inner());
            let (Some(rw), Some(rh)) = (fs.output_width, fs.output_height) else {
                return None;
            };
            if rw == 0 || rh == 0 {
                return None;
            }
            let ver = fs.frame_version;
            let cache_key = (fs.seq, fs.active_rect, fs.active_rotate);
            if let Some((_, cached)) = fs.png_cache.iter().find(|(k, _)| *k == cache_key) {
                let png = Arc::clone(cached);
                fs.png_cache_hits += 1;
                fs.frames_served += 1;
                return Some((ver, png));
            }
            let bgra = fs.last_output_bgra.as_ref()?.clone();
            (ver, cache_key, rw, rh, bgra)
        };

        let png = Arc::new(bgra_to_png(rw, rh, &bgra).ok()?);
        let mut fs = self.cond_pair.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = fs.png_cache.iter_mut().find(|(k, _)| *k == cache_key) {
            existing.1 = Arc::clone(&png);
        } else {
            if fs.png_cache.len() >= 4 {
                fs.png_cache.remove(0);
            }
            fs.png_cache.push((cache_key, Arc::clone(&png)));
        }
        fs.png_encodes += 1;
        fs.frames_served += 1;
        Some((ver, png))
    }

    pub fn get_latest_png(&self, wait_timeout: Duration) -> Option<(u64, Arc<Vec<u8>>)> {
        let deadline = Instant::now() + wait_timeout;
        {
            let mut fs = self.cond_pair.0.lock().unwrap_or_else(|e| e.into_inner());
            while fs.last_output_bgra.is_none() && !self.stop_flag.load(Ordering::Relaxed) {
                let now = Instant::now();
                if now >= deadline {
                    return None;
                }
                let (next, _) = self
                    .cond_pair
                    .1
                    .wait_timeout(fs, deadline.saturating_duration_since(now))
                    .unwrap_or_else(|e| e.into_inner());
                fs = next;
            }
            fs.last_output_bgra.as_ref()?;
        }
        self.get_or_encode_current_png()
    }

    pub fn wait_next_png(
        &self,
        last_version: u64,
        timeout: Duration,
    ) -> Option<(u64, Arc<Vec<u8>>)> {
        let deadline = Instant::now() + timeout;
        {
            let mut fs = self.cond_pair.0.lock().unwrap_or_else(|e| e.into_inner());
            while (fs.last_output_bgra.is_none() || fs.frame_version == last_version)
                && !self.stop_flag.load(Ordering::Relaxed)
            {
                let now = Instant::now();
                if now >= deadline {
                    return None;
                }
                let (next, _) = self
                    .cond_pair
                    .1
                    .wait_timeout(fs, deadline.saturating_duration_since(now))
                    .unwrap_or_else(|e| e.into_inner());
                fs = next;
            }
            if fs.last_output_bgra.is_none() || self.stop_flag.load(Ordering::Relaxed) {
                return None;
            }
        }
        self.get_or_encode_current_png()
    }

    pub fn handle_input_events(&self, events: &[Value]) -> usize {
        let mut total_sent = 0usize;
        let mut processed = 0u64;
        for ev in events {
            if !ev.is_object() {
                continue;
            }
            processed += 1;
            if ev.get("type").and_then(Value::as_str) == Some("quit") {
                continue;
            }
            let (_keep, sent) = self.sink.handle_event_ex(ev);
            total_sent += sent;
        }
        let mut fs = self.cond_pair.0.lock().unwrap_or_else(|e| e.into_inner());
        fs.input_events += processed;
        total_sent
    }

    pub fn handle_action(&self, action: &str) -> Result<Value, String> {
        let norm = action.trim().to_ascii_lowercase();
        if simhid_action_commands(&norm).is_none() {
            return Err(format!(
                "unsupported action {action:?}; expected one of {}",
                valid_simhid_action_names().join(", ")
            ));
        }
        let (_keep, sent) = self
            .sink
            .handle_event_ex(&json!({ "type": "action", "action": norm }));
        {
            let mut fs = self.cond_pair.0.lock().unwrap_or_else(|e| e.into_inner());
            fs.input_events += 1;
        }
        Ok(json!({
            "ok": true,
            "action": norm,
            "commands_sent": sent,
        }))
    }

    pub fn handle_resize(&self, payload: &Value) -> Result<Value, String> {
        let (w, h, scale) = parse_resize_event(payload).ok_or_else(|| {
            r#"expected JSON object with positive "width" and "height" (and optional positive "scale")"#
                .to_string()
        })?;
        let _ = self.sink.handle_event_ex(&json!({
            "type": "resize",
            "width": w,
            "height": h,
            "scale": scale,
        }));
        {
            let mut fs = self.cond_pair.0.lock().unwrap_or_else(|e| e.into_inner());
            fs.input_events += 1;
        }
        Ok(json!({
            "ok": true,
            "width": w,
            "height": h,
            "scale": scale,
            "dynamic_resize": self.resize_handler.enabled(),
            "resize_debounce_ms": self.resize_handler.debounce_ms(),
        }))
    }
}

fn wait_flag_timeout(
    stop_flag: &AtomicBool,
    cond_pair: &(Mutex<FrameState>, Condvar),
    dur: Duration,
) {
    let deadline = Instant::now() + dur;
    let mut g = cond_pair.0.lock().unwrap_or_else(|e| e.into_inner());
    while !stop_flag.load(Ordering::Relaxed) {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        let (next, _) = cond_pair
            .1
            .wait_timeout(g, deadline.saturating_duration_since(now))
            .unwrap_or_else(|e| e.into_inner());
        g = next;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::{ParseOutcome, parse_kiosk_args};

    #[test]
    fn live_rotation_and_refresh_update_sink_without_holding_frame_lock() {
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "onix-kiosk-state-rot-{}-{ts}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        let ring = dir.join("simfb.ring");
        let argv: Vec<String> = [
            "--synthetic-sfbr",
            ring.to_str().unwrap(),
            "--width",
            "80",
            "--height",
            "60",
            "--fps",
            "60",
        ]
        .iter()
        .map(|s| (*s).to_string())
        .collect();
        let ParseOutcome::Parsed(args) = parse_kiosk_args(&argv).unwrap() else {
            panic!("expected parsed");
        };
        let state = KioskState::new(&args).unwrap();
        state.start();

        for deg in [90, 180, 270, 0] {
            let res = state.set_live_rotation(Some(&json!(deg)), None).unwrap();
            assert_eq!(res["rotate"], json!(deg));
            assert_eq!(state.sink.get_rotation(), deg);
            let h = state.get_health();
            assert_eq!(h["ok"], json!(true));
        }

        state.close();
        let _ = fs::remove_dir_all(&dir);
    }
}
