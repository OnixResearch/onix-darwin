//! Apple Secure Enclave (Face ID) `onix.mesh.lease.v1` Signer Port &
//! fail-closed `aspen_quorum_auth` 128-byte attestation bridge.
//!
//! Enforces TTL non-escalation, expiry window bounds, monotonic anti-replay
//! nonces, non-zero host tag binding, duplicate-shard rejection, and action-tier
//! quorum policies strictly **before** invoking the biometric hardware signer.

use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

use crate::blake3_ref::{Blake3Digest, blake3_derive_key, blake3_keyed_hash};
use crate::preserves::{
    ASPEN_FABRIC_PORT_LEASE_AUTHORITY, BiometricLeaseDecision, CanonicalIdentity, UcanLeaseRequest,
    biometric_lease_decision_identity, ucan_lease_signing_payload,
};
use crate::quorum_wire::{
    ASPEN_QUORUM_MAX_SLOTS, ASPEN_QUORUM_MAX_TTL_SECS, ASPEN_QUORUM_REQ_LEN, ActionTier,
    AspenQuorumAuditRecord, AspenQuorumRequestDescriptor, HardwareShardId, QuorumDecisionCode,
    QuorumWireError, VerifiedSignatureSlot, evaluate_aspen_quorum_auth, host_tag_from_hostname,
};

/// Apple Security.framework token identifier for hardware Secure Enclave keys.
pub const SEC_ATTR_TOKEN_ID_SECURE_ENCLAVE: &str = "kSecAttrTokenIDSecureEnclave";

/// Apple Security.framework key type for NIST P-256 EC keys.
pub const SEC_ATTR_KEY_TYPE_EC_SEC_PRIME_RANDOM: &str = "kSecAttrKeyTypeECSECPrimeRandom";

/// Apple Security.framework access control flag binding key custody to current Face ID / Touch ID enrollment.
pub const SEC_ACCESS_CONTROL_BIOMETRY_CURRENT_SET: &str = "kSecAccessControlBiometryCurrentSet";

/// Apple Security.framework access control flag allowing biometry or device passcode presence.
pub const SEC_ACCESS_CONTROL_USER_PRESENCE: &str = "kSecAccessControlUserPresence";

/// Apple Security.framework P-256 ECDSA signature algorithm identifier.
pub const SEC_KEY_ALGORITHM_ECDSA_X962_SHA256: &str = "ecdsaSignatureMessageX962SHA256";

const SOFTWARE_SE_PUBKEY_DOMAIN: &str = "onix.darwin.software.se.pubkey.v1";
const SOFTWARE_SE_SIGNING_KEY_DOMAIN: &str = "onix.darwin.software.se.sigkey.v1";
const SOFTWARE_SE_SIG_TAG_DOMAIN: &str = "onix.darwin.software.se.sig.v1";

/// Explicit Apple Secure Enclave biometric custody policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BiometricCustodyPolicy {
    /// `kSecAccessControlBiometryCurrentSet`: hardware key is invalidated if Face ID / Touch ID enrollment changes.
    BiometryCurrentSet,
    /// `kSecAccessControlUserPresence`: requires interactive biometry or device passcode confirmation.
    UserPresence,
}

impl BiometricCustodyPolicy {
    /// Exact Apple `Security.framework` `SecAccessControlCreateFlags` constant name.
    #[must_use]
    pub const fn sec_access_control_flag(self) -> &'static str {
        match self {
            Self::BiometryCurrentSet => SEC_ACCESS_CONTROL_BIOMETRY_CURRENT_SET,
            Self::UserPresence => SEC_ACCESS_CONTROL_USER_PRESENCE,
        }
    }
}

/// Apple `Security.framework` `SecKeyAlgorithm` supported by Secure Enclave keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AppleKeyAlgorithm {
    /// `ecdsaSignatureMessageX962SHA256` (NIST P-256 / secp256r1).
    EcdsaSignatureMessageX962Sha256,
}

impl AppleKeyAlgorithm {
    /// Exact Apple `Security.framework` `SecKeyAlgorithm` identifier.
    #[must_use]
    pub const fn sec_key_algorithm(self) -> &'static str {
        match self {
            Self::EcdsaSignatureMessageX962Sha256 => SEC_KEY_ALGORITHM_ECDSA_X962_SHA256,
        }
    }
}

/// Swift / Apple `Security.framework` integration specification for an iPhone or
/// Mac Pro Secure Enclave signing key bound to `onix.mesh.lease.v1`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppleSecureEnclaveKeySpec {
    /// Keychain item label (`kSecAttrLabel`).
    pub key_label: String,
    /// Application tag (`kSecAttrApplicationTag`, e.g. `onix.mesh.lease.v1`).
    pub application_tag: String,
    /// Security.framework hardware token ID (`kSecAttrTokenIDSecureEnclave`).
    pub sec_attr_token_id: String,
    /// Security.framework key type (`kSecAttrKeyTypeECSECPrimeRandom`).
    pub sec_attr_key_type: String,
    /// EC curve bit size (always 256 for Apple Secure Enclave P-256).
    pub key_size_bits: u16,
    /// Biometric custody policy (`kSecAccessControlBiometryCurrentSet` or `kSecAccessControlUserPresence`).
    pub access_control: BiometricCustodyPolicy,
    /// Security.framework `SecAccessControlCreateFlags` string constant.
    pub sec_access_control_flag: String,
    /// Signature algorithm (`ecdsaSignatureMessageX962SHA256`).
    pub signing_algorithm: AppleKeyAlgorithm,
    /// Security.framework `SecKeyAlgorithm` string constant.
    pub sec_key_algorithm: String,
    /// Fleet hardware shard identity in `aspen_quorum_auth.nssa`.
    pub shard_id: HardwareShardId,
    /// Whether `LAContext` interactive biometric prompt is mandatory.
    pub requires_biometric_prompt: bool,
}

impl AppleSecureEnclaveKeySpec {
    /// Canonical iPhone Apple Secure Enclave (Face ID, `BiometryCurrentSet`) key spec
    /// for `onix.mesh.lease.v1`.
    #[must_use]
    pub fn iphone_face_id_primary(key_label: impl Into<String>) -> Self {
        Self::new(
            key_label,
            ASPEN_FABRIC_PORT_LEASE_AUTHORITY,
            BiometricCustodyPolicy::BiometryCurrentSet,
            HardwareShardId::IphoneSecureEnclave,
        )
    }

    /// Construct an explicit Apple Secure Enclave key specification.
    #[must_use]
    pub fn new(
        key_label: impl Into<String>,
        application_tag: impl Into<String>,
        access_control: BiometricCustodyPolicy,
        shard_id: HardwareShardId,
    ) -> Self {
        let signing_algorithm = AppleKeyAlgorithm::EcdsaSignatureMessageX962Sha256;
        Self {
            key_label: key_label.into(),
            application_tag: application_tag.into(),
            sec_attr_token_id: SEC_ATTR_TOKEN_ID_SECURE_ENCLAVE.to_string(),
            sec_attr_key_type: SEC_ATTR_KEY_TYPE_EC_SEC_PRIME_RANDOM.to_string(),
            key_size_bits: 256,
            access_control,
            sec_access_control_flag: access_control.sec_access_control_flag().to_string(),
            signing_algorithm,
            sec_key_algorithm: signing_algorithm.sec_key_algorithm().to_string(),
            shard_id,
            requires_biometric_prompt: true,
        }
    }

    /// Validate that the key spec preserves mandatory Secure Enclave P-256 invariants.
    #[must_use]
    pub fn is_valid_secure_enclave_spec(&self) -> bool {
        !self.key_label.trim().is_empty()
            && !self.application_tag.trim().is_empty()
            && self.sec_attr_token_id == SEC_ATTR_TOKEN_ID_SECURE_ENCLAVE
            && self.sec_attr_key_type == SEC_ATTR_KEY_TYPE_EC_SEC_PRIME_RANDOM
            && self.key_size_bits == 256
            && self.sec_access_control_flag == self.access_control.sec_access_control_flag()
            && self.sec_key_algorithm == self.signing_algorithm.sec_key_algorithm()
            && self.requires_biometric_prompt
    }
}

/// Fail-closed error returned by the Secure Enclave lease signer & quorum bridge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LeaseBridgeError {
    /// Lease is expired or remaining window exceeds `max_ttl_secs` (`-3`).
    ExpiredOrTtlOverflow {
        now_epoch_secs: u64,
        expires_at_secs: u64,
        max_ttl_secs: u64,
    },
    /// Violated `1 <= approved_ttl <= requested_ttl <= max_ttl <= 86400` (`-4`).
    TtlEscalationOrOutOfBounds {
        approved_ttl_secs: u64,
        requested_ttl_secs: u64,
        max_ttl_secs: u64,
    },
    /// Nonce is not strictly monotonic (`nonce_seq <= last_seen_nonce`, `-5`).
    ReplayNonce {
        nonce_seq: u64,
        last_seen_nonce: u64,
    },
    /// Host binding tag is zero or mismatched (`-6`).
    HostBindingMismatch {
        expected_host_tag: u64,
        signed_host_tag: u64,
    },
    /// Total verified signature slots exceed 4 (`-7`).
    TooManySignatureSlots { count: usize },
    /// Co-signer or primary signature slot is not verified (`-8`).
    UnverifiedSignatureSlot { shard_id: HardwareShardId },
    /// Duplicate hardware shard present in quorum slots (`-10`).
    DuplicateHardwareShard { shard_id: HardwareShardId },
    /// Tier 0 continuity requires iPhone Secure Enclave shard 0 (`-11`).
    IphoneSeRequired,
    /// Tier 1 lease approval requires iPhone SE (shard 0) or YubiKey FIDO2 (shard 2) (`-12`).
    ApproverNotAuthorized { shard_mask: u64 },
    /// Tier 2 root-critical action requires at least 2 distinct verified shards (`-13`).
    QuorumNotMet { distinct_count: usize },
    /// Signer rejected biometric prompt (e.g. Face ID cancelled / unavailable).
    BiometricDenied { reason: String },
    /// Signer key spec failed Secure Enclave contract validation.
    InvalidKeySpec,
    /// Signer returned an attestation that failed post-sign verification or shard binding.
    InvalidHardwareAttestation,
    /// Final self-check against `evaluate_aspen_quorum_auth` did not yield ALLOW.
    QuorumKernelRejected { code: QuorumDecisionCode },
    /// Wire error during host-tag derivation.
    Wire(QuorumWireError),
}

impl LeaseBridgeError {
    /// Corresponding `aspen_quorum_auth.nssa` decision code when mapped to a kernel check.
    #[must_use]
    pub const fn quorum_decision_code(&self) -> Option<QuorumDecisionCode> {
        match self {
            Self::ExpiredOrTtlOverflow { .. } => Some(QuorumDecisionCode::ExpiredOrTtlOverflow),
            Self::TtlEscalationOrOutOfBounds { .. } => Some(QuorumDecisionCode::TtlEscalation),
            Self::ReplayNonce { .. } => Some(QuorumDecisionCode::ReplayNonce),
            Self::HostBindingMismatch { .. } => Some(QuorumDecisionCode::HostMismatch),
            Self::TooManySignatureSlots { .. } => Some(QuorumDecisionCode::BadSigCount),
            Self::UnverifiedSignatureSlot { .. } => Some(QuorumDecisionCode::UnverifiedSig),
            Self::DuplicateHardwareShard { .. } => Some(QuorumDecisionCode::DuplicateShard),
            Self::IphoneSeRequired => Some(QuorumDecisionCode::IphoneSeRequired),
            Self::ApproverNotAuthorized { .. } => Some(QuorumDecisionCode::ApproverNotAuthorized),
            Self::QuorumNotMet { .. } => Some(QuorumDecisionCode::QuorumNotMet),
            Self::QuorumKernelRejected { code } => Some(*code),
            Self::BiometricDenied { .. }
            | Self::InvalidKeySpec
            | Self::InvalidHardwareAttestation
            | Self::Wire(_) => None,
        }
    }
}

impl std::fmt::Display for LeaseBridgeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ExpiredOrTtlOverflow {
                now_epoch_secs,
                expires_at_secs,
                max_ttl_secs,
            } => write!(
                f,
                "lease expired or TTL window overflow: now={now_epoch_secs}, expires_at={expires_at_secs}, max_ttl={max_ttl_secs}"
            ),
            Self::TtlEscalationOrOutOfBounds {
                approved_ttl_secs,
                requested_ttl_secs,
                max_ttl_secs,
            } => write!(
                f,
                "TTL non-escalation violated: approved={approved_ttl_secs}, requested={requested_ttl_secs}, max={max_ttl_secs} (hard cap {ASPEN_QUORUM_MAX_TTL_SECS})"
            ),
            Self::ReplayNonce {
                nonce_seq,
                last_seen_nonce,
            } => write!(
                f,
                "replay nonce rejected: nonce_seq={nonce_seq} must be > last_seen_nonce={last_seen_nonce}"
            ),
            Self::HostBindingMismatch {
                expected_host_tag,
                signed_host_tag,
            } => write!(
                f,
                "host binding mismatch or zero tag: expected={expected_host_tag:#018x}, signed={signed_host_tag:#018x}"
            ),
            Self::TooManySignatureSlots { count } => {
                write!(
                    f,
                    "too many signature slots: {count} (max {ASPEN_QUORUM_MAX_SLOTS})"
                )
            }
            Self::UnverifiedSignatureSlot { shard_id } => {
                write!(f, "unverified signature slot for shard {shard_id:?}")
            }
            Self::DuplicateHardwareShard { shard_id } => {
                write!(f, "duplicate hardware shard {shard_id:?} in quorum")
            }
            Self::IphoneSeRequired => {
                write!(
                    f,
                    "Tier 0 continuity requires iPhone Secure Enclave (shard 0)"
                )
            }
            Self::ApproverNotAuthorized { shard_mask } => {
                write!(
                    f,
                    "Tier 1 lease approval requires iPhone SE (0) or YubiKey FIDO2 (2), got mask {shard_mask:#x}"
                )
            }
            Self::QuorumNotMet { distinct_count } => {
                write!(
                    f,
                    "Tier 2 root-critical action requires >= 2 distinct shards, got {distinct_count}"
                )
            }
            Self::BiometricDenied { reason } => write!(f, "biometric signing denied: {reason}"),
            Self::InvalidKeySpec => write!(f, "invalid Apple Secure Enclave key specification"),
            Self::InvalidHardwareAttestation => {
                write!(f, "hardware signature attestation failed verification")
            }
            Self::QuorumKernelRejected { code } => {
                write!(f, "aspen_quorum_auth kernel rejected bundle: {code:?}")
            }
            Self::Wire(err) => write!(f, "quorum wire error: {err}"),
        }
    }
}

impl std::error::Error for LeaseBridgeError {}

impl From<QuorumWireError> for LeaseBridgeError {
    fn from(value: QuorumWireError) -> Self {
        Self::Wire(value)
    }
}

/// Hardware-backed cryptographic signature attestation emitted by a
/// [`SecureEnclaveLeaseSigner`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HardwareSignatureAttestation {
    pub shard_id: HardwareShardId,
    pub custody_policy: BiometricCustodyPolicy,
    pub algorithm: AppleKeyAlgorithm,
    pub public_key_fingerprint: Blake3Digest,
    pub signing_domain_digest: Blake3Digest,
    pub signature_bytes: Vec<u8>,
    pub biometric_verified: bool,
}

/// Hexagonal port implemented by real iOS/macOS Apple Secure Enclave (Face ID)
/// adapters and deterministic Linux CI software enclaves.
pub trait SecureEnclaveLeaseSigner {
    /// Security.framework key specification for this hardware key.
    fn key_spec(&self) -> &AppleSecureEnclaveKeySpec;

    /// Fleet hardware shard identity (`0..=3`).
    fn shard_id(&self) -> HardwareShardId {
        self.key_spec().shard_id
    }

    /// Content-addressed BLAKE3 fingerprint of the hardware public key.
    fn public_key_fingerprint(&self) -> Blake3Digest;

    /// Sign the exact 32-byte domain-separated BLAKE3 digest of a canonical
    /// packed Preserves `UcanLeaseRequest` under interactive biometric custody.
    fn sign_digest(
        &self,
        signing_digest: &[u8; 32],
        custody_policy: BiometricCustodyPolicy,
        prompt_reason: &str,
    ) -> Result<HardwareSignatureAttestation, LeaseBridgeError>;

    /// Verify a signature attestation produced by this signer against `signing_digest`.
    fn verify_attestation(
        &self,
        signing_digest: &[u8; 32],
        attestation: &HardwareSignatureAttestation,
    ) -> bool;
}

/// Explicit parameters for approving a [`UcanLeaseRequest`] and emitting an
/// `aspen_quorum_auth` 128-byte attestation bundle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeaseApprovalParams {
    pub action_tier: ActionTier,
    pub now_epoch_secs: u64,
    /// Optional explicit expiry timestamp. When `None`, derived as
    /// `now_epoch_secs.checked_add(approved_ttl_secs)`.
    pub expires_at_secs: Option<u64>,
    pub approved_ttl_secs: u64,
    pub max_ttl_secs: u64,
    pub nonce_seq: u64,
    pub last_seen_nonce: u64,
    pub expected_host_tag: u64,
    pub signed_host_tag: u64,
    pub additional_verified_shards: Vec<VerifiedSignatureSlot>,
    pub approver_device_label: Option<String>,
}

impl LeaseApprovalParams {
    /// Convenience constructor binding both `expected_host_tag` and `signed_host_tag`
    /// deterministically to `request.origin_host`.
    pub fn for_request_host(
        request: &UcanLeaseRequest,
        action_tier: ActionTier,
        now_epoch_secs: u64,
        approved_ttl_secs: u64,
        max_ttl_secs: u64,
        nonce_seq: u64,
        last_seen_nonce: u64,
    ) -> Result<Self, LeaseBridgeError> {
        let host_tag = host_tag_from_hostname(&request.origin_host)?;
        Ok(Self {
            action_tier,
            now_epoch_secs,
            expires_at_secs: None,
            approved_ttl_secs,
            max_ttl_secs,
            nonce_seq,
            last_seen_nonce,
            expected_host_tag: host_tag,
            signed_host_tag: host_tag,
            additional_verified_shards: Vec::new(),
            approver_device_label: None,
        })
    }
}

/// Complete, verified approval output combining canonical Preserves identity,
/// hardware biometric attestation, and the exact 128-byte `aspen_quorum_auth`
/// wire buffer + audit verdict.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedLeaseBundle {
    pub request: UcanLeaseRequest,
    pub request_identity: CanonicalIdentity,
    pub decision: BiometricLeaseDecision,
    pub decision_identity: CanonicalIdentity,
    pub primary_attestation: HardwareSignatureAttestation,
    pub quorum_descriptor: AspenQuorumRequestDescriptor,
    pub quorum_wire_bytes: Vec<u8>,
    pub quorum_audit: AspenQuorumAuditRecord,
}

impl SignedLeaseBundle {
    /// Exact 128-byte `%req` wire buffer for `kernels/fleet/aspen_quorum_auth.nssa`.
    #[must_use]
    pub fn quorum_wire_array(&self) -> [u8; ASPEN_QUORUM_REQ_LEN] {
        self.quorum_descriptor.encode_wire()
    }
}

/// Fail-closed approval bridge:
/// 1. Validates Secure Enclave key spec, TTL non-escalation, expiry window,
///    monotonic nonce, non-zero host binding, slot uniqueness, and tier quorum
///    policy **strictly before** invoking the biometric hardware signer.
/// 2. Computes the canonical packed Preserves `UcanLeaseRequest` digest matching
///    `onix-mesh` byte-for-byte.
/// 3. Invokes `signer.sign_digest(...)` and verifies the returned attestation.
/// 4. Emits the exact 128-byte `aspen_quorum_auth.nssa` wire descriptor and
///    runs the reference kernel evaluator as a final fail-closed gate.
pub fn approve_and_build_quorum_bundle<S: SecureEnclaveLeaseSigner>(
    signer: &S,
    request: &UcanLeaseRequest,
    params: &LeaseApprovalParams,
) -> Result<SignedLeaseBundle, LeaseBridgeError> {
    let key_spec = signer.key_spec();
    if !key_spec.is_valid_secure_enclave_spec() {
        return Err(LeaseBridgeError::InvalidKeySpec);
    }

    // Gate 1 (pre-sign): Strict TTL non-escalation (1 <= approved <= requested <= max <= 86400).
    if !(1 <= params.approved_ttl_secs
        && params.approved_ttl_secs <= request.requested_ttl_secs
        && request.requested_ttl_secs <= params.max_ttl_secs
        && params.max_ttl_secs <= ASPEN_QUORUM_MAX_TTL_SECS)
    {
        return Err(LeaseBridgeError::TtlEscalationOrOutOfBounds {
            approved_ttl_secs: params.approved_ttl_secs,
            requested_ttl_secs: request.requested_ttl_secs,
            max_ttl_secs: params.max_ttl_secs,
        });
    }

    // Gate 2 (pre-sign): Expiry window (expires_at > now && expires_at - now <= max_ttl).
    let expires_at_secs = match params.expires_at_secs {
        Some(explicit) => explicit,
        None => params
            .now_epoch_secs
            .checked_add(params.approved_ttl_secs)
            .ok_or(LeaseBridgeError::ExpiredOrTtlOverflow {
                now_epoch_secs: params.now_epoch_secs,
                expires_at_secs: u64::MAX,
                max_ttl_secs: params.max_ttl_secs,
            })?,
    };
    if expires_at_secs <= params.now_epoch_secs
        || expires_at_secs - params.now_epoch_secs > params.max_ttl_secs
    {
        return Err(LeaseBridgeError::ExpiredOrTtlOverflow {
            now_epoch_secs: params.now_epoch_secs,
            expires_at_secs,
            max_ttl_secs: params.max_ttl_secs,
        });
    }

    // Gate 3 (pre-sign): Monotonic anti-replay nonce (nonce_seq > last_seen_nonce).
    if params.nonce_seq <= params.last_seen_nonce {
        return Err(LeaseBridgeError::ReplayNonce {
            nonce_seq: params.nonce_seq,
            last_seen_nonce: params.last_seen_nonce,
        });
    }

    // Gate 4 (pre-sign): Non-zero host binding (signed_host_tag == expected_host_tag && != 0).
    if params.expected_host_tag == 0 || params.signed_host_tag != params.expected_host_tag {
        return Err(LeaseBridgeError::HostBindingMismatch {
            expected_host_tag: params.expected_host_tag,
            signed_host_tag: params.signed_host_tag,
        });
    }

    // Gate 5 (pre-sign): Slot bounds, verified co-signers, and duplicate-shard rejection.
    let total_slots = 1usize.saturating_add(params.additional_verified_shards.len());
    if total_slots > ASPEN_QUORUM_MAX_SLOTS {
        return Err(LeaseBridgeError::TooManySignatureSlots { count: total_slots });
    }

    let primary_shard = signer.shard_id();
    let mut shard_mask: u64 = primary_shard.mask_bit();
    let mut slots: [Option<VerifiedSignatureSlot>; ASPEN_QUORUM_MAX_SLOTS] =
        [None; ASPEN_QUORUM_MAX_SLOTS];
    slots[0] = Some(VerifiedSignatureSlot::verified(primary_shard));

    for (idx, &slot) in params.additional_verified_shards.iter().enumerate() {
        if !slot.sig_verified {
            return Err(LeaseBridgeError::UnverifiedSignatureSlot {
                shard_id: slot.shard_id,
            });
        }
        let bit = slot.shard_id.mask_bit();
        if shard_mask & bit != 0 {
            return Err(LeaseBridgeError::DuplicateHardwareShard {
                shard_id: slot.shard_id,
            });
        }
        shard_mask |= bit;
        slots[idx + 1] = Some(slot);
    }

    // Gate 6 (pre-sign): Action-tier hardware quorum enforcement.
    let distinct_count = usize::try_from((shard_mask & 0x0f).count_ones()).unwrap_or(0);
    match params.action_tier {
        ActionTier::Continuity => {
            if shard_mask & HardwareShardId::IphoneSecureEnclave.mask_bit() == 0 {
                return Err(LeaseBridgeError::IphoneSeRequired);
            }
        }
        ActionTier::LeaseApproval => {
            let allowed_approvers = HardwareShardId::IphoneSecureEnclave.mask_bit()
                | HardwareShardId::YubiKeyFido2.mask_bit();
            if shard_mask & allowed_approvers == 0 {
                return Err(LeaseBridgeError::ApproverNotAuthorized { shard_mask });
            }
        }
        ActionTier::RootCritical => {
            if distinct_count < 2 {
                return Err(LeaseBridgeError::QuorumNotMet { distinct_count });
            }
        }
    }

    // All pre-sign security gates passed -> compute canonical Preserves signing digest & sign.
    let request_identity = ucan_lease_signing_payload(request);
    let signing_digest = request_identity.domain_digest_bytes();
    let prompt_reason = format!(
        "Approve {} lease for {} on {} ({}s)",
        ASPEN_FABRIC_PORT_LEASE_AUTHORITY,
        request.requester_agent,
        request.origin_host,
        params.approved_ttl_secs
    );
    let primary_attestation =
        signer.sign_digest(&signing_digest, key_spec.access_control, &prompt_reason)?;

    if !primary_attestation.biometric_verified
        || primary_attestation.shard_id != primary_shard
        || primary_attestation.custody_policy != key_spec.access_control
        || primary_attestation.signing_domain_digest != request_identity.domain_digest
        || !signer.verify_attestation(&signing_digest, &primary_attestation)
    {
        return Err(LeaseBridgeError::InvalidHardwareAttestation);
    }

    let quorum_descriptor = AspenQuorumRequestDescriptor {
        action_tier: params.action_tier,
        now_epoch_secs: params.now_epoch_secs,
        expires_at_secs,
        requested_ttl_secs: request.requested_ttl_secs,
        approved_ttl_secs: params.approved_ttl_secs,
        max_ttl_secs: params.max_ttl_secs,
        nonce_seq: params.nonce_seq,
        last_seen_nonce: params.last_seen_nonce,
        expected_host_tag: params.expected_host_tag,
        signed_host_tag: params.signed_host_tag,
        sig_count: total_slots as u8,
        slots,
        reserved_zero: 0,
    };

    let quorum_wire_arr = quorum_descriptor.encode_wire();
    let quorum_audit = evaluate_aspen_quorum_auth(&quorum_wire_arr);
    if quorum_audit.decision != QuorumDecisionCode::Allow {
        return Err(LeaseBridgeError::QuorumKernelRejected {
            code: quorum_audit.decision,
        });
    }

    let approver_device = params
        .approver_device_label
        .clone()
        .unwrap_or_else(|| primary_shard.canonical_label().to_string());
    let decision = BiometricLeaseDecision::Approved {
        request_id: request.request_id.clone(),
        approver_device,
        granted_scopes: request.scopes.clone(),
        expires_at_ms: expires_at_secs.saturating_mul(1_000),
    };
    let decision_identity = biometric_lease_decision_identity(&decision);

    Ok(SignedLeaseBundle {
        request: request.clone(),
        request_identity,
        decision,
        decision_identity,
        primary_attestation,
        quorum_descriptor,
        quorum_wire_bytes: quorum_wire_arr.to_vec(),
        quorum_audit,
    })
}

/// Deterministic biometric gate state for [`SoftwareSecureEnclaveSigner`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BiometricGateState {
    /// Face ID / Touch ID verification succeeds deterministically.
    Verified,
    /// Operator cancelled or Face ID failed; signing fails closed.
    Denied(String),
}

/// Deterministic software Secure Enclave implementation for Linux CI testing.
///
/// Uses zero ambient randomness, zero wall-clock reads, and zero unsafe code.
/// Tracks signing invocation counts so tests can prove rejected requests never
/// trigger the biometric prompt or signing path.
pub struct SoftwareSecureEnclaveSigner {
    seed: [u8; 32],
    spec: AppleSecureEnclaveKeySpec,
    gate: BiometricGateState,
    sign_invocations: AtomicU64,
}

impl SoftwareSecureEnclaveSigner {
    /// Construct a deterministic software enclave for iPhone Face ID (`shard 0`).
    #[must_use]
    pub fn iphone_se_for_ci(seed: [u8; 32]) -> Self {
        Self::new(
            seed,
            AppleSecureEnclaveKeySpec::iphone_face_id_primary("dev.onix.mesh.lease.iphone-se.ci"),
            BiometricGateState::Verified,
        )
    }

    /// Construct a deterministic software enclave for any hardware shard and policy.
    #[must_use]
    pub fn new(seed: [u8; 32], spec: AppleSecureEnclaveKeySpec, gate: BiometricGateState) -> Self {
        Self {
            seed,
            spec,
            gate,
            sign_invocations: AtomicU64::new(0),
        }
    }

    /// Number of times [`SecureEnclaveLeaseSigner::sign_digest`] was invoked.
    #[must_use]
    pub fn sign_invocations(&self) -> u64 {
        self.sign_invocations.load(Ordering::SeqCst)
    }

    fn derived_signing_key(&self) -> [u8; 32] {
        let mut material = Vec::with_capacity(48);
        material.extend_from_slice(&self.seed);
        material.extend_from_slice(&self.spec.shard_id.as_u32().to_le_bytes());
        material.extend_from_slice(self.spec.application_tag.as_bytes());
        *blake3_derive_key(SOFTWARE_SE_SIGNING_KEY_DOMAIN, &material).as_bytes()
    }

    fn compute_signature_bytes(
        &self,
        signing_digest: &[u8; 32],
        custody_policy: BiometricCustodyPolicy,
    ) -> Vec<u8> {
        let key = self.derived_signing_key();
        let mut msg_a = Vec::with_capacity(96);
        msg_a.extend_from_slice(SOFTWARE_SE_SIG_TAG_DOMAIN.as_bytes());
        msg_a.push(0x00);
        msg_a.extend_from_slice(&self.spec.shard_id.as_u32().to_le_bytes());
        msg_a.extend_from_slice(custody_policy.sec_access_control_flag().as_bytes());
        msg_a.push(0x00);
        msg_a.extend_from_slice(signing_digest);

        let r_half = blake3_keyed_hash(&key, &msg_a);
        let mut msg_b = msg_a;
        msg_b.extend_from_slice(r_half.as_bytes());
        let s_half = blake3_keyed_hash(&key, &msg_b);

        let mut sig = Vec::with_capacity(64);
        sig.extend_from_slice(r_half.as_bytes());
        sig.extend_from_slice(s_half.as_bytes());
        sig
    }
}

impl SecureEnclaveLeaseSigner for SoftwareSecureEnclaveSigner {
    fn key_spec(&self) -> &AppleSecureEnclaveKeySpec {
        &self.spec
    }

    fn public_key_fingerprint(&self) -> Blake3Digest {
        let mut material = Vec::with_capacity(64);
        material.extend_from_slice(&self.derived_signing_key());
        material.extend_from_slice(self.spec.key_label.as_bytes());
        blake3_derive_key(SOFTWARE_SE_PUBKEY_DOMAIN, &material)
    }

    fn sign_digest(
        &self,
        signing_digest: &[u8; 32],
        custody_policy: BiometricCustodyPolicy,
        _prompt_reason: &str,
    ) -> Result<HardwareSignatureAttestation, LeaseBridgeError> {
        self.sign_invocations.fetch_add(1, Ordering::SeqCst);
        match &self.gate {
            BiometricGateState::Verified => Ok(HardwareSignatureAttestation {
                shard_id: self.spec.shard_id,
                custody_policy,
                algorithm: self.spec.signing_algorithm,
                public_key_fingerprint: self.public_key_fingerprint(),
                signing_domain_digest: Blake3Digest::from_bytes(*signing_digest),
                signature_bytes: self.compute_signature_bytes(signing_digest, custody_policy),
                biometric_verified: true,
            }),
            BiometricGateState::Denied(reason) => Err(LeaseBridgeError::BiometricDenied {
                reason: reason.clone(),
            }),
        }
    }

    fn verify_attestation(
        &self,
        signing_digest: &[u8; 32],
        attestation: &HardwareSignatureAttestation,
    ) -> bool {
        if !attestation.biometric_verified
            || attestation.shard_id != self.spec.shard_id
            || attestation.algorithm != self.spec.signing_algorithm
            || attestation.public_key_fingerprint != self.public_key_fingerprint()
            || attestation.signing_domain_digest.as_bytes() != signing_digest
        {
            return false;
        }
        let expected = self.compute_signature_bytes(signing_digest, attestation.custody_policy);
        constant_time_eq(&attestation.signature_bytes, &expected)
    }
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}
