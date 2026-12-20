//! iPhone Apple Secure Enclave (Face ID) `onix.mesh.lease.v1` signer &
//! `aspen_quorum_auth` 128-byte attestation bridge for `onix-darwin`.
//!
//! Pure safe Rust (`#![forbid(unsafe_code)]`) with zero network/wall-clock/ambient
//! dependencies:
//! - Byte-for-byte canonical packed Preserves `UcanLeaseRequest` &
//!   `BiometricLeaseDecision` codec matching `OnixResearch/onix-mesh`
//!   (`preserves.rs`) and Aspen's `molten-preserves-core`.
//! - Apple Secure Enclave Face ID signer port ([`SecureEnclaveLeaseSigner`]),
//!   explicit Swift/`Security.framework` key specification
//!   ([`AppleSecureEnclaveKeySpec`]), and deterministic Linux CI software enclave
//!   ([`SoftwareSecureEnclaveSigner`]).
//! - Exact 128-byte `%req` wire descriptor and 32-byte `%audit` codec + reference
//!   evaluator matching `kernels/fleet/aspen_quorum_auth.nssa`.

#![forbid(unsafe_code)]

pub mod blake3_ref;
pub mod preserves;
pub mod quorum_wire;
pub mod signer;

pub use blake3_ref::{
    BLAKE3_REF_PREFIX, Blake3Digest, Blake3Hasher, blake3_derive_key, blake3_hash,
    blake3_keyed_hash, bytes_to_lower_hex,
};
pub use preserves::{
    ASPEN_FABRIC_PORT_LEASE_AUTHORITY, BiometricLeaseDecision, CanonicalIdentity,
    DEFAULT_MAX_UCAN_LEASE_TTL_SECS, DOMAIN_BIOMETRIC_LEASE_DECISION_V1,
    DOMAIN_UCAN_LEASE_SIGNING_V1, PRESERVES_HASH_ALGORITHM, PreservesLeaseError, UcanLeaseRequest,
    biometric_lease_decision_identity, encode_biometric_lease_decision, encode_ucan_lease_request,
    ucan_lease_signing_payload,
};
pub use quorum_wire::{
    ASPEN_QUORUM_AUDIT_LEN, ASPEN_QUORUM_MAX_SLOTS, ASPEN_QUORUM_MAX_TTL_SECS,
    ASPEN_QUORUM_REQ_LEN, ActionTier, AspenQuorumAuditRecord, AspenQuorumRequestDescriptor,
    DOMAIN_ASPEN_HOST_TAG_V1, HardwareShardId, QuorumDecisionCode, QuorumWireError,
    VerifiedSignatureSlot, evaluate_aspen_quorum_auth, host_tag_from_hostname,
};
pub use signer::{
    AppleKeyAlgorithm, AppleSecureEnclaveKeySpec, BiometricCustodyPolicy, BiometricGateState,
    HardwareSignatureAttestation, LeaseApprovalParams, LeaseBridgeError,
    SEC_ACCESS_CONTROL_BIOMETRY_CURRENT_SET, SEC_ACCESS_CONTROL_USER_PRESENCE,
    SEC_ATTR_KEY_TYPE_EC_SEC_PRIME_RANDOM, SEC_ATTR_TOKEN_ID_SECURE_ENCLAVE,
    SEC_KEY_ALGORITHM_ECDSA_X962_SHA256, SecureEnclaveLeaseSigner, SignedLeaseBundle,
    SoftwareSecureEnclaveSigner, approve_and_build_quorum_bundle,
};

#[cfg(test)]
mod tests {
    use super::*;

    fn smoke_lease_request() -> UcanLeaseRequest {
        UcanLeaseRequest::new(
            "req-smoke-1",
            "mesh-llm",
            "britton-mac-pro",
            vec!["read:photos/2026".to_string()],
            300,
            None,
        )
        .expect("smoke request must be valid")
    }

    #[test]
    fn blake3_ref_matches_official_vectors_single_and_multi_chunk() {
        // Official BLAKE3 empty-input test vector.
        assert_eq!(
            blake3_hash(b"").to_hex(),
            "af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262"
        );
        // Official BLAKE3 3-byte input [0, 1, 2].
        assert_eq!(
            blake3_hash(&[0u8, 1, 2]).to_hex(),
            "e1be4d7a8ab5560aa4199eea339849ba8e293d55ca0a81006726d184519e647f"
        );
        // Official BLAKE3 multi-chunk vectors: N bytes of (i % 251), verified against `b3sum`.
        let vectors = [
            (
                1024usize,
                "42214739f095a406f3fc83deb889744ac00df831c10daa55189b5d121c855af7",
            ),
            (
                1025usize,
                "d00278ae47eb27b34faecf67b4fe263f82d5412916c1ffd97c8cb7fb814b8444",
            ),
            (
                2048usize,
                "e776b6028c7cd22a4d0ba182a8bf62205d2ef576467e838ed6f2529b85fba24a",
            ),
            (
                3072usize,
                "b98cb0ff3623be03326b373de6b9095218513e64f1ee2edd2525c7ad1e5cffd2",
            ),
            (
                5120usize,
                "9cadc15fed8b5d854562b26a9536d9707cadeda9b143978f319ab34230535833",
            ),
        ];
        for (len, expected_hex) in vectors {
            let input: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
            assert_eq!(blake3_hash(&input).to_hex(), expected_hex, "len={len}");

            // Streaming uneven slices must produce the exact same digest.
            let mut hasher = Blake3Hasher::new();
            for chunk in input.chunks(37) {
                hasher.update(chunk);
            }
            assert_eq!(hasher.finalize().to_hex(), expected_hex, "stream len={len}");
        }
    }

    #[test]
    fn lease_request_validation_and_field_sensitivity() {
        assert_eq!(
            UcanLeaseRequest::new(
                " ",
                "mesh-llm",
                "britton-mac-pro",
                vec!["read:photos/2026".into()],
                300,
                None
            ),
            Err(PreservesLeaseError::EmptyField {
                field: "request_id"
            })
        );
        assert_eq!(
            UcanLeaseRequest::new(
                "req-1",
                "",
                "britton-mac-pro",
                vec!["read:photos/2026".into()],
                300,
                None
            ),
            Err(PreservesLeaseError::EmptyField {
                field: "requester_agent"
            })
        );
        assert_eq!(
            UcanLeaseRequest::new(
                "req-1",
                "mesh-llm",
                "  ",
                vec!["read:photos/2026".into()],
                300,
                None
            ),
            Err(PreservesLeaseError::EmptyField {
                field: "origin_host"
            })
        );
        assert_eq!(
            UcanLeaseRequest::new("req-1", "mesh-llm", "britton-mac-pro", vec![], 300, None),
            Err(PreservesLeaseError::EmptyScope)
        );
        assert_eq!(
            UcanLeaseRequest::new(
                "req-1",
                "mesh-llm",
                "britton-mac-pro",
                vec!["read:photos/2026".into()],
                0,
                None
            ),
            Err(PreservesLeaseError::InvalidTtl {
                ttl_secs: 0,
                max_secs: ASPEN_QUORUM_MAX_TTL_SECS
            })
        );
        assert_eq!(
            UcanLeaseRequest::new(
                "req-1",
                "mesh-llm",
                "britton-mac-pro",
                vec!["read:photos/2026".into()],
                ASPEN_QUORUM_MAX_TTL_SECS + 1,
                None
            ),
            Err(PreservesLeaseError::InvalidTtl {
                ttl_secs: ASPEN_QUORUM_MAX_TTL_SECS + 1,
                max_secs: ASPEN_QUORUM_MAX_TTL_SECS
            })
        );

        let base = smoke_lease_request();
        let base_id = ucan_lease_signing_payload(&base);
        let mut with_reason = base.clone();
        with_reason.reason = Some("audit".to_string());
        assert_ne!(
            ucan_lease_signing_payload(&with_reason).domain_digest,
            base_id.domain_digest
        );
        let mut diff_ttl = base.clone();
        diff_ttl.requested_ttl_secs = 301;
        assert_ne!(
            ucan_lease_signing_payload(&diff_ttl).domain_digest,
            base_id.domain_digest
        );

        // Decision receipt digest is domain-separated from request signing digest.
        let decision = BiometricLeaseDecision::Approved {
            request_id: base.request_id.clone(),
            approver_device: HardwareShardId::IphoneSecureEnclave
                .canonical_label()
                .to_string(),
            granted_scopes: base.scopes.clone(),
            expires_at_ms: 1_760_000_300_000,
        };
        let decision_id = biometric_lease_decision_identity(&decision);
        assert_eq!(
            decision_id.domain_context,
            DOMAIN_BIOMETRIC_LEASE_DECISION_V1
        );
        assert_ne!(decision_id.domain_digest, decision_id.content_digest);
        assert_ne!(decision_id.domain_digest, base_id.domain_digest);
    }

    #[test]
    fn exact_onix_mesh_golden_smoke_vector_and_cross_repo_blake3_match() {
        let req = smoke_lease_request();
        let id = ucan_lease_signing_payload(&req);

        assert_eq!(id.algorithm, PRESERVES_HASH_ALGORITHM);
        assert_eq!(id.domain_context, DOMAIN_UCAN_LEASE_SIGNING_V1);
        assert_eq!(id.canonical_bytes.len(), 88);
        assert_eq!(
            id.content_ref(),
            "blake3:ee9cb403505e0a9082b148eafea206488205f01ff2d028ed4435fe5ccd81e915"
        );
        assert_eq!(
            id.signing_domain_ref(),
            "blake3:7d44efcf8e020f05e8c2d7225f86ed78aac6094540f3942cb48f9c6eebbb47dc"
        );
        assert_eq!(
            bytes_to_lower_hex(&id.domain_digest_bytes()),
            "7d44efcf8e020f05e8c2d7225f86ed78aac6094540f3942cb48f9c6eebbb47dc"
        );
        assert_ne!(id.content_digest, id.domain_digest);
    }

    #[test]
    fn exact_onix_mesh_golden_multi_scope_vector_matches_preserves_rs() {
        // Cross-check the pinned golden vector from onix-mesh/crates/onix-mesh-protocol/src/preserves.rs
        let req = UcanLeaseRequest::new(
            "req-golden-001",
            "mesh-llm",
            "britton-mac-pro",
            vec![
                "read:photos/2026".to_string(),
                "read:notes/daily".to_string(),
            ],
            600,
            Some("index recent receipts".to_string()),
        )
        .expect("golden request must be valid");
        let id = ucan_lease_signing_payload(&req);

        assert_eq!(
            id.canonical_hex(),
            "b4b3127563616e2d6c656173652d72657175657374b10e7265712d676f6c64656e2d303031b1086d6573682d6c6c6db10f62726974746f6e2d6d61632d70726fb5b110726561643a70686f746f732f32303236b110726561643a6e6f7465732f6461696c7984b0020258b115696e64657820726563656e7420726563656970747384"
        );
        assert_eq!(
            id.content_ref(),
            "blake3:28bb2cd17d88ad0d966eaab12e6eda259cb085df8651412e1d5d1efd404e53a4"
        );
        assert_eq!(
            id.signing_domain_ref(),
            "blake3:e70d9e60ebac118ae105bb9cc4a64553fcdc050f446b7b25398edc185a549942"
        );
    }

    #[test]
    fn apple_secure_enclave_key_spec_matches_security_framework_constants() {
        let spec = AppleSecureEnclaveKeySpec::iphone_face_id_primary("dev.onix.mesh.lease.primary");
        assert!(spec.is_valid_secure_enclave_spec());
        assert_eq!(spec.sec_attr_token_id, "kSecAttrTokenIDSecureEnclave");
        assert_eq!(
            spec.sec_access_control_flag,
            "kSecAccessControlBiometryCurrentSet"
        );
        assert_eq!(spec.sec_key_algorithm, "ecdsaSignatureMessageX962SHA256");
        assert_eq!(spec.key_size_bits, 256);
        assert_eq!(spec.shard_id, HardwareShardId::IphoneSecureEnclave);
        assert_eq!(spec.application_tag, ASPEN_FABRIC_PORT_LEASE_AUTHORITY);

        let user_presence = AppleSecureEnclaveKeySpec::new(
            "dev.onix.mesh.lease.macpro",
            ASPEN_FABRIC_PORT_LEASE_AUTHORITY,
            BiometricCustodyPolicy::UserPresence,
            HardwareShardId::MacProSecureEnclave,
        );
        assert!(user_presence.is_valid_secure_enclave_spec());
        assert_eq!(
            user_presence.sec_access_control_flag,
            "kSecAccessControlUserPresence"
        );

        let json = serde_json::to_string(&spec).expect("serialize key spec");
        let parsed: AppleSecureEnclaveKeySpec =
            serde_json::from_str(&json).expect("deserialize key spec");
        assert_eq!(parsed, spec);
    }

    #[test]
    fn tier0_tier1_and_tier2_approvals_emit_exact_128_byte_wire_descriptors() {
        let req = smoke_lease_request();
        let iphone = SoftwareSecureEnclaveSigner::iphone_se_for_ci([0x11; 32]);
        let yubikey = SoftwareSecureEnclaveSigner::new(
            [0x22; 32],
            AppleSecureEnclaveKeySpec::new(
                "dev.onix.mesh.lease.yubikey",
                ASPEN_FABRIC_PORT_LEASE_AUTHORITY,
                BiometricCustodyPolicy::UserPresence,
                HardwareShardId::YubiKeyFido2,
            ),
            BiometricGateState::Verified,
        );

        // Tier 0 (Continuity): iPhone SE primary (shard 0) allowed with attenuated TTL (180 <= 300).
        let t0_params = LeaseApprovalParams::for_request_host(
            &req,
            ActionTier::Continuity,
            1_760_000_000,
            180,
            3_600,
            10,
            9,
        )
        .expect("tier 0 params");
        let t0 = approve_and_build_quorum_bundle(&iphone, &req, &t0_params)
            .expect("tier 0 approval with iPhone SE must succeed");
        assert_eq!(t0.quorum_wire_bytes.len(), ASPEN_QUORUM_REQ_LEN);
        assert_eq!(t0.quorum_audit.decision, QuorumDecisionCode::Allow);
        assert_eq!(t0.quorum_audit.distinct_shard_mask, 0b0001);
        assert_eq!(t0.quorum_audit.distinct_count, 1);
        assert_eq!(t0.quorum_audit.approved_ttl_secs, 180);
        assert_eq!(
            t0.request_identity.signing_domain_ref(),
            "blake3:7d44efcf8e020f05e8c2d7225f86ed78aac6094540f3942cb48f9c6eebbb47dc"
        );
        assert!(iphone.verify_attestation(
            &t0.request_identity.domain_digest_bytes(),
            &t0.primary_attestation
        ));

        // Verify exact byte-offset layout of the 128-byte wire descriptor.
        let wire = t0.quorum_wire_array();
        assert_eq!(u64::from_le_bytes(wire[0..8].try_into().unwrap()), 0); // action_tier
        assert_eq!(
            u64::from_le_bytes(wire[8..16].try_into().unwrap()),
            1_760_000_000
        ); // now_epoch
        assert_eq!(
            u64::from_le_bytes(wire[16..24].try_into().unwrap()),
            1_760_000_180
        ); // expires_at
        assert_eq!(u64::from_le_bytes(wire[24..32].try_into().unwrap()), 300); // requested_ttl
        assert_eq!(u64::from_le_bytes(wire[32..40].try_into().unwrap()), 180); // approved_ttl
        assert_eq!(u64::from_le_bytes(wire[40..48].try_into().unwrap()), 3_600); // max_ttl
        assert_eq!(u64::from_le_bytes(wire[48..56].try_into().unwrap()), 10); // nonce_seq
        assert_eq!(u64::from_le_bytes(wire[56..64].try_into().unwrap()), 9); // last_seen_nonce
        let expected_host = host_tag_from_hostname("britton-mac-pro").unwrap();
        assert_ne!(expected_host, 0);
        assert_eq!(
            u64::from_le_bytes(wire[64..72].try_into().unwrap()),
            expected_host
        ); // expected_host_tag
        assert_eq!(
            u64::from_le_bytes(wire[72..80].try_into().unwrap()),
            expected_host
        ); // signed_host_tag
        assert_eq!(u64::from_le_bytes(wire[80..88].try_into().unwrap()), 1); // sig_count
        assert_eq!(u32::from_le_bytes(wire[88..92].try_into().unwrap()), 0); // slot[0].shard_id = iPhone SE
        assert_eq!(u32::from_le_bytes(wire[92..96].try_into().unwrap()), 1); // slot[0].sig_verified = 1
        assert_eq!(&wire[96..120], &[0u8; 24]); // unused slots zeroed
        assert_eq!(u64::from_le_bytes(wire[120..128].try_into().unwrap()), 0); // reserved_zero

        let roundtrip =
            AspenQuorumRequestDescriptor::decode_wire(&wire).expect("wire decode roundtrip");
        assert_eq!(roundtrip, t0.quorum_descriptor);

        // Tier 1 (LeaseApproval): both iPhone SE (shard 0) and YubiKey FIDO2 (shard 2) succeed.
        let t1_params = LeaseApprovalParams::for_request_host(
            &req,
            ActionTier::LeaseApproval,
            1_760_000_000,
            300,
            3_600,
            11,
            10,
        )
        .expect("tier 1 params");
        let t1_iphone = approve_and_build_quorum_bundle(&iphone, &req, &t1_params)
            .expect("tier 1 with iPhone SE succeeds");
        assert_eq!(t1_iphone.quorum_audit.decision, QuorumDecisionCode::Allow);
        assert_eq!(t1_iphone.quorum_audit.distinct_shard_mask, 0b0001);

        let t1_yubi = approve_and_build_quorum_bundle(&yubikey, &req, &t1_params)
            .expect("tier 1 with YubiKey FIDO2 succeeds");
        assert_eq!(t1_yubi.quorum_audit.decision, QuorumDecisionCode::Allow);
        assert_eq!(t1_yubi.quorum_audit.distinct_shard_mask, 0b0100);

        // Tier 2 (RootCritical): 2-of-4 quorum (iPhone SE + Mac Pro SE) succeeds.
        let mut t2_params = LeaseApprovalParams::for_request_host(
            &req,
            ActionTier::RootCritical,
            1_760_000_000,
            240,
            86_400,
            12,
            11,
        )
        .expect("tier 2 params");
        t2_params
            .additional_verified_shards
            .push(VerifiedSignatureSlot::verified(
                HardwareShardId::MacProSecureEnclave,
            ));
        let t2 = approve_and_build_quorum_bundle(&iphone, &req, &t2_params)
            .expect("tier 2 with 2 distinct verified shards succeeds");
        assert_eq!(t2.quorum_audit.decision, QuorumDecisionCode::Allow);
        assert_eq!(t2.quorum_audit.distinct_shard_mask, 0b0011);
        assert_eq!(t2.quorum_audit.distinct_count, 2);
        assert_eq!(t2.quorum_audit.approved_ttl_secs, 240);
        let t2_wire = t2.quorum_wire_array();
        assert_eq!(u64::from_le_bytes(t2_wire[0..8].try_into().unwrap()), 2);
        assert_eq!(u64::from_le_bytes(t2_wire[80..88].try_into().unwrap()), 2);
        assert_eq!(u32::from_le_bytes(t2_wire[88..92].try_into().unwrap()), 0);
        assert_eq!(u32::from_le_bytes(t2_wire[92..96].try_into().unwrap()), 1);
        assert_eq!(u32::from_le_bytes(t2_wire[96..100].try_into().unwrap()), 1);
        assert_eq!(u32::from_le_bytes(t2_wire[100..104].try_into().unwrap()), 1);
    }

    #[test]
    fn fail_closed_rejections_occur_before_invoking_hardware_signer() {
        let req = smoke_lease_request(); // requested_ttl_secs = 300
        let iphone = SoftwareSecureEnclaveSigner::iphone_se_for_ci([0x33; 32]);
        let mac_pro = SoftwareSecureEnclaveSigner::new(
            [0x44; 32],
            AppleSecureEnclaveKeySpec::new(
                "dev.onix.mesh.lease.macpro",
                ASPEN_FABRIC_PORT_LEASE_AUTHORITY,
                BiometricCustodyPolicy::UserPresence,
                HardwareShardId::MacProSecureEnclave,
            ),
            BiometricGateState::Verified,
        );

        // 1. TTL escalation (approved 301 > requested 300)
        let ttl_esc = LeaseApprovalParams::for_request_host(
            &req,
            ActionTier::LeaseApproval,
            1_760_000_000,
            301,
            3_600,
            5,
            4,
        )
        .unwrap();
        let err = approve_and_build_quorum_bundle(&iphone, &req, &ttl_esc).unwrap_err();
        assert_eq!(
            err.quorum_decision_code(),
            Some(QuorumDecisionCode::TtlEscalation)
        );

        // 2. Zero approved TTL or max_ttl > 86400
        let zero_ttl = LeaseApprovalParams::for_request_host(
            &req,
            ActionTier::LeaseApproval,
            1_760_000_000,
            0,
            3_600,
            5,
            4,
        )
        .unwrap();
        assert_eq!(
            approve_and_build_quorum_bundle(&iphone, &req, &zero_ttl)
                .unwrap_err()
                .quorum_decision_code(),
            Some(QuorumDecisionCode::TtlEscalation)
        );
        let over_day = LeaseApprovalParams::for_request_host(
            &req,
            ActionTier::LeaseApproval,
            1_760_000_000,
            300,
            ASPEN_QUORUM_MAX_TTL_SECS + 1,
            5,
            4,
        )
        .unwrap();
        assert_eq!(
            approve_and_build_quorum_bundle(&iphone, &req, &over_day)
                .unwrap_err()
                .quorum_decision_code(),
            Some(QuorumDecisionCode::TtlEscalation)
        );

        // 3. Expired lease (expires_at <= now_epoch) & TTL window overflow (expires_at - now > max_ttl)
        let mut expired = LeaseApprovalParams::for_request_host(
            &req,
            ActionTier::LeaseApproval,
            1_760_000_500,
            300,
            3_600,
            5,
            4,
        )
        .unwrap();
        expired.expires_at_secs = Some(1_760_000_500);
        assert_eq!(
            approve_and_build_quorum_bundle(&iphone, &req, &expired)
                .unwrap_err()
                .quorum_decision_code(),
            Some(QuorumDecisionCode::ExpiredOrTtlOverflow)
        );
        expired.expires_at_secs = Some(1_760_000_500 + 3_601);
        assert_eq!(
            approve_and_build_quorum_bundle(&iphone, &req, &expired)
                .unwrap_err()
                .quorum_decision_code(),
            Some(QuorumDecisionCode::ExpiredOrTtlOverflow)
        );

        // 4. Replay nonce (nonce_seq == last_seen_nonce and nonce_seq < last_seen_nonce)
        let replay_eq = LeaseApprovalParams::for_request_host(
            &req,
            ActionTier::LeaseApproval,
            1_760_000_000,
            300,
            3_600,
            42,
            42,
        )
        .unwrap();
        assert_eq!(
            approve_and_build_quorum_bundle(&iphone, &req, &replay_eq)
                .unwrap_err()
                .quorum_decision_code(),
            Some(QuorumDecisionCode::ReplayNonce)
        );
        let replay_lt = LeaseApprovalParams::for_request_host(
            &req,
            ActionTier::LeaseApproval,
            1_760_000_000,
            300,
            3_600,
            41,
            42,
        )
        .unwrap();
        assert_eq!(
            approve_and_build_quorum_bundle(&iphone, &req, &replay_lt)
                .unwrap_err()
                .quorum_decision_code(),
            Some(QuorumDecisionCode::ReplayNonce)
        );

        // 5. Host binding mismatch and zero host tag
        let mut bad_host = LeaseApprovalParams::for_request_host(
            &req,
            ActionTier::LeaseApproval,
            1_760_000_000,
            300,
            3_600,
            5,
            4,
        )
        .unwrap();
        bad_host.signed_host_tag ^= 1;
        assert_eq!(
            approve_and_build_quorum_bundle(&iphone, &req, &bad_host)
                .unwrap_err()
                .quorum_decision_code(),
            Some(QuorumDecisionCode::HostMismatch)
        );
        bad_host.expected_host_tag = 0;
        bad_host.signed_host_tag = 0;
        assert_eq!(
            approve_and_build_quorum_bundle(&iphone, &req, &bad_host)
                .unwrap_err()
                .quorum_decision_code(),
            Some(QuorumDecisionCode::HostMismatch)
        );

        // 6. Duplicate shard (two iPhone SE slots attempting to fake 2-of-4 quorum)
        let mut dup_shard = LeaseApprovalParams::for_request_host(
            &req,
            ActionTier::RootCritical,
            1_760_000_000,
            300,
            3_600,
            5,
            4,
        )
        .unwrap();
        dup_shard
            .additional_verified_shards
            .push(VerifiedSignatureSlot::verified(
                HardwareShardId::IphoneSecureEnclave,
            ));
        assert_eq!(
            approve_and_build_quorum_bundle(&iphone, &req, &dup_shard)
                .unwrap_err()
                .quorum_decision_code(),
            Some(QuorumDecisionCode::DuplicateShard)
        );

        // 7. Unverified co-signer slot
        let mut unverified_cosigner = LeaseApprovalParams::for_request_host(
            &req,
            ActionTier::RootCritical,
            1_760_000_000,
            300,
            3_600,
            5,
            4,
        )
        .unwrap();
        unverified_cosigner
            .additional_verified_shards
            .push(VerifiedSignatureSlot::unverified(
                HardwareShardId::YubiKeyFido2,
            ));
        assert_eq!(
            approve_and_build_quorum_bundle(&iphone, &req, &unverified_cosigner)
                .unwrap_err()
                .quorum_decision_code(),
            Some(QuorumDecisionCode::UnverifiedSig)
        );

        // 8. Tier 2 with only 1 shard (QuorumNotMet)
        let t2_single = LeaseApprovalParams::for_request_host(
            &req,
            ActionTier::RootCritical,
            1_760_000_000,
            300,
            3_600,
            5,
            4,
        )
        .unwrap();
        assert_eq!(
            approve_and_build_quorum_bundle(&iphone, &req, &t2_single)
                .unwrap_err()
                .quorum_decision_code(),
            Some(QuorumDecisionCode::QuorumNotMet)
        );

        // 9. Tier 0 without iPhone SE (MacPro SE only -> IphoneSeRequired)
        let t0_macpro = LeaseApprovalParams::for_request_host(
            &req,
            ActionTier::Continuity,
            1_760_000_000,
            300,
            3_600,
            5,
            4,
        )
        .unwrap();
        assert_eq!(
            approve_and_build_quorum_bundle(&mac_pro, &req, &t0_macpro)
                .unwrap_err()
                .quorum_decision_code(),
            Some(QuorumDecisionCode::IphoneSeRequired)
        );

        // 10. Tier 1 with MacPro SE only (ApproverNotAuthorized)
        let t1_macpro = LeaseApprovalParams::for_request_host(
            &req,
            ActionTier::LeaseApproval,
            1_760_000_000,
            300,
            3_600,
            5,
            4,
        )
        .unwrap();
        assert_eq!(
            approve_and_build_quorum_bundle(&mac_pro, &req, &t1_macpro)
                .unwrap_err()
                .quorum_decision_code(),
            Some(QuorumDecisionCode::ApproverNotAuthorized)
        );

        // CRITICAL INVARIANT: Not a single rejected request invoked either hardware signer!
        assert_eq!(iphone.sign_invocations(), 0);
        assert_eq!(mac_pro.sign_invocations(), 0);
    }

    #[test]
    fn biometric_prompt_denial_and_raw_kernel_negative_controls_fail_closed() {
        let req = smoke_lease_request();
        let denied_signer = SoftwareSecureEnclaveSigner::new(
            [0x55; 32],
            AppleSecureEnclaveKeySpec::iphone_face_id_primary("dev.onix.mesh.lease.denied"),
            BiometricGateState::Denied("Face ID cancelled by user".to_string()),
        );
        let params = LeaseApprovalParams::for_request_host(
            &req,
            ActionTier::LeaseApproval,
            1_760_000_000,
            300,
            3_600,
            2,
            1,
        )
        .unwrap();
        let err = approve_and_build_quorum_bundle(&denied_signer, &req, &params).unwrap_err();
        assert!(matches!(err, LeaseBridgeError::BiometricDenied { .. }));
        assert_eq!(denied_signer.sign_invocations(), 1);

        // Build a valid 128-byte buffer and test raw `evaluate_aspen_quorum_auth` negative mutations
        // matching all 14 error codes in `kernels/fleet/aspen_quorum_auth.nssa`.
        let ok_signer = SoftwareSecureEnclaveSigner::iphone_se_for_ci([0x66; 32]);
        let bundle = approve_and_build_quorum_bundle(&ok_signer, &req, &params).unwrap();
        let base = bundle.quorum_wire_array();
        assert_eq!(
            evaluate_aspen_quorum_auth(&base).decision,
            QuorumDecisionCode::Allow
        );

        // -1: BadLen
        assert_eq!(
            evaluate_aspen_quorum_auth(&base[..127]).decision,
            QuorumDecisionCode::BadLen
        );
        // -2: BadTier
        let mut bad_tier = base;
        bad_tier[0..8].copy_from_slice(&3u64.to_le_bytes());
        assert_eq!(
            evaluate_aspen_quorum_auth(&bad_tier).decision,
            QuorumDecisionCode::BadTier
        );
        // -9: UnknownShard (shard_id = 4)
        let mut bad_shard = base;
        bad_shard[88..92].copy_from_slice(&4u32.to_le_bytes());
        assert_eq!(
            evaluate_aspen_quorum_auth(&bad_shard).decision,
            QuorumDecisionCode::UnknownShard
        );
        // -14: NonzeroReserved
        let mut bad_res = base;
        bad_res[120..128].copy_from_slice(&1u64.to_le_bytes());
        let audit_res = evaluate_aspen_quorum_auth(&bad_res);
        assert_eq!(audit_res.decision, QuorumDecisionCode::NonzeroReserved);
        assert_eq!(audit_res.approved_ttl_secs, 0);

        // Audit record 32-byte roundtrip
        let audit_bytes = bundle.quorum_audit.encode_wire();
        assert_eq!(audit_bytes.len(), ASPEN_QUORUM_AUDIT_LEN);
        assert_eq!(
            AspenQuorumAuditRecord::decode_wire(&audit_bytes).unwrap(),
            bundle.quorum_audit
        );

        // Tampered signature attestation fails verification fail-closed.
        let mut tampered = bundle.primary_attestation.clone();
        tampered.signature_bytes[0] ^= 0xff;
        assert!(
            !ok_signer
                .verify_attestation(&bundle.request_identity.domain_digest_bytes(), &tampered)
        );
    }

    #[test]
    fn evaluate_aspen_quorum_auth_covers_all_14_deny_codes_and_4_of_4_quorum() {
        let req = smoke_lease_request();
        let iphone = SoftwareSecureEnclaveSigner::iphone_se_for_ci([0x77; 32]);
        let mut params = LeaseApprovalParams::for_request_host(
            &req,
            ActionTier::RootCritical,
            1_760_000_000,
            300,
            3_600,
            99,
            98,
        )
        .unwrap();
        params.additional_verified_shards = vec![
            VerifiedSignatureSlot::verified(HardwareShardId::MacProSecureEnclave),
            VerifiedSignatureSlot::verified(HardwareShardId::YubiKeyFido2),
            VerifiedSignatureSlot::verified(HardwareShardId::OfflineMetal),
        ];

        let bundle = approve_and_build_quorum_bundle(&iphone, &req, &params)
            .expect("4-of-4 quorum must succeed");
        assert_eq!(bundle.quorum_audit.decision, QuorumDecisionCode::Allow);
        assert_eq!(bundle.quorum_audit.distinct_shard_mask, 0b1111);
        assert_eq!(bundle.quorum_audit.distinct_count, 4);
        assert_eq!(bundle.quorum_audit.approved_ttl_secs, 300);

        let base = bundle.quorum_wire_array();
        // -3: ExpiredOrTtlOverflow
        let mut m = base;
        m[16..24].copy_from_slice(&1_760_000_000u64.to_le_bytes());
        assert_eq!(
            evaluate_aspen_quorum_auth(&m).decision,
            QuorumDecisionCode::ExpiredOrTtlOverflow
        );
        // -4: TtlEscalation
        let mut m = base;
        m[32..40].copy_from_slice(&301u64.to_le_bytes());
        assert_eq!(
            evaluate_aspen_quorum_auth(&m).decision,
            QuorumDecisionCode::TtlEscalation
        );
        // -5: ReplayNonce
        let mut m = base;
        m[48..56].copy_from_slice(&98u64.to_le_bytes());
        assert_eq!(
            evaluate_aspen_quorum_auth(&m).decision,
            QuorumDecisionCode::ReplayNonce
        );
        // -6: HostMismatch
        let mut m = base;
        m[72..80].copy_from_slice(&0u64.to_le_bytes());
        assert_eq!(
            evaluate_aspen_quorum_auth(&m).decision,
            QuorumDecisionCode::HostMismatch
        );
        // -7: BadSigCount (0 and 5)
        let mut m = base;
        m[80..88].copy_from_slice(&0u64.to_le_bytes());
        assert_eq!(
            evaluate_aspen_quorum_auth(&m).decision,
            QuorumDecisionCode::BadSigCount
        );
        m[80..88].copy_from_slice(&5u64.to_le_bytes());
        assert_eq!(
            evaluate_aspen_quorum_auth(&m).decision,
            QuorumDecisionCode::BadSigCount
        );
        // -8: UnverifiedSig
        let mut m = base;
        m[92..96].copy_from_slice(&0u32.to_le_bytes());
        assert_eq!(
            evaluate_aspen_quorum_auth(&m).decision,
            QuorumDecisionCode::UnverifiedSig
        );
        // -10: DuplicateShard
        let mut m = base;
        m[96..100].copy_from_slice(&0u32.to_le_bytes());
        assert_eq!(
            evaluate_aspen_quorum_auth(&m).decision,
            QuorumDecisionCode::DuplicateShard
        );
        // -11: IphoneSeRequired (Tier 0 with only shard 1)
        let mut m = base;
        m[0..8].copy_from_slice(&0u64.to_le_bytes());
        m[80..88].copy_from_slice(&1u64.to_le_bytes());
        m[88..92].copy_from_slice(&1u32.to_le_bytes());
        assert_eq!(
            evaluate_aspen_quorum_auth(&m).decision,
            QuorumDecisionCode::IphoneSeRequired
        );
        // -12: ApproverNotAuthorized (Tier 1 with only shard 3 OfflineMetal)
        let mut m = base;
        m[0..8].copy_from_slice(&1u64.to_le_bytes());
        m[80..88].copy_from_slice(&1u64.to_le_bytes());
        m[88..92].copy_from_slice(&3u32.to_le_bytes());
        assert_eq!(
            evaluate_aspen_quorum_auth(&m).decision,
            QuorumDecisionCode::ApproverNotAuthorized
        );
        // -13: QuorumNotMet (Tier 2 with only 1 shard)
        let mut m = base;
        m[80..88].copy_from_slice(&1u64.to_le_bytes());
        assert_eq!(
            evaluate_aspen_quorum_auth(&m).decision,
            QuorumDecisionCode::QuorumNotMet
        );
    }

    #[test]
    fn golden_host_tag_matches_onix_mesh_aspen_bit_for_bit() {
        assert_eq!(DOMAIN_ASPEN_HOST_TAG_V1, "onix.mesh.aspen.host-tag.v1");
        let tag = host_tag_from_hostname("britton-mac-pro").expect("valid host tag");
        assert_eq!(tag, 0x5a5f_3593_4d5c_a9fd);
        assert_eq!(format!("{tag:#018x}"), "0x5a5f35934d5ca9fd");
        assert_eq!(
            host_tag_from_hostname("   "),
            Err(QuorumWireError::EmptyHostname)
        );
    }

    #[test]
    fn hardening_rejects_disabled_biometric_prompt_and_mismatched_custody_policy() {
        let req = smoke_lease_request();
        let params = LeaseApprovalParams::for_request_host(
            &req,
            ActionTier::LeaseApproval,
            1_760_000_000,
            300,
            3_600,
            7,
            6,
        )
        .unwrap();

        // 1. Key spec with requires_biometric_prompt == false MUST fail closed before signing.
        let mut no_prompt_spec =
            AppleSecureEnclaveKeySpec::iphone_face_id_primary("dev.onix.mesh.lease.no-prompt");
        no_prompt_spec.requires_biometric_prompt = false;
        assert!(!no_prompt_spec.is_valid_secure_enclave_spec());
        let no_prompt_signer = SoftwareSecureEnclaveSigner::new(
            [0x88; 32],
            no_prompt_spec,
            BiometricGateState::Verified,
        );
        assert_eq!(
            approve_and_build_quorum_bundle(&no_prompt_signer, &req, &params),
            Err(LeaseBridgeError::InvalidKeySpec)
        );
        assert_eq!(no_prompt_signer.sign_invocations(), 0);

        // 2. Signer returning a downgraded custody_policy MUST fail post-sign attestation check.
        struct DowngradingSigner {
            inner: SoftwareSecureEnclaveSigner,
        }
        impl SecureEnclaveLeaseSigner for DowngradingSigner {
            fn key_spec(&self) -> &AppleSecureEnclaveKeySpec {
                self.inner.key_spec()
            }
            fn public_key_fingerprint(&self) -> Blake3Digest {
                self.inner.public_key_fingerprint()
            }
            fn sign_digest(
                &self,
                signing_digest: &[u8; 32],
                _custody_policy: BiometricCustodyPolicy,
                prompt_reason: &str,
            ) -> Result<HardwareSignatureAttestation, LeaseBridgeError> {
                self.inner.sign_digest(
                    signing_digest,
                    BiometricCustodyPolicy::UserPresence,
                    prompt_reason,
                )
            }
            fn verify_attestation(
                &self,
                signing_digest: &[u8; 32],
                attestation: &HardwareSignatureAttestation,
            ) -> bool {
                self.inner.verify_attestation(signing_digest, attestation)
            }
        }

        let downgrading = DowngradingSigner {
            inner: SoftwareSecureEnclaveSigner::iphone_se_for_ci([0x99; 32]),
        };
        assert_eq!(
            approve_and_build_quorum_bundle(&downgrading, &req, &params),
            Err(LeaseBridgeError::InvalidHardwareAttestation)
        );
    }
}
