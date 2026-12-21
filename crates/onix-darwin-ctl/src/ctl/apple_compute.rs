// SPDX-License-Identifier: Apache-2.0

//! Imperative CLI adapter for `onix-darwin-ctl apple-compute`.
//!
//! All policy, kernel-ICD ABI validation, UMA heap sizing, and `drirc` rendering
//! live in the pure functional core (`onix_darwin_core::apple_compute`).

use onix_darwin_core::apple_compute::{
    AppleGpuDriverStack, AppleKernelStack, AppleSiliconChip, audit_britton_mac_pro_m2_ultra,
    evaluate_compute_plan, render_borealis_drirc,
};
use serde_json::json;

const APPLE_COMPUTE_HELP: &str = "\
usage: onix-darwin-ctl apple-compute [-h] {audit-m2-ultra,plan,drirc} ...

Apple Silicon compute stack preflight, kernel-ICD ABI guard & Borealis drirc generator

subcommands:
  audit-m2-ultra   Emit deterministic 3-stage M2 Ultra (189 GiB) audit & ABI negative control
  plan             Evaluate a chip/kernel/driver/heap plan
                     --chip CHIP --ram-gib N --kernel KERNEL --driver DRIVER [--heap-pct N]
  drirc            Emit Borealis drirc XML for UMA heap_memory_percent (--heap-pct N)";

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
        other => {
            eprintln!("onix-darwin-ctl apple-compute: invalid subcommand '{other}'");
            2
        }
    }
}
