// SPDX-License-Identifier: Apache-2.0

//! Dynamic window & display resize coordination: non-overlapping tiled/split reflow,
//! `--simfb-ctrl-sock` forwarding, and `--hid-sock` orientation + Stage Manager corner drag.

use std::fs;
use std::io::{self, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

use serde_json::{Value, json};

use crate::layout::{
    SceneMap, SceneRect, any_scenes_overlap, clamp01, default_title, rects_overlap,
};

pub struct WindowResizeCoordinator {
    simfb_ctrl_sock: Option<String>,
    hid_sock: Option<String>,
    auto_orientation: bool,
    min_size: i64,
    last_orientation: Mutex<Option<String>>,
}

impl WindowResizeCoordinator {
    #[must_use]
    pub fn new(
        simfb_ctrl_sock: Option<String>,
        hid_sock: Option<String>,
        auto_orientation: bool,
        min_size: i64,
    ) -> Self {
        Self {
            simfb_ctrl_sock,
            hid_sock,
            auto_orientation,
            min_size: min_size.max(1),
            last_orientation: Mutex::new(None),
        }
    }

    fn connect_unix_with_timeout(path: &str) -> io::Result<UnixStream> {
        let resolved = fs::canonicalize(path).unwrap_or_else(|_| PathBuf::from(path));
        let stream = UnixStream::connect(&resolved)?;
        let timeout = Some(Duration::from_millis(1500));
        let _ = stream.set_read_timeout(timeout);
        let _ = stream.set_write_timeout(timeout);
        Ok(stream)
    }

    pub fn forward_simfb_resize(&self, width: i64, height: i64, scale: f64) -> bool {
        let Some(ref sock_path) = self.simfb_ctrl_sock else {
            return false;
        };
        let payload = json!({
            "cmd": "display-resize",
            "width": width,
            "height": height,
            "scale": scale,
        });
        let raw = format!("{payload}\n");
        match Self::connect_unix_with_timeout(sock_path).and_then(|mut s| {
            s.write_all(raw.as_bytes())?;
            let _ = s.shutdown(Shutdown::Write);
            Ok(())
        }) {
            Ok(()) => true,
            Err(e) => {
                eprintln!("onix-ios-scene-mux: simfb-ctrl-sock send failed: {e}");
                false
            }
        }
    }

    fn send_hid_lines(&self, lines: &[String]) -> bool {
        let Some(ref sock_path) = self.hid_sock else {
            return false;
        };
        if lines.is_empty() {
            return false;
        }
        let mut raw = String::new();
        for line in lines {
            raw.push_str(line);
            raw.push('\n');
        }
        match Self::connect_unix_with_timeout(sock_path).and_then(|mut s| {
            s.write_all(raw.as_bytes())?;
            let _ = s.shutdown(Shutdown::Write);
            Ok(())
        }) {
            Ok(()) => true,
            Err(e) => {
                eprintln!("onix-ios-scene-mux: hid-sock send failed: {e}");
                false
            }
        }
    }

    pub fn sync_hid_orientation(&self, width: i64, height: i64, force: bool) -> Option<String> {
        if self.hid_sock.is_none() || width <= 0 || height <= 0 || width == height {
            return None;
        }
        if !(self.auto_orientation || force) {
            return None;
        }
        let target = if width > height {
            "landscapeLeft"
        } else {
            "portrait"
        };
        {
            let mut guard = self
                .last_orientation
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if !force && guard.as_deref() == Some(target) {
                return None;
            }
            *guard = Some(target.to_string());
        }
        if self.send_hid_lines(&[format!("orientation {target}")]) {
            Some(target.to_string())
        } else {
            None
        }
    }

    pub fn send_stage_manager_corner_drag(
        &self,
        old_rect: (i64, i64, i64, i64),
        new_rect: (i64, i64, i64, i64),
        screen_width: i64,
        screen_height: i64,
        steps: usize,
    ) -> bool {
        if self.hid_sock.is_none() || screen_width <= 0 || screen_height <= 0 {
            return false;
        }
        let (ox, oy, ow, oh) = old_rect;
        let (nx, ny, nw, nh) = new_rect;
        let inset_ox = (ow / 2).clamp(0, 4);
        let inset_oy = (oh / 2).clamp(0, 4);
        let inset_nx = (nw / 2).clamp(0, 4);
        let inset_ny = (nh / 2).clamp(0, 4);

        let sw = screen_width as f64;
        let sh = screen_height as f64;
        let x0 = clamp01(((ox + ow - inset_ox) as f64) / sw);
        let y0 = clamp01(((oy + oh - inset_oy) as f64) / sh);
        let x1 = clamp01(((nx + nw - inset_nx) as f64) / sw);
        let y1 = clamp01(((ny + nh - inset_ny) as f64) / sh);

        let n_steps = steps.max(1);
        let mut lines = Vec::with_capacity(n_steps + 2);
        lines.push(format!("touch down {x0:.5} {y0:.5} none"));
        for i in 1..=n_steps {
            let t = (i as f64) / (n_steps as f64);
            let xi = clamp01(x0 + (x1 - x0) * t);
            let yi = clamp01(y0 + (y1 - y0) * t);
            lines.push(format!("touch move {xi:.5} {yi:.5}"));
        }
        lines.push(format!("touch up {x1:.5} {y1:.5}"));
        self.send_hid_lines(&lines)
    }

    fn tile_scenes(scenes: &SceneMap, screen_width: i64, screen_height: i64) -> SceneMap {
        let ids: Vec<&String> = scenes.keys().collect();
        let n = ids.len() as i64;
        if n == 0 {
            return SceneMap::new();
        }
        let mut out = SceneMap::new();
        let horizontal = screen_width >= screen_height;
        for (idx, sid) in ids.iter().enumerate() {
            let i = idx as i64;
            let raw_title = &scenes[*sid].title;
            let title = if raw_title.is_empty() {
                default_title(sid)
            } else {
                raw_title.clone()
            };
            if horizontal {
                let mut x0 = (i * screen_width) / n;
                let x1 = ((i + 1) * screen_width) / n;
                let w = (x1 - x0).max(1);
                if x0 + w > screen_width {
                    x0 = (screen_width - w).max(0);
                }
                out.insert(
                    (*sid).clone(),
                    SceneRect {
                        x: x0,
                        y: 0,
                        w,
                        h: screen_height,
                        title,
                    },
                );
            } else {
                let mut y0 = (i * screen_height) / n;
                let y1 = ((i + 1) * screen_height) / n;
                let h = (y1 - y0).max(1);
                if y0 + h > screen_height {
                    y0 = (screen_height - h).max(0);
                }
                out.insert(
                    (*sid).clone(),
                    SceneRect {
                        x: 0,
                        y: y0,
                        w: screen_width,
                        h,
                        title,
                    },
                );
            }
        }
        out
    }

    #[must_use]
    pub fn recalculate_scene_resize(
        &self,
        scenes: &SceneMap,
        resized_id: &str,
        target_rect: (i64, i64, i64, i64),
        screen: (i64, i64),
        title: String,
        reflow: Option<&Value>,
    ) -> (SceneMap, bool) {
        let (rx, ry, rw, rh) = target_rect;
        let (screen_width, screen_height) = screen;
        let mut updated = scenes.clone();
        let new_entry = SceneRect {
            x: rx,
            y: ry,
            w: rw,
            h: rh,
            title: title.clone(),
        };
        updated.insert(resized_id.to_string(), new_entry.clone());

        let reflow_disabled = match reflow {
            Some(Value::Bool(false)) => true,
            Some(Value::String(s)) => {
                matches!(s.trim().to_ascii_lowercase().as_str(), "none" | "false" | "0")
            }
            Some(Value::Number(n)) => n.as_i64() == Some(0),
            _ => false,
        };
        if reflow_disabled {
            return (updated, false);
        }

        let siblings: Vec<String> = updated
            .keys()
            .filter(|k| k.as_str() != resized_id)
            .cloned()
            .collect();
        if siblings.is_empty() {
            return (updated, false);
        }

        let force_tile = match reflow {
            Some(Value::Bool(true)) => true,
            Some(Value::String(s)) => matches!(
                s.trim().to_ascii_lowercase().as_str(),
                "tile" | "split" | "true" | "1"
            ),
            Some(Value::Number(n)) => n.as_i64() == Some(1),
            _ => false,
        };

        let has_overlap = siblings
            .iter()
            .any(|oid| rects_overlap(&new_entry, &updated[oid]));
        if !force_tile && !has_overlap {
            return (updated, false);
        }

        if siblings.len() == 1 {
            let other_id = &siblings[0];
            let other = &scenes[other_id];
            let orig = scenes.get(resized_id).unwrap_or(&new_entry);
            let orig_cx = (orig.x as f64) + (orig.w as f64) / 2.0;
            let orig_cy = (orig.y as f64) + (orig.h as f64) / 2.0;
            let oth_cx = (other.x as f64) + (other.w as f64) / 2.0;
            let oth_cy = (other.y as f64) + (other.h as f64) / 2.0;
            let dx_sep = (orig_cx - oth_cx).abs();
            let dy_sep = (orig_cy - oth_cy).abs();
            let horizontal =
                dx_sep > dy_sep || (dx_sep == dy_sep && screen_width >= screen_height);

            let other_title = if other.title.is_empty() {
                default_title(other_id)
            } else {
                other.title.clone()
            };

            if horizontal {
                let min_pane = self.min_size.min((screen_width / 2).max(1));
                let rw_c = rw.clamp(min_pane, screen_width - min_pane);
                let rh_c = rh.clamp(1, screen_height);
                let ry_c = ry.clamp(0, screen_height - rh_c);
                let oth_y = other.y.clamp(0, screen_height - 1);
                let oth_h = other.h.clamp(1, screen_height - oth_y);
                if orig.x <= other.x {
                    updated.insert(
                        resized_id.to_string(),
                        SceneRect {
                            x: 0,
                            y: ry_c,
                            w: rw_c,
                            h: rh_c,
                            title,
                        },
                    );
                    updated.insert(
                        other_id.clone(),
                        SceneRect {
                            x: rw_c,
                            y: oth_y,
                            w: screen_width - rw_c,
                            h: oth_h,
                            title: other_title,
                        },
                    );
                } else {
                    let left_w = screen_width - rw_c;
                    updated.insert(
                        other_id.clone(),
                        SceneRect {
                            x: 0,
                            y: oth_y,
                            w: left_w,
                            h: oth_h,
                            title: other_title,
                        },
                    );
                    updated.insert(
                        resized_id.to_string(),
                        SceneRect {
                            x: left_w,
                            y: ry_c,
                            w: rw_c,
                            h: rh_c,
                            title,
                        },
                    );
                }
            } else {
                let min_pane = self.min_size.min((screen_height / 2).max(1));
                let rh_c = rh.clamp(min_pane, screen_height - min_pane);
                let rw_c = rw.clamp(1, screen_width);
                let rx_c = rx.clamp(0, screen_width - rw_c);
                let oth_x = other.x.clamp(0, screen_width - 1);
                let oth_w = other.w.clamp(1, screen_width - oth_x);
                if orig.y <= other.y {
                    updated.insert(
                        resized_id.to_string(),
                        SceneRect {
                            x: rx_c,
                            y: 0,
                            w: rw_c,
                            h: rh_c,
                            title,
                        },
                    );
                    updated.insert(
                        other_id.clone(),
                        SceneRect {
                            x: oth_x,
                            y: rh_c,
                            w: oth_w,
                            h: screen_height - rh_c,
                            title: other_title,
                        },
                    );
                } else {
                    let top_h = screen_height - rh_c;
                    updated.insert(
                        other_id.clone(),
                        SceneRect {
                            x: oth_x,
                            y: 0,
                            w: oth_w,
                            h: top_h,
                            title: other_title,
                        },
                    );
                    updated.insert(
                        resized_id.to_string(),
                        SceneRect {
                            x: rx_c,
                            y: top_h,
                            w: rw_c,
                            h: rh_c,
                            title,
                        },
                    );
                }
            }
            return (updated, true);
        }

        // 3+ scenes: master pane on the left for resized_id + non-overlapping vertical stack on right
        let min_col = self.min_size.min((screen_width / 3).max(1));
        let rw_c = rw.clamp(min_col, screen_width - min_col);
        let stack_x = rw_c;
        let stack_w = screen_width - rw_c;
        updated.insert(
            resized_id.to_string(),
            SceneRect {
                x: 0,
                y: 0,
                w: rw_c,
                h: screen_height,
                title,
            },
        );
        let k = siblings.len() as i64;
        for (idx, oid) in siblings.iter().enumerate() {
            let i = idx as i64;
            let mut y0 = (i * screen_height) / k;
            let y1 = ((i + 1) * screen_height) / k;
            let h_i = (y1 - y0).max(1);
            if y0 + h_i > screen_height {
                y0 = (screen_height - h_i).max(0);
            }
            let raw_title = &scenes[oid].title;
            let otitle = if raw_title.is_empty() {
                default_title(oid)
            } else {
                raw_title.clone()
            };
            updated.insert(
                oid.clone(),
                SceneRect {
                    x: stack_x,
                    y: y0,
                    w: stack_w,
                    h: h_i,
                    title: otitle,
                },
            );
        }
        (updated, true)
    }

    #[must_use]
    pub fn recalculate_display_resize(
        &self,
        scenes: &SceneMap,
        old_w: i64,
        old_h: i64,
        new_w: i64,
        new_h: i64,
        reflow: &str,
    ) -> SceneMap {
        if scenes.is_empty() {
            return SceneMap::new();
        }
        let mode = reflow.trim().to_ascii_lowercase();
        if matches!(mode.as_str(), "tile" | "split") || old_w <= 0 || old_h <= 0 {
            return Self::tile_scenes(scenes, new_w, new_h);
        }

        let sx = (new_w as f64) / (old_w as f64);
        let sy = (new_h as f64) / (old_h as f64);
        let mut scaled = SceneMap::new();
        for (sid, info) in scenes {
            let x0 = ((info.x as f64) * sx)
                .round_ties_even()
                .clamp(0.0, (new_w - 1) as f64) as i64;
            let y0 = ((info.y as f64) * sy)
                .round_ties_even()
                .clamp(0.0, (new_h - 1) as f64) as i64;
            let x1 = (((info.x + info.w) as f64) * sx)
                .round_ties_even()
                .clamp((x0 + 1) as f64, new_w as f64) as i64;
            let y1 = (((info.y + info.h) as f64) * sy)
                .round_ties_even()
                .clamp((y0 + 1) as f64, new_h as f64) as i64;
            let title = if info.title.is_empty() {
                default_title(sid)
            } else {
                info.title.clone()
            };
            scaled.insert(
                sid.clone(),
                SceneRect {
                    x: x0,
                    y: y0,
                    w: (x1 - x0).max(1),
                    h: (y1 - y0).max(1),
                    title,
                },
            );
        }

        if any_scenes_overlap(&scaled) {
            return Self::tile_scenes(scenes, new_w, new_h);
        }
        scaled
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_scenes_two() -> SceneMap {
        let mut m = SceneMap::new();
        m.insert(
            "app.left".to_string(),
            SceneRect {
                x: 0,
                y: 0,
                w: 800,
                h: 1200,
                title: "Left".to_string(),
            },
        );
        m.insert(
            "app.right".to_string(),
            SceneRect {
                x: 800,
                y: 0,
                w: 800,
                h: 1200,
                title: "Right".to_string(),
            },
        );
        m
    }

    #[test]
    fn test_two_pane_horizontal_and_vertical_reflow() {
        let coord = WindowResizeCoordinator::new(None, None, false, 32);
        let scenes = mk_scenes_two();
        let (out, reflowed) = coord.recalculate_scene_resize(
            &scenes,
            "app.left",
            (0, 0, 1100, 800),
            (1600, 2400),
            "Left".to_string(),
            None,
        );
        assert!(reflowed);
        assert_eq!(out["app.left"].w, 1100);
        assert_eq!(out["app.left"].h, 800);
        assert_eq!(out["app.right"].x, 1100);
        assert_eq!(out["app.right"].w, 500);
        assert!(!any_scenes_overlap(&out));

        // Vertical stack reflow
        let mut vert = SceneMap::new();
        vert.insert(
            "app.top".to_string(),
            SceneRect {
                x: 0,
                y: 0,
                w: 1000,
                h: 800,
                title: "Top".to_string(),
            },
        );
        vert.insert(
            "app.bot".to_string(),
            SceneRect {
                x: 0,
                y: 800,
                w: 1000,
                h: 800,
                title: "Bot".to_string(),
            },
        );
        let (vout, vreflow) = coord.recalculate_scene_resize(
            &vert,
            "app.top",
            (0, 0, 1000, 1100),
            (1000, 1600),
            "Top".to_string(),
            None,
        );
        assert!(vreflow);
        assert_eq!(vout["app.top"].h, 1100);
        assert_eq!(vout["app.bot"].y, 1100);
        assert_eq!(vout["app.bot"].h, 500);
        assert!(!any_scenes_overlap(&vout));

        // Shrinking left does not overlap -> no reflow
        let (out2, reflowed2) = coord.recalculate_scene_resize(
            &scenes,
            "app.left",
            (0, 0, 600, 1000),
            (1600, 2400),
            "Left".to_string(),
            None,
        );
        assert!(!reflowed2);
        assert_eq!(out2["app.left"].w, 600);
        assert_eq!(out2["app.right"].x, 800);
    }

    #[test]
    fn test_three_scenes_and_display_resize() {
        let coord = WindowResizeCoordinator::new(None, None, false, 32);
        let mut scenes = mk_scenes_two();
        scenes.insert(
            "app.third".to_string(),
            SceneRect {
                x: 400,
                y: 1200,
                w: 800,
                h: 1200,
                title: "Third".to_string(),
            },
        );

        let (out, reflowed) = coord.recalculate_scene_resize(
            &scenes,
            "app.left",
            (0, 0, 900, 1400),
            (1600, 2400),
            "Left".to_string(),
            None,
        );
        assert!(reflowed);
        assert!(!any_scenes_overlap(&out));
        assert_eq!(out["app.left"].w, 900);
        assert_eq!(out["app.left"].h, 2400);
        assert_eq!(out["app.right"].x, 900);
        assert_eq!(out["app.third"].x, 900);

        let scaled = coord.recalculate_display_resize(
            &mk_scenes_two(),
            1600,
            2400,
            2000,
            1200,
            "proportional",
        );
        assert_eq!(scaled["app.left"].w, 1000);
        assert_eq!(scaled["app.right"].x, 1000);
        assert_eq!(scaled["app.right"].w, 1000);
        assert!(!any_scenes_overlap(&scaled));
    }
}
