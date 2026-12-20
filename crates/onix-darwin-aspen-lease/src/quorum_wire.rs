//! Exact 128-byte wire descriptor & 32-byte audit codec for the Noble SSA
//! `kernels/fleet/aspen_quorum_auth.nssa` fleet TCB kernel.
//!
//! Layout (`%req`, 128 bytes, little-endian):
//! - `[0..8)    u64 action_tier`        (`0=CONTINUITY, 1=LEASE_APPROVAL, 2=ROOT_CRITICAL`)
//! - `[8..16)   u64 now_epoch_secs`
//! - `[16..24)  u64 expires_at_secs`
//! - `[24..32)  u64 requested_ttl_secs`
//! - `[32..40)  u64 approved_ttl_secs`
//! - `[40..48)  u64 max_ttl_secs`
//! - `[48..56)  u64 nonce_seq`
//! - `[56..64)  u64 last_seen_nonce`
//! - `[64..72)  u64 expected_host_tag`
//! - `[72..80)  u64 signed_host_tag`
//! - `[80..88)  u64 sig_count`          (`1..=4`)
//! - `[88..120) 4x8B verified-signature slots` (`u32 shard_id` LE, `u32 sig_verified_flag` LE)
//! - `[120..128) u64 reserved_zero`     (must equal `0`)

use serde::{Deserialize, Serialize};

use crate::blake3_ref::blake3_derive_key;

/// Exact byte length of `%req` consumed by `kernels/fleet/aspen_quorum_auth.nssa`.
pub const ASPEN_QUORUM_REQ_LEN: usize = 128;

/// Exact byte length of `%audit` written by `kernels/fleet/aspen_quorum_auth.nssa`.
pub const ASPEN_QUORUM_AUDIT_LEN: usize = 32;

/// Hard maximum lease TTL ceiling enforced by `aspen_quorum_auth.nssa` (24 hours).
pub const ASPEN_QUORUM_MAX_TTL_SECS: u64 = 86_400;

/// Maximum number of signature slots encoded in `[88..120)`.
pub const ASPEN_QUORUM_MAX_SLOTS: usize = 4;

/// Domain-separation context for deriving 64-bit host binding tags
/// (exact wire match with `onix-mesh-aspen::DOMAIN_HOST_TAG_V1`).
pub const DOMAIN_ASPEN_HOST_TAG_V1: &str = "onix.mesh.aspen.host-tag.v1";

/// Action tier enforced by `aspen_quorum_auth.nssa`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(u64)]
pub enum ActionTier {
    /// Tier 0 (`CONTINUITY`): requires iPhone Secure Enclave primary (`shard 0`).
    Continuity = 0,
    /// Tier 1 (`LEASE_APPROVAL`): requires iPhone Secure Enclave (`shard 0`) OR YubiKey FIDO2 (`shard 2`).
    LeaseApproval = 1,
    /// Tier 2 (`ROOT_CRITICAL`): requires `>= 2` distinct verified hardware shards (2-of-4 quorum).
    RootCritical = 2,
}

impl ActionTier {
    /// Convert to wire `u64`.
    #[must_use]
    pub const fn as_u64(self) -> u64 {
        self as u64
    }

    /// Parse from wire `u64`, failing closed on unknown tiers.
    #[must_use]
    pub const fn from_u64(raw: u64) -> Option<Self> {
        match raw {
            0 => Some(Self::Continuity),
            1 => Some(Self::LeaseApproval),
            2 => Some(Self::RootCritical),
            _ => None,
        }
    }
}

/// Hardware custody shard IDs recognized by `aspen_quorum_auth.nssa`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[repr(u32)]
pub enum HardwareShardId {
    /// Shard 0: iPhone Apple Secure Enclave (Face ID primary approver).
    IphoneSecureEnclave = 0,
    /// Shard 1: Mac Pro Apple Secure Enclave (Touch ID / workstation co-signer).
    MacProSecureEnclave = 1,
    /// Shard 2: YubiKey FIDO2 hardware security key.
    YubiKeyFido2 = 2,
    /// Shard 3: Offline Metal cold-custody hardware shard.
    OfflineMetal = 3,
}

impl HardwareShardId {
    /// Exhaustive list of all four fleet hardware shards.
    pub const ALL: [Self; 4] = [
        Self::IphoneSecureEnclave,
        Self::MacProSecureEnclave,
        Self::YubiKeyFido2,
        Self::OfflineMetal,
    ];

    /// Wire `u32` identifier (`0..=3`).
    #[must_use]
    pub const fn as_u32(self) -> u32 {
        self as u32
    }

    /// 4-bit shard mask (`1u64 << shard_id`).
    #[must_use]
    pub const fn mask_bit(self) -> u64 {
        1u64 << (self as u32)
    }

    /// Parse from wire `u32`, failing closed on unknown shard IDs (`> 3`).
    #[must_use]
    pub const fn from_u32(raw: u32) -> Option<Self> {
        match raw {
            0 => Some(Self::IphoneSecureEnclave),
            1 => Some(Self::MacProSecureEnclave),
            2 => Some(Self::YubiKeyFido2),
            3 => Some(Self::OfflineMetal),
            _ => None,
        }
    }

    /// Human-readable canonical device label used in audit receipts.
    #[must_use]
    pub const fn canonical_label(self) -> &'static str {
        match self {
            Self::IphoneSecureEnclave => "iphone-secure-enclave",
            Self::MacProSecureEnclave => "mac-pro-secure-enclave",
            Self::YubiKeyFido2 => "yubikey-fido2",
            Self::OfflineMetal => "offline-metal",
        }
    }
}

/// One 8-byte verified-signature slot in `[88..120)` of `%req`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifiedSignatureSlot {
    pub shard_id: HardwareShardId,
    pub sig_verified: bool,
}

impl VerifiedSignatureSlot {
    /// Construct a verified hardware-shard slot (`sig_verified = true`).
    #[must_use]
    pub const fn verified(shard_id: HardwareShardId) -> Self {
        Self {
            shard_id,
            sig_verified: true,
        }
    }

    /// Construct an unverified hardware-shard slot (`sig_verified = false`).
    #[must_use]
    pub const fn unverified(shard_id: HardwareShardId) -> Self {
        Self {
            shard_id,
            sig_verified: false,
        }
    }

    /// Encode into the exact 8-byte little-endian slot layout.
    #[must_use]
    pub fn to_wire_bytes(self) -> [u8; 8] {
        let mut out = [0u8; 8];
        out[0..4].copy_from_slice(&self.shard_id.as_u32().to_le_bytes());
        let flag: u32 = u32::from(self.sig_verified);
        out[4..8].copy_from_slice(&flag.to_le_bytes());
        out
    }
}

/// Exact decision codes returned by `kernels/fleet/aspen_quorum_auth.nssa`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(i64)]
pub enum QuorumDecisionCode {
    Allow = 0,
    BadLen = -1,
    BadTier = -2,
    ExpiredOrTtlOverflow = -3,
    TtlEscalation = -4,
    ReplayNonce = -5,
    HostMismatch = -6,
    BadSigCount = -7,
    UnverifiedSig = -8,
    UnknownShard = -9,
    DuplicateShard = -10,
    IphoneSeRequired = -11,
    ApproverNotAuthorized = -12,
    QuorumNotMet = -13,
    NonzeroReserved = -14,
}

impl QuorumDecisionCode {
    /// Wire `i64` decision value.
    #[must_use]
    pub const fn as_i64(self) -> i64 {
        self as i64
    }

    /// Parse from wire `i64`.
    #[must_use]
    pub const fn from_i64(code: i64) -> Option<Self> {
        match code {
            0 => Some(Self::Allow),
            -1 => Some(Self::BadLen),
            -2 => Some(Self::BadTier),
            -3 => Some(Self::ExpiredOrTtlOverflow),
            -4 => Some(Self::TtlEscalation),
            -5 => Some(Self::ReplayNonce),
            -6 => Some(Self::HostMismatch),
            -7 => Some(Self::BadSigCount),
            -8 => Some(Self::UnverifiedSig),
            -9 => Some(Self::UnknownShard),
            -10 => Some(Self::DuplicateShard),
            -11 => Some(Self::IphoneSeRequired),
            -12 => Some(Self::ApproverNotAuthorized),
            -13 => Some(Self::QuorumNotMet),
            -14 => Some(Self::NonzeroReserved),
            _ => None,
        }
    }
}

/// Wire decoding errors for [`AspenQuorumRequestDescriptor`] and [`AspenQuorumAuditRecord`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QuorumWireError {
    InvalidLength { expected: usize, actual: usize },
    InvalidActionTier(u64),
    InvalidSigCount(u64),
    InvalidShardId { slot: usize, raw: u32 },
    InvalidVerifiedFlag { slot: usize, raw: u32 },
    NonzeroReserved(u64),
    UnknownDecisionCode(i64),
    EmptyHostname,
}

impl std::fmt::Display for QuorumWireError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidLength { expected, actual } => {
                write!(f, "invalid wire length: expected {expected}, got {actual}")
            }
            Self::InvalidActionTier(tier) => write!(f, "invalid action tier: {tier}"),
            Self::InvalidSigCount(count) => {
                write!(f, "invalid sig_count: {count} (expected 1..=4)")
            }
            Self::InvalidShardId { slot, raw } => {
                write!(f, "invalid shard_id {raw} in signature slot {slot}")
            }
            Self::InvalidVerifiedFlag { slot, raw } => {
                write!(
                    f,
                    "invalid sig_verified_flag {raw} in signature slot {slot}"
                )
            }
            Self::NonzeroReserved(val) => write!(f, "reserved_zero must be 0, got {val:#x}"),
            Self::UnknownDecisionCode(code) => write!(f, "unknown quorum decision code: {code}"),
            Self::EmptyHostname => write!(f, "hostname for host_tag derivation must be non-empty"),
        }
    }
}

impl std::error::Error for QuorumWireError {}

/// Derive a deterministic non-zero 64-bit host binding tag from a hostname.
pub fn host_tag_from_hostname(hostname: &str) -> Result<u64, QuorumWireError> {
    if hostname.trim().is_empty() {
        return Err(QuorumWireError::EmptyHostname);
    }
    let digest = blake3_derive_key(DOMAIN_ASPEN_HOST_TAG_V1, hostname.as_bytes());
    let bytes = digest.as_bytes();
    let raw = u64::from_le_bytes([
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
    ]);
    Ok(if raw == 0 { 1 } else { raw })
}

/// Typed representation of the exact 128-byte `%req` wire descriptor consumed by
/// `kernels/fleet/aspen_quorum_auth.nssa`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AspenQuorumRequestDescriptor {
    pub action_tier: ActionTier,
    pub now_epoch_secs: u64,
    pub expires_at_secs: u64,
    pub requested_ttl_secs: u64,
    pub approved_ttl_secs: u64,
    pub max_ttl_secs: u64,
    pub nonce_seq: u64,
    pub last_seen_nonce: u64,
    pub expected_host_tag: u64,
    pub signed_host_tag: u64,
    pub sig_count: u8,
    pub slots: [Option<VerifiedSignatureSlot>; ASPEN_QUORUM_MAX_SLOTS],
    pub reserved_zero: u64,
}

impl AspenQuorumRequestDescriptor {
    /// Encode into the exact 128-byte little-endian `%req` wire buffer.
    #[must_use]
    pub fn encode_wire(&self) -> [u8; ASPEN_QUORUM_REQ_LEN] {
        let mut out = [0u8; ASPEN_QUORUM_REQ_LEN];
        write_u64_le(&mut out, 0, self.action_tier.as_u64());
        write_u64_le(&mut out, 8, self.now_epoch_secs);
        write_u64_le(&mut out, 16, self.expires_at_secs);
        write_u64_le(&mut out, 24, self.requested_ttl_secs);
        write_u64_le(&mut out, 32, self.approved_ttl_secs);
        write_u64_le(&mut out, 40, self.max_ttl_secs);
        write_u64_le(&mut out, 48, self.nonce_seq);
        write_u64_le(&mut out, 56, self.last_seen_nonce);
        write_u64_le(&mut out, 64, self.expected_host_tag);
        write_u64_le(&mut out, 72, self.signed_host_tag);
        write_u64_le(&mut out, 80, u64::from(self.sig_count));
        for (idx, maybe_slot) in self.slots.iter().enumerate() {
            if let Some(slot) = maybe_slot {
                let off = 88 + idx * 8;
                out[off..off + 8].copy_from_slice(&slot.to_wire_bytes());
            }
        }
        write_u64_le(&mut out, 120, self.reserved_zero);
        out
    }

    /// Decode a 128-byte little-endian `%req` wire buffer into a typed descriptor.
    pub fn decode_wire(bytes: &[u8]) -> Result<Self, QuorumWireError> {
        if bytes.len() != ASPEN_QUORUM_REQ_LEN {
            return Err(QuorumWireError::InvalidLength {
                expected: ASPEN_QUORUM_REQ_LEN,
                actual: bytes.len(),
            });
        }
        let raw_tier = read_u64_le(bytes, 0);
        let action_tier =
            ActionTier::from_u64(raw_tier).ok_or(QuorumWireError::InvalidActionTier(raw_tier))?;
        let now_epoch_secs = read_u64_le(bytes, 8);
        let expires_at_secs = read_u64_le(bytes, 16);
        let requested_ttl_secs = read_u64_le(bytes, 24);
        let approved_ttl_secs = read_u64_le(bytes, 32);
        let max_ttl_secs = read_u64_le(bytes, 40);
        let nonce_seq = read_u64_le(bytes, 48);
        let last_seen_nonce = read_u64_le(bytes, 56);
        let expected_host_tag = read_u64_le(bytes, 64);
        let signed_host_tag = read_u64_le(bytes, 72);
        let raw_sig_count = read_u64_le(bytes, 80);
        if raw_sig_count == 0 || raw_sig_count > ASPEN_QUORUM_MAX_SLOTS as u64 {
            return Err(QuorumWireError::InvalidSigCount(raw_sig_count));
        }
        let sig_count = raw_sig_count as u8;
        let mut slots = [None; ASPEN_QUORUM_MAX_SLOTS];
        for (idx, slot_out) in slots.iter_mut().enumerate().take(usize::from(sig_count)) {
            let off = 88 + idx * 8;
            let raw_shard = read_u32_le(bytes, off);
            let raw_flag = read_u32_le(bytes, off + 4);
            let shard_id =
                HardwareShardId::from_u32(raw_shard).ok_or(QuorumWireError::InvalidShardId {
                    slot: idx,
                    raw: raw_shard,
                })?;
            let sig_verified = match raw_flag {
                0 => false,
                1 => true,
                _ => {
                    return Err(QuorumWireError::InvalidVerifiedFlag {
                        slot: idx,
                        raw: raw_flag,
                    });
                }
            };
            *slot_out = Some(VerifiedSignatureSlot {
                shard_id,
                sig_verified,
            });
        }
        let reserved_zero = read_u64_le(bytes, 120);
        if reserved_zero != 0 {
            return Err(QuorumWireError::NonzeroReserved(reserved_zero));
        }
        Ok(Self {
            action_tier,
            now_epoch_secs,
            expires_at_secs,
            requested_ttl_secs,
            approved_ttl_secs,
            max_ttl_secs,
            nonce_seq,
            last_seen_nonce,
            expected_host_tag,
            signed_host_tag,
            sig_count,
            slots,
            reserved_zero,
        })
    }
}

/// Structured 32-byte audit output written by `kernels/fleet/aspen_quorum_auth.nssa`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AspenQuorumAuditRecord {
    pub decision: QuorumDecisionCode,
    pub distinct_shard_mask: u64,
    pub distinct_count: u64,
    pub approved_ttl_secs: u64,
}

impl AspenQuorumAuditRecord {
    /// Encode into the exact 32-byte little-endian `%audit` layout.
    #[must_use]
    pub fn encode_wire(&self) -> [u8; ASPEN_QUORUM_AUDIT_LEN] {
        let mut out = [0u8; ASPEN_QUORUM_AUDIT_LEN];
        out[0..8].copy_from_slice(&self.decision.as_i64().to_le_bytes());
        out[8..16].copy_from_slice(&self.distinct_shard_mask.to_le_bytes());
        out[16..24].copy_from_slice(&self.distinct_count.to_le_bytes());
        out[24..32].copy_from_slice(&self.approved_ttl_secs.to_le_bytes());
        out
    }

    /// Decode a 32-byte little-endian `%audit` wire buffer.
    pub fn decode_wire(bytes: &[u8]) -> Result<Self, QuorumWireError> {
        if bytes.len() != ASPEN_QUORUM_AUDIT_LEN {
            return Err(QuorumWireError::InvalidLength {
                expected: ASPEN_QUORUM_AUDIT_LEN,
                actual: bytes.len(),
            });
        }
        let raw_decision = i64::from_le_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ]);
        let decision = QuorumDecisionCode::from_i64(raw_decision)
            .ok_or(QuorumWireError::UnknownDecisionCode(raw_decision))?;
        Ok(Self {
            decision,
            distinct_shard_mask: read_u64_le(bytes, 8),
            distinct_count: read_u64_le(bytes, 16),
            approved_ttl_secs: read_u64_le(bytes, 24),
        })
    }
}

/// Pure-Rust reference evaluator bit-identical to Steps 1..10 of
/// `kernels/fleet/aspen_quorum_auth.nssa`.
#[must_use]
pub fn evaluate_aspen_quorum_auth(req: &[u8]) -> AspenQuorumAuditRecord {
    if req.len() != ASPEN_QUORUM_REQ_LEN {
        return AspenQuorumAuditRecord {
            decision: QuorumDecisionCode::BadLen,
            distinct_shard_mask: 0,
            distinct_count: 0,
            approved_ttl_secs: 0,
        };
    }

    let action_tier = read_u64_le(req, 0);
    let now_epoch = read_u64_le(req, 8);
    let expires_at = read_u64_le(req, 16);
    let requested_ttl = read_u64_le(req, 24);
    let approved_ttl = read_u64_le(req, 32);
    let max_ttl = read_u64_le(req, 40);
    let nonce_seq = read_u64_le(req, 48);
    let last_seen_nonce = read_u64_le(req, 56);
    let expected_host_tag = read_u64_le(req, 64);
    let signed_host_tag = read_u64_le(req, 72);
    let sig_count = read_u64_le(req, 80);
    let reserved_zero = read_u64_le(req, 120);

    let mut decision = QuorumDecisionCode::Allow;
    let mut mask: u64 = 0;
    let mut distinct_count: u64 = 0;
    let mut audit_approved_ttl: u64 = 0;

    // Step 2: Action tier in {0, 1, 2}
    if action_tier > 2 {
        decision = QuorumDecisionCode::BadTier;
    }

    // Step 3: Expiry and TTL window
    if decision == QuorumDecisionCode::Allow {
        if now_epoch < expires_at {
            let rem_ttl = expires_at - now_epoch;
            if rem_ttl > max_ttl {
                decision = QuorumDecisionCode::ExpiredOrTtlOverflow;
            }
        } else {
            decision = QuorumDecisionCode::ExpiredOrTtlOverflow;
        }
    }

    // Step 4: Strict TTL non-escalation (1 <= approved <= requested <= max <= 86400)
    if decision == QuorumDecisionCode::Allow
        && !(1 <= approved_ttl
            && approved_ttl <= requested_ttl
            && requested_ttl <= max_ttl
            && max_ttl <= ASPEN_QUORUM_MAX_TTL_SECS)
    {
        decision = QuorumDecisionCode::TtlEscalation;
    }

    // Step 5: Monotonic anti-replay nonce
    if decision == QuorumDecisionCode::Allow && last_seen_nonce >= nonce_seq {
        decision = QuorumDecisionCode::ReplayNonce;
    }

    // Step 6: Host tag binding
    if decision == QuorumDecisionCode::Allow
        && !(signed_host_tag == expected_host_tag && expected_host_tag != 0)
    {
        decision = QuorumDecisionCode::HostMismatch;
    }

    // Step 7: Signature slot count bounds (1 <= sig_count <= 4)
    if decision == QuorumDecisionCode::Allow
        && !(1 <= sig_count && sig_count <= ASPEN_QUORUM_MAX_SLOTS as u64)
    {
        decision = QuorumDecisionCode::BadSigCount;
    }

    // Step 8: Bounded signature slot validation & distinct 4-bit shard mask
    if decision == QuorumDecisionCode::Allow {
        for idx in 0..(sig_count as usize) {
            if decision != QuorumDecisionCode::Allow {
                break;
            }
            let off = 88 + idx * 8;
            let shard_id = read_u32_le(req, off);
            let sig_verified = read_u32_le(req, off + 4);
            if sig_verified != 1 {
                decision = QuorumDecisionCode::UnverifiedSig;
            } else if shard_id > 3 {
                decision = QuorumDecisionCode::UnknownShard;
            } else {
                let shard_bit = 1u64 << shard_id;
                if mask & shard_bit != 0 {
                    decision = QuorumDecisionCode::DuplicateShard;
                } else {
                    mask |= shard_bit;
                }
            }
        }
        distinct_count = u64::from((mask & 0x0f).count_ones());
    }

    // Step 9: Action-tier hardware quorum enforcement
    if decision == QuorumDecisionCode::Allow {
        match action_tier {
            0 => {
                if mask & 0x1 == 0 {
                    decision = QuorumDecisionCode::IphoneSeRequired;
                }
            }
            1 => {
                if mask & 0x5 == 0 {
                    decision = QuorumDecisionCode::ApproverNotAuthorized;
                }
            }
            _ => {
                if distinct_count < 2 {
                    decision = QuorumDecisionCode::QuorumNotMet;
                }
            }
        }
    }

    // Step 10: Trailing reserved word must be zero
    if decision == QuorumDecisionCode::Allow {
        if reserved_zero == 0 {
            audit_approved_ttl = approved_ttl;
        } else {
            decision = QuorumDecisionCode::NonzeroReserved;
        }
    }

    AspenQuorumAuditRecord {
        decision,
        distinct_shard_mask: mask,
        distinct_count,
        approved_ttl_secs: audit_approved_ttl,
    }
}

fn write_u64_le(buf: &mut [u8; ASPEN_QUORUM_REQ_LEN], offset: usize, val: u64) {
    buf[offset..offset + 8].copy_from_slice(&val.to_le_bytes());
}

fn read_u64_le(buf: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes([
        buf[offset],
        buf[offset + 1],
        buf[offset + 2],
        buf[offset + 3],
        buf[offset + 4],
        buf[offset + 5],
        buf[offset + 6],
        buf[offset + 7],
    ])
}

fn read_u32_le(buf: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        buf[offset],
        buf[offset + 1],
        buf[offset + 2],
        buf[offset + 3],
    ])
}
