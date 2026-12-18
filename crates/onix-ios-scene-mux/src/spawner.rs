// SPDX-License-Identifier: Apache-2.0

//! Per-scene `(onix-x86sim-surface-bridge + onix-ios-window)` process spawner and reaper.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::PathBuf;
use std::process::{Child, Command};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::layout::{SceneMap, SceneRect, abs_path, default_title, sanitize_slug};

static SOCK_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Serialize)]
pub struct SpawnedPids {
    pub bridge_pid: u32,
    pub window_pid: u32,
}

struct SpawnedEntry {
    bridge: Child,
    window: Child,
    socket: PathBuf,
}

pub struct SpawnerConfig {
    pub bridge_bin: String,
    pub window_bin: String,
    pub ring_path: String,
    pub region_file: PathBuf,
    pub hid_sock: Option<String>,
    pub socket_dir: Option<PathBuf>,
    pub input_mode: Option<String>,
}

pub struct SceneWindowSpawner {
    bridge_bin: String,
    window_bin: String,
    ring_path: String,
    region_file: PathBuf,
    hid_sock: Option<String>,
    input_mode: Option<String>,
    extra_bridge_args: Vec<String>,
    extra_window_args: Vec<String>,
    owns_socket_dir: bool,
    socket_dir: PathBuf,
    children: BTreeMap<String, SpawnedEntry>,
}

impl SceneWindowSpawner {
    pub fn new(cfg: SpawnerConfig) -> Result<Self, String> {
        let abs_region =
            abs_path(&cfg.region_file).map_err(|e| format!("resolve region file: {e}"))?;
        let (owns_socket_dir, dir) = match cfg.socket_dir {
            Some(d) => {
                fs::create_dir_all(&d)
                    .map_err(|e| format!("create socket dir {}: {e}", d.display()))?;
                (false, d)
            }
            None => {
                let mut created = None;
                let pid = std::process::id();
                for _ in 0..64 {
                    let seq = SOCK_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
                    let candidate =
                        std::env::temp_dir().join(format!("onix-scene-mux-{pid}-{seq}"));
                    match fs::create_dir(&candidate) {
                        Ok(()) => {
                            created = Some(candidate);
                            break;
                        }
                        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                        Err(e) => {
                            return Err(format!(
                                "create temp socket dir {}: {e}",
                                candidate.display()
                            ));
                        }
                    }
                }
                let d = created.ok_or_else(|| "failed to create temp socket dir".to_string())?;
                (true, d)
            }
        };

        Ok(Self {
            bridge_bin: cfg.bridge_bin,
            window_bin: cfg.window_bin,
            ring_path: cfg.ring_path,
            region_file: abs_region,
            hid_sock: cfg.hid_sock,
            input_mode: cfg.input_mode,
            extra_bridge_args: Vec::new(),
            extra_window_args: Vec::new(),
            owns_socket_dir,
            socket_dir: dir,
            children: BTreeMap::new(),
        })
    }

    fn terminate_proc(proc: &mut Child) {
        if matches!(proc.try_wait(), Ok(Some(_))) {
            return;
        }
        let pid = proc.id() as libc::pid_t;
        if pid > 0 {
            let _ = unsafe { libc::kill(pid, libc::SIGTERM) };
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if matches!(proc.try_wait(), Ok(Some(_))) {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = proc.kill();
        let _ = proc.wait();
    }

    fn stop_scene(&mut self, scene_id: &str) {
        let Some(mut entry) = self.children.remove(scene_id) else {
            return;
        };
        Self::terminate_proc(&mut entry.window);
        Self::terminate_proc(&mut entry.bridge);
        if entry.socket.exists() {
            let _ = fs::remove_file(&entry.socket);
        }
    }

    fn fnv1a_64(bytes: &[u8]) -> u64 {
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for &b in bytes {
            hash ^= u64::from(b);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        hash
    }

    fn scene_socket_path(&self, scene_id: &str) -> PathBuf {
        let slug = sanitize_slug(scene_id);
        let short_slug: String = slug.chars().take(32).collect();
        let digest = Self::fnv1a_64(scene_id.as_bytes());
        let base_candidate = self
            .socket_dir
            .join(format!("scene-{short_slug}-{digest:016x}.sock"));
        if !self.children.values().any(|e| e.socket == base_candidate) {
            return base_candidate;
        }
        for suffix in 2u32.. {
            let candidate = self
                .socket_dir
                .join(format!("scene-{short_slug}-{digest:016x}-{suffix}.sock"));
            if !self.children.values().any(|e| e.socket == candidate) {
                return candidate;
            }
        }
        base_candidate
    }

    fn spawn_scene(&mut self, scene_id: &str, info: &SceneRect) -> Result<(), String> {
        let slug = sanitize_slug(scene_id);
        let sock_path = self.scene_socket_path(scene_id);
        if fs::symlink_metadata(&sock_path).is_ok() {
            let _ = fs::remove_file(&sock_path);
        }

        let mut bridge_cmd = Command::new(&self.bridge_bin);
        bridge_cmd
            .arg("--ring")
            .arg(&self.ring_path)
            .arg("--region-file")
            .arg(&self.region_file)
            .arg("--scene-id")
            .arg(scene_id)
            .arg("--socket")
            .arg(&sock_path);
        if let Some(ref hid) = self.hid_sock {
            bridge_cmd.arg("--hid-sock").arg(hid);
        }
        if let Some(ref mode) = self.input_mode
            && (mode == "touch" || mode == "pointer")
        {
            bridge_cmd.arg("--input-mode").arg(mode);
        }
        bridge_cmd.args(&self.extra_bridge_args);

        let mut bridge_proc = bridge_cmd
            .spawn()
            .map_err(|e| format!("spawn bridge {:?} for {scene_id}: {e}", self.bridge_bin))?;

        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if sock_path.exists() {
                break;
            }
            if matches!(bridge_proc.try_wait(), Ok(Some(_))) {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }

        let title = if info.title.is_empty() {
            default_title(scene_id)
        } else {
            info.title.clone()
        };
        let mut window_cmd = Command::new(&self.window_bin);
        window_cmd
            .arg("--socket")
            .arg(&sock_path)
            .arg("--title")
            .arg(&title)
            .arg("--app-id")
            .arg(format!("onix-ios-{slug}"))
            .arg("--width")
            .arg(info.w.to_string())
            .arg("--height")
            .arg(info.h.to_string())
            .args(&self.extra_window_args);

        let window_proc = match window_cmd.spawn() {
            Ok(p) => p,
            Err(e) => {
                Self::terminate_proc(&mut bridge_proc);
                return Err(format!(
                    "spawn window {:?} for {scene_id}: {e}",
                    self.window_bin
                ));
            }
        };

        self.children.insert(
            scene_id.to_string(),
            SpawnedEntry {
                bridge: bridge_proc,
                window: window_proc,
                socket: sock_path,
            },
        );
        Ok(())
    }

    pub fn reconcile(&mut self, scenes: &SceneMap) -> Result<(), String> {
        let existing_keys: Vec<String> = self.children.keys().cloned().collect();
        for sid in existing_keys {
            if !scenes.contains_key(&sid) {
                self.stop_scene(&sid);
                continue;
            }
            let dead = if let Some(entry) = self.children.get_mut(&sid) {
                let b_dead = matches!(entry.bridge.try_wait(), Ok(Some(_)));
                let w_dead = matches!(entry.window.try_wait(), Ok(Some(_)));
                b_dead || w_dead
            } else {
                false
            };
            if dead {
                self.stop_scene(&sid);
            }
        }

        for (sid, info) in scenes {
            if !self.children.contains_key(sid) {
                self.spawn_scene(sid, info)?;
            }
        }
        Ok(())
    }

    #[must_use]
    pub fn active_pids(&self) -> BTreeMap<String, SpawnedPids> {
        self.children
            .iter()
            .map(|(sid, entry)| {
                (
                    sid.clone(),
                    SpawnedPids {
                        bridge_pid: entry.bridge.id(),
                        window_pid: entry.window.id(),
                    },
                )
            })
            .collect()
    }

    pub fn close(&mut self) {
        let keys: Vec<String> = self.children.keys().cloned().collect();
        for sid in keys {
            self.stop_scene(&sid);
        }
        if self.owns_socket_dir && self.socket_dir.is_dir() {
            let _ = fs::remove_dir_all(&self.socket_dir);
        }
    }
}

impl Drop for SceneWindowSpawner {
    fn drop(&mut self) {
        self.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_scene_socket_path_prevents_slug_collision() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "onix-spawner-slug-test-{}",
            std::process::id()
        ));
        let _ = fs::create_dir_all(&tmp_dir);
        let spawner = SceneWindowSpawner::new(SpawnerConfig {
            bridge_bin: "true".to_string(),
            window_bin: "true".to_string(),
            ring_path: "/tmp/ring".to_string(),
            region_file: tmp_dir.join("scenes.json"),
            hid_sock: None,
            socket_dir: Some(tmp_dir.clone()),
            input_mode: None,
        })
        .unwrap();

        let id_a = "my app / #2!";
        let id_b = "my-app-2";
        assert_eq!(sanitize_slug(id_a), sanitize_slug(id_b));

        let sock_a = spawner.scene_socket_path(id_a);
        let sock_b = spawner.scene_socket_path(id_b);
        assert_ne!(sock_a, sock_b);
        assert_eq!(sock_a, spawner.scene_socket_path(id_a));

        let _ = fs::remove_dir_all(&tmp_dir);
    }
}
