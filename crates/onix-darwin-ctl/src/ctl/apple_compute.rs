// SPDX-License-Identifier: Apache-2.0

//! Imperative CLI adapter for `onix-darwin-ctl apple-compute`.
//!
//! All policy, kernel-ICD ABI validation, UMA heap sizing, and `drirc` rendering
//! live in the pure functional core (`onix_darwin_core::apple_compute`).

use onix_darwin_core::apple_amx::{
    AmxBenchReceipt, AmxPrecision, GemmDims, M2_ULTRA_AMX_CLUSTER_CPUS, PackedB16, PackedB32,
    PackedBf16ToF32B, deterministic_f32_matrix, f32_to_bf16, f32_to_f16, gemm_bf16_f32_parallel,
    gemm_bf16_f32_prepacked_b, gemm_bf16_f32_scalar, gemm_bf16_parallel, gemm_bf16_prepacked_b,
    gemm_bf16_scalar, gemm_f16_parallel, gemm_f16_prepacked_b, gemm_f16_scalar, gemm_f32_parallel,
    gemm_f32_prepacked_b, gemm_f32_scalar, max_abs_diff_bf16, max_abs_diff_f16, max_abs_diff_f32,
    parse_apple_amx_cpuinfo, select_backend,
};
use onix_darwin_core::apple_amx_int8::{
    PackedI8B, deterministic_i8_matrix, gemm_i8_i16_parallel, gemm_i8_i16_prepacked_b,
    gemm_i8_i16_scalar, gemm_i8_i32_parallel, gemm_i8_i32_prepacked_b, gemm_i8_i32_scalar,
    max_abs_diff_i16, max_abs_diff_i32,
};
use onix_darwin_core::apple_amx_quant::{
    DEFAULT_INT4_LUT, PackedU4LutB, PackedXnor32B, PackedXnor64B, deterministic_u4_indices,
    deterministic_u16_bits, gemm_i8_u4lut_i16_parallel, gemm_i8_u4lut_i16_prepacked_b,
    gemm_i8_u4lut_i16_scalar, gemm_i8_u4lut_i32_parallel, gemm_i8_u4lut_i32_prepacked_b,
    gemm_i8_u4lut_i32_scalar, gemm_xnor1b_i16_parallel, gemm_xnor1b_i16_prepacked_b,
    gemm_xnor1b_i16_scalar, gemm_xnor1b_i32_parallel, gemm_xnor1b_i32_prepacked_b,
    gemm_xnor1b_i32_scalar,
};
use onix_darwin_core::apple_compute::{
    AppleGpuDriverStack, AppleKernelStack, AppleSiliconChip, audit_britton_mac_pro_m2_ultra,
    evaluate_compute_plan, render_borealis_drirc,
};
use serde_json::json;
use std::time::Instant;

const APPLE_COMPUTE_HELP: &str = "\
usage: onix-darwin-ctl apple-compute [-h] {audit-m2-ultra,plan,drirc,bench-amx} ...

Apple Silicon compute stack preflight, kernel-ICD ABI guard, Borealis drirc & Apple AMX engine

subcommands:
  audit-m2-ultra   Emit deterministic 3-stage M2 Ultra (189 GiB) audit & ABI negative control
  plan             Evaluate a chip/kernel/driver/heap plan
                     --chip CHIP --ram-gib N --kernel KERNEL --driver DRIVER [--heap-pct N]
  drirc            Emit Borealis drirc XML for UMA heap_memory_percent (--heap-pct N)
  bench-amx        Run & verify Apple AMX v2 multi-cluster GEMM benchmark
                     [--precision fp32|fp16|bf16|bf16-f32|int8|int8-i16|int4-lut|int4-lut-i16|xnor-1bit|xnor-1bit-i32] [--size N | --m M --n N --k K] [--iters N] [--cpus 4,8,16,20] [--prepack-b] [--verify]";

fn next_arg(args: &[String], idx: &mut usize, flag: &str) -> Result<String, String> {
    if *idx + 1 >= args.len() {
        return Err(format!("argument {flag}: expected a value"));
    }
    *idx += 1;
    Ok(args[*idx].clone())
}

fn print_json(value: &serde_json::Value) -> i32 {
    match serde_json::to_string_pretty(value) {
        Ok(text) => {
            println!("{text}");
            0
        }
        Err(err) => {
            eprintln!("onix-darwin-ctl apple-compute: failed to serialize JSON: {err}");
            1
        }
    }
}

pub fn cmd_apple_compute(args: &[String]) -> i32 {
    let Some(sub) = args.first().map(String::as_str) else {
        println!("{APPLE_COMPUTE_HELP}");
        return 0;
    };
    if matches!(sub, "-h" | "--help") {
        println!("{APPLE_COMPUTE_HELP}");
        return 0;
    }

    match sub {
        "audit-m2-ultra" => match audit_britton_mac_pro_m2_ultra() {
            Ok(audit) => {
                let code = if audit.passed { 0 } else { 1 };
                let val = serde_json::to_value(&audit)
                    .unwrap_or_else(|e| json!({"ok": false, "error": e.to_string()}));
                let _ = print_json(&val);
                code
            }
            Err(err) => {
                let _ = print_json(&json!({"ok": false, "error": err}));
                1
            }
        },
        "drirc" => {
            let mut heap_pct: u8 = 90;
            let mut idx = 1usize;
            while idx < args.len() {
                match args[idx].as_str() {
                    "-h" | "--help" => {
                        println!("{APPLE_COMPUTE_HELP}");
                        return 0;
                    }
                    "--heap-pct" => match next_arg(args, &mut idx, "--heap-pct")
                        .and_then(|s| s.parse::<u8>().map_err(|_| format!("invalid --heap-pct: {s}")))
                    {
                        Ok(v) => heap_pct = v,
                        Err(e) => {
                            eprintln!("onix-darwin-ctl apple-compute drirc: {e}");
                            return 2;
                        }
                    },
                    other => {
                        eprintln!("onix-darwin-ctl apple-compute drirc: unknown argument '{other}'");
                        return 2;
                    }
                }
                idx += 1;
            }
            match render_borealis_drirc(heap_pct) {
                Ok(xml) => {
                    print!("{xml}");
                    0
                }
                Err(err) => {
                    eprintln!("onix-darwin-ctl apple-compute drirc: {err}");
                    2
                }
            }
        }
        "plan" => {
            let mut chip = AppleSiliconChip::M2Ultra;
            let mut ram_gib: f64 = 189.0;
            let mut kernel = AppleKernelStack::LinuxAsahi73;
            let mut driver = AppleGpuDriverStack::OmarchyCoopMatHoneykrisp263;
            let mut heap_pct: u8 = 90;

            let mut idx = 1usize;
            while idx < args.len() {
                match args[idx].as_str() {
                    "-h" | "--help" => {
                        println!("{APPLE_COMPUTE_HELP}");
                        return 0;
                    }
                    "--chip" => match next_arg(args, &mut idx, "--chip") {
                        Ok(s) => match AppleSiliconChip::parse_slug(&s) {
                            Some(c) => chip = c,
                            None => {
                                eprintln!("onix-darwin-ctl apple-compute plan: unknown chip '{s}'");
                                return 2;
                            }
                        },
                        Err(e) => {
                            eprintln!("onix-darwin-ctl apple-compute plan: {e}");
                            return 2;
                        }
                    },
                    "--ram-gib" => match next_arg(args, &mut idx, "--ram-gib")
                        .and_then(|s| s.parse::<f64>().map_err(|_| format!("invalid --ram-gib: {s}")))
                    {
                        Ok(v) => ram_gib = v,
                        Err(e) => {
                            eprintln!("onix-darwin-ctl apple-compute plan: {e}");
                            return 2;
                        }
                    },
                    "--kernel" => match next_arg(args, &mut idx, "--kernel") {
                        Ok(s) => match AppleKernelStack::parse_slug(&s) {
                            Some(k) => kernel = k,
                            None => {
                                eprintln!("onix-darwin-ctl apple-compute plan: unknown kernel '{s}'");
                                return 2;
                            }
                        },
                        Err(e) => {
                            eprintln!("onix-darwin-ctl apple-compute plan: {e}");
                            return 2;
                        }
                    },
                    "--driver" => match next_arg(args, &mut idx, "--driver") {
                        Ok(s) => match AppleGpuDriverStack::parse_slug(&s) {
                            Some(d) => driver = d,
                            None => {
                                eprintln!("onix-darwin-ctl apple-compute plan: unknown driver '{s}'");
                                return 2;
                            }
                        },
                        Err(e) => {
                            eprintln!("onix-darwin-ctl apple-compute plan: {e}");
                            return 2;
                        }
                    },
                    "--heap-pct" => match next_arg(args, &mut idx, "--heap-pct")
                        .and_then(|s| s.parse::<u8>().map_err(|_| format!("invalid --heap-pct: {s}")))
                    {
                        Ok(v) => heap_pct = v,
                        Err(e) => {
                            eprintln!("onix-darwin-ctl apple-compute plan: {e}");
                            return 2;
                        }
                    },
                    other => {
                        eprintln!("onix-darwin-ctl apple-compute plan: unknown argument '{other}'");
                        return 2;
                    }
                }
                idx += 1;
            }

            match evaluate_compute_plan(chip, ram_gib, kernel, driver, heap_pct) {
                Ok(plan) => {
                    let exit = if plan.compatible { 0 } else { 1 };
                    let val = serde_json::to_value(&plan)
                        .unwrap_or_else(|e| json!({"ok": false, "error": e.to_string()}));
                    let _ = print_json(&val);
                    exit
                }
                Err(err) => {
                    let _ = print_json(&json!({"ok": false, "error": err}));
                    2
                }
            }
        }
        "bench-amx" => {
            let mut precision = AmxPrecision::Fp32;
            let mut m_dim: Option<usize> = None;
            let mut n_dim: Option<usize> = None;
            let mut k_dim: Option<usize> = None;
            let mut size: usize = 512;
            let mut iters: usize = 4;
            let mut verify = false;
            let mut prepack_b = false;
            let mut cpus: Vec<usize> = M2_ULTRA_AMX_CLUSTER_CPUS.to_vec();

            let mut idx = 1usize;
            while idx < args.len() {
                match args[idx].as_str() {
                    "-h" | "--help" => {
                        println!("{APPLE_COMPUTE_HELP}");
                        return 0;
                    }
                    "--precision" => match next_arg(args, &mut idx, "--precision") {
                        Ok(s) => match AmxPrecision::parse_slug(&s) {
                            Some(p) => precision = p,
                            None => {
                                eprintln!(
                                    "onix-darwin-ctl apple-compute bench-amx: invalid precision '{s}'"
                                );
                                return 2;
                            }
                        },
                        Err(e) => {
                            eprintln!("onix-darwin-ctl apple-compute bench-amx: {e}");
                            return 2;
                        }
                    },
                    "--size" => match next_arg(args, &mut idx, "--size")
                        .and_then(|s| s.parse::<usize>().map_err(|_| format!("invalid --size: {s}")))
                    {
                        Ok(v) if v >= 32 => size = v,
                        Ok(v) => {
                            eprintln!(
                                "onix-darwin-ctl apple-compute bench-amx: --size must be >= 32 (got {v})"
                            );
                            return 2;
                        }
                        Err(e) => {
                            eprintln!("onix-darwin-ctl apple-compute bench-amx: {e}");
                            return 2;
                        }
                    },
                    "--m" | "--n" | "--k" => {
                        let flag = args[idx].clone();
                        match next_arg(args, &mut idx, &flag).and_then(|s| {
                            s.parse::<usize>().map_err(|_| format!("invalid {flag}: {s}"))
                        }) {
                            Ok(v) if v >= 32 => match flag.as_str() {
                                "--m" => m_dim = Some(v),
                                "--n" => n_dim = Some(v),
                                _ => k_dim = Some(v),
                            },
                            Ok(v) => {
                                eprintln!(
                                    "onix-darwin-ctl apple-compute bench-amx: {flag} must be >= 32 (got {v})"
                                );
                                return 2;
                            }
                            Err(e) => {
                                eprintln!("onix-darwin-ctl apple-compute bench-amx: {e}");
                                return 2;
                            }
                        }
                    }
                    "--iters" => match next_arg(args, &mut idx, "--iters").and_then(|s| {
                        s.parse::<usize>()
                            .map_err(|_| format!("invalid --iters: {s}"))
                    }) {
                        Ok(v) if v >= 1 => iters = v,
                        Ok(_) => {
                            eprintln!("onix-darwin-ctl apple-compute bench-amx: --iters must be >= 1");
                            return 2;
                        }
                        Err(e) => {
                            eprintln!("onix-darwin-ctl apple-compute bench-amx: {e}");
                            return 2;
                        }
                    },
                    "--cpus" => match next_arg(args, &mut idx, "--cpus") {
                        Ok(s) => {
                            let mut parsed = Vec::new();
                            for part in s.split(',') {
                                match part.trim().parse::<usize>() {
                                    Ok(c) => parsed.push(c),
                                    Err(_) => {
                                        eprintln!(
                                            "onix-darwin-ctl apple-compute bench-amx: invalid cpu '{part}'"
                                        );
                                        return 2;
                                    }
                                }
                            }
                            if parsed.is_empty() {
                                eprintln!(
                                    "onix-darwin-ctl apple-compute bench-amx: --cpus cannot be empty"
                                );
                                return 2;
                            }
                            cpus = parsed;
                        }
                        Err(e) => {
                            eprintln!("onix-darwin-ctl apple-compute bench-amx: {e}");
                            return 2;
                        }
                    },
                    "--verify" => {
                        verify = true;
                    }
                    "--prepack-b" => {
                        prepack_b = true;
                    }
                    other => {
                        eprintln!(
                            "onix-darwin-ctl apple-compute bench-amx: unknown argument '{other}'"
                        );
                        return 2;
                    }
                }
                idx += 1;
            }

            let cpuinfo = std::fs::read_to_string("/proc/cpuinfo").unwrap_or_default();
            let backend = select_backend(parse_apple_amx_cpuinfo(&cpuinfo));
            let (m, n, k) = (
                m_dim.unwrap_or(size),
                n_dim.unwrap_or(size),
                k_dim.unwrap_or(size),
            );
            let a_f32 = deterministic_f32_matrix(m, k, 1337);
            let b_f32 = deterministic_f32_matrix(k, n, 4242);

            let dims = GemmDims::new(m, n, k);
            let (elapsed_s, max_abs_err, verified) = match precision {
                AmxPrecision::Fp32 => {
                    let mut c = vec![0.0f32; m * n];
                    let elapsed = if prepack_b {
                        let b_packed = PackedB32::pack(&b_f32, n, k, &cpus);
                        gemm_f32_prepacked_b(&a_f32, &b_packed, &mut c, m, &cpus, backend);
                        let t0 = Instant::now();
                        for _ in 0..iters {
                            gemm_f32_prepacked_b(&a_f32, &b_packed, &mut c, m, &cpus, backend);
                        }
                        t0.elapsed().as_secs_f64()
                    } else {
                        gemm_f32_parallel(&a_f32, &b_f32, &mut c, dims, &cpus, backend);
                        let t0 = Instant::now();
                        for _ in 0..iters {
                            gemm_f32_parallel(&a_f32, &b_f32, &mut c, dims, &cpus, backend);
                        }
                        t0.elapsed().as_secs_f64()
                    };
                    if verify {
                        let (vm, vn, vk) = (m.min(128), n.min(128), k.min(128));
                        let va = deterministic_f32_matrix(vm, vk, 101);
                        let vb = deterministic_f32_matrix(vk, vn, 202);
                        let mut ref_c = vec![0.0f32; vm * vn];
                        let mut hw_c = vec![0.0f32; vm * vn];
                        gemm_f32_scalar(&va, &vb, &mut ref_c, vm, vn, vk);
                        gemm_f32_parallel(
                            &va,
                            &vb,
                            &mut hw_c,
                            GemmDims::new(vm, vn, vk),
                            &cpus,
                            backend,
                        );
                        let err = max_abs_diff_f32(&ref_c, &hw_c);
                        (elapsed, Some(err), err < 1e-4)
                    } else {
                        (elapsed, None, true)
                    }
                }
                AmxPrecision::Fp16 => {
                    let a: Vec<u16> = a_f32.iter().map(|&v| f32_to_f16(v)).collect();
                    let b: Vec<u16> = b_f32.iter().map(|&v| f32_to_f16(v)).collect();
                    let mut c = vec![0u16; m * n];
                    let elapsed = if prepack_b {
                        let b_packed = PackedB16::pack(&b, n, k, &cpus);
                        gemm_f16_prepacked_b(&a, &b_packed, &mut c, m, &cpus, backend);
                        let t0 = Instant::now();
                        for _ in 0..iters {
                            gemm_f16_prepacked_b(&a, &b_packed, &mut c, m, &cpus, backend);
                        }
                        t0.elapsed().as_secs_f64()
                    } else {
                        gemm_f16_parallel(&a, &b, &mut c, dims, &cpus, backend);
                        let t0 = Instant::now();
                        for _ in 0..iters {
                            gemm_f16_parallel(&a, &b, &mut c, dims, &cpus, backend);
                        }
                        t0.elapsed().as_secs_f64()
                    };
                    if verify {
                        let (vm, vn, vk) = (m.min(128), n.min(128), k.min(128));
                        let va_f = deterministic_f32_matrix(vm, vk, 101);
                        let vb_f = deterministic_f32_matrix(vk, vn, 202);
                        let va: Vec<u16> = va_f.iter().map(|&v| f32_to_f16(v)).collect();
                        let vb: Vec<u16> = vb_f.iter().map(|&v| f32_to_f16(v)).collect();
                        let mut ref_c = vec![0u16; vm * vn];
                        let mut hw_c = vec![0u16; vm * vn];
                        gemm_f16_scalar(&va, &vb, &mut ref_c, vm, vn, vk);
                        gemm_f16_parallel(
                            &va,
                            &vb,
                            &mut hw_c,
                            GemmDims::new(vm, vn, vk),
                            &cpus,
                            backend,
                        );
                        let err = max_abs_diff_f16(&ref_c, &hw_c);
                        (elapsed, Some(err), err < 0.15)
                    } else {
                        (elapsed, None, true)
                    }
                }
                AmxPrecision::Bf16 => {
                    let a: Vec<u16> = a_f32.iter().map(|&v| f32_to_bf16(v)).collect();
                    let b: Vec<u16> = b_f32.iter().map(|&v| f32_to_bf16(v)).collect();
                    let mut c = vec![0u16; m * n];
                    let elapsed = if prepack_b {
                        let b_packed = PackedB16::pack(&b, n, k, &cpus);
                        gemm_bf16_prepacked_b(&a, &b_packed, &mut c, m, &cpus, backend);
                        let t0 = Instant::now();
                        for _ in 0..iters {
                            gemm_bf16_prepacked_b(&a, &b_packed, &mut c, m, &cpus, backend);
                        }
                        t0.elapsed().as_secs_f64()
                    } else {
                        gemm_bf16_parallel(&a, &b, &mut c, dims, &cpus, backend);
                        let t0 = Instant::now();
                        for _ in 0..iters {
                            gemm_bf16_parallel(&a, &b, &mut c, dims, &cpus, backend);
                        }
                        t0.elapsed().as_secs_f64()
                    };
                    if verify {
                        let (vm, vn, vk) = (m.min(128), n.min(128), k.min(128));
                        let va_f = deterministic_f32_matrix(vm, vk, 101);
                        let vb_f = deterministic_f32_matrix(vk, vn, 202);
                        let va: Vec<u16> = va_f.iter().map(|&v| f32_to_bf16(v)).collect();
                        let vb: Vec<u16> = vb_f.iter().map(|&v| f32_to_bf16(v)).collect();
                        let mut ref_c = vec![0u16; vm * vn];
                        let mut hw_c = vec![0u16; vm * vn];
                        gemm_bf16_scalar(&va, &vb, &mut ref_c, vm, vn, vk);
                        gemm_bf16_parallel(
                            &va,
                            &vb,
                            &mut hw_c,
                            GemmDims::new(vm, vn, vk),
                            &cpus,
                            backend,
                        );
                        let err = max_abs_diff_bf16(&ref_c, &hw_c);
                        (elapsed, Some(err), err < 0.5)
                    } else {
                        (elapsed, None, true)
                    }
                }
                AmxPrecision::Bf16F32 => {
                    let a: Vec<u16> = a_f32.iter().map(|&v| f32_to_bf16(v)).collect();
                    let b: Vec<u16> = b_f32.iter().map(|&v| f32_to_bf16(v)).collect();
                    let mut c = vec![0.0f32; m * n];
                    let elapsed = if prepack_b {
                        let b_packed = PackedBf16ToF32B::pack(&b, n, k, &cpus);
                        gemm_bf16_f32_prepacked_b(&a, &b_packed, &mut c, m, &cpus, backend);
                        let t0 = Instant::now();
                        for _ in 0..iters {
                            gemm_bf16_f32_prepacked_b(&a, &b_packed, &mut c, m, &cpus, backend);
                        }
                        t0.elapsed().as_secs_f64()
                    } else {
                        gemm_bf16_f32_parallel(&a, &b, &mut c, dims, &cpus, backend);
                        let t0 = Instant::now();
                        for _ in 0..iters {
                            gemm_bf16_f32_parallel(&a, &b, &mut c, dims, &cpus, backend);
                        }
                        t0.elapsed().as_secs_f64()
                    };
                    if verify {
                        let (vm, vn, vk) = (m.min(128), n.min(128), k.min(128));
                        let va_f = deterministic_f32_matrix(vm, vk, 101);
                        let vb_f = deterministic_f32_matrix(vk, vn, 202);
                        let va: Vec<u16> = va_f.iter().map(|&v| f32_to_bf16(v)).collect();
                        let vb: Vec<u16> = vb_f.iter().map(|&v| f32_to_bf16(v)).collect();
                        let mut ref_c = vec![0.0f32; vm * vn];
                        let mut hw_c = vec![0.0f32; vm * vn];
                        gemm_bf16_f32_scalar(&va, &vb, &mut ref_c, vm, vn, vk);
                        gemm_bf16_f32_parallel(
                            &va,
                            &vb,
                            &mut hw_c,
                            GemmDims::new(vm, vn, vk),
                            &cpus,
                            backend,
                        );
                        let err = max_abs_diff_f32(&ref_c, &hw_c);
                        (elapsed, Some(err), err < 1e-4)
                    } else {
                        (elapsed, None, true)
                    }
                }
                AmxPrecision::Int8 => {
                    drop((a_f32, b_f32));
                    let a = deterministic_i8_matrix(m, k, 1337, 127);
                    let b = deterministic_i8_matrix(k, n, 4242, 127);
                    let mut c = vec![0i32; m * n];
                    let elapsed = if prepack_b {
                        let b_packed = PackedI8B::pack(&b, n, k, &cpus);
                        gemm_i8_i32_prepacked_b(&a, &b_packed, &mut c, m, &cpus, backend);
                        let t0 = Instant::now();
                        for _ in 0..iters {
                            gemm_i8_i32_prepacked_b(&a, &b_packed, &mut c, m, &cpus, backend);
                        }
                        t0.elapsed().as_secs_f64()
                    } else {
                        gemm_i8_i32_parallel(&a, &b, &mut c, dims, &cpus, backend);
                        let t0 = Instant::now();
                        for _ in 0..iters {
                            gemm_i8_i32_parallel(&a, &b, &mut c, dims, &cpus, backend);
                        }
                        t0.elapsed().as_secs_f64()
                    };
                    if verify {
                        let (vm, vn, vk) = (m.min(128), n.min(128), k.min(128));
                        let va = deterministic_i8_matrix(vm, vk, 101, 127);
                        let vb = deterministic_i8_matrix(vk, vn, 202, 127);
                        let mut ref_c = vec![0i32; vm * vn];
                        let mut hw_c = vec![0i32; vm * vn];
                        gemm_i8_i32_scalar(&va, &vb, &mut ref_c, vm, vn, vk);
                        gemm_i8_i32_parallel(
                            &va,
                            &vb,
                            &mut hw_c,
                            GemmDims::new(vm, vn, vk),
                            &cpus,
                            backend,
                        );
                        let err = max_abs_diff_i32(&ref_c, &hw_c) as f64;
                        (elapsed, Some(err), err == 0.0)
                    } else {
                        (elapsed, None, true)
                    }
                }
                AmxPrecision::Int8I16 => {
                    drop((a_f32, b_f32));
                    let a = deterministic_i8_matrix(m, k, 1337, 7);
                    let b = deterministic_i8_matrix(k, n, 4242, 7);
                    let mut c = vec![0i16; m * n];
                    let elapsed = if prepack_b {
                        let b_packed = PackedI8B::pack(&b, n, k, &cpus);
                        gemm_i8_i16_prepacked_b(&a, &b_packed, &mut c, m, &cpus, backend);
                        let t0 = Instant::now();
                        for _ in 0..iters {
                            gemm_i8_i16_prepacked_b(&a, &b_packed, &mut c, m, &cpus, backend);
                        }
                        t0.elapsed().as_secs_f64()
                    } else {
                        gemm_i8_i16_parallel(&a, &b, &mut c, dims, &cpus, backend);
                        let t0 = Instant::now();
                        for _ in 0..iters {
                            gemm_i8_i16_parallel(&a, &b, &mut c, dims, &cpus, backend);
                        }
                        t0.elapsed().as_secs_f64()
                    };
                    if verify {
                        let (vm, vn, vk) = (m.min(128), n.min(128), k.min(128));
                        let va = deterministic_i8_matrix(vm, vk, 101, 7);
                        let vb = deterministic_i8_matrix(vk, vn, 202, 7);
                        let mut ref_c = vec![0i16; vm * vn];
                        let mut hw_c = vec![0i16; vm * vn];
                        gemm_i8_i16_scalar(&va, &vb, &mut ref_c, vm, vn, vk);
                        gemm_i8_i16_parallel(
                            &va,
                            &vb,
                            &mut hw_c,
                            GemmDims::new(vm, vn, vk),
                            &cpus,
                            backend,
                        );
                        let err = max_abs_diff_i16(&ref_c, &hw_c) as f64;
                        (elapsed, Some(err), err == 0.0)
                    } else {
                        (elapsed, None, true)
                    }
                }
                AmxPrecision::Int4Lut => {
                    drop((a_f32, b_f32));
                    let a = deterministic_i8_matrix(m, k, 1337, 127);
                    let b_idx = deterministic_u4_indices(k, n, 4242);
                    let mut c = vec![0i32; m * n];
                    let elapsed = if prepack_b {
                        let b_packed = PackedU4LutB::pack(&b_idx, DEFAULT_INT4_LUT, n, k, &cpus);
                        gemm_i8_u4lut_i32_prepacked_b(&a, &b_packed, &mut c, m, &cpus, backend);
                        let t0 = Instant::now();
                        for _ in 0..iters {
                            gemm_i8_u4lut_i32_prepacked_b(&a, &b_packed, &mut c, m, &cpus, backend);
                        }
                        t0.elapsed().as_secs_f64()
                    } else {
                        gemm_i8_u4lut_i32_parallel(
                            &a,
                            &b_idx,
                            &DEFAULT_INT4_LUT,
                            &mut c,
                            dims,
                            &cpus,
                            backend,
                        );
                        let t0 = Instant::now();
                        for _ in 0..iters {
                            gemm_i8_u4lut_i32_parallel(
                                &a,
                                &b_idx,
                                &DEFAULT_INT4_LUT,
                                &mut c,
                                dims,
                                &cpus,
                                backend,
                            );
                        }
                        t0.elapsed().as_secs_f64()
                    };
                    if verify {
                        let (vm, vn, vk) = (m.min(128), n.min(128), k.min(128));
                        let va = deterministic_i8_matrix(vm, vk, 101, 127);
                        let vb = deterministic_u4_indices(vk, vn, 202);
                        let mut ref_c = vec![0i32; vm * vn];
                        let mut hw_c = vec![0i32; vm * vn];
                        gemm_i8_u4lut_i32_scalar(&va, &vb, &DEFAULT_INT4_LUT, &mut ref_c, vm, vn, vk);
                        gemm_i8_u4lut_i32_parallel(
                            &va,
                            &vb,
                            &DEFAULT_INT4_LUT,
                            &mut hw_c,
                            GemmDims::new(vm, vn, vk),
                            &cpus,
                            backend,
                        );
                        let err = max_abs_diff_i32(&ref_c, &hw_c) as f64;
                        (elapsed, Some(err), err == 0.0)
                    } else {
                        (elapsed, None, true)
                    }
                }
                AmxPrecision::Int4LutI16 => {
                    drop((a_f32, b_f32));
                    let a = deterministic_i8_matrix(m, k, 1337, 7);
                    let b_idx = deterministic_u4_indices(k, n, 4242);
                    let mut c = vec![0i16; m * n];
                    let elapsed = if prepack_b {
                        let b_packed = PackedU4LutB::pack(&b_idx, DEFAULT_INT4_LUT, n, k, &cpus);
                        gemm_i8_u4lut_i16_prepacked_b(&a, &b_packed, &mut c, m, &cpus, backend);
                        let t0 = Instant::now();
                        for _ in 0..iters {
                            gemm_i8_u4lut_i16_prepacked_b(&a, &b_packed, &mut c, m, &cpus, backend);
                        }
                        t0.elapsed().as_secs_f64()
                    } else {
                        gemm_i8_u4lut_i16_parallel(
                            &a,
                            &b_idx,
                            &DEFAULT_INT4_LUT,
                            &mut c,
                            dims,
                            &cpus,
                            backend,
                        );
                        let t0 = Instant::now();
                        for _ in 0..iters {
                            gemm_i8_u4lut_i16_parallel(
                                &a,
                                &b_idx,
                                &DEFAULT_INT4_LUT,
                                &mut c,
                                dims,
                                &cpus,
                                backend,
                            );
                        }
                        t0.elapsed().as_secs_f64()
                    };
                    if verify {
                        let (vm, vn, vk) = (m.min(128), n.min(128), k.min(128));
                        let va = deterministic_i8_matrix(vm, vk, 101, 7);
                        let vb = deterministic_u4_indices(vk, vn, 202);
                        let mut ref_c = vec![0i16; vm * vn];
                        let mut hw_c = vec![0i16; vm * vn];
                        gemm_i8_u4lut_i16_scalar(&va, &vb, &DEFAULT_INT4_LUT, &mut ref_c, vm, vn, vk);
                        gemm_i8_u4lut_i16_parallel(
                            &va,
                            &vb,
                            &DEFAULT_INT4_LUT,
                            &mut hw_c,
                            GemmDims::new(vm, vn, vk),
                            &cpus,
                            backend,
                        );
                        let err = max_abs_diff_i16(&ref_c, &hw_c) as f64;
                        (elapsed, Some(err), err == 0.0)
                    } else {
                        (elapsed, None, true)
                    }
                }
                AmxPrecision::Xnor1Bit => {
                    drop((a_f32, b_f32));
                    let k_words = k.div_ceil(16);
                    let a = deterministic_u16_bits(m, k_words, 1337);
                    let b = deterministic_u16_bits(k_words, n, 4242);
                    let mut c = vec![0i16; m * n];
                    let elapsed = if prepack_b {
                        let b_packed = PackedXnor64B::pack(&b, n, k_words, &cpus);
                        gemm_xnor1b_i16_prepacked_b(&a, &b_packed, &mut c, m, &cpus, backend);
                        let t0 = Instant::now();
                        for _ in 0..iters {
                            gemm_xnor1b_i16_prepacked_b(&a, &b_packed, &mut c, m, &cpus, backend);
                        }
                        t0.elapsed().as_secs_f64()
                    } else {
                        gemm_xnor1b_i16_parallel(
                            &a,
                            &b,
                            &mut c,
                            GemmDims::new(m, n, k_words),
                            &cpus,
                            backend,
                        );
                        let t0 = Instant::now();
                        for _ in 0..iters {
                            gemm_xnor1b_i16_parallel(
                                &a,
                                &b,
                                &mut c,
                                GemmDims::new(m, n, k_words),
                                &cpus,
                                backend,
                            );
                        }
                        t0.elapsed().as_secs_f64()
                    };
                    if verify {
                        let (vm, vn, vkw) = (m.min(128), n.min(128), k_words.min(32));
                        let va = deterministic_u16_bits(vm, vkw, 101);
                        let vb = deterministic_u16_bits(vkw, vn, 202);
                        let mut ref_c = vec![0i16; vm * vn];
                        let mut hw_c = vec![0i16; vm * vn];
                        gemm_xnor1b_i16_scalar(&va, &vb, &mut ref_c, vm, vn, vkw);
                        gemm_xnor1b_i16_parallel(
                            &va,
                            &vb,
                            &mut hw_c,
                            GemmDims::new(vm, vn, vkw),
                            &cpus,
                            backend,
                        );
                        let err = max_abs_diff_i16(&ref_c, &hw_c) as f64;
                        (elapsed, Some(err), err == 0.0)
                    } else {
                        (elapsed, None, true)
                    }
                }
                AmxPrecision::Xnor1BitI32 => {
                    drop((a_f32, b_f32));
                    let k_words = k.div_ceil(16);
                    let a = deterministic_u16_bits(m, k_words, 1337);
                    let b = deterministic_u16_bits(k_words, n, 4242);
                    let mut c = vec![0i32; m * n];
                    let elapsed = if prepack_b {
                        let b_packed = PackedXnor32B::pack(&b, n, k_words, &cpus);
                        gemm_xnor1b_i32_prepacked_b(&a, &b_packed, &mut c, m, &cpus, backend);
                        let t0 = Instant::now();
                        for _ in 0..iters {
                            gemm_xnor1b_i32_prepacked_b(&a, &b_packed, &mut c, m, &cpus, backend);
                        }
                        t0.elapsed().as_secs_f64()
                    } else {
                        gemm_xnor1b_i32_parallel(
                            &a,
                            &b,
                            &mut c,
                            GemmDims::new(m, n, k_words),
                            &cpus,
                            backend,
                        );
                        let t0 = Instant::now();
                        for _ in 0..iters {
                            gemm_xnor1b_i32_parallel(
                                &a,
                                &b,
                                &mut c,
                                GemmDims::new(m, n, k_words),
                                &cpus,
                                backend,
                            );
                        }
                        t0.elapsed().as_secs_f64()
                    };
                    if verify {
                        let (vm, vn, vkw) = (m.min(128), n.min(128), k_words.min(32));
                        let va = deterministic_u16_bits(vm, vkw, 101);
                        let vb = deterministic_u16_bits(vkw, vn, 202);
                        let mut ref_c = vec![0i32; vm * vn];
                        let mut hw_c = vec![0i32; vm * vn];
                        gemm_xnor1b_i32_scalar(&va, &vb, &mut ref_c, vm, vn, vkw);
                        gemm_xnor1b_i32_parallel(
                            &va,
                            &vb,
                            &mut hw_c,
                            GemmDims::new(vm, vn, vkw),
                            &cpus,
                            backend,
                        );
                        let err = max_abs_diff_i32(&ref_c, &hw_c) as f64;
                        (elapsed, Some(err), err == 0.0)
                    } else {
                        (elapsed, None, true)
                    }
                }
            };

            let total_flops = 2.0 * (m as f64) * (n as f64) * (k as f64) * (iters as f64);
            let gflops = if elapsed_s > 0.0 {
                total_flops / elapsed_s / 1e9
            } else {
                0.0
            };
            let receipt = AmxBenchReceipt {
                backend,
                precision,
                m,
                n,
                k,
                iterations: iters,
                cluster_cpus: cpus,
                elapsed_s,
                gflops,
                tflops: gflops / 1e3,
                max_abs_err,
                verified,
            };
            let code = if receipt.verified { 0 } else { 1 };
            let val = serde_json::to_value(&receipt)
                .unwrap_or_else(|e| json!({"ok": false, "error": e.to_string()}));
            let _ = print_json(&val);
            code
        }
        other => {
            eprintln!("onix-darwin-ctl apple-compute: invalid subcommand '{other}'");
            2
        }
    }
}
