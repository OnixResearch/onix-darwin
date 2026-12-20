//! Canonical packed Preserves wire codec for `onix.mesh.lease.v1`.
//!
//! Byte-for-byte compatible with `OnixResearch/onix-mesh`
//! (`crates/onix-mesh-protocol/src/preserves.rs`) and Aspen's
//! `molten-preserves-core` packed binary representation (`0x80..=0xB7` tags,
//! minimal LEB128 varint lengths, minimal big-endian two's-complement signed
//! integers, and deterministic `<ucan-lease-request ...>` records).

use serde::{Deserialize, Serialize};

use crate::blake3_ref::{Blake3Digest, blake3_derive_key, blake3_hash, bytes_to_lower_hex};
use crate::quorum_wire::ASPEN_QUORUM_MAX_TTL_SECS;

/// Canonical Aspen fabric port ID for hardware-rooted biometric lease approvals.
pub const ASPEN_FABRIC_PORT_LEASE_AUTHORITY: &str = "onix.mesh.lease.v1";

/// Identity construction algorithm matching `molten-preserves-core` & `onix-mesh`.
pub const PRESERVES_HASH_ALGORITHM: &str = "blake3-preserves-packed-v1";

/// Domain-separation context for hardware-key signing of [`UcanLeaseRequest`]
/// payloads (iPhone Apple Secure Enclave / Android StrongBox).
pub const DOMAIN_UCAN_LEASE_SIGNING_V1: &str = "onix.mesh.ucan.lease.signing.v1";

/// Domain-separation context for canonical [`BiometricLeaseDecision`] receipts.
pub const DOMAIN_BIOMETRIC_LEASE_DECISION_V1: &str = "onix.mesh.ucan.lease.decision.v1";

/// Standard `onix-mesh-core` UCAN lease TTL ceiling (1 hour).
pub const DEFAULT_MAX_UCAN_LEASE_TTL_SECS: u64 = 3_600;

// Packed Preserves wire tags (`molten-preserves-core/src/tags.rs`).
const TAG_END: u8 = 0x84;
const TAG_SIGNED_INTEGER: u8 = 0xB0;
const TAG_STRING: u8 = 0xB1;
const TAG_SYMBOL: u8 = 0xB3;
const TAG_RECORD: u8 = 0xB4;
const TAG_SEQUENCE: u8 = 0xB5;

/// Validation errors for canonical UCAN lease requests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreservesLeaseError {
    EmptyField { field: &'static str },
    EmptyScope,
    InvalidTtl { ttl_secs: u64, max_secs: u64 },
}

impl std::fmt::Display for PreservesLeaseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::EmptyField { field } => write!(f, "UCAN lease field `{field}` must be non-empty"),
            Self::EmptyScope => write!(f, "UCAN lease must contain at least one non-empty scope"),
            Self::InvalidTtl { ttl_secs, max_secs } => {
                write!(
                    f,
                    "invalid UCAN lease TTL {ttl_secs}s: must be in 1..={max_secs}"
                )
            }
        }
    }
}

impl std::error::Error for PreservesLeaseError {}

/// Scoped, time-bounded UCAN capability lease request for `onix.mesh.lease.v1`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UcanLeaseRequest {
    pub request_id: String,
    pub requester_agent: String,
    pub origin_host: String,
    pub scopes: Vec<String>,
    pub requested_ttl_secs: u64,
    pub reason: Option<String>,
}

impl UcanLeaseRequest {
    /// Construct and validate a [`UcanLeaseRequest`].
    ///
    /// Enforces non-empty identifiers, non-empty capability scopes, and
    /// `1 <= requested_ttl_secs <= ASPEN_QUORUM_MAX_TTL_SECS` (86,400s).
    pub fn new(
        request_id: impl Into<String>,
        requester_agent: impl Into<String>,
        origin_host: impl Into<String>,
        scopes: Vec<String>,
        requested_ttl_secs: u64,
        reason: Option<String>,
    ) -> Result<Self, PreservesLeaseError> {
        let request_id = request_id.into();
        let requester_agent = requester_agent.into();
        let origin_host = origin_host.into();

        if request_id.trim().is_empty() {
            return Err(PreservesLeaseError::EmptyField {
                field: "request_id",
            });
        }
        if requester_agent.trim().is_empty() {
            return Err(PreservesLeaseError::EmptyField {
                field: "requester_agent",
            });
        }
        if origin_host.trim().is_empty() {
            return Err(PreservesLeaseError::EmptyField {
                field: "origin_host",
            });
        }
        if scopes.is_empty() || scopes.iter().any(|s| s.trim().is_empty()) {
            return Err(PreservesLeaseError::EmptyScope);
        }
        if requested_ttl_secs == 0 || requested_ttl_secs > ASPEN_QUORUM_MAX_TTL_SECS {
            return Err(PreservesLeaseError::InvalidTtl {
                ttl_secs: requested_ttl_secs,
                max_secs: ASPEN_QUORUM_MAX_TTL_SECS,
            });
        }

        Ok(Self {
            request_id,
            requester_agent,
            origin_host,
            scopes,
            requested_ttl_secs,
            reason,
        })
    }

    /// Canonical wire string representation of `reason` matching `onix-mesh`
    /// (`None` encodes as `""`).
    #[must_use]
    pub fn reason_wire_str(&self) -> &str {
        self.reason.as_deref().unwrap_or("")
    }
}

/// Deterministic biometric lease decision matching `onix-mesh-core::BiometricLeaseDecision`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "verdict", rename_all = "snake_case")]
pub enum BiometricLeaseDecision {
    Approved {
        request_id: String,
        approver_device: String,
        granted_scopes: Vec<String>,
        expires_at_ms: u64,
    },
    Denied {
        request_id: String,
        approver_device: String,
        reason: String,
    },
}

/// Canonical packed Preserves wire bytes + plain and domain-separated BLAKE3 digests.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CanonicalIdentity {
    /// Hash construction identifier (`blake3-preserves-packed-v1`).
    pub algorithm: String,
    /// Domain-separation context passed to BLAKE3 `derive_key`.
    pub domain_context: String,
    /// Exact canonical packed Preserves wire bytes.
    pub canonical_bytes: Vec<u8>,
    /// Plain `blake3::hash(&canonical_bytes)` digest (`molten-preserves-core::ContentRef`).
    pub content_digest: Blake3Digest,
    /// Domain-separated `blake3::derive_key(domain_context, &canonical_bytes)` digest.
    pub domain_digest: Blake3Digest,
}

impl CanonicalIdentity {
    /// Build a [`CanonicalIdentity`] from already-canonical packed Preserves bytes.
    #[must_use]
    pub fn from_canonical_bytes(domain_context: &str, canonical_bytes: Vec<u8>) -> Self {
        let content_digest = blake3_hash(&canonical_bytes);
        let domain_digest = blake3_derive_key(domain_context, &canonical_bytes);
        Self {
            algorithm: PRESERVES_HASH_ALGORITHM.to_string(),
            domain_context: domain_context.to_string(),
            canonical_bytes,
            content_digest,
            domain_digest,
        }
    }

    /// Plain content reference formatted as `blake3:<64 lowercase hex>`.
    #[must_use]
    pub fn content_ref(&self) -> String {
        self.content_digest.to_content_ref()
    }

    /// Domain-separated signing reference formatted as `blake3:<64 lowercase hex>`.
    #[must_use]
    pub fn signing_domain_ref(&self) -> String {
        self.domain_digest.to_content_ref()
    }

    /// Lowercase hexadecimal encoding of [`Self::canonical_bytes`].
    #[must_use]
    pub fn canonical_hex(&self) -> String {
        bytes_to_lower_hex(&self.canonical_bytes)
    }

    /// Exact 32-byte domain-separated BLAKE3 digest signed by hardware keys.
    #[must_use]
    pub const fn domain_digest_bytes(&self) -> [u8; 32] {
        *self.domain_digest.as_bytes()
    }
}

struct PackedWriter {
    buf: Vec<u8>,
}

impl PackedWriter {
    fn new() -> Self {
        Self {
            buf: Vec::with_capacity(128),
        }
    }

    fn into_bytes(self) -> Vec<u8> {
        self.buf
    }

    fn write_varint(&mut self, mut length: usize) {
        while length >= 0x80 {
            self.buf.push(((length & 0x7f) as u8) | 0x80);
            length >>= 7;
        }
        self.buf.push((length & 0x7f) as u8);
    }

    fn write_atom(&mut self, tag: u8, payload: &[u8]) {
        self.buf.push(tag);
        self.write_varint(payload.len());
        self.buf.extend_from_slice(payload);
    }

    /// Encode an unsigned 64-bit integer as a canonical minimal big-endian
    /// two's-complement Preserves signed integer (`0xB0`), byte-identical to
    /// `molten-preserves-core` and `onix-mesh-protocol`.
    fn write_u64(&mut self, value: u64) {
        if value == 0 {
            self.write_atom(TAG_SIGNED_INTEGER, &[]);
            return;
        }
        let be = value.to_be_bytes();
        let first_nonzero = be.iter().position(|&b| b != 0).unwrap_or(be.len());
        let slice = &be[first_nonzero..];
        if slice[0] & 0x80 != 0 {
            let mut padded = [0u8; 9];
            padded[0] = 0x00;
            padded[1..=slice.len()].copy_from_slice(slice);
            self.write_atom(TAG_SIGNED_INTEGER, &padded[..=slice.len()]);
        } else {
            self.write_atom(TAG_SIGNED_INTEGER, slice);
        }
    }

    fn write_string(&mut self, text: &str) {
        self.write_atom(TAG_STRING, text.as_bytes());
    }

    fn write_symbol(&mut self, symbol: &str) {
        self.write_atom(TAG_SYMBOL, symbol.as_bytes());
    }

    fn write_record(&mut self, label: &str, f: impl FnOnce(&mut Self)) {
        self.buf.push(TAG_RECORD);
        self.write_symbol(label);
        f(self);
        self.buf.push(TAG_END);
    }

    fn write_sequence(&mut self, f: impl FnOnce(&mut Self)) {
        self.buf.push(TAG_SEQUENCE);
        f(self);
        self.buf.push(TAG_END);
    }

    fn write_ucan_lease_request(&mut self, req: &UcanLeaseRequest) {
        self.write_record("ucan-lease-request", |w| {
            w.write_string(&req.request_id);
            w.write_string(&req.requester_agent);
            w.write_string(&req.origin_host);
            w.write_sequence(|w| {
                for scope in &req.scopes {
                    w.write_string(scope);
                }
            });
            w.write_u64(req.requested_ttl_secs);
            w.write_string(req.reason_wire_str());
        });
    }

    fn write_biometric_lease_decision(&mut self, decision: &BiometricLeaseDecision) {
        match decision {
            BiometricLeaseDecision::Approved {
                request_id,
                approver_device,
                granted_scopes,
                expires_at_ms,
            } => self.write_record("biometric-lease-approved", |w| {
                w.write_string(request_id);
                w.write_string(approver_device);
                w.write_sequence(|w| {
                    for scope in granted_scopes {
                        w.write_string(scope);
                    }
                });
                w.write_u64(*expires_at_ms);
            }),
            BiometricLeaseDecision::Denied {
                request_id,
                approver_device,
                reason,
            } => self.write_record("biometric-lease-denied", |w| {
                w.write_string(request_id);
                w.write_string(approver_device);
                w.write_string(reason);
            }),
        }
    }
}

/// Encode a [`UcanLeaseRequest`] into canonical packed Preserves bytes.
#[must_use]
pub fn encode_ucan_lease_request(req: &UcanLeaseRequest) -> Vec<u8> {
    let mut writer = PackedWriter::new();
    writer.write_ucan_lease_request(req);
    writer.into_bytes()
}

/// Compute the exact domain-separated signing payload for a [`UcanLeaseRequest`]
/// matching `onix-mesh-protocol::preserves::ucan_lease_signing_payload`.
#[must_use]
pub fn ucan_lease_signing_payload(req: &UcanLeaseRequest) -> CanonicalIdentity {
    CanonicalIdentity::from_canonical_bytes(
        DOMAIN_UCAN_LEASE_SIGNING_V1,
        encode_ucan_lease_request(req),
    )
}

/// Encode a [`BiometricLeaseDecision`] into canonical packed Preserves bytes.
#[must_use]
pub fn encode_biometric_lease_decision(decision: &BiometricLeaseDecision) -> Vec<u8> {
    let mut writer = PackedWriter::new();
    writer.write_biometric_lease_decision(decision);
    writer.into_bytes()
}

/// Compute the canonical Preserves + BLAKE3 identity of a [`BiometricLeaseDecision`].
#[must_use]
pub fn biometric_lease_decision_identity(decision: &BiometricLeaseDecision) -> CanonicalIdentity {
    CanonicalIdentity::from_canonical_bytes(
        DOMAIN_BIOMETRIC_LEASE_DECISION_V1,
        encode_biometric_lease_decision(decision),
    )
}
