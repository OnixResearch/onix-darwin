// SPDX-License-Identifier: Apache-2.0

//! End-to-end integration tests exercising the wired `onix-darwin-aspen-lease`
//! bridge through the real `onix-darwin-ctl` CLI binary and library API.

use std::process::Command;

use onix_darwin_aspen_lease::{
    ASPEN_QUORUM_REQ_LEN, ActionTier, BiometricCustodyPolicy, BiometricGateState, HardwareShardId,
    QuorumDecisionCode, VerifiedSignatureSlot,
};
use onix_darwin_ctl::ctl::aspen_lease::{
    AspenLeaseApproveInput, DEFAULT_KEY_LABEL, DEFAULT_SOFTWARE_SE_SEED,
    execute_aspen_lease_approve,
};
use serde_json::Value;

fn run_ctl(args: &[&str]) -> (i32, Value, String) {
    let bin = env!("CARGO_BIN_EXE_onix-darwin-ctl");
    let output = Command::new(bin)
        .args(args)
        .output()
        .expect("spawn onix-darwin-ctl binary");
    let code = output.status.code().unwrap_or(-1);
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    let json = serde_json::from_str::<Value>(&stdout).unwrap_or_else(|err| {
        panic!("expected valid JSON stdout (exit={code}, err={err}):\nstdout:\n{stdout}\nstderr:\n{stderr}")
    });
    (code, json, stderr)
}

#[test]
fn cli_approve_emits_exact_88b_preserves_128b_quorum_wire_and_key_spec_json() {
    let (code, json, _stderr) = run_ctl(&[
        "aspen-lease",
        "approve",
        "--request-id",
        "req-smoke-1",
        "--agent",
        "mesh-llm",
        "--host",
        "britton-mac-pro",
        "--scope",
        "read:photos/2026",
        "--req-ttl",
        "300",
        "--approved-ttl",
        "180",
        "--tier",
        "continuity",
        "--now-epoch",
        "1760000000",
        "--nonce",
        "10",
        "--last-seen-nonce",
        "9",
        "--json",
    ]);

    assert_eq!(code, 0);
    assert_eq!(json["ok"], true);
    assert_eq!(json["fabric_port"], "onix.mesh.lease.v1");

    // Canonical 88-byte Preserves digest matches onix-mesh & onix-darwin-aspen-lease bit-for-bit.
    assert_eq!(json["request_identity"]["canonical_len"], 88);
    assert_eq!(
        json["request_identity"]["content_ref"],
        "blake3:ee9cb403505e0a9082b148eafea206488205f01ff2d028ed4435fe5ccd81e915"
    );
    assert_eq!(
        json["request_identity"]["signing_domain_ref"],
        "blake3:7d44efcf8e020f05e8c2d7225f86ed78aac6094540f3942cb48f9c6eebbb47dc"
    );
    assert_eq!(
        json["request_identity"]["signing_domain_digest_hex"],
        "7d44efcf8e020f05e8c2d7225f86ed78aac6094540f3942cb48f9c6eebbb47dc"
    );

    // Host tag matches onix-mesh-aspen (`host_tag("britton-mac-pro") == 0x5a5f35934d5ca9fd`).
    assert_eq!(json["host_tag_hex"], "0x5a5f35934d5ca9fd");
    assert_eq!(json["host_tag"], 0x5a5f_3593_4d5c_a9fd_u64);

    // Exact 128-byte aspen_quorum_auth wire descriptor hex (256 lowercase hex chars).
    assert_eq!(json["quorum_wire_len"], ASPEN_QUORUM_REQ_LEN);
    let wire_hex = json["quorum_wire_hex"]
        .as_str()
        .expect("quorum_wire_hex string");
    assert_eq!(wire_hex.len(), 256);

    // Exact AppleSecureEnclaveKeySpec Security.framework JSON contract.
    assert_eq!(
        json["key_spec"]["sec_attr_token_id"],
        "kSecAttrTokenIDSecureEnclave"
    );
    assert_eq!(
        json["key_spec"]["sec_attr_key_type"],
        "kSecAttrKeyTypeECSECPrimeRandom"
    );
    assert_eq!(json["key_spec"]["key_size_bits"], 256);
    assert_eq!(
        json["key_spec"]["sec_access_control_flag"],
        "kSecAccessControlBiometryCurrentSet"
    );
    assert_eq!(
        json["key_spec"]["sec_key_algorithm"],
        "ecdsaSignatureMessageX962SHA256"
    );
    assert_eq!(json["key_spec"]["shard_id"], "IphoneSecureEnclave");
    assert_eq!(json["key_spec"]["application_tag"], "onix.mesh.lease.v1");
    assert_eq!(json["key_spec"]["requires_biometric_prompt"], true);

    // Audit record & signer invocations.
    assert_eq!(json["quorum_audit"]["decision"], "Allow");
    assert_eq!(json["quorum_audit"]["decision_code"], 0);
    assert_eq!(json["quorum_audit"]["distinct_shard_mask"], 1);
    assert_eq!(json["quorum_audit"]["distinct_count"], 1);
    assert_eq!(json["quorum_audit"]["approved_ttl_secs"], 180);
    assert_eq!(json["signer_invocations"], 1);

    // Roundtrip the emitted 128-byte wire hex through `aspen-lease verify`.
    let (v_code, v_json, _) = run_ctl(&["aspen-lease", "verify", "--wire-hex", wire_hex, "--json"]);
    assert_eq!(v_code, 0);
    assert_eq!(v_json["ok"], true);
    assert_eq!(v_json["decision"], "Allow");
    assert_eq!(v_json["decision_code"], 0);
    assert_eq!(v_json["approved_ttl_secs"], 180);

    // Mutate the last byte (reserved_zero) -> must fail closed with NonzeroReserved (-14).
    let mut bad_wire_hex = wire_hex.to_string();
    bad_wire_hex.replace_range(254..256, "01");
    let (bad_code, bad_json, _) = run_ctl(&[
        "aspen-lease",
        "verify",
        "--wire-hex",
        &bad_wire_hex,
        "--json",
    ]);
    assert_eq!(bad_code, 1);
    assert_eq!(bad_json["ok"], false);
    assert_eq!(bad_json["decision"], "NonzeroReserved");
    assert_eq!(bad_json["decision_code"], -14);
}

#[test]
fn cli_approve_multi_scope_golden_vector_and_tier2_quorum() {
    let (code, json, _) = run_ctl(&[
        "aspen-lease",
        "approve",
        "--request-id",
        "req-golden-001",
        "--agent",
        "mesh-llm",
        "--host",
        "britton-mac-pro",
        "--scope",
        "read:photos/2026",
        "--scope",
        "read:notes/daily",
        "--req-ttl",
        "600",
        "--approved-ttl",
        "600",
        "--reason",
        "index recent receipts",
        "--tier",
        "root-critical",
        "--cosigner-shard",
        "mac-pro-se",
        "--now-epoch",
        "1760000000",
        "--nonce",
        "42",
        "--last-seen-nonce",
        "41",
        "--json",
    ]);

    assert_eq!(code, 0);
    assert_eq!(json["ok"], true);
    assert_eq!(
        json["request_identity"]["canonical_hex"],
        "b4b3127563616e2d6c656173652d72657175657374b10e7265712d676f6c64656e2d303031b1086d6573682d6c6c6db10f62726974746f6e2d6d61632d70726fb5b110726561643a70686f746f732f32303236b110726561643a6e6f7465732f6461696c7984b0020258b115696e64657820726563656e7420726563656970747384"
    );
    assert_eq!(
        json["request_identity"]["content_ref"],
        "blake3:28bb2cd17d88ad0d966eaab12e6eda259cb085df8651412e1d5d1efd404e53a4"
    );
    assert_eq!(
        json["request_identity"]["signing_domain_ref"],
        "blake3:e70d9e60ebac118ae105bb9cc4a64553fcdc050f446b7b25398edc185a549942"
    );
    assert_eq!(json["quorum_audit"]["distinct_shard_mask"], 0b0011);
    assert_eq!(json["quorum_audit"]["distinct_count"], 2);
}

#[test]
fn cli_approve_enforces_all_fail_closed_guards_without_invoking_signer() {
    let cases: [(&str, Vec<&str>, i64); 8] = [
        (
            "ttl escalation",
            vec![
                "--req-ttl",
                "300",
                "--approved-ttl",
                "301",
                "--tier",
                "lease-approval",
            ],
            QuorumDecisionCode::TtlEscalation.as_i64(),
        ),
        (
            "expired lease",
            vec![
                "--req-ttl",
                "300",
                "--approved-ttl",
                "180",
                "--now-epoch",
                "1760000500",
                "--expires-at",
                "1760000500",
            ],
            QuorumDecisionCode::ExpiredOrTtlOverflow.as_i64(),
        ),
        (
            "replay nonce",
            vec![
                "--req-ttl",
                "300",
                "--approved-ttl",
                "180",
                "--nonce",
                "7",
                "--last-seen-nonce",
                "7",
            ],
            QuorumDecisionCode::ReplayNonce.as_i64(),
        ),
        (
            "host mismatch",
            vec![
                "--req-ttl",
                "300",
                "--approved-ttl",
                "180",
                "--signed-host-tag",
                "0xdeadbeef",
            ],
            QuorumDecisionCode::HostMismatch.as_i64(),
        ),
        (
            "duplicate shard",
            vec![
                "--req-ttl",
                "300",
                "--approved-ttl",
                "180",
                "--tier",
                "root-critical",
                "--cosigner-shard",
                "iphone-se",
            ],
            QuorumDecisionCode::DuplicateShard.as_i64(),
        ),
        (
            "unverified cosigner",
            vec![
                "--req-ttl",
                "300",
                "--approved-ttl",
                "180",
                "--tier",
                "root-critical",
                "--unverified-cosigner-shard",
                "yubikey",
            ],
            QuorumDecisionCode::UnverifiedSig.as_i64(),
        ),
        (
            "tier0 without iphone-se",
            vec![
                "--req-ttl",
                "300",
                "--approved-ttl",
                "180",
                "--tier",
                "continuity",
                "--primary-shard",
                "mac-pro-se",
            ],
            QuorumDecisionCode::IphoneSeRequired.as_i64(),
        ),
        (
            "tier2 quorum not met",
            vec![
                "--req-ttl",
                "300",
                "--approved-ttl",
                "180",
                "--tier",
                "root-critical",
            ],
            QuorumDecisionCode::QuorumNotMet.as_i64(),
        ),
    ];

    for (label, extra, expected_code) in cases {
        let mut args = vec![
            "aspen-lease",
            "approve",
            "--request-id",
            "req-smoke-1",
            "--agent",
            "mesh-llm",
            "--host",
            "britton-mac-pro",
            "--scope",
            "read:photos/2026",
            "--json",
        ];
        args.extend(extra);
        let (code, json, _) = run_ctl(&args);
        assert_eq!(code, 1, "case `{label}` must fail closed with exit code 1");
        assert_eq!(json["ok"], false, "case `{label}` must report ok=false");
        assert_eq!(
            json["quorum_decision_code"], expected_code,
            "case `{label}` mismatch: {json}"
        );
        assert_eq!(
            json["signer_invocations"], 0,
            "case `{label}` MUST NOT invoke hardware signer on pre-sign rejection"
        );
    }

    // Biometric prompt denial (Face ID cancelled) fails closed after invoking signer once.
    let (deny_code, deny_json, _) = run_ctl(&[
        "aspen-lease",
        "approve",
        "--request-id",
        "req-smoke-1",
        "--agent",
        "mesh-llm",
        "--host",
        "britton-mac-pro",
        "--scope",
        "read:photos/2026",
        "--req-ttl",
        "300",
        "--approved-ttl",
        "180",
        "--deny-biometric",
        "Face ID cancelled by user",
        "--json",
    ]);
    assert_eq!(deny_code, 1);
    assert_eq!(deny_json["ok"], false);
    assert_eq!(deny_json["signer_invocations"], 1);
}

#[test]
fn cli_key_spec_and_library_api_emit_canonical_bundle() {
    let (code, json, _) = run_ctl(&["aspen-lease", "key-spec", "--json"]);
    assert_eq!(code, 0);
    assert_eq!(json["ok"], true);
    assert_eq!(
        json["key_spec"]["sec_attr_token_id"],
        "kSecAttrTokenIDSecureEnclave"
    );
    assert_eq!(
        json["key_spec"]["sec_access_control_flag"],
        "kSecAccessControlBiometryCurrentSet"
    );

    let out = execute_aspen_lease_approve(&AspenLeaseApproveInput {
        request_id: "req-smoke-1".to_string(),
        requester_agent: "mesh-llm".to_string(),
        origin_host: "britton-mac-pro".to_string(),
        scopes: vec!["read:photos/2026".to_string()],
        requested_ttl_secs: 300,
        approved_ttl_secs: 180,
        reason: None,
        action_tier: ActionTier::RootCritical,
        now_epoch_secs: 1_760_000_000,
        expires_at_secs: None,
        max_ttl_secs: 3_600,
        nonce_seq: 10,
        last_seen_nonce: 9,
        expected_host_tag: None,
        signed_host_tag: None,
        primary_shard: HardwareShardId::IphoneSecureEnclave,
        cosigner_slots: vec![VerifiedSignatureSlot::verified(
            HardwareShardId::YubiKeyFido2,
        )],
        custody_policy: BiometricCustodyPolicy::BiometryCurrentSet,
        key_label: DEFAULT_KEY_LABEL.to_string(),
        seed: DEFAULT_SOFTWARE_SE_SEED,
        biometric_gate: BiometricGateState::Verified,
    })
    .expect("library API 2-of-4 approval must succeed");

    assert_eq!(out.bundle.request_identity.canonical_bytes.len(), 88);
    assert_eq!(out.bundle.quorum_wire_bytes.len(), 128);
    assert_eq!(out.bundle.quorum_audit.distinct_shard_mask, 0b0101);
    assert_eq!(out.bundle.quorum_audit.distinct_count, 2);
}
