// SPDX-License-Identifier: Apache-2.0

//! Monotonic TCB Admission & W^X RX Ratchet Test (`cargo test` companion to
//! `nix/checks/code-quality-ratchet-check.nix` Section 4).

use std::fs;
use std::path::{Path, PathBuf};

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("workspace root")
        .to_path_buf()
}

fn strip_rust_comments(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    let bytes = src.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'/' {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
        } else if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
        } else {
            out.push(bytes[i] as char);
            i += 1;
        }
    }
    out
}

fn collect_crate_rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                collect_crate_rs_files(&p, out);
            } else if p.extension().and_then(|e| e.to_str()) == Some("rs") {
                out.push(p);
            }
        }
    }
}

#[test]
fn noble_tcb_admission_and_rx_seal_monotonic_ratchet() {
    let root = workspace_root();

    // 1. onix-darwin-core/src/noble_npkg_amx.rs must stay 100% pure-core (0 unsafe, 0 mmap/mprotect)
    let amx_core = fs::read_to_string(root.join("crates/onix-darwin-core/src/noble_npkg_amx.rs"))
        .expect("read noble_npkg_amx.rs");
    let amx_code = strip_rust_comments(&amx_core);
    assert!(
        !amx_code.contains("unsafe"),
        "TCB RATCHET VIOLATION: noble_npkg_amx.rs must contain 0 unsafe tokens"
    );
    assert!(
        !amx_code.contains("libc::mprotect") && !amx_code.contains("libc::mmap"),
        "TCB RATCHET VIOLATION: noble_npkg_amx.rs must contain 0 mmap/mprotect syscalls"
    );

    // 2. Workspace-wide scan across crates/*/src/**/*.rs:
    //    - PROT_EXEC must appear in exactly 1 site: crates/onix-noble-qwen3-serve/src/rx_seal.rs
    //    - Banned legacy bypasses must remain at 0
    let mut rs_files = Vec::new();
    for entry in fs::read_dir(root.join("crates")).expect("read crates/") {
        let src_dir = entry.expect("crate entry").path().join("src");
        if src_dir.is_dir() {
            collect_crate_rs_files(&src_dir, &mut rs_files);
        }
    }
    rs_files.sort();

    let mut prot_exec_sites = Vec::new();
    let banned = [
        "seal_rx_from_admitted_npkg_v3",
        "LegacyBundleDir",
        "--bundle-dir",
        "if !loaded.fn_catalog.is_empty()",
    ];
    for p in &rs_files {
        let rel = p
            .strip_prefix(&root)
            .expect("strip root")
            .to_string_lossy()
            .into_owned();
        let code = strip_rust_comments(&fs::read_to_string(p).expect("read rs"));
        for _ in code.match_indices("PROT_EXEC") {
            prot_exec_sites.push(rel.clone());
        }
        for sym in banned {
            assert!(
                !code.contains(sym),
                "TCB RATCHET VIOLATION: banned legacy bypass `{sym}` found in `{rel}`"
            );
        }
    }
    assert_eq!(
        prot_exec_sites,
        vec!["crates/onix-noble-qwen3-serve/src/rx_seal.rs".to_string()],
        "TCB RATCHET VIOLATION: PROT_EXEC must remain confined to the single rx_seal.rs waist"
    );

    // 3. rx_seal.rs signature & anti-forgery tripwire
    let rx_raw = fs::read_to_string(root.join("crates/onix-noble-qwen3-serve/src/rx_seal.rs"))
        .expect("read rx_seal.rs");
    let rx_code = strip_rust_comments(&rx_raw);
    assert!(
        rx_code.contains("pub fn seal_rx(")
            && rx_code.contains("admitted: &NpkgV3Admitted<'_>")
            && rx_code.contains("permit: SealPermit"),
        "TCB RATCHET VIOLATION: seal_rx must require (&NpkgV3Admitted, SealPermit)"
    );
    assert!(
        !rx_code.contains("pub fn new("),
        "TCB RATCHET VIOLATION: rx_seal.rs must not expose pub fn new()"
    );
    let compile_fail_count = rx_raw.matches("```compile_fail").count();
    assert!(
        compile_fail_count >= 3,
        "TCB RATCHET VIOLATION: expected >= 3 compile_fail forgery proofs, got {compile_fail_count}"
    );

    // 4. admit.rs verify_npkg_v3_and_admit call-site ceiling (ratcheted from 7 -> <= 2)
    let admit_raw = fs::read_to_string(root.join("crates/onix-noble-qwen3-serve/src/admit.rs"))
        .expect("read admit.rs");
    let admit_code = strip_rust_comments(&admit_raw);
    let admit_calls = admit_code.matches("verify_npkg_v3_and_admit(").count();
    assert!(
        admit_calls <= 2,
        "TCB RATCHET VIOLATION: admit.rs verify_npkg_v3_and_admit call sites={admit_calls} (max 2)"
    );
}
