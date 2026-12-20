// SPDX-License-Identifier: Apache-2.0

import COnixMeshFFI
import Foundation
import XCTest
@testable import OnixSecureEnclaveLease

// MARK: - Cross-Repo Pinned Golden Vectors

private enum CrossRepoGoldenVectors {
    // Pinned smoke vector (`req-smoke-1`) matching:
    // - OnixResearch/onix-mesh: crates/onix-mesh-protocol/src/preserves.rs
    // - OnixResearch/onix-darwin: crates/onix-darwin-aspen-lease/src/lib.rs
    static let smokeCanonicalHex =
        "b4b3127563616e2d6c656173652d72657175657374b10b7265712d736d6f6b652d31b1086d6573682d6c6c6db10f62726974746f6e2d6d61632d70726fb5b110726561643a70686f746f732f3230323684b002012cb10084"
    static let smokeCanonicalLen = 88
    static let smokeContentRefHex =
        "ee9cb403505e0a9082b148eafea206488205f01ff2d028ed4435fe5ccd81e915"
    static let smokeSigningDomainRefHex =
        "7d44efcf8e020f05e8c2d7225f86ed78aac6094540f3942cb48f9c6eebbb47dc"

    // Pinned multi-scope vector (`req-golden-001`) matching onix-mesh & onix-darwin-aspen-lease.
    static let multiScopeCanonicalHex =
        "b4b3127563616e2d6c656173652d72657175657374b10e7265712d676f6c64656e2d303031b1086d6573682d6c6c6db10f62726974746f6e2d6d61632d70726fb5b110726561643a70686f746f732f32303236b110726561643a6e6f7465732f6461696c7984b0020258b115696e64657820726563656e7420726563656970747384"
    static let multiScopeContentRefHex =
        "28bb2cd17d88ad0d966eaab12e6eda259cb085df8651412e1d5d1efd404e53a4"
    static let multiScopeSigningDomainRefHex =
        "e70d9e60ebac118ae105bb9cc4a64553fcdc050f446b7b25398edc185a549942"

    // Pinned host tag (`onix.mesh.aspen.host-tag.v1`, "britton-mac-pro").
    static let brittonMacProHostTag: UInt64 = 0x5a5f_3593_4d5c_a9fd

    // Pinned 128-byte `aspen_quorum_auth` wire descriptor for Tier 0 Continuity:
    // now=1760000000, expires=1760000180, req_ttl=300, approved_ttl=180, max_ttl=3600,
    // nonce=10, last_seen=9, host_tag=0x5a5f35934d5ca9fd, sig_count=1, slot[0]=(0 [iPhone_SE], 1).
    static let goldenTier0QuorumWireHex =
        "00000000000000000078e76800000000b478e768000000002c01000000000000b400000000000000100e0000000000000a000000000000000900000000000000fda95c4d93355f5afda95c4d93355f5a010000000000000000000000010000000000000000000000000000000000000000000000000000000000000000000000"

    // Pinned 32-byte `aspen_quorum_auth` ALLOW audit record for the Tier 0 descriptor above.
    static let goldenTier0AuditWireHex =
        "000000000000000001000000000000000100000000000000b400000000000000"
}

// MARK: - Deterministic Swift 6 Test Doubles

private actor SignerRecorder {
    private(set) var invocations: Int = 0
    private(set) var lastPrompt: String?
    private(set) var lastDigest: Data?

    func record(digest: Data, prompt: String) {
        invocations += 1
        lastDigest = digest
        lastPrompt = prompt
    }
}

private struct DeterministicTestSigner: SecureEnclaveLeaseSignerPort {
    let keySpec: AppleSecureEnclaveKeySpec
    let denyReason: String?
    let recorder: SignerRecorder

    init(
        keySpec: AppleSecureEnclaveKeySpec = .iphoneFaceIDPrimary(),
        denyReason: String? = nil,
        recorder: SignerRecorder = SignerRecorder()
    ) {
        self.keySpec = keySpec
        self.denyReason = denyReason
        self.recorder = recorder
    }

    func signDigest(
        _ signingDigest: Data,
        promptReason: String
    ) async throws -> HardwareSignatureAttestation {
        await recorder.record(digest: signingDigest, prompt: promptReason)
        if let denyReason {
            throw SecureEnclaveLeaseError.biometricDenied(denyReason)
        }
        guard let shard = keySpec.hardwareShardId else {
            throw SecureEnclaveLeaseError.invalidKeySpec
        }
        return HardwareSignatureAttestation(
            shardId: shard,
            custodyPolicy: keySpec.accessControl,
            publicKeyExternalRepresentation: Data(repeating: 0x04, count: 65),
            signingDomainDigest: signingDigest,
            signatureBytes: Data(repeating: 0x30, count: 70),
            biometricVerified: true
        )
    }
}

private struct PinnedGoldenFFIBackend: OnixMeshFFIBackend {
    func computeLeaseSigningPayload(_ request: UcanLeaseRequest) throws -> LeaseSigningPayload {
        if request.requestId == "req-smoke-1" {
            return try LeaseSigningPayload(
                canonicalBytes: OnixHexCodec.decodeHex(CrossRepoGoldenVectors.smokeCanonicalHex),
                contentRefDigest: OnixHexCodec.decodeHex(CrossRepoGoldenVectors.smokeContentRefHex),
                signingDomainDigest: OnixHexCodec.decodeHex(CrossRepoGoldenVectors.smokeSigningDomainRefHex)
            )
        }
        if request.requestId == "req-golden-001" {
            return try LeaseSigningPayload(
                canonicalBytes: OnixHexCodec.decodeHex(CrossRepoGoldenVectors.multiScopeCanonicalHex),
                contentRefDigest: OnixHexCodec.decodeHex(CrossRepoGoldenVectors.multiScopeContentRefHex),
                signingDomainDigest: OnixHexCodec.decodeHex(CrossRepoGoldenVectors.multiScopeSigningDomainRefHex)
            )
        }
        throw SecureEnclaveLeaseError.ffiError(
            function: "onix_mesh_lease_signing_payload",
            code: ONIX_MESH_ERR_INVALID_INPUT
        )
    }

    func verifyQuorumAttestation(_ wireBytes: Data) throws -> AspenQuorumAuditRecord {
        let descriptor = try AspenQuorumRequestDescriptor.decodeWire(wireBytes)
        var mask: UInt64 = 0
        for slot in descriptor.slots {
            mask |= slot.shardId.maskBit
        }
        return AspenQuorumAuditRecord(
            decision: .allow,
            distinctShardMask: mask,
            distinctCount: UInt64((mask & 0x0f).nonzeroBitCount),
            approvedTtlSecs: descriptor.approvedTtlSecs
        )
    }

    func isDropTransitionAllowed(from: MeshDropState, to: MeshDropState) throws -> Bool {
        switch (from, to) {
        case (.offered, .accepted),
            (.offered, .rejected),
            (.offered, .cancelled),
            (.accepted, .streaming),
            (.accepted, .cancelled),
            (.streaming, .verified),
            (.streaming, .cancelled):
            return true
        default:
            return false
        }
    }

    func validateDropFilename(_ filename: String) throws {
        let trimmed = filename.trimmingCharacters(in: .whitespacesAndNewlines)
        if trimmed.isEmpty
            || filename.utf8.count > 255
            || filename.contains("/")
            || filename.contains("\\")
            || filename.contains("..")
            || filename.contains("\0")
        {
            throw SecureEnclaveLeaseError.ffiError(
                function: "onix_mesh_validate_drop_filename",
                code: ONIX_MESH_ERR_INVALID_INPUT
            )
        }
    }

    func ffiVersion() -> String {
        "pinned-golden-test"
    }
}

// MARK: - Golden Wire Parity Tests

final class GoldenWireParityTests: XCTestCase {
    func testExact128ByteAspenQuorumWireAnd32ByteAuditParity() throws {
        let descriptor = AspenQuorumRequestDescriptor(
            actionTier: .continuity,
            nowEpochSecs: 1_760_000_000,
            expiresAtSecs: 1_760_000_180,
            requestedTtlSecs: 300,
            approvedTtlSecs: 180,
            maxTtlSecs: 3_600,
            nonceSeq: 10,
            lastSeenNonce: 9,
            expectedHostTag: CrossRepoGoldenVectors.brittonMacProHostTag,
            signedHostTag: CrossRepoGoldenVectors.brittonMacProHostTag,
            slots: [.verified(.iphoneSecureEnclave)],
            reservedZero: 0
        )

        let wire = descriptor.encodeWire()
        XCTAssertEqual(wire.count, OnixMeshLeaseConstants.aspenQuorumReqLen)
        XCTAssertEqual(
            OnixHexCodec.encodeLowerHex(wire),
            CrossRepoGoldenVectors.goldenTier0QuorumWireHex
        )

        // Verify exact byte offsets matching kernels/fleet/aspen_quorum_auth.nssa.
        XCTAssertEqual(OnixWireLE.readUInt64(wire, offset: 0), 0)
        XCTAssertEqual(OnixWireLE.readUInt64(wire, offset: 8), 1_760_000_000)
        XCTAssertEqual(OnixWireLE.readUInt64(wire, offset: 16), 1_760_000_180)
        XCTAssertEqual(OnixWireLE.readUInt64(wire, offset: 24), 300)
        XCTAssertEqual(OnixWireLE.readUInt64(wire, offset: 32), 180)
        XCTAssertEqual(OnixWireLE.readUInt64(wire, offset: 40), 3_600)
        XCTAssertEqual(OnixWireLE.readUInt64(wire, offset: 48), 10)
        XCTAssertEqual(OnixWireLE.readUInt64(wire, offset: 56), 9)
        XCTAssertEqual(OnixWireLE.readUInt64(wire, offset: 64), 0x5a5f_3593_4d5c_a9fd)
        XCTAssertEqual(OnixWireLE.readUInt64(wire, offset: 72), 0x5a5f_3593_4d5c_a9fd)
        XCTAssertEqual(OnixWireLE.readUInt64(wire, offset: 80), 1)
        XCTAssertEqual(OnixWireLE.readUInt32(wire, offset: 88), 0) // Shard 0 = iPhone_SE
        XCTAssertEqual(OnixWireLE.readUInt32(wire, offset: 92), 1) // sig_verified = 1
        XCTAssertEqual(wire.subdata(in: 96..<120), Data(repeating: 0, count: 24))
        XCTAssertEqual(OnixWireLE.readUInt64(wire, offset: 120), 0)

        let decoded = try AspenQuorumRequestDescriptor.decodeWire(wire)
        XCTAssertEqual(decoded, descriptor)

        // Exact 32-byte audit wire parity.
        let auditBytes = try OnixHexCodec.decodeHex(CrossRepoGoldenVectors.goldenTier0AuditWireHex)
        let audit = try AspenQuorumAuditRecord.decodeWire(auditBytes)
        XCTAssertEqual(audit.decision, .allow)
        XCTAssertEqual(audit.distinctShardMask, 0b0001)
        XCTAssertEqual(audit.distinctCount, 1)
        XCTAssertEqual(audit.approvedTtlSecs, 180)
        XCTAssertEqual(
            OnixHexCodec.encodeLowerHex(audit.encodeWire()),
            CrossRepoGoldenVectors.goldenTier0AuditWireHex
        )
    }

    func testAppleSecureEnclaveKeySpecMatchesSecurityFrameworkAndRustJson() throws {
        let spec = AppleSecureEnclaveKeySpec.iphoneFaceIDPrimary()
        XCTAssertTrue(spec.isValidSecureEnclaveSpec)
        XCTAssertEqual(spec.applicationTag, "onix.mesh.lease.v1")
        XCTAssertEqual(spec.secAttrTokenID, "kSecAttrTokenIDSecureEnclave")
        XCTAssertEqual(spec.secAttrKeyType, "kSecAttrKeyTypeECSECPrimeRandom")
        XCTAssertEqual(spec.keySizeBits, 256)
        XCTAssertEqual(spec.secAccessControlFlag, "kSecAccessControlBiometryCurrentSet")
        XCTAssertEqual(spec.secKeyAlgorithm, "ecdsaSignatureMessageX962SHA256")
        XCTAssertEqual(spec.hardwareShardId, .iphoneSecureEnclave)
        XCTAssertTrue(spec.requiresBiometricPrompt)

        let encoded = try JSONEncoder().encode(spec)
        let decoded = try JSONDecoder().decode(AppleSecureEnclaveKeySpec.self, from: encoded)
        XCTAssertEqual(decoded, spec)

        // Disabled biometric prompt MUST fail closed.
        let disabled = AppleSecureEnclaveKeySpec(
            keyLabel: "dev.onix.mesh.lease.disabled",
            requiresBiometricPrompt: false
        )
        XCTAssertFalse(disabled.isValidSecureEnclaveSpec)
    }

    func testBridgeApprovalSignsExact88ByteDigestAndDisplaysFaceIDPromptFields() async throws {
        let request = try UcanLeaseRequest(
            requestId: "req-smoke-1",
            requesterAgent: "mesh-llm",
            originHost: "britton-mac-pro",
            scopes: ["read:photos/2026"],
            requestedTtlSecs: 300,
            reason: nil
        )
        let params = LeaseApprovalParams(
            actionTier: .continuity,
            nowEpochSecs: 1_760_000_000,
            approvedTtlSecs: 180,
            maxTtlSecs: 3_600,
            nonceSeq: 10,
            lastSeenNonce: 9,
            expectedHostTag: OnixMeshLeaseConstants.goldenBrittonMacProHostTag,
            signedHostTag: OnixMeshLeaseConstants.goldenBrittonMacProHostTag
        )
        let recorder = SignerRecorder()
        let bridge = SecureEnclaveLeaseBridge(
            signer: DeterministicTestSigner(recorder: recorder),
            ffi: PinnedGoldenFFIBackend()
        )

        let bundle = try await bridge.approveAndBuildQuorumBundle(
            request: request,
            params: params
        )

        // Pin exact 88-byte Preserves canonical digest + BLAKE3 refs.
        XCTAssertEqual(bundle.signingPayload.canonicalBytes.count, CrossRepoGoldenVectors.smokeCanonicalLen)
        XCTAssertEqual(
            bundle.signingPayload.canonicalHex,
            CrossRepoGoldenVectors.smokeCanonicalHex
        )
        XCTAssertEqual(
            bundle.signingPayload.contentRef,
            "blake3:\(CrossRepoGoldenVectors.smokeContentRefHex)"
        )
        XCTAssertEqual(
            bundle.signingPayload.signingDomainRef,
            "blake3:\(CrossRepoGoldenVectors.smokeSigningDomainRefHex)"
        )

        // Pin exact 128-byte aspen_quorum_auth wire hex.
        XCTAssertEqual(bundle.quorumWireBytes.count, 128)
        XCTAssertEqual(bundle.quorumWireHex, CrossRepoGoldenVectors.goldenTier0QuorumWireHex)
        XCTAssertEqual(bundle.quorumAudit.decision, .allow)

        // Verify Face ID LAContext prompt displays agent, host, scopes, and approved_ttl_secs.
        let recordedPrompt = await recorder.lastPrompt
        let recordedInvocations = await recorder.invocations
        XCTAssertEqual(recordedInvocations, 1)
        XCTAssertEqual(recordedPrompt, bundle.promptReason)
        XCTAssertTrue(bundle.promptReason.contains("mesh-llm"))
        XCTAssertTrue(bundle.promptReason.contains("britton-mac-pro"))
        XCTAssertTrue(bundle.promptReason.contains("read:photos/2026"))
        XCTAssertTrue(bundle.promptReason.contains("180s"))
    }

    func testPreSignGuardsFailClosedBeforeInvokingSecureEnclaveSigner() async throws {
        let request = try UcanLeaseRequest(
            requestId: "req-smoke-1",
            requesterAgent: "mesh-llm",
            originHost: "britton-mac-pro",
            scopes: ["read:photos/2026"],
            requestedTtlSecs: 300,
            reason: nil
        )
        let recorder = SignerRecorder()
        let bridge = SecureEnclaveLeaseBridge(
            signer: DeterministicTestSigner(recorder: recorder),
            ffi: PinnedGoldenFFIBackend()
        )

        let rejectedCases: [(String, LeaseApprovalParams, QuorumDecisionCode)] = [
            (
                "TTL escalation",
                LeaseApprovalParams(
                    actionTier: .leaseApproval,
                    nowEpochSecs: 1_760_000_000,
                    approvedTtlSecs: 301,
                    nonceSeq: 10,
                    lastSeenNonce: 9,
                    expectedHostTag: CrossRepoGoldenVectors.brittonMacProHostTag,
                    signedHostTag: CrossRepoGoldenVectors.brittonMacProHostTag
                ),
                .ttlEscalation
            ),
            (
                "Replay nonce",
                LeaseApprovalParams(
                    actionTier: .leaseApproval,
                    nowEpochSecs: 1_760_000_000,
                    approvedTtlSecs: 180,
                    nonceSeq: 9,
                    lastSeenNonce: 9,
                    expectedHostTag: CrossRepoGoldenVectors.brittonMacProHostTag,
                    signedHostTag: CrossRepoGoldenVectors.brittonMacProHostTag
                ),
                .replayNonce
            ),
            (
                "Host mismatch",
                LeaseApprovalParams(
                    actionTier: .leaseApproval,
                    nowEpochSecs: 1_760_000_000,
                    approvedTtlSecs: 180,
                    nonceSeq: 10,
                    lastSeenNonce: 9,
                    expectedHostTag: CrossRepoGoldenVectors.brittonMacProHostTag,
                    signedHostTag: CrossRepoGoldenVectors.brittonMacProHostTag ^ 1
                ),
                .hostMismatch
            ),
            (
                "Duplicate shard",
                LeaseApprovalParams(
                    actionTier: .rootCritical,
                    nowEpochSecs: 1_760_000_000,
                    approvedTtlSecs: 180,
                    nonceSeq: 10,
                    lastSeenNonce: 9,
                    expectedHostTag: CrossRepoGoldenVectors.brittonMacProHostTag,
                    signedHostTag: CrossRepoGoldenVectors.brittonMacProHostTag,
                    additionalVerifiedShards: [.verified(.iphoneSecureEnclave)]
                ),
                .duplicateShard
            ),
            (
                "Tier 2 quorum not met",
                LeaseApprovalParams(
                    actionTier: .rootCritical,
                    nowEpochSecs: 1_760_000_000,
                    approvedTtlSecs: 180,
                    nonceSeq: 10,
                    lastSeenNonce: 9,
                    expectedHostTag: CrossRepoGoldenVectors.brittonMacProHostTag,
                    signedHostTag: CrossRepoGoldenVectors.brittonMacProHostTag
                ),
                .quorumNotMet
            ),
        ]

        for (label, params, expectedDecision) in rejectedCases {
            do {
                _ = try await bridge.approveAndBuildQuorumBundle(request: request, params: params)
                XCTFail("Expected fail-closed rejection for \(label)")
            } catch let err as SecureEnclaveLeaseError {
                XCTAssertEqual(err.quorumDecisionCode, expectedDecision, "Mismatch for \(label)")
            }
        }

        // CRITICAL INVARIANT: Zero hardware signer / Face ID invocations on pre-sign rejections.
        let count = await recorder.invocations
        XCTAssertEqual(count, 0)
    }

    func testCOnixMeshFFIHeaderConstantsMatchProtocolContract() {
        XCTAssertEqual(ONIX_MESH_OK, 0)
        XCTAssertEqual(ONIX_MESH_ERR_BUFFER_TOO_SMALL, -4)
        XCTAssertEqual(ONIX_MESH_BLAKE3_LEN, 32)
        XCTAssertEqual(ONIX_MESH_QUORUM_REQ_LEN, 128)
        XCTAssertEqual(ONIX_MESH_QUORUM_AUDIT_LEN, 32)
        XCTAssertEqual(ONIX_MESH_DROP_STATE_OFFERED, 0)
        XCTAssertEqual(ONIX_MESH_DROP_STATE_CANCELLED, 5)
    }

    func testLiveCOnixMeshFFIWhenLinked() throws {
        // When `ONIX_MESH_FFI_LIB_DIR` is supplied on macOS/iOS CI with `libonix_mesh_ffi.a`,
        // exercise the real C-ABI symbols directly against the pinned golden vectors.
        guard let libDir = ProcessInfo.processInfo.environment["ONIX_MESH_FFI_LIB_DIR"],
            !libDir.isEmpty
        else {
            throw XCTSkip("Set ONIX_MESH_FFI_LIB_DIR to run live libonix_mesh_ffi C-ABI parity checks")
        }

        let liveFFI = LiveOnixMeshFFIBridge()

        let smokeReq = try UcanLeaseRequest(
            requestId: "req-smoke-1",
            requesterAgent: "mesh-llm",
            originHost: "britton-mac-pro",
            scopes: ["read:photos/2026"],
            requestedTtlSecs: 300,
            reason: nil
        )
        let smokePayload = try liveFFI.computeLeaseSigningPayload(smokeReq)
        XCTAssertEqual(smokePayload.canonicalBytes.count, CrossRepoGoldenVectors.smokeCanonicalLen)
        XCTAssertEqual(smokePayload.canonicalHex, CrossRepoGoldenVectors.smokeCanonicalHex)
        XCTAssertEqual(
            smokePayload.contentRef,
            "blake3:\(CrossRepoGoldenVectors.smokeContentRefHex)"
        )
        XCTAssertEqual(
            smokePayload.signingDomainRef,
            "blake3:\(CrossRepoGoldenVectors.smokeSigningDomainRefHex)"
        )

        let multiReq = try UcanLeaseRequest(
            requestId: "req-golden-001",
            requesterAgent: "mesh-llm",
            originHost: "britton-mac-pro",
            scopes: ["read:photos/2026", "read:notes/daily"],
            requestedTtlSecs: 600,
            reason: "index recent receipts"
        )
        let multiPayload = try liveFFI.computeLeaseSigningPayload(multiReq)
        XCTAssertEqual(multiPayload.canonicalHex, CrossRepoGoldenVectors.multiScopeCanonicalHex)
        XCTAssertEqual(
            multiPayload.contentRef,
            "blake3:\(CrossRepoGoldenVectors.multiScopeContentRefHex)"
        )
        XCTAssertEqual(
            multiPayload.signingDomainRef,
            "blake3:\(CrossRepoGoldenVectors.multiScopeSigningDomainRefHex)"
        )

        let wire = try OnixHexCodec.decodeHex(CrossRepoGoldenVectors.goldenTier0QuorumWireHex)
        let audit = try liveFFI.verifyQuorumAttestation(wire)
        XCTAssertEqual(audit.decision, .allow)
        XCTAssertEqual(audit.distinctShardMask, 1)
        XCTAssertEqual(audit.approvedTtlSecs, 180)

        XCTAssertTrue(try liveFFI.isDropTransitionAllowed(from: .offered, to: .accepted))
        XCTAssertFalse(try liveFFI.isDropTransitionAllowed(from: .verified, to: .offered))
        XCTAssertNoThrow(try liveFFI.validateDropFilename("receipt-2026.pdf"))
        XCTAssertThrowsError(try liveFFI.validateDropFilename("../escape.txt"))
    }
}
