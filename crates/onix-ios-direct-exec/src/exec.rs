// SPDX-License-Identifier: Apache-2.0

//! Zero-SpringBoard direct execution engine (`run`, `run-with-surface`,
//! and `smoke-runtime-binary`).

use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::discovery::{discover_surface_bin, discover_window_bin, probe_runtime};
use crate::macho::{TIER_DIRECT_EXEC, TIER_SCENE_SHIM_REQUIRED};
use crate::plan::{PlanOptions, build_darling_argv, build_exec_plan};
use crate::{
    RUN_SCHEMA, SMOKE_SCHEMA, SURFACE_RUN_SCHEMA, TempDirGuard, abspath, abspath_expanded,
    is_executable, to_darling_path,
};

const HOST_ONLY_KEYS: &[&str] = &[
    "DPREFIX",
    "X86SIM_DPREFIX",
    "X86SIM_PRIVATE_SHM",
    "ONIX_DIRECT_SURFACE_HOST_SOCK",
];

pub const SMOKE_RUNTIME_CANDIDATES: &[(&str, &[&str])] = &[
    ("usr/bin/true", &[]),
    ("bin/echo", &["onix-b2-m1-smoke"]),
    ("usr/bin/uname", &["-m"]),
    ("bin/pwd", &[]),
    ("usr/bin/id", &[]),
    ("usr/bin/env", &[]),
    ("bin/df", &["-h"]),
    ("usr/bin/defaults", &["domains"]),
];

pub struct RunOptions<'a> {
    pub runtime_arg: Option<&'a str>,
    pub data_root_arg: Option<&'a str>,
    pub darling_arg: Option<&'a str>,
    pub prefix_arg: Option<&'a str>,
    pub udid_arg: Option<&'a str>,
    pub timeout: f64,
    pub dry_run: bool,
    pub allow_uikit_experimental: bool,
    pub shim_dylib_arg: Option<&'a str>,
    pub passthrough: bool,
    pub target_args: &'a [String],
}

pub struct SurfaceRunOptions<'a> {
    pub window_bin_arg: Option<&'a str>,
    pub surface_bin_arg: Option<&'a str>,
    pub width: u32,
    pub height: u32,
    pub frame_mode: &'a str,
    pub sfbr_ring: Option<&'a str>,
    pub surface_sock_arg: Option<&'a str>,
    pub window_sock_arg: Option<&'a str>,
    pub title_arg: Option<&'a str>,
    pub runtime_arg: Option<&'a str>,
    pub data_root_arg: Option<&'a str>,
    pub darling_arg: Option<&'a str>,
    pub prefix_arg: Option<&'a str>,
    pub udid_arg: Option<&'a str>,
    pub timeout: f64,
    pub dry_run: bool,
    pub shim_dylib_arg: Option<&'a str>,
    pub passthrough: bool,
    pub target_args: &'a [String],
}

pub struct SmokeOptions<'a> {
    pub runtime_arg: Option<&'a str>,
    pub data_root_arg: Option<&'a str>,
    pub darling_arg: Option<&'a str>,
    pub binary_arg: Option<&'a str>,
    pub prefix_arg: Option<&'a str>,
    pub timeout: f64,
    pub dry_run: bool,
    pub target_args: &'a [String],
}

struct ChildExecOutcome {
    returncode: i32,
    timed_out: bool,
    elapsed_ms: u64,
    stdout: String,
    stderr: String,
}

fn run_isolated_darling(
    argv: &[String],
    sim_env: &BTreeMap<String, String>,
    timeout: f64,
    passthrough: bool,
) -> Result<ChildExecOutcome, String> {
    if argv.is_empty() {
        return Err("empty execution argv".to_owned());
    }

    let mut cmd = Command::new(&argv[0]);
    cmd.args(&argv[1..]);

    // CRITICAL DARLING ISOLATION INVARIANT:
    // Never leak guest DYLD_ROOT_PATH or DYLD_INSERT_LIBRARIES into host proc_env.
    cmd.env_remove("DYLD_ROOT_PATH");
    cmd.env_remove("DYLD_INSERT_LIBRARIES");
    for &key in HOST_ONLY_KEYS {
        if let Some(val) = sim_env.get(key) {
            cmd.env(key, val);
        }
    }

    if !passthrough {
        cmd.stdout(Stdio::piped());
        cmd.stderr(Stdio::piped());
    }

    let t0 = Instant::now();
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed spawning {}: {e}", argv[0]))?;

    let stdout_handle = if !passthrough {
        child.stdout.take().map(|mut pipe| {
            thread::spawn(move || {
                let mut buf = Vec::new();
                let _ = pipe.read_to_end(&mut buf);
                buf
            })
        })
    } else {
        None
    };

    let stderr_handle = if !passthrough {
        child.stderr.take().map(|mut pipe| {
            thread::spawn(move || {
                let mut buf = Vec::new();
                let _ = pipe.read_to_end(&mut buf);
                buf
            })
        })
    } else {
        None
    };

    let deadline = if timeout > 0.0 && timeout.is_finite() {
        Some(t0 + Duration::from_secs_f64(timeout))
    } else {
        None
    };

    let mut timed_out = false;
    let returncode = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.code().unwrap_or(1),
            Ok(None) => {
                if let Some(dl) = deadline
                    && Instant::now() >= dl
                {
                    timed_out = true;
                    let _ = child.kill();
                    let _ = child.wait();
                    break 124;
                }
                thread::sleep(Duration::from_millis(5));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("failed waiting on child process: {e}"));
            }
        }
    };

    let stdout_bytes = stdout_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();
    let stderr_bytes = stderr_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();

    let elapsed_ms = t0.elapsed().as_millis() as u64;
    Ok(ChildExecOutcome {
        returncode,
        timed_out,
        elapsed_ms,
        stdout: String::from_utf8_lossy(&stdout_bytes).into_owned(),
        stderr: String::from_utf8_lossy(&stderr_bytes).into_owned(),
    })
}

fn env_map_from_value(val: &Value) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    if let Some(obj) = val.as_object() {
        for (k, v) in obj {
            if let Some(s) = v.as_str() {
                out.insert(k.clone(), s.to_owned());
            }
        }
    }
    out
}

fn string_vec_from_value(val: &Value) -> Vec<String> {
    val.as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn terminate_child(child: &mut Option<Child>) {
    let Some(mut proc) = child.take() else {
        return;
    };
    if proc.try_wait().ok().flatten().is_some() {
        return;
    }
    let pid = proc.id() as libc::pid_t;
    unsafe {
        libc::kill(pid, libc::SIGTERM);
    }
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        if proc.try_wait().ok().flatten().is_some() {
            return;
        }
        thread::sleep(Duration::from_millis(15));
    }
    let _ = proc.kill();
    let _ = proc.wait();
}

struct ChildGuard(Option<Child>);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        terminate_child(&mut self.0);
    }
}

fn wait_for_path(path: &Path, timeout_secs: f64) -> bool {
    let deadline = Instant::now() + Duration::from_secs_f64(timeout_secs);
    while Instant::now() < deadline {
        if path.exists() {
            return true;
        }
        thread::sleep(Duration::from_millis(20));
    }
    path.exists()
}

pub fn run_direct_exec(target_path: &str, opts: &RunOptions<'_>) -> Result<(i32, Value), String> {
    let _temp_prefix_guard: Option<TempDirGuard>;
    let temp_prefix_path: Option<String>;
    let effective_prefix = if opts.prefix_arg.is_none() && !opts.dry_run {
        let guard = TempDirGuard::new("onix-ios-direct-exec-")?;
        let dprefix = guard.path().join("dprefix").to_string_lossy().into_owned();
        temp_prefix_path = Some(dprefix);
        _temp_prefix_guard = Some(guard);
        temp_prefix_path.as_deref()
    } else {
        _temp_prefix_guard = None;
        opts.prefix_arg
    };

    let plan = build_exec_plan(
        target_path,
        &PlanOptions {
            runtime_arg: opts.runtime_arg,
            data_root_arg: opts.data_root_arg,
            darling_arg: opts.darling_arg,
            prefix_arg: effective_prefix,
            udid_arg: opts.udid_arg,
            allow_uikit_experimental: opts.allow_uikit_experimental,
            shim_dylib_arg: opts.shim_dylib_arg,
            target_args: opts.target_args,
        },
    )?;

    if plan["ok"].as_bool() != Some(true) {
        return Ok((
            2,
            json!({
                "ok": false,
                "schema": RUN_SCHEMA,
                "dry_run": opts.dry_run,
                "zero_springboard": true,
                "tier": plan["tier"],
                "shim_dylib": plan["shim_dylib"],
                "target": plan["target"],
                "executable": plan["executable"],
                "runtime_root": plan["runtime_root"],
                "darling_bin": plan["darling_bin"],
                "prefix": plan["prefix"],
                "argv": [],
                "env": {},
                "returncode": 2,
                "timed_out": false,
                "elapsed_ms": 0,
                "stdout": "",
                "stderr": "",
                "warnings": plan["warnings"],
                "errors": plan["errors"],
            }),
        ));
    }

    if plan["tier"].as_str() == Some(TIER_SCENE_SHIM_REQUIRED) && !opts.allow_uikit_experimental {
        let ui_fws = string_vec_from_value(&plan["ui_frameworks"]).join(", ");
        let err = format!(
            "Target links UI/scene frameworks ({ui_fws}) and requires \
             Milestone 2/3 CARenderServer/IOSurface/FBSWorkspace scene shim; \
             pass --shim-dylib <PATH> or --allow-uikit-experimental to attempt launch."
        );
        return Ok((
            3,
            json!({
                "ok": false,
                "schema": RUN_SCHEMA,
                "dry_run": opts.dry_run,
                "zero_springboard": true,
                "tier": plan["tier"],
                "shim_dylib": plan["shim_dylib"],
                "target": plan["target"],
                "executable": plan["executable"],
                "runtime_root": plan["runtime_root"],
                "darling_bin": plan["darling_bin"],
                "prefix": plan["prefix"],
                "argv": plan["argv"],
                "env": plan["env"],
                "returncode": 3,
                "timed_out": false,
                "elapsed_ms": 0,
                "stdout": "",
                "stderr": "",
                "warnings": plan["warnings"],
                "errors": [err],
            }),
        ));
    }

    if opts.dry_run {
        return Ok((
            0,
            json!({
                "ok": true,
                "schema": RUN_SCHEMA,
                "dry_run": true,
                "zero_springboard": true,
                "tier": plan["tier"],
                "shim_dylib": plan["shim_dylib"],
                "target": plan["target"],
                "executable": plan["executable"],
                "runtime_root": plan["runtime_root"],
                "darling_bin": plan["darling_bin"],
                "prefix": plan["prefix"],
                "argv": plan["argv"],
                "env": plan["env"],
                "returncode": 0,
                "timed_out": false,
                "elapsed_ms": 0,
                "stdout": "",
                "stderr": "",
                "warnings": plan["warnings"],
                "errors": [],
            }),
        ));
    }

    let mut pre_errors: Vec<String> = Vec::new();
    let rt_ok = plan["runtime_root"]
        .as_str()
        .is_some_and(|p| Path::new(p).is_dir());
    if !rt_ok {
        pre_errors.push(
            "iOS Simulator RuntimeRoot not found; pass --runtime <DIR> or provision $X86SIM_DATA/runtimes/ios-*/RuntimeRoot."
                .to_owned(),
        );
    }
    let darling_ok = plan["darling_bin"]
        .as_str()
        .is_some_and(|p| is_executable(Path::new(p)));
    if !darling_ok {
        pre_errors.push(
            "Executable Darling binary not found; pass --darling-bin <PATH> or provision $X86SIM_DATA/app/*/darling-userns/bin/darling."
                .to_owned(),
        );
    }
    if !pre_errors.is_empty() {
        return Ok((
            4,
            json!({
                "ok": false,
                "schema": RUN_SCHEMA,
                "dry_run": false,
                "zero_springboard": true,
                "tier": plan["tier"],
                "shim_dylib": plan["shim_dylib"],
                "target": plan["target"],
                "executable": plan["executable"],
                "runtime_root": plan["runtime_root"],
                "darling_bin": plan["darling_bin"],
                "prefix": plan["prefix"],
                "argv": plan["argv"],
                "env": plan["env"],
                "returncode": 4,
                "timed_out": false,
                "elapsed_ms": 0,
                "stdout": "",
                "stderr": "",
                "warnings": plan["warnings"],
                "errors": pre_errors,
            }),
        ));
    }

    let prefix_str = plan["prefix"].as_str().unwrap_or_default();
    let sim_home = format!("{prefix_str}.simhome");
    fs::create_dir_all(Path::new(&sim_home).join("tmp"))
        .map_err(|e| format!("failed creating simulator tmp dir: {e}"))?;
    fs::create_dir_all(Path::new(&sim_home).join("Library").join("Logs"))
        .map_err(|e| format!("failed creating simulator log dir: {e}"))?;

    let argv = string_vec_from_value(&plan["argv"]);
    let sim_env = env_map_from_value(&plan["env"]);
    let outcome = run_isolated_darling(&argv, &sim_env, opts.timeout, opts.passthrough)?;
    let ok = outcome.returncode == 0 && !outcome.timed_out;
    let errs: Vec<String> = if outcome.timed_out {
        vec![format!("Execution timed out after {}s", opts.timeout)]
    } else {
        Vec::new()
    };

    Ok((
        outcome.returncode,
        json!({
            "ok": ok,
            "schema": RUN_SCHEMA,
            "dry_run": false,
            "zero_springboard": true,
            "tier": plan["tier"],
            "shim_dylib": plan["shim_dylib"],
            "target": plan["target"],
            "executable": plan["executable"],
            "runtime_root": plan["runtime_root"],
            "darling_bin": plan["darling_bin"],
            "prefix": plan["prefix"],
            "argv": plan["argv"],
            "env": plan["env"],
            "returncode": outcome.returncode,
            "timed_out": outcome.timed_out,
            "elapsed_ms": outcome.elapsed_ms,
            "stdout": outcome.stdout,
            "stderr": outcome.stderr,
            "warnings": plan["warnings"],
            "errors": errs,
        }),
    ))
}

pub fn run_with_surface(
    target_path: &str,
    opts: &SurfaceRunOptions<'_>,
) -> Result<(i32, Value), String> {
    if opts.width == 0 || opts.height == 0 || opts.width > 16384 || opts.height > 16384 {
        return Err(format!(
            "Invalid surface dimensions: {}x{}",
            opts.width, opts.height
        ));
    }
    if opts.frame_mode != "bgra" && opts.frame_mode != "dmabuf" {
        return Err(format!(
            "Invalid --frame-mode: {} (expected bgra or dmabuf)",
            opts.frame_mode
        ));
    }

    let effective_milestone: u32 = if opts.shim_dylib_arg.is_some() { 3 } else { 2 };

    let _temp_prefix_guard: Option<TempDirGuard>;
    let temp_prefix_path: Option<String>;
    let effective_prefix = if opts.prefix_arg.is_none() && !opts.dry_run {
        let guard = TempDirGuard::new("onix-ios-direct-surface-pfx-")?;
        let dprefix = guard.path().join("dprefix").to_string_lossy().into_owned();
        temp_prefix_path = Some(dprefix);
        _temp_prefix_guard = Some(guard);
        temp_prefix_path.as_deref()
    } else {
        _temp_prefix_guard = None;
        opts.prefix_arg
    };

    let plan = build_exec_plan(
        target_path,
        &PlanOptions {
            runtime_arg: opts.runtime_arg,
            data_root_arg: opts.data_root_arg,
            darling_arg: opts.darling_arg,
            prefix_arg: effective_prefix,
            udid_arg: opts.udid_arg,
            allow_uikit_experimental: opts.shim_dylib_arg.is_none(),
            shim_dylib_arg: opts.shim_dylib_arg,
            target_args: opts.target_args,
        },
    )?;

    if plan["ok"].as_bool() != Some(true) {
        return Ok((
            2,
            json!({
                "ok": false,
                "schema": SURFACE_RUN_SCHEMA,
                "milestone": effective_milestone,
                "dry_run": opts.dry_run,
                "zero_springboard": true,
                "tier": plan["tier"],
                "shim_dylib": plan["shim_dylib"],
                "shim_inspection": plan["shim_inspection"],
                "target": plan["target"],
                "executable": plan["executable"],
                "width": opts.width,
                "height": opts.height,
                "frame_mode": opts.frame_mode,
                "surface_sock": Value::Null,
                "window_sock": Value::Null,
                "sfbr_ring": opts.sfbr_ring,
                "surface_argv": [],
                "window_argv": [],
                "argv": [],
                "env": {},
                "returncode": 2,
                "timed_out": false,
                "elapsed_ms": 0,
                "stdout": "",
                "stderr": "",
                "warnings": plan["warnings"],
                "errors": plan["errors"],
            }),
        ));
    }

    let _temp_sock_guard: Option<TempDirGuard>;
    let sock_base = if opts.dry_run {
        _temp_sock_guard = None;
        Path::new(plan["prefix"].as_str().unwrap_or_default())
            .join("surface-ipc")
            .to_string_lossy()
            .into_owned()
    } else {
        let guard = TempDirGuard::new("onix-ios-direct-surface-ipc-")?;
        let p = guard.path().to_string_lossy().into_owned();
        _temp_sock_guard = Some(guard);
        p
    };

    let surface_sock = match opts.surface_sock_arg.filter(|s| !s.is_empty()) {
        Some(s) => abspath_expanded(s),
        None => Path::new(&sock_base)
            .join("direct-surface.sock")
            .to_string_lossy()
            .into_owned(),
    };
    let window_sock = match opts.window_sock_arg.filter(|s| !s.is_empty()) {
        Some(s) => abspath_expanded(s),
        None => Path::new(&sock_base)
            .join("direct-window.sock")
            .to_string_lossy()
            .into_owned(),
    };
    let sfbr_ring_abs = opts
        .sfbr_ring
        .filter(|s| !s.is_empty())
        .map(abspath_expanded);

    let surface_bin = discover_surface_bin(opts.surface_bin_arg);
    let window_bin = discover_window_bin(opts.window_bin_arg);

    let title = match opts.title_arg.filter(|s| !s.is_empty()) {
        Some(t) => t.to_owned(),
        None => plan["plist"]["display_name"]
            .as_str()
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| {
                Path::new(plan["executable"].as_str().unwrap_or_default())
                    .file_name()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_default()
            }),
    };

    let mut sim_env = env_map_from_value(&plan["env"]);
    sim_env.insert(
        "ONIX_DIRECT_SURFACE_SOCK".to_owned(),
        to_darling_path(&surface_sock),
    );
    sim_env.insert(
        "ONIX_DIRECT_SURFACE_HOST_SOCK".to_owned(),
        surface_sock.clone(),
    );
    sim_env.insert("ONIX_DIRECT_SURFACE_W".to_owned(), opts.width.to_string());
    sim_env.insert("ONIX_DIRECT_SURFACE_H".to_owned(), opts.height.to_string());

    let darling_argv = if plan["runtime_root"].as_str().is_some()
        && let Some(db) = plan["darling_bin"].as_str()
    {
        build_darling_argv(
            db,
            plan["executable"].as_str().unwrap_or_default(),
            &sim_env,
            opts.target_args,
        )
    } else {
        Vec::new()
    };

    let mut surface_argv = vec![
        surface_bin
            .clone()
            .unwrap_or_else(|| "onix-ios-direct-surface".to_owned()),
        "--surface-sock".to_owned(),
        surface_sock.clone(),
        "--window-sock".to_owned(),
        window_sock.clone(),
        "--frame-mode".to_owned(),
        opts.frame_mode.to_owned(),
        "--title".to_owned(),
        title.clone(),
    ];
    if let Some(ring) = sfbr_ring_abs.as_deref() {
        surface_argv.push("--sfbr-ring".to_owned());
        surface_argv.push(ring.to_owned());
    }

    let window_argv = match window_bin.as_deref() {
        Some(wb) => vec![
            wb.to_owned(),
            "--socket".to_owned(),
            window_sock.clone(),
            "--title".to_owned(),
            title.clone(),
        ],
        None => Vec::new(),
    };

    if opts.dry_run {
        return Ok((
            0,
            json!({
                "ok": true,
                "schema": SURFACE_RUN_SCHEMA,
                "milestone": effective_milestone,
                "dry_run": true,
                "zero_springboard": true,
                "tier": plan["tier"],
                "shim_dylib": plan["shim_dylib"],
                "shim_inspection": plan["shim_inspection"],
                "target": plan["target"],
                "executable": plan["executable"],
                "title": title,
                "width": opts.width,
                "height": opts.height,
                "frame_mode": opts.frame_mode,
                "surface_bin": surface_bin,
                "window_bin": window_bin,
                "surface_sock": surface_sock,
                "window_sock": window_sock,
                "sfbr_ring": sfbr_ring_abs,
                "surface_argv": surface_argv,
                "window_argv": window_argv,
                "runtime_root": plan["runtime_root"],
                "darling_bin": plan["darling_bin"],
                "prefix": plan["prefix"],
                "argv": darling_argv,
                "env": sim_env,
                "returncode": 0,
                "timed_out": false,
                "elapsed_ms": 0,
                "stdout": "",
                "stderr": "",
                "warnings": plan["warnings"],
                "errors": [],
            }),
        ));
    }

    let mut pre_errors: Vec<String> = Vec::new();
    if surface_bin
        .as_deref()
        .is_none_or(|p| !is_executable(Path::new(p)))
    {
        pre_errors.push(
            "Executable onix-ios-direct-surface binary not found; pass --surface-bin <PATH> or build packages.onix-ios-direct-exec."
                .to_owned(),
        );
    }
    if plan["runtime_root"]
        .as_str()
        .is_none_or(|p| !Path::new(p).is_dir())
    {
        pre_errors.push(
            "iOS Simulator RuntimeRoot not found; pass --runtime <DIR> or provision $X86SIM_DATA/runtimes/ios-*/RuntimeRoot."
                .to_owned(),
        );
    }
    if plan["darling_bin"]
        .as_str()
        .is_none_or(|p| !is_executable(Path::new(p)))
    {
        pre_errors.push(
            "Executable Darling binary not found; pass --darling-bin <PATH> or provision $X86SIM_DATA/app/*/darling-userns/bin/darling."
                .to_owned(),
        );
    }
    if !pre_errors.is_empty() {
        return Ok((
            4,
            json!({
                "ok": false,
                "schema": SURFACE_RUN_SCHEMA,
                "milestone": effective_milestone,
                "dry_run": false,
                "zero_springboard": true,
                "tier": plan["tier"],
                "shim_dylib": plan["shim_dylib"],
                "shim_inspection": plan["shim_inspection"],
                "target": plan["target"],
                "executable": plan["executable"],
                "title": title,
                "width": opts.width,
                "height": opts.height,
                "frame_mode": opts.frame_mode,
                "surface_bin": surface_bin,
                "window_bin": window_bin,
                "surface_sock": surface_sock,
                "window_sock": window_sock,
                "sfbr_ring": sfbr_ring_abs,
                "surface_argv": surface_argv,
                "window_argv": window_argv,
                "runtime_root": plan["runtime_root"],
                "darling_bin": plan["darling_bin"],
                "prefix": plan["prefix"],
                "argv": darling_argv,
                "env": sim_env,
                "returncode": 4,
                "timed_out": false,
                "elapsed_ms": 0,
                "stdout": "",
                "stderr": "",
                "warnings": plan["warnings"],
                "errors": pre_errors,
            }),
        ));
    }

    if let Some(parent) = Path::new(&surface_sock).parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Some(parent) = Path::new(&window_sock).parent() {
        let _ = fs::create_dir_all(parent);
    }
    let prefix_str = plan["prefix"].as_str().unwrap_or_default();
    let sim_home = format!("{prefix_str}.simhome");
    fs::create_dir_all(Path::new(&sim_home).join("tmp"))
        .map_err(|e| format!("failed creating simulator tmp dir: {e}"))?;
    fs::create_dir_all(Path::new(&sim_home).join("Library").join("Logs"))
        .map_err(|e| format!("failed creating simulator log dir: {e}"))?;

    let surface_child = Command::new(&surface_argv[0])
        .args(&surface_argv[1..])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("failed starting onix-ios-direct-surface: {e}"))?;
    let _surface_guard = ChildGuard(Some(surface_child));

    if !(wait_for_path(Path::new(&surface_sock), 5.0)
        && wait_for_path(Path::new(&window_sock), 5.0))
    {
        return Ok((
            5,
            json!({
                "ok": false,
                "schema": SURFACE_RUN_SCHEMA,
                "milestone": effective_milestone,
                "dry_run": false,
                "zero_springboard": true,
                "tier": plan["tier"],
                "shim_dylib": plan["shim_dylib"],
                "shim_inspection": plan["shim_inspection"],
                "target": plan["target"],
                "executable": plan["executable"],
                "title": title,
                "width": opts.width,
                "height": opts.height,
                "frame_mode": opts.frame_mode,
                "surface_bin": surface_bin,
                "window_bin": window_bin,
                "surface_sock": surface_sock,
                "window_sock": window_sock,
                "sfbr_ring": sfbr_ring_abs,
                "surface_argv": surface_argv,
                "window_argv": window_argv,
                "runtime_root": plan["runtime_root"],
                "darling_bin": plan["darling_bin"],
                "prefix": plan["prefix"],
                "argv": darling_argv,
                "env": sim_env,
                "returncode": 5,
                "timed_out": false,
                "elapsed_ms": 0,
                "stdout": "",
                "stderr": "",
                "warnings": plan["warnings"],
                "errors": ["onix-ios-direct-surface did not open IPC sockets within 5s"],
            }),
        ));
    }

    let _window_guard = if !window_argv.is_empty()
        && window_bin
            .as_deref()
            .is_some_and(|p| is_executable(Path::new(p)))
    {
        let child = Command::new(&window_argv[0])
            .args(&window_argv[1..])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .ok();
        ChildGuard(child)
    } else {
        ChildGuard(None)
    };

    let outcome = run_isolated_darling(&darling_argv, &sim_env, opts.timeout, opts.passthrough)?;
    let ok = outcome.returncode == 0 && !outcome.timed_out;
    let errs: Vec<String> = if outcome.timed_out {
        vec![format!("Execution timed out after {}s", opts.timeout)]
    } else {
        Vec::new()
    };

    Ok((
        outcome.returncode,
        json!({
            "ok": ok,
            "schema": SURFACE_RUN_SCHEMA,
            "milestone": effective_milestone,
            "dry_run": false,
            "zero_springboard": true,
            "tier": plan["tier"],
            "shim_dylib": plan["shim_dylib"],
            "shim_inspection": plan["shim_inspection"],
            "target": plan["target"],
            "executable": plan["executable"],
            "title": title,
            "width": opts.width,
            "height": opts.height,
            "frame_mode": opts.frame_mode,
            "surface_bin": surface_bin,
            "window_bin": window_bin,
            "surface_sock": surface_sock,
            "window_sock": window_sock,
            "sfbr_ring": sfbr_ring_abs,
            "surface_argv": surface_argv,
            "window_argv": window_argv,
            "runtime_root": plan["runtime_root"],
            "darling_bin": plan["darling_bin"],
            "prefix": plan["prefix"],
            "argv": darling_argv,
            "env": sim_env,
            "returncode": outcome.returncode,
            "timed_out": outcome.timed_out,
            "elapsed_ms": outcome.elapsed_ms,
            "stdout": outcome.stdout,
            "stderr": outcome.stderr,
            "warnings": plan["warnings"],
            "errors": errs,
        }),
    ))
}

pub fn smoke_runtime_binary(opts: &SmokeOptions<'_>) -> Result<(i32, Value), String> {
    let probe = probe_runtime(opts.runtime_arg, opts.data_root_arg, opts.darling_arg);
    let runtime_root = probe["runtime_root"].as_str().map(ToOwned::to_owned);
    let darling_bin = probe["darling_bin"].as_str().map(ToOwned::to_owned);

    let Some(rt) = runtime_root.as_deref().filter(|p| Path::new(p).is_dir()) else {
        return Ok((
            4,
            json!({
                "ok": false,
                "schema": SMOKE_SCHEMA,
                "dry_run": opts.dry_run,
                "zero_springboard": true,
                "runtime_root": runtime_root,
                "darling_bin": darling_bin,
                "selected_binary": Value::Null,
                "relative_path": Value::Null,
                "candidates_checked": [],
                "returncode": 4,
                "timed_out": false,
                "elapsed_ms": 0,
                "stdout": "",
                "stderr": "",
                "warnings": [],
                "errors": [
                    "No user-provisioned arm64 iOS Simulator RuntimeRoot found; \
                     pass --runtime <DIR> or provision $X86SIM_DATA/runtimes/ios-*/RuntimeRoot."
                ],
            }),
        ));
    };

    let mut candidates: Vec<(String, Vec<String>)> = Vec::new();
    if let Some(bin_arg) = opts.binary_arg.filter(|s| !s.is_empty()) {
        let rel = bin_arg.trim_start_matches('/').to_owned();
        candidates.push((rel, opts.target_args.to_vec()));
    } else {
        for &(rel, default_args) in SMOKE_RUNTIME_CANDIDATES {
            let args = if !opts.target_args.is_empty() {
                opts.target_args.to_vec()
            } else {
                default_args.iter().map(|&s| s.to_owned()).collect()
            };
            candidates.push((rel.to_owned(), args));
        }
    }

    let mut checked: Vec<Value> = Vec::new();
    let mut selected: Option<(String, String, Vec<String>, Value)> = None;

    for (rel, cand_args) in candidates {
        let full_path = if let Some(b) = opts.binary_arg.filter(|s| Path::new(s).is_absolute()) {
            abspath(b)
        } else {
            abspath(&Path::new(rt).join(&rel).to_string_lossy())
        };
        if !Path::new(&full_path).is_file() {
            checked.push(json!({
                "relative_path": rel,
                "exists": false,
                "valid": false,
            }));
            continue;
        }
        match build_exec_plan(
            &full_path,
            &PlanOptions {
                runtime_arg: Some(rt),
                data_root_arg: opts.data_root_arg,
                darling_arg: darling_bin.as_deref(),
                prefix_arg: opts.prefix_arg,
                udid_arg: None,
                allow_uikit_experimental: false,
                shim_dylib_arg: None,
                target_args: &cand_args,
            },
        ) {
            Ok(plan) => {
                let valid = plan["ok"].as_bool() == Some(true)
                    && plan["tier"].as_str() == Some(TIER_DIRECT_EXEC);
                checked.push(json!({
                    "relative_path": rel,
                    "exists": true,
                    "valid": valid,
                    "tier": plan["tier"],
                }));
                if valid {
                    selected = Some((full_path, rel, cand_args, plan));
                    break;
                }
            }
            Err(exc) => {
                checked.push(json!({
                    "relative_path": rel,
                    "exists": true,
                    "valid": false,
                    "error": exc,
                }));
            }
        }
    }

    let Some((selected_path, selected_rel, selected_args, selected_plan)) = selected else {
        return Ok((
            2,
            json!({
                "ok": false,
                "schema": SMOKE_SCHEMA,
                "dry_run": opts.dry_run,
                "zero_springboard": true,
                "runtime_root": rt,
                "darling_bin": darling_bin,
                "selected_binary": Value::Null,
                "relative_path": Value::Null,
                "candidates_checked": checked,
                "returncode": 2,
                "timed_out": false,
                "elapsed_ms": 0,
                "stdout": "",
                "stderr": "",
                "warnings": [],
                "errors": [
                    format!(
                        "No unencrypted arm64 PLATFORM_IOSSIMULATOR CLI Mach-O found in RuntimeRoot ({rt}). \
                         Checked standard CLI utilities (usr/bin/true, bin/echo, usr/bin/uname, bin/pwd, usr/bin/id, usr/bin/env)."
                    )
                ],
            }),
        ));
    };

    if opts.dry_run {
        return Ok((
            0,
            json!({
                "ok": true,
                "schema": SMOKE_SCHEMA,
                "dry_run": true,
                "zero_springboard": true,
                "runtime_root": rt,
                "darling_bin": darling_bin,
                "selected_binary": selected_path,
                "relative_path": selected_rel,
                "forwarded_args": selected_args,
                "candidates_checked": checked,
                "tier": selected_plan["tier"],
                "argv": selected_plan["argv"],
                "env": selected_plan["env"],
                "returncode": 0,
                "timed_out": false,
                "elapsed_ms": 0,
                "stdout": "",
                "stderr": "",
                "warnings": selected_plan["warnings"],
                "errors": [],
            }),
        ));
    }

    let (rc, run_res) = run_direct_exec(
        &selected_path,
        &RunOptions {
            runtime_arg: Some(rt),
            data_root_arg: opts.data_root_arg,
            darling_arg: darling_bin.as_deref(),
            prefix_arg: opts.prefix_arg,
            udid_arg: None,
            timeout: opts.timeout,
            dry_run: false,
            allow_uikit_experimental: false,
            shim_dylib_arg: None,
            passthrough: false,
            target_args: &selected_args,
        },
    )?;

    Ok((
        rc,
        json!({
            "ok": run_res["ok"],
            "schema": SMOKE_SCHEMA,
            "dry_run": false,
            "zero_springboard": true,
            "runtime_root": rt,
            "darling_bin": run_res["darling_bin"],
            "selected_binary": selected_path,
            "relative_path": selected_rel,
            "forwarded_args": selected_args,
            "candidates_checked": checked,
            "tier": run_res["tier"],
            "argv": run_res["argv"],
            "env": run_res["env"],
            "returncode": run_res["returncode"],
            "timed_out": run_res["timed_out"],
            "elapsed_ms": run_res["elapsed_ms"],
            "stdout": run_res["stdout"],
            "stderr": run_res["stderr"],
            "warnings": run_res["warnings"],
            "errors": run_res["errors"],
        }),
    ))
}
