// SPDX-License-Identifier: Apache-2.0

//! Wired `onix-darwin-aspen-lease` bridge & `aspen-lease` subcommand for `onix-darwin-ctl`.
//!
//! Exposes both a pure deterministic library API and the `onix-darwin-ctl aspen-lease`
//! CLI surface (`approve`, `verify`, `key-spec`) over `onix-darwin-aspen-lease`:
//! - Canonical packed Preserves `UcanLeaseRequest` & `BiometricLeaseDecision` digests
//! - Exact 128-byte `aspen_quorum_auth` wire descriptor & 32-byte audit codec
//! - Apple `Security.framework` Secure Enclave (`AppleSecureEnclaveKeySpec`) JSON
//! - Fail-closed pre-sign enforcement (zero signer invocations on policy rejection)

use std::time::{SystemTime, UNIX_EPOCH};

use onix_darwin_aspen_lease::{
    ASPEN_FABRIC_PORT_LEASE_AUTHORITY, ASPEN_QUORUM_AUDIT_LEN, ASPEN_QUORUM_REQ_LEN, ActionTier,
    AppleSecureEnclaveKeySpec, AspenQuorumAuditRecord, BiometricCustodyPolicy, BiometricGateState,
    DEFAULT_MAX_UCAN_LEASE_TTL_SECS, HardwareShardId, LeaseApprovalParams, LeaseBridgeError,
    PreservesLeaseError, QuorumDecisionCode, SignedLeaseBundle, SoftwareSecureEnclaveSigner,
    UcanLeaseRequest, VerifiedSignatureSlot, approve_and_build_quorum_bundle, bytes_to_lower_hex,
    evaluate_aspen_quorum_auth, host_tag_from_hostname,
};
use serde_json::{Value, json};

const ASPEN_LEASE_HELP: &str = "\
usage: onix-darwin-ctl aspen-lease [-h] {approve,verify,key-spec} ...

Apple Secure Enclave (Face ID) onix.mesh.lease.v1 signer & aspen_quorum_auth bridge

subcommands:
  approve               Validate, sign, and emit 88B Preserves + 128B aspen_quorum_auth bundle
  verify                Evaluate a 128-byte aspen_quorum_auth hex wire descriptor fail-closed
  key-spec              Emit Apple Security.framework Secure Enclave key specification JSON";

const APPROVE_HELP: &str = "\
usage: onix-darwin-ctl aspen-lease approve [-h]
       --request-id ID --agent AGENT --host HOST --scope SCOPE [--scope SCOPE ...]
       --req-ttl SECS --approved-ttl SECS
       [--reason TEXT] [--tier {continuity,lease-approval,root-critical,0,1,2}]
       [--now-epoch SECS] [--expires-at SECS] [--max-ttl SECS]
       [--nonce N] [--last-seen-nonce N]
       [--expected-host-tag U64_OR_HEX] [--signed-host-tag U64_OR_HEX]
       [--primary-shard {iphone-se,mac-pro-se,yubikey,offline-metal,0,1,2,3}]
       [--cosigner-shard SHARD ...] [--unverified-cosigner-shard SHARD ...]
       [--custody-policy {biometry-current-set,user-presence}]
       [--key-label LABEL] [--seed-hex 64_HEX_CHARS]
       [--deny-biometric REASON] [--json]";

const VERIFY_HELP: &str = "\
usage: onix-darwin-ctl aspen-lease verify [-h] --wire-hex HEX [--json]";

const KEY_SPEC_HELP: &str = "\
usage: onix-darwin-ctl aspen-lease key-spec [-h]
       [--shard {iphone-se,mac-pro-se,yubikey,offline-metal,0,1,2,3}]
       [--custody-policy {biometry-current-set,user-presence}]
       [--key-label LABEL] [--json]";

/// Default deterministic 32-byte seed used for the CI software Secure Enclave adapter
/// when running on non-Darwin hosts without Apple Secure Enclave hardware.
pub const DEFAULT_SOFTWARE_SE_SEED: [u8; 32] = [0x11; 32];

/// Default Apple Keychain label for the primary `onix.mesh.lease.v1` Secure Enclave key.
pub const DEFAULT_KEY_LABEL: &str = "dev.onix.mesh.lease.primary";

/// Explicit, deterministic input parameters for [`execute_aspen_lease_approve`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AspenLeaseApproveInput {
    pub request_id: String,
    pub requester_agent: String,
    pub origin_host: String,
    pub scopes: Vec<String>,
    pub requested_ttl_secs: u64,
    pub approved_ttl_secs: u64,
    pub reason: Option<String>,
    pub action_tier: ActionTier,
    pub now_epoch_secs: u64,
    pub expires_at_secs: Option<u64>,
    pub max_ttl_secs: u64,
    pub nonce_seq: u64,
    pub last_seen_nonce: u64,
    pub expected_host_tag: Option<u64>,
    pub signed_host_tag: Option<u64>,
    pub primary_shard: HardwareShardId,
    pub cosigner_slots: Vec<VerifiedSignatureSlot>,
    pub custody_policy: BiometricCustodyPolicy,
    pub key_label: String,
    pub seed: [u8; 32],
    pub biometric_gate: BiometricGateState,
}

/// Complete typed output returned by [`execute_aspen_lease_approve`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AspenLeaseApproveOutput {
    pub key_spec: AppleSecureEnclaveKeySpec,
    pub bundle: SignedLeaseBundle,
    pub signer_invocations: u64,
}

impl AspenLeaseApproveOutput {
    /// Lowercase hex encoding of the exact 128-byte `aspen_quorum_auth` wire descriptor.
    #[must_use]
    pub fn quorum_wire_hex(&self) -> String {
        bytes_to_lower_hex(&self.bundle.quorum_wire_bytes)
    }

    /// Lowercase hex encoding of the exact 32-byte `aspen_quorum_auth` audit record.
    #[must_use]
    pub fn audit_wire_hex(&self) -> String {
        let audit_bytes = self.bundle.quorum_audit.encode_wire();
        bytes_to_lower_hex(&audit_bytes)
    }

    /// Structured JSON payload emitted by `onix-darwin-ctl aspen-lease approve --json`.
    #[must_use]
    pub fn to_json(&self) -> Value {
        let req_id = &self.bundle.request_identity;
        let dec_id = &self.bundle.decision_identity;
        let att = &self.bundle.primary_attestation;
        let audit = self.bundle.quorum_audit;
        let host_tag = self.bundle.quorum_descriptor.expected_host_tag;

        json!({
            "ok": true,
            "fabric_port": ASPEN_FABRIC_PORT_LEASE_AUTHORITY,
            "request": self.bundle.request,
            "request_identity": {
                "algorithm": req_id.algorithm,
                "domain_context": req_id.domain_context,
                "canonical_len": req_id.canonical_bytes.len(),
                "canonical_hex": req_id.canonical_hex(),
                "content_ref": req_id.content_ref(),
                "signing_domain_ref": req_id.signing_domain_ref(),
                "signing_domain_digest_hex": req_id.domain_digest.to_hex(),
            },
            "decision": self.bundle.decision,
            "decision_identity": {
                "algorithm": dec_id.algorithm,
                "domain_context": dec_id.domain_context,
                "canonical_len": dec_id.canonical_bytes.len(),
                "canonical_hex": dec_id.canonical_hex(),
                "content_ref": dec_id.content_ref(),
                "signing_domain_ref": dec_id.signing_domain_ref(),
                "signing_domain_digest_hex": dec_id.domain_digest.to_hex(),
            },
            "key_spec": self.key_spec,
            "host_tag": host_tag,
            "host_tag_hex": format!("{host_tag:#018x}"),
            "primary_attestation": {
                "shard_id": att.shard_id,
                "custody_policy": att.custody_policy,
                "algorithm": att.algorithm,
                "public_key_fingerprint": att.public_key_fingerprint.to_content_ref(),
                "signing_domain_digest": att.signing_domain_digest.to_content_ref(),
                "signature_hex": bytes_to_lower_hex(&att.signature_bytes),
                "biometric_verified": att.biometric_verified,
            },
            "signer_invocations": self.signer_invocations,
            "quorum_wire_len": self.bundle.quorum_wire_bytes.len(),
            "quorum_wire_hex": self.quorum_wire_hex(),
            "quorum_descriptor": self.bundle.quorum_descriptor,
            "quorum_audit": {
                "decision": audit.decision,
                "decision_code": audit.decision.as_i64(),
                "distinct_shard_mask": audit.distinct_shard_mask,
                "distinct_count": audit.distinct_count,
                "approved_ttl_secs": audit.approved_ttl_secs,
                "audit_wire_len": ASPEN_QUORUM_AUDIT_LEN,
                "audit_wire_hex": self.audit_wire_hex(),
            },
        })
    }
}

/// Fail-closed error returned by [`execute_aspen_lease_approve`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AspenLeaseFailure {
    RequestValidation(PreservesLeaseError),
    Bridge {
        error: LeaseBridgeError,
        signer_invocations: u64,
    },
}

impl AspenLeaseFailure {
    /// Exact `aspen_quorum_auth` kernel decision code if the failure maps to a kernel check.
    #[must_use]
    pub fn quorum_decision_code(&self) -> Option<QuorumDecisionCode> {
        match self {
            Self::RequestValidation(_) => None,
            Self::Bridge { error, .. } => error.quorum_decision_code(),
        }
    }

    /// Number of hardware-signer invocations before failure (always `0` for pre-sign rejections).
    #[must_use]
    pub fn signer_invocations(&self) -> u64 {
        match self {
            Self::RequestValidation(_) => 0,
            Self::Bridge {
                signer_invocations, ..
            } => *signer_invocations,
        }
    }

    /// Structured fail-closed JSON representation.
    #[must_use]
    pub fn to_json(&self) -> Value {
        let (kind, message) = match self {
            Self::RequestValidation(err) => ("request_validation", err.to_string()),
            Self::Bridge { error, .. } => ("lease_bridge", error.to_string()),
        };
        let decision = self.quorum_decision_code();
        json!({
            "ok": false,
            "error_kind": kind,
            "error": message,
            "quorum_decision": decision,
            "quorum_decision_code": decision.map(QuorumDecisionCode::as_i64),
            "signer_invocations": self.signer_invocations(),
        })
    }
}

impl std::fmt::Display for AspenLeaseFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::RequestValidation(err) => write!(f, "{err}"),
            Self::Bridge { error, .. } => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for AspenLeaseFailure {}

/// Pure, deterministic approval bridge executing `onix_darwin_aspen_lease::approve_and_build_quorum_bundle`.
pub fn execute_aspen_lease_approve(
    input: &AspenLeaseApproveInput,
) -> Result<AspenLeaseApproveOutput, AspenLeaseFailure> {
    let request = UcanLeaseRequest::new(
        input.request_id.clone(),
        input.requester_agent.clone(),
        input.origin_host.clone(),
        input.scopes.clone(),
        input.requested_ttl_secs,
        input.reason.clone(),
    )
    .map_err(AspenLeaseFailure::RequestValidation)?;

    let derived_host_tag =
        host_tag_from_hostname(&request.origin_host).map_err(|err| AspenLeaseFailure::Bridge {
            error: LeaseBridgeError::Wire(err),
            signer_invocations: 0,
        })?;

    let expected_host_tag = input.expected_host_tag.unwrap_or(derived_host_tag);
    let signed_host_tag = input.signed_host_tag.unwrap_or(derived_host_tag);

    let params = LeaseApprovalParams {
        action_tier: input.action_tier,
        now_epoch_secs: input.now_epoch_secs,
        expires_at_secs: input.expires_at_secs,
        approved_ttl_secs: input.approved_ttl_secs,
        max_ttl_secs: input.max_ttl_secs,
        nonce_seq: input.nonce_seq,
        last_seen_nonce: input.last_seen_nonce,
        expected_host_tag,
        signed_host_tag,
        additional_verified_shards: input.cosigner_slots.clone(),
        approver_device_label: None,
    };

    let key_spec = AppleSecureEnclaveKeySpec::new(
        input.key_label.clone(),
        ASPEN_FABRIC_PORT_LEASE_AUTHORITY,
        input.custody_policy,
        input.primary_shard,
    );
    let signer = SoftwareSecureEnclaveSigner::new(
        input.seed,
        key_spec.clone(),
        input.biometric_gate.clone(),
    );

    let bundle = approve_and_build_quorum_bundle(&signer, &request, &params).map_err(|error| {
        AspenLeaseFailure::Bridge {
            error,
            signer_invocations: signer.sign_invocations(),
        }
    })?;

    Ok(AspenLeaseApproveOutput {
        key_spec,
        bundle,
        signer_invocations: signer.sign_invocations(),
    })
}

/// Evaluate a hex-encoded `aspen_quorum_auth` wire descriptor fail-closed.
pub fn verify_quorum_wire_hex(wire_hex: &str) -> Result<AspenQuorumAuditRecord, String> {
    let raw = decode_hex_bytes(wire_hex)?;
    Ok(evaluate_aspen_quorum_auth(&raw))
}

/// Format an [`AspenQuorumAuditRecord`] as structured JSON.
#[must_use]
pub fn quorum_audit_to_json(audit: AspenQuorumAuditRecord, input_len: usize) -> Value {
    let audit_bytes = audit.encode_wire();
    json!({
        "ok": audit.decision == QuorumDecisionCode::Allow,
        "input_wire_len": input_len,
        "expected_wire_len": ASPEN_QUORUM_REQ_LEN,
        "decision": audit.decision,
        "decision_code": audit.decision.as_i64(),
        "distinct_shard_mask": audit.distinct_shard_mask,
        "distinct_count": audit.distinct_count,
        "approved_ttl_secs": audit.approved_ttl_secs,
        "audit_wire_len": ASPEN_QUORUM_AUDIT_LEN,
        "audit_wire_hex": bytes_to_lower_hex(&audit_bytes),
    })
}

/// Parse an [`ActionTier`] CLI token (`continuity`/`lease-approval`/`root-critical` or `0`/`1`/`2`).
pub fn parse_action_tier(raw: &str) -> Result<ActionTier, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "0" | "continuity" | "tier0" => Ok(ActionTier::Continuity),
        "1" | "lease-approval" | "lease_approval" | "tier1" => Ok(ActionTier::LeaseApproval),
        "2" | "root-critical" | "root_critical" | "tier2" => Ok(ActionTier::RootCritical),
        _ => Err(format!(
            "invalid --tier '{raw}': expected continuity|lease-approval|root-critical|0|1|2"
        )),
    }
}

/// Parse a [`HardwareShardId`] CLI token.
pub fn parse_hardware_shard(raw: &str) -> Result<HardwareShardId, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "0" | "iphone-se" | "iphone_se" | "iphone-secure-enclave" => {
            Ok(HardwareShardId::IphoneSecureEnclave)
        }
        "1" | "mac-pro-se" | "mac_pro_se" | "mac-pro-secure-enclave" => {
            Ok(HardwareShardId::MacProSecureEnclave)
        }
        "2" | "yubikey" | "yubikey-fido2" | "yubikey_fido2" => Ok(HardwareShardId::YubiKeyFido2),
        "3" | "offline-metal" | "offline_metal" => Ok(HardwareShardId::OfflineMetal),
        _ => Err(format!(
            "invalid shard '{raw}': expected iphone-se|mac-pro-se|yubikey|offline-metal|0|1|2|3"
        )),
    }
}

/// Parse a [`BiometricCustodyPolicy`] CLI token.
pub fn parse_custody_policy(raw: &str) -> Result<BiometricCustodyPolicy, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "biometry-current-set" | "biometry_current_set" | "ksecaccesscontrolbiometrycurrentset" => {
            Ok(BiometricCustodyPolicy::BiometryCurrentSet)
        }
        "user-presence" | "user_presence" | "ksecaccesscontroluserpresence" => {
            Ok(BiometricCustodyPolicy::UserPresence)
        }
        _ => Err(format!(
            "invalid --custody-policy '{raw}': expected biometry-current-set|user-presence"
        )),
    }
}

fn parse_u64_dec_or_hex(raw: &str, flag: &str) -> Result<u64, String> {
    let trimmed = raw.trim();
    if let Some(hex) = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
    {
        u64::from_str_radix(hex, 16)
            .map_err(|_| format!("argument {flag}: invalid hex u64 value '{raw}'"))
    } else {
        trimmed
            .parse::<u64>()
            .map_err(|_| format!("argument {flag}: invalid u64 value '{raw}'"))
    }
}

fn decode_hex_bytes(raw: &str) -> Result<Vec<u8>, String> {
    let trimmed = raw
        .trim()
        .strip_prefix("0x")
        .or_else(|| raw.trim().strip_prefix("0X"))
        .unwrap_or_else(|| raw.trim());
    if !trimmed.len().is_multiple_of(2) {
        return Err(format!(
            "invalid hex string: odd length ({} chars)",
            trimmed.len()
        ));
    }
    let bytes = trimmed.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.chunks_exact(2) {
        let hi = decode_hex_nibble(pair[0])?;
        let lo = decode_hex_nibble(pair[1])?;
        out.push((hi << 4) | lo);
    }
    Ok(out)
}

fn decode_hex_nibble(b: u8) -> Result<u8, String> {
    match b {
        b'0'..=b'9' => Ok(b - b'0'),
        b'a'..=b'f' => Ok(b - b'a' + 10),
        b'A'..=b'F' => Ok(b - b'A' + 10),
        _ => Err(format!("invalid hex digit '{}'", b as char)),
    }
}

fn parse_seed_hex(raw: &str) -> Result<[u8; 32], String> {
    let bytes = decode_hex_bytes(raw)?;
    if bytes.len() != 32 {
        return Err(format!(
            "argument --seed-hex: expected 32 bytes (64 hex chars), got {} bytes",
            bytes.len()
        ));
    }
    let mut seed = [0u8; 32];
    seed.copy_from_slice(&bytes);
    Ok(seed)
}

fn current_unix_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(1_760_000_000)
}

fn split_flag_value(arg: &str) -> (&str, Option<&str>) {
    if let Some((flag, val)) = arg.split_once('=') {
        (flag, Some(val))
    } else {
        (arg, None)
    }
}

fn next_value(
    args: &[String],
    idx: &mut usize,
    inline: Option<&str>,
    flag: &str,
) -> Result<String, String> {
    if let Some(v) = inline {
        return Ok(v.to_string());
    }
    if *idx + 1 >= args.len() {
        return Err(format!("argument {flag}: expected one argument"));
    }
    *idx += 1;
    Ok(args[*idx].clone())
}

/// CLI entrypoint for `onix-darwin-ctl aspen-lease ...`.
pub fn cmd_aspen_lease(args: &[String]) -> i32 {
    let Some(sub) = args.first().map(String::as_str) else {
        eprintln!("{ASPEN_LEASE_HELP}");
        return 2;
    };
    match sub {
        "-h" | "--help" => {
            println!("{ASPEN_LEASE_HELP}");
            0
        }
        "approve" => cmd_aspen_lease_approve(&args[1..]),
        "verify" => cmd_aspen_lease_verify(&args[1..]),
        "key-spec" => cmd_aspen_lease_key_spec(&args[1..]),
        other => {
            eprintln!("onix-darwin-ctl aspen-lease: error: invalid subcommand '{other}'");
            2
        }
    }
}

fn cmd_aspen_lease_approve(args: &[String]) -> i32 {
    let mut request_id: Option<String> = None;
    let mut agent: Option<String> = None;
    let mut host: Option<String> = None;
    let mut scopes: Vec<String> = Vec::new();
    let mut req_ttl: Option<u64> = None;
    let mut approved_ttl: Option<u64> = None;
    let mut reason: Option<String> = None;
    let mut action_tier = ActionTier::LeaseApproval;
    let mut now_epoch: Option<u64> = None;
    let mut expires_at: Option<u64> = None;
    let mut max_ttl = DEFAULT_MAX_UCAN_LEASE_TTL_SECS;
    let mut nonce_seq: u64 = 1;
    let mut last_seen_nonce: u64 = 0;
    let mut expected_host_tag: Option<u64> = None;
    let mut signed_host_tag: Option<u64> = None;
    let mut primary_shard = HardwareShardId::IphoneSecureEnclave;
    let mut cosigner_slots: Vec<VerifiedSignatureSlot> = Vec::new();
    let mut custody_policy = BiometricCustodyPolicy::BiometryCurrentSet;
    let mut key_label = DEFAULT_KEY_LABEL.to_string();
    let mut seed = DEFAULT_SOFTWARE_SE_SEED;
    let mut biometric_gate = BiometricGateState::Verified;
    let mut as_json = false;

    let mut i = 0;
    while i < args.len() {
        let (flag, inline) = split_flag_value(&args[i]);
        let res: Result<(), String> = match flag {
            "-h" | "--help" => {
                println!("{APPROVE_HELP}");
                return 0;
            }
            "--request-id" => next_value(args, &mut i, inline, flag).map(|v| request_id = Some(v)),
            "--agent" => next_value(args, &mut i, inline, flag).map(|v| agent = Some(v)),
            "--host" => next_value(args, &mut i, inline, flag).map(|v| host = Some(v)),
            "--scope" => next_value(args, &mut i, inline, flag).map(|v| scopes.push(v)),
            "--req-ttl" => next_value(args, &mut i, inline, flag)
                .and_then(|v| parse_u64_dec_or_hex(&v, flag))
                .map(|v| req_ttl = Some(v)),
            "--approved-ttl" => next_value(args, &mut i, inline, flag)
                .and_then(|v| parse_u64_dec_or_hex(&v, flag))
                .map(|v| approved_ttl = Some(v)),
            "--reason" => next_value(args, &mut i, inline, flag).map(|v| reason = Some(v)),
            "--tier" => next_value(args, &mut i, inline, flag)
                .and_then(|v| parse_action_tier(&v))
                .map(|v| action_tier = v),
            "--now-epoch" => next_value(args, &mut i, inline, flag)
                .and_then(|v| parse_u64_dec_or_hex(&v, flag))
                .map(|v| now_epoch = Some(v)),
            "--expires-at" => next_value(args, &mut i, inline, flag)
                .and_then(|v| parse_u64_dec_or_hex(&v, flag))
                .map(|v| expires_at = Some(v)),
            "--max-ttl" => next_value(args, &mut i, inline, flag)
                .and_then(|v| parse_u64_dec_or_hex(&v, flag))
                .map(|v| max_ttl = v),
            "--nonce" => next_value(args, &mut i, inline, flag)
                .and_then(|v| parse_u64_dec_or_hex(&v, flag))
                .map(|v| nonce_seq = v),
            "--last-seen-nonce" => next_value(args, &mut i, inline, flag)
                .and_then(|v| parse_u64_dec_or_hex(&v, flag))
                .map(|v| last_seen_nonce = v),
            "--expected-host-tag" => next_value(args, &mut i, inline, flag)
                .and_then(|v| parse_u64_dec_or_hex(&v, flag))
                .map(|v| expected_host_tag = Some(v)),
            "--signed-host-tag" => next_value(args, &mut i, inline, flag)
                .and_then(|v| parse_u64_dec_or_hex(&v, flag))
                .map(|v| signed_host_tag = Some(v)),
            "--primary-shard" => next_value(args, &mut i, inline, flag)
                .and_then(|v| parse_hardware_shard(&v))
                .map(|v| primary_shard = v),
            "--cosigner-shard" => next_value(args, &mut i, inline, flag)
                .and_then(|v| parse_hardware_shard(&v))
                .map(|shard| cosigner_slots.push(VerifiedSignatureSlot::verified(shard))),
            "--unverified-cosigner-shard" => next_value(args, &mut i, inline, flag)
                .and_then(|v| parse_hardware_shard(&v))
                .map(|shard| cosigner_slots.push(VerifiedSignatureSlot::unverified(shard))),
            "--custody-policy" => next_value(args, &mut i, inline, flag)
                .and_then(|v| parse_custody_policy(&v))
                .map(|v| custody_policy = v),
            "--key-label" => next_value(args, &mut i, inline, flag).map(|v| key_label = v),
            "--seed-hex" => next_value(args, &mut i, inline, flag)
                .and_then(|v| parse_seed_hex(&v))
                .map(|v| seed = v),
            "--deny-biometric" => next_value(args, &mut i, inline, flag)
                .map(|v| biometric_gate = BiometricGateState::Denied(v)),
            "--json" => {
                as_json = true;
                Ok(())
            }
            other => Err(format!("unrecognized argument: {other}")),
        };
        if let Err(err) = res {
            eprintln!("onix-darwin-ctl aspen-lease approve: error: {err}");
            return 2;
        }
        i += 1;
    }

    let missing: Vec<&str> = [
        request_id.is_none().then_some("--request-id"),
        agent.is_none().then_some("--agent"),
        host.is_none().then_some("--host"),
        scopes.is_empty().then_some("--scope"),
        req_ttl.is_none().then_some("--req-ttl"),
        approved_ttl.is_none().then_some("--approved-ttl"),
    ]
    .into_iter()
    .flatten()
    .collect();
    if !missing.is_empty() {
        eprintln!(
            "onix-darwin-ctl aspen-lease approve: error: missing required arguments: {}",
            missing.join(", ")
        );
        return 2;
    }

    let input = AspenLeaseApproveInput {
        request_id: request_id.unwrap_or_default(),
        requester_agent: agent.unwrap_or_default(),
        origin_host: host.unwrap_or_default(),
        scopes,
        requested_ttl_secs: req_ttl.unwrap_or(0),
        approved_ttl_secs: approved_ttl.unwrap_or(0),
        reason,
        action_tier,
        now_epoch_secs: now_epoch.unwrap_or_else(current_unix_epoch_secs),
        expires_at_secs: expires_at,
        max_ttl_secs: max_ttl,
        nonce_seq,
        last_seen_nonce,
        expected_host_tag,
        signed_host_tag,
        primary_shard,
        cosigner_slots,
        custody_policy,
        key_label,
        seed,
        biometric_gate,
    };

    match execute_aspen_lease_approve(&input) {
        Ok(output) => {
            if as_json {
                if let Ok(s) = serde_json::to_string_pretty(&output.to_json()) {
                    println!("{s}");
                }
            } else {
                println!(
                    "aspen-lease ALLOW: request_id={} canonical_len={} signing_domain_ref={} host_tag={:#018x} quorum_wire_hex={}",
                    output.bundle.request.request_id,
                    output.bundle.request_identity.canonical_bytes.len(),
                    output.bundle.request_identity.signing_domain_ref(),
                    output.bundle.quorum_descriptor.expected_host_tag,
                    output.quorum_wire_hex()
                );
            }
            0
        }
        Err(failure) => {
            if as_json {
                if let Ok(s) = serde_json::to_string_pretty(&failure.to_json()) {
                    println!("{s}");
                }
            } else {
                eprintln!("onix-darwin-ctl aspen-lease approve: denied: {failure}");
            }
            1
        }
    }
}

fn cmd_aspen_lease_verify(args: &[String]) -> i32 {
    let mut wire_hex: Option<String> = None;
    let mut as_json = false;
    let mut i = 0;
    while i < args.len() {
        let (flag, inline) = split_flag_value(&args[i]);
        let res: Result<(), String> = match flag {
            "-h" | "--help" => {
                println!("{VERIFY_HELP}");
                return 0;
            }
            "--wire-hex" => next_value(args, &mut i, inline, flag).map(|v| wire_hex = Some(v)),
            "--json" => {
                as_json = true;
                Ok(())
            }
            other => Err(format!("unrecognized argument: {other}")),
        };
        if let Err(err) = res {
            eprintln!("onix-darwin-ctl aspen-lease verify: error: {err}");
            return 2;
        }
        i += 1;
    }

    let Some(hex_str) = wire_hex else {
        eprintln!(
            "onix-darwin-ctl aspen-lease verify: error: missing required argument --wire-hex"
        );
        return 2;
    };

    match decode_hex_bytes(&hex_str) {
        Ok(raw) => {
            let audit = evaluate_aspen_quorum_auth(&raw);
            let payload = quorum_audit_to_json(audit, raw.len());
            if as_json {
                if let Ok(s) = serde_json::to_string_pretty(&payload) {
                    println!("{s}");
                }
            } else {
                println!(
                    "aspen-lease verify: decision={:?} ({}) distinct_shards={} mask={:#x} approved_ttl={}s",
                    audit.decision,
                    audit.decision.as_i64(),
                    audit.distinct_count,
                    audit.distinct_shard_mask,
                    audit.approved_ttl_secs
                );
            }
            if audit.decision == QuorumDecisionCode::Allow {
                0
            } else {
                1
            }
        }
        Err(err) => {
            if as_json {
                let payload = json!({
                    "ok": false,
                    "error_kind": "hex_decode",
                    "error": err,
                });
                if let Ok(s) = serde_json::to_string_pretty(&payload) {
                    println!("{s}");
                }
            } else {
                eprintln!("onix-darwin-ctl aspen-lease verify: error: {err}");
            }
            2
        }
    }
}

fn cmd_aspen_lease_key_spec(args: &[String]) -> i32 {
    let mut shard = HardwareShardId::IphoneSecureEnclave;
    let mut custody_policy = BiometricCustodyPolicy::BiometryCurrentSet;
    let mut key_label = DEFAULT_KEY_LABEL.to_string();
    let mut as_json = false;

    let mut i = 0;
    while i < args.len() {
        let (flag, inline) = split_flag_value(&args[i]);
        let res: Result<(), String> = match flag {
            "-h" | "--help" => {
                println!("{KEY_SPEC_HELP}");
                return 0;
            }
            "--shard" => next_value(args, &mut i, inline, flag)
                .and_then(|v| parse_hardware_shard(&v))
                .map(|v| shard = v),
            "--custody-policy" => next_value(args, &mut i, inline, flag)
                .and_then(|v| parse_custody_policy(&v))
                .map(|v| custody_policy = v),
            "--key-label" => next_value(args, &mut i, inline, flag).map(|v| key_label = v),
            "--json" => {
                as_json = true;
                Ok(())
            }
            other => Err(format!("unrecognized argument: {other}")),
        };
        if let Err(err) = res {
            eprintln!("onix-darwin-ctl aspen-lease key-spec: error: {err}");
            return 2;
        }
        i += 1;
    }

    let spec = AppleSecureEnclaveKeySpec::new(
        key_label,
        ASPEN_FABRIC_PORT_LEASE_AUTHORITY,
        custody_policy,
        shard,
    );
    if !spec.is_valid_secure_enclave_spec() {
        let err_msg = "invalid Apple Secure Enclave key specification (empty label or invalid Security.framework attributes)";
        if as_json {
            let payload = json!({
                "ok": false,
                "error_kind": "invalid_key_spec",
                "error": err_msg,
            });
            if let Ok(s) = serde_json::to_string_pretty(&payload) {
                println!("{s}");
            }
        } else {
            eprintln!("onix-darwin-ctl aspen-lease key-spec: error: {err_msg}");
        }
        return 1;
    }

    if as_json {
        let payload = json!({
            "ok": true,
            "key_spec": spec,
        });
        if let Ok(s) = serde_json::to_string_pretty(&payload) {
            println!("{s}");
        }
    } else {
        println!(
            "AppleSecureEnclaveKeySpec: label={} tag={} token={} key_type={} bits={} access_control={} alg={} shard={:?}",
            spec.key_label,
            spec.application_tag,
            spec.sec_attr_token_id,
            spec.sec_attr_key_type,
            spec.key_size_bits,
            spec.sec_access_control_flag,
            spec.sec_key_algorithm,
            spec.shard_id,
        );
    }
    0
}
