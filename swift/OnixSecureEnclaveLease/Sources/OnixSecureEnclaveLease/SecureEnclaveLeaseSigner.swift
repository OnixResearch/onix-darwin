// SPDX-License-Identifier: Apache-2.0

import COnixMeshFFI
import Foundation

#if canImport(Security)
import Security
#endif

#if canImport(LocalAuthentication)
import LocalAuthentication
#endif

// MARK: - Canonical Cross-Repo Constants

/// Canonical wire, domain-separation, and Apple `Security.framework` constants matching
/// `OnixResearch/onix-mesh` (`preserves.rs`), `onix-mesh-aspen`, and
/// `OnixResearch/onix-darwin` (`crates/onix-darwin-aspen-lease`).
public enum OnixMeshLeaseConstants {
    public static let fabricPortLeaseAuthority = "onix.mesh.lease.v1"
    public static let preservesHashAlgorithm = "blake3-preserves-packed-v1"
    public static let domainUcanLeaseSigningV1 = "onix.mesh.ucan.lease.signing.v1"
    public static let domainBiometricLeaseDecisionV1 = "onix.mesh.ucan.lease.decision.v1"
    public static let domainAspenHostTagV1 = "onix.mesh.aspen.host-tag.v1"

    public static let defaultMaxUcanLeaseTtlSecs: UInt64 = 3_600
    public static let aspenQuorumMaxTtlSecs: UInt64 = 86_400
    public static let blake3DigestLen: Int = Int(ONIX_MESH_BLAKE3_LEN)
    public static let aspenQuorumReqLen: Int = Int(ONIX_MESH_QUORUM_REQ_LEN)
    public static let aspenQuorumAuditLen: Int = Int(ONIX_MESH_QUORUM_AUDIT_LEN)
    public static let aspenQuorumMaxSlots: Int = 4

    public static let secAttrTokenIDSecureEnclave = "kSecAttrTokenIDSecureEnclave"
    public static let secAttrKeyTypeECSECPrimeRandom = "kSecAttrKeyTypeECSECPrimeRandom"
    public static let secAccessControlBiometryCurrentSet = "kSecAccessControlBiometryCurrentSet"
    public static let secAccessControlUserPresence = "kSecAccessControlUserPresence"
    public static let secKeyAlgorithmEcdsaX962Sha256 = "ecdsaSignatureMessageX962SHA256"

    /// Golden host binding tag for `"britton-mac-pro"` under `onix.mesh.aspen.host-tag.v1`.
    public static let goldenBrittonMacProHostTag: UInt64 = 0x5a5f_3593_4d5c_a9fd
}

// MARK: - Typed Domain Models

/// Action tier enforced by `kernels/fleet/aspen_quorum_auth.nssa`.
public enum ActionTier: UInt64, Sendable, Codable, CaseIterable {
    /// Tier 0 (`CONTINUITY`): requires iPhone Secure Enclave primary (`shard 0`).
    case continuity = 0
    /// Tier 1 (`LEASE_APPROVAL`): requires iPhone SE (`shard 0`) or YubiKey FIDO2 (`shard 2`).
    case leaseApproval = 1
    /// Tier 2 (`ROOT_CRITICAL`): requires `>= 2` distinct verified hardware shards (2-of-4 quorum).
    case rootCritical = 2
}

/// Hardware custody shard IDs recognized by `aspen_quorum_auth.nssa`.
public enum HardwareShardId: UInt32, Sendable, Codable, CaseIterable {
    /// Shard 0: iPhone Apple Secure Enclave (Face ID primary approver).
    case iphoneSecureEnclave = 0
    /// Shard 1: Mac Pro Apple Secure Enclave (Touch ID / workstation co-signer).
    case macProSecureEnclave = 1
    /// Shard 2: YubiKey FIDO2 hardware security key.
    case yubiKeyFido2 = 2
    /// Shard 3: Offline Metal cold-custody hardware shard.
    case offlineMetal = 3

    /// 4-bit shard bitmask (`1 << shard_id`).
    public var maskBit: UInt64 {
        UInt64(1) << UInt64(rawValue)
    }

    /// Canonical device label used in `BiometricLeaseDecision` receipts.
    public var canonicalLabel: String {
        switch self {
        case .iphoneSecureEnclave:
            return "iphone-secure-enclave"
        case .macProSecureEnclave:
            return "mac-pro-secure-enclave"
        case .yubiKeyFido2:
            return "yubikey-fido2"
        case .offlineMetal:
            return "offline-metal"
        }
    }

    /// Exact Rust serde enum variant name matching `onix-darwin-aspen-lease`.
    public var rustVariantName: String {
        switch self {
        case .iphoneSecureEnclave:
            return "IphoneSecureEnclave"
        case .macProSecureEnclave:
            return "MacProSecureEnclave"
        case .yubiKeyFido2:
            return "YubiKeyFido2"
        case .offlineMetal:
            return "OfflineMetal"
        }
    }
}

/// Exact decision codes returned by `kernels/fleet/aspen_quorum_auth.nssa` and
/// `onix_mesh_verify_quorum_attestation`.
public enum QuorumDecisionCode: Int64, Sendable, Codable, Equatable {
    case allow = 0
    case badLen = -1
    case badTier = -2
    case expiredOrTtlOverflow = -3
    case ttlEscalation = -4
    case replayNonce = -5
    case hostMismatch = -6
    case badSigCount = -7
    case unverifiedSig = -8
    case unknownShard = -9
    case duplicateShard = -10
    case iphoneSeRequired = -11
    case approverNotAuthorized = -12
    case quorumNotMet = -13
    case nonzeroReserved = -14
}

/// Mesh Drop state machine discriminants matching `ONIX_MESH_DROP_STATE_*`.
public enum MeshDropState: UInt8, Sendable, CaseIterable {
    case offered = 0
    case accepted = 1
    case streaming = 2
    case verified = 3
    case rejected = 4
    case cancelled = 5
}

/// Explicit Apple Secure Enclave biometric custody policy.
public enum BiometricCustodyPolicy: String, Sendable, Codable, Equatable {
    /// `kSecAccessControlBiometryCurrentSet`: hardware key is invalidated if Face ID enrollment changes.
    case biometryCurrentSet = "biometry_current_set"
    /// `kSecAccessControlUserPresence`: requires interactive biometry or device passcode confirmation.
    case userPresence = "user_presence"

    public var secAccessControlFlag: String {
        switch self {
        case .biometryCurrentSet:
            return OnixMeshLeaseConstants.secAccessControlBiometryCurrentSet
        case .userPresence:
            return OnixMeshLeaseConstants.secAccessControlUserPresence
        }
    }
}

/// Apple `Security.framework` P-256 key specification matching `onix_darwin_aspen_lease::AppleSecureEnclaveKeySpec`.
public struct AppleSecureEnclaveKeySpec: Sendable, Equatable, Codable {
    public let keyLabel: String
    public let applicationTag: String
    public let secAttrTokenID: String
    public let secAttrKeyType: String
    public let keySizeBits: UInt16
    public let accessControl: BiometricCustodyPolicy
    public let secAccessControlFlag: String
    public let signingAlgorithm: String
    public let secKeyAlgorithm: String
    public let shardId: String
    public let requiresBiometricPrompt: Bool

    enum CodingKeys: String, CodingKey {
        case keyLabel = "key_label"
        case applicationTag = "application_tag"
        case secAttrTokenID = "sec_attr_token_id"
        case secAttrKeyType = "sec_attr_key_type"
        case keySizeBits = "key_size_bits"
        case accessControl = "access_control"
        case secAccessControlFlag = "sec_access_control_flag"
        case signingAlgorithm = "signing_algorithm"
        case secKeyAlgorithm = "sec_key_algorithm"
        case shardId = "shard_id"
        case requiresBiometricPrompt = "requires_biometric_prompt"
    }

    public init(
        keyLabel: String,
        applicationTag: String = OnixMeshLeaseConstants.fabricPortLeaseAuthority,
        accessControl: BiometricCustodyPolicy = .biometryCurrentSet,
        shardId: HardwareShardId = .iphoneSecureEnclave,
        requiresBiometricPrompt: Bool = true
    ) {
        self.keyLabel = keyLabel
        self.applicationTag = applicationTag
        self.secAttrTokenID = OnixMeshLeaseConstants.secAttrTokenIDSecureEnclave
        self.secAttrKeyType = OnixMeshLeaseConstants.secAttrKeyTypeECSECPrimeRandom
        self.keySizeBits = 256
        self.accessControl = accessControl
        self.secAccessControlFlag = accessControl.secAccessControlFlag
        self.signingAlgorithm = "ecdsa_signature_message_x962_sha256"
        self.secKeyAlgorithm = OnixMeshLeaseConstants.secKeyAlgorithmEcdsaX962Sha256
        self.shardId = shardId.rustVariantName
        self.requiresBiometricPrompt = requiresBiometricPrompt
    }

    /// Canonical iPhone Face ID primary key spec (`Shard 0 = iPhone_SE`, `.biometryCurrentSet`).
    public static func iphoneFaceIDPrimary(
        keyLabel: String = "dev.onix.mesh.lease.primary"
    ) -> AppleSecureEnclaveKeySpec {
        AppleSecureEnclaveKeySpec(
            keyLabel: keyLabel,
            applicationTag: OnixMeshLeaseConstants.fabricPortLeaseAuthority,
            accessControl: .biometryCurrentSet,
            shardId: .iphoneSecureEnclave,
            requiresBiometricPrompt: true
        )
    }

    /// Typed hardware shard ID parsed fail-closed from `shardId`.
    public var hardwareShardId: HardwareShardId? {
        HardwareShardId.allCases.first { $0.rustVariantName == shardId }
    }

    /// Validates mandatory Apple Secure Enclave P-256 + biometric custody invariants.
    public var isValidSecureEnclaveSpec: Bool {
        !keyLabel.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
            && !applicationTag.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
            && secAttrTokenID == OnixMeshLeaseConstants.secAttrTokenIDSecureEnclave
            && secAttrKeyType == OnixMeshLeaseConstants.secAttrKeyTypeECSECPrimeRandom
            && keySizeBits == 256
            && secAccessControlFlag == accessControl.secAccessControlFlag
            && secKeyAlgorithm == OnixMeshLeaseConstants.secKeyAlgorithmEcdsaX962Sha256
            && hardwareShardId != nil
            && requiresBiometricPrompt
    }
}

/// Fail-closed typed errors emitted by `OnixSecureEnclaveLease`.
public enum SecureEnclaveLeaseError: Error, Sendable, Equatable {
    case emptyField(String)
    case emptyScope
    case invalidRequestedTtl(ttlSecs: UInt64, maxSecs: UInt64)
    case invalidKeySpec
    case invalidDigestLength(expected: Int, actual: Int)
    case ttlEscalationOrOutOfBounds(approved: UInt64, requested: UInt64, max: UInt64)
    case expiredOrTtlOverflow(nowEpoch: UInt64, expiresAt: UInt64, maxTtl: UInt64)
    case replayNonce(nonceSeq: UInt64, lastSeenNonce: UInt64)
    case hostBindingMismatch(expected: UInt64, signed: UInt64)
    case tooManySignatureSlots(count: Int)
    case unverifiedSignatureSlot(HardwareShardId)
    case duplicateHardwareShard(HardwareShardId)
    case iphoneSeRequired
    case approverNotAuthorized(shardMask: UInt64)
    case quorumNotMet(distinctCount: Int)
    case wireDecodeError(String)
    case ffiError(function: String, code: Int32)
    case quorumKernelRejected(QuorumDecisionCode)
    case biometricUnavailable(String)
    case biometricDenied(String)
    case secureEnclaveKeyError(String)
    case signatureVerificationFailed
    case unsupportedPlatform

    /// Corresponding `aspen_quorum_auth.nssa` decision code when mapped to a kernel check.
    public var quorumDecisionCode: QuorumDecisionCode? {
        switch self {
        case .expiredOrTtlOverflow:
            return .expiredOrTtlOverflow
        case .ttlEscalationOrOutOfBounds:
            return .ttlEscalation
        case .replayNonce:
            return .replayNonce
        case .hostBindingMismatch:
            return .hostMismatch
        case .tooManySignatureSlots:
            return .badSigCount
        case .unverifiedSignatureSlot:
            return .unverifiedSig
        case .duplicateHardwareShard:
            return .duplicateShard
        case .iphoneSeRequired:
            return .iphoneSeRequired
        case .approverNotAuthorized:
            return .approverNotAuthorized
        case .quorumNotMet:
            return .quorumNotMet
        case .quorumKernelRejected(let code):
            return code
        default:
            return nil
        }
    }
}

/// Validated `onix.mesh.lease.v1` UCAN capability lease request.
public struct UcanLeaseRequest: Sendable, Equatable, Codable {
    public let requestId: String
    public let requesterAgent: String
    public let originHost: String
    public let scopes: [String]
    public let requestedTtlSecs: UInt64
    public let reason: String?

    public init(
        requestId: String,
        requesterAgent: String,
        originHost: String,
        scopes: [String],
        requestedTtlSecs: UInt64,
        reason: String? = nil
    ) throws {
        if requestId.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            throw SecureEnclaveLeaseError.emptyField("request_id")
        }
        if requesterAgent.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            throw SecureEnclaveLeaseError.emptyField("requester_agent")
        }
        if originHost.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            throw SecureEnclaveLeaseError.emptyField("origin_host")
        }
        if scopes.isEmpty
            || scopes.contains(where: { $0.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty })
        {
            throw SecureEnclaveLeaseError.emptyScope
        }
        if requestedTtlSecs == 0 || requestedTtlSecs > OnixMeshLeaseConstants.aspenQuorumMaxTtlSecs {
            throw SecureEnclaveLeaseError.invalidRequestedTtl(
                ttlSecs: requestedTtlSecs,
                maxSecs: OnixMeshLeaseConstants.aspenQuorumMaxTtlSecs
            )
        }
        self.requestId = requestId
        self.requesterAgent = requesterAgent
        self.originHost = originHost
        self.scopes = scopes
        self.requestedTtlSecs = requestedTtlSecs
        self.reason = reason
    }
}

/// Canonical packed Preserves wire bytes and BLAKE3 digests produced by `onix_mesh_lease_signing_payload`.
public struct LeaseSigningPayload: Sendable, Equatable {
    public let canonicalBytes: Data
    public let contentRefDigest: Data
    public let signingDomainDigest: Data

    public init(canonicalBytes: Data, contentRefDigest: Data, signingDomainDigest: Data) throws {
        guard contentRefDigest.count == OnixMeshLeaseConstants.blake3DigestLen else {
            throw SecureEnclaveLeaseError.invalidDigestLength(
                expected: OnixMeshLeaseConstants.blake3DigestLen,
                actual: contentRefDigest.count
            )
        }
        guard signingDomainDigest.count == OnixMeshLeaseConstants.blake3DigestLen else {
            throw SecureEnclaveLeaseError.invalidDigestLength(
                expected: OnixMeshLeaseConstants.blake3DigestLen,
                actual: signingDomainDigest.count
            )
        }
        self.canonicalBytes = canonicalBytes
        self.contentRefDigest = contentRefDigest
        self.signingDomainDigest = signingDomainDigest
    }

    public var canonicalHex: String {
        OnixHexCodec.encodeLowerHex(canonicalBytes)
    }

    public var contentRef: String {
        "blake3:\(OnixHexCodec.encodeLowerHex(contentRefDigest))"
    }

    public var signingDomainRef: String {
        "blake3:\(OnixHexCodec.encodeLowerHex(signingDomainDigest))"
    }
}

/// One 8-byte verified-signature slot in `[88..120)` of `%req`.
public struct VerifiedSignatureSlot: Sendable, Equatable {
    public let shardId: HardwareShardId
    public let sigVerified: Bool

    public init(shardId: HardwareShardId, sigVerified: Bool) {
        self.shardId = shardId
        self.sigVerified = sigVerified
    }

    public static func verified(_ shardId: HardwareShardId) -> VerifiedSignatureSlot {
        VerifiedSignatureSlot(shardId: shardId, sigVerified: true)
    }

    public static func unverified(_ shardId: HardwareShardId) -> VerifiedSignatureSlot {
        VerifiedSignatureSlot(shardId: shardId, sigVerified: false)
    }

    public func encodeWire() -> Data {
        var out = Data(capacity: 8)
        OnixWireLE.appendUInt32(&out, shardId.rawValue)
        OnixWireLE.appendUInt32(&out, sigVerified ? 1 : 0)
        return out
    }
}

/// Exact 128-byte little-endian `%req` wire descriptor consumed by `kernels/fleet/aspen_quorum_auth.nssa`.
public struct AspenQuorumRequestDescriptor: Sendable, Equatable {
    public let actionTier: ActionTier
    public let nowEpochSecs: UInt64
    public let expiresAtSecs: UInt64
    public let requestedTtlSecs: UInt64
    public let approvedTtlSecs: UInt64
    public let maxTtlSecs: UInt64
    public let nonceSeq: UInt64
    public let lastSeenNonce: UInt64
    public let expectedHostTag: UInt64
    public let signedHostTag: UInt64
    public let slots: [VerifiedSignatureSlot]
    public let reservedZero: UInt64

    public init(
        actionTier: ActionTier,
        nowEpochSecs: UInt64,
        expiresAtSecs: UInt64,
        requestedTtlSecs: UInt64,
        approvedTtlSecs: UInt64,
        maxTtlSecs: UInt64,
        nonceSeq: UInt64,
        lastSeenNonce: UInt64,
        expectedHostTag: UInt64,
        signedHostTag: UInt64,
        slots: [VerifiedSignatureSlot],
        reservedZero: UInt64 = 0
    ) {
        self.actionTier = actionTier
        self.nowEpochSecs = nowEpochSecs
        self.expiresAtSecs = expiresAtSecs
        self.requestedTtlSecs = requestedTtlSecs
        self.approvedTtlSecs = approvedTtlSecs
        self.maxTtlSecs = maxTtlSecs
        self.nonceSeq = nonceSeq
        self.lastSeenNonce = lastSeenNonce
        self.expectedHostTag = expectedHostTag
        self.signedHostTag = signedHostTag
        self.slots = slots
        self.reservedZero = reservedZero
    }

    /// Encode into the exact 128-byte little-endian `%req` wire buffer.
    public func encodeWire() -> Data {
        var out = Data(capacity: OnixMeshLeaseConstants.aspenQuorumReqLen)
        OnixWireLE.appendUInt64(&out, actionTier.rawValue)       // [0..8)
        OnixWireLE.appendUInt64(&out, nowEpochSecs)              // [8..16)
        OnixWireLE.appendUInt64(&out, expiresAtSecs)             // [16..24)
        OnixWireLE.appendUInt64(&out, requestedTtlSecs)          // [24..32)
        OnixWireLE.appendUInt64(&out, approvedTtlSecs)           // [32..40)
        OnixWireLE.appendUInt64(&out, maxTtlSecs)                // [40..48)
        OnixWireLE.appendUInt64(&out, nonceSeq)                  // [48..56)
        OnixWireLE.appendUInt64(&out, lastSeenNonce)             // [56..64)
        OnixWireLE.appendUInt64(&out, expectedHostTag)           // [64..72)
        OnixWireLE.appendUInt64(&out, signedHostTag)             // [72..80)
        OnixWireLE.appendUInt64(&out, UInt64(slots.count))       // [80..88)

        for idx in 0..<OnixMeshLeaseConstants.aspenQuorumMaxSlots {
            if idx < slots.count {
                out.append(slots[idx].encodeWire())
            } else {
                out.append(contentsOf: repeatElement(UInt8(0), count: 8))
            }
        }                                                        // [88..120)
        OnixWireLE.appendUInt64(&out, reservedZero)              // [120..128)
        return out
    }

    /// Decode an exact 128-byte little-endian `%req` wire buffer fail-closed.
    public static func decodeWire(_ data: Data) throws -> AspenQuorumRequestDescriptor {
        guard data.count == OnixMeshLeaseConstants.aspenQuorumReqLen else {
            throw SecureEnclaveLeaseError.wireDecodeError(
                "expected \(OnixMeshLeaseConstants.aspenQuorumReqLen) bytes, got \(data.count)"
            )
        }
        let rawTier = OnixWireLE.readUInt64(data, offset: 0)
        guard let tier = ActionTier(rawValue: rawTier) else {
            throw SecureEnclaveLeaseError.wireDecodeError("invalid action_tier \(rawTier)")
        }
        let rawSigCount = OnixWireLE.readUInt64(data, offset: 80)
        guard rawSigCount >= 1 && rawSigCount <= UInt64(OnixMeshLeaseConstants.aspenQuorumMaxSlots) else {
            throw SecureEnclaveLeaseError.wireDecodeError("invalid sig_count \(rawSigCount)")
        }
        var decodedSlots: [VerifiedSignatureSlot] = []
        decodedSlots.reserveCapacity(Int(rawSigCount))
        for idx in 0..<Int(rawSigCount) {
            let off = 88 + idx * 8
            let rawShard = OnixWireLE.readUInt32(data, offset: off)
            let rawFlag = OnixWireLE.readUInt32(data, offset: off + 4)
            guard let shard = HardwareShardId(rawValue: rawShard) else {
                throw SecureEnclaveLeaseError.wireDecodeError("invalid shard_id \(rawShard) at slot \(idx)")
            }
            guard rawFlag == 0 || rawFlag == 1 else {
                throw SecureEnclaveLeaseError.wireDecodeError("invalid sig_verified flag \(rawFlag) at slot \(idx)")
            }
            decodedSlots.append(VerifiedSignatureSlot(shardId: shard, sigVerified: rawFlag == 1))
        }
        let reserved = OnixWireLE.readUInt64(data, offset: 120)
        guard reserved == 0 else {
            throw SecureEnclaveLeaseError.wireDecodeError("reserved_zero must be 0, got \(reserved)")
        }
        return AspenQuorumRequestDescriptor(
            actionTier: tier,
            nowEpochSecs: OnixWireLE.readUInt64(data, offset: 8),
            expiresAtSecs: OnixWireLE.readUInt64(data, offset: 16),
            requestedTtlSecs: OnixWireLE.readUInt64(data, offset: 24),
            approvedTtlSecs: OnixWireLE.readUInt64(data, offset: 32),
            maxTtlSecs: OnixWireLE.readUInt64(data, offset: 40),
            nonceSeq: OnixWireLE.readUInt64(data, offset: 48),
            lastSeenNonce: OnixWireLE.readUInt64(data, offset: 56),
            expectedHostTag: OnixWireLE.readUInt64(data, offset: 64),
            signedHostTag: OnixWireLE.readUInt64(data, offset: 72),
            slots: decodedSlots,
            reservedZero: reserved
        )
    }
}

/// Exact 32-byte little-endian `%audit` record written by `aspen_quorum_auth.nssa`.
public struct AspenQuorumAuditRecord: Sendable, Equatable {
    public let decision: QuorumDecisionCode
    public let distinctShardMask: UInt64
    public let distinctCount: UInt64
    public let approvedTtlSecs: UInt64

    public init(
        decision: QuorumDecisionCode,
        distinctShardMask: UInt64,
        distinctCount: UInt64,
        approvedTtlSecs: UInt64
    ) {
        self.decision = decision
        self.distinctShardMask = distinctShardMask
        self.distinctCount = distinctCount
        self.approvedTtlSecs = approvedTtlSecs
    }

    public func encodeWire() -> Data {
        var out = Data(capacity: OnixMeshLeaseConstants.aspenQuorumAuditLen)
        OnixWireLE.appendUInt64(&out, UInt64(bitPattern: decision.rawValue))
        OnixWireLE.appendUInt64(&out, distinctShardMask)
        OnixWireLE.appendUInt64(&out, distinctCount)
        OnixWireLE.appendUInt64(&out, approvedTtlSecs)
        return out
    }

    public static func decodeWire(_ data: Data) throws -> AspenQuorumAuditRecord {
        guard data.count == OnixMeshLeaseConstants.aspenQuorumAuditLen else {
            throw SecureEnclaveLeaseError.wireDecodeError(
                "expected \(OnixMeshLeaseConstants.aspenQuorumAuditLen) audit bytes, got \(data.count)"
            )
        }
        let rawDecision = Int64(bitPattern: OnixWireLE.readUInt64(data, offset: 0))
        guard let code = QuorumDecisionCode(rawValue: rawDecision) else {
            throw SecureEnclaveLeaseError.wireDecodeError("unknown decision code \(rawDecision)")
        }
        return AspenQuorumAuditRecord(
            decision: code,
            distinctShardMask: OnixWireLE.readUInt64(data, offset: 8),
            distinctCount: OnixWireLE.readUInt64(data, offset: 16),
            approvedTtlSecs: OnixWireLE.readUInt64(data, offset: 24)
        )
    }
}

/// Explicit approval policy parameters validated strictly before invoking Face ID / Secure Enclave.
public struct LeaseApprovalParams: Sendable, Equatable {
    public let actionTier: ActionTier
    public let nowEpochSecs: UInt64
    public let expiresAtSecs: UInt64?
    public let approvedTtlSecs: UInt64
    public let maxTtlSecs: UInt64
    public let nonceSeq: UInt64
    public let lastSeenNonce: UInt64
    public let expectedHostTag: UInt64
    public let signedHostTag: UInt64
    public let additionalVerifiedShards: [VerifiedSignatureSlot]

    public init(
        actionTier: ActionTier,
        nowEpochSecs: UInt64,
        expiresAtSecs: UInt64? = nil,
        approvedTtlSecs: UInt64,
        maxTtlSecs: UInt64 = OnixMeshLeaseConstants.defaultMaxUcanLeaseTtlSecs,
        nonceSeq: UInt64,
        lastSeenNonce: UInt64,
        expectedHostTag: UInt64,
        signedHostTag: UInt64,
        additionalVerifiedShards: [VerifiedSignatureSlot] = []
    ) {
        self.actionTier = actionTier
        self.nowEpochSecs = nowEpochSecs
        self.expiresAtSecs = expiresAtSecs
        self.approvedTtlSecs = approvedTtlSecs
        self.maxTtlSecs = maxTtlSecs
        self.nonceSeq = nonceSeq
        self.lastSeenNonce = lastSeenNonce
        self.expectedHostTag = expectedHostTag
        self.signedHostTag = signedHostTag
        self.additionalVerifiedShards = additionalVerifiedShards
    }
}

/// Hardware-backed P-256 ECDSA attestation produced by Apple Secure Enclave under Face ID custody.
public struct HardwareSignatureAttestation: Sendable, Equatable {
    public let shardId: HardwareShardId
    public let custodyPolicy: BiometricCustodyPolicy
    public let publicKeyExternalRepresentation: Data
    public let signingDomainDigest: Data
    public let signatureBytes: Data
    public let biometricVerified: Bool

    public init(
        shardId: HardwareShardId,
        custodyPolicy: BiometricCustodyPolicy,
        publicKeyExternalRepresentation: Data,
        signingDomainDigest: Data,
        signatureBytes: Data,
        biometricVerified: Bool
    ) {
        self.shardId = shardId
        self.custodyPolicy = custodyPolicy
        self.publicKeyExternalRepresentation = publicKeyExternalRepresentation
        self.signingDomainDigest = signingDomainDigest
        self.signatureBytes = signatureBytes
        self.biometricVerified = biometricVerified
    }
}

/// Complete verified bundle combining canonical packed Preserves digest, Secure Enclave attestation,
/// exact 128-byte `aspen_quorum_auth` wire descriptor, and verified 32-byte audit record.
public struct SignedLeaseQuorumBundle: Sendable, Equatable {
    public let request: UcanLeaseRequest
    public let signingPayload: LeaseSigningPayload
    public let keySpec: AppleSecureEnclaveKeySpec
    public let promptReason: String
    public let primaryAttestation: HardwareSignatureAttestation
    public let quorumDescriptor: AspenQuorumRequestDescriptor
    public let quorumWireBytes: Data
    public let quorumAudit: AspenQuorumAuditRecord

    public var quorumWireHex: String {
        OnixHexCodec.encodeLowerHex(quorumWireBytes)
    }
}

// MARK: - Hex & Little-Endian Wire Utilities

public enum OnixHexCodec {
    private static let hexDigits: [UInt8] = Array("0123456789abcdef".utf8)

    public static func encodeLowerHex(_ data: Data) -> String {
        var out = [UInt8]()
        out.reserveCapacity(data.count * 2)
        for byte in data {
            out.append(hexDigits[Int(byte >> 4)])
            out.append(hexDigits[Int(byte & 0x0f)])
        }
        return String(decoding: out, as: UTF8.self)
    }

    public static func decodeHex(_ hex: String) throws -> Data {
        let cleaned = hex.trimmingCharacters(in: .whitespacesAndNewlines)
        guard cleaned.count % 2 == 0 else {
            throw SecureEnclaveLeaseError.wireDecodeError("odd hex length \(cleaned.count)")
        }
        let bytes = Array(cleaned.utf8)
        var out = Data(capacity: bytes.count / 2)
        var idx = 0
        while idx < bytes.count {
            guard let hi = nibble(bytes[idx]), let lo = nibble(bytes[idx + 1]) else {
                throw SecureEnclaveLeaseError.wireDecodeError("invalid hex digit at offset \(idx)")
            }
            out.append((hi << 4) | lo)
            idx += 2
        }
        return out
    }

    private static func nibble(_ ch: UInt8) -> UInt8? {
        switch ch {
        case UInt8(ascii: "0")...UInt8(ascii: "9"):
            return ch - UInt8(ascii: "0")
        case UInt8(ascii: "a")...UInt8(ascii: "f"):
            return ch - UInt8(ascii: "a") + 10
        case UInt8(ascii: "A")...UInt8(ascii: "F"):
            return ch - UInt8(ascii: "A") + 10
        default:
            return nil
        }
    }
}

public enum OnixWireLE {
    public static func appendUInt32(_ data: inout Data, _ value: UInt32) {
        var le = value.littleEndian
        withUnsafeBytes(of: &le) { data.append(contentsOf: $0) }
    }

    public static func appendUInt64(_ data: inout Data, _ value: UInt64) {
        var le = value.littleEndian
        withUnsafeBytes(of: &le) { data.append(contentsOf: $0) }
    }

    public static func readUInt32(_ data: Data, offset: Int) -> UInt32 {
        let base = data.startIndex + offset
        return UInt32(data[base])
            | (UInt32(data[base + 1]) << 8)
            | (UInt32(data[base + 2]) << 16)
            | (UInt32(data[base + 3]) << 24)
    }

    public static func readUInt64(_ data: Data, offset: Int) -> UInt64 {
        let base = data.startIndex + offset
        var value: UInt64 = 0
        for shift in 0..<8 {
            value |= UInt64(data[base + shift]) << UInt64(shift * 8)
        }
        return value
    }
}

// MARK: - Direct COnixMeshFFI C-ABI Bridge

/// Port abstracting the `onix_mesh_ffi.h` C-ABI so both real linked `libonix_mesh_ffi`
/// and deterministic unit-test harnesses share identical wire invariants.
public protocol OnixMeshFFIBackend: Sendable {
    func computeLeaseSigningPayload(_ request: UcanLeaseRequest) throws -> LeaseSigningPayload
    func verifyQuorumAttestation(_ wireBytes: Data) throws -> AspenQuorumAuditRecord
    func isDropTransitionAllowed(from: MeshDropState, to: MeshDropState) throws -> Bool
    func validateDropFilename(_ filename: String) throws
    func ffiVersion() -> String
}

/// Live C-ABI bridge calling `COnixMeshFFI` (`onix_mesh_ffi.h`) directly.
public struct LiveOnixMeshFFIBridge: OnixMeshFFIBackend {
    public init() {}

    public func computeLeaseSigningPayload(_ request: UcanLeaseRequest) throws -> LeaseSigningPayload {
        let reqIdBytes = Array(request.requestId.utf8)
        let agentBytes = Array(request.requesterAgent.utf8)
        let hostBytes = Array(request.originHost.utf8)
        let reasonBytes: [UInt8]? = request.reason.map { Array($0.utf8) }

        // Pack all scope UTF-8 bytes contiguously so every scope pointer remains valid for the FFI call.
        var flatScopes = [UInt8]()
        var scopeOffsets = [Int]()
        var scopeLens = [Int]()
        scopeOffsets.reserveCapacity(request.scopes.count)
        scopeLens.reserveCapacity(request.scopes.count)
        for scope in request.scopes {
            let utf8 = Array(scope.utf8)
            scopeOffsets.append(flatScopes.count)
            scopeLens.append(utf8.count)
            flatScopes.append(contentsOf: utf8)
        }

        var contentRef = [UInt8](repeating: 0, count: OnixMeshLeaseConstants.blake3DigestLen)
        var signingDomain = [UInt8](repeating: 0, count: OnixMeshLeaseConstants.blake3DigestLen)
        var canonicalLen: Int = 0

        func invokeFFI(outBuf: UnsafeMutablePointer<UInt8>?, outCap: Int) -> Int32 {
            reqIdBytes.withUnsafeBufferPointer { reqIdBuf in
                agentBytes.withUnsafeBufferPointer { agentBuf in
                    hostBytes.withUnsafeBufferPointer { hostBuf in
                        flatScopes.withUnsafeBufferPointer { flatBuf in
                            var scopePtrs: [UnsafePointer<UInt8>?] = scopeOffsets.map { offset in
                                flatBuf.baseAddress?.advanced(by: offset)
                            }
                            return scopePtrs.withUnsafeBufferPointer { ptrsBuf in
                                scopeLens.withUnsafeBufferPointer { lensBuf in
                                    let callWithReason: (UnsafePointer<UInt8>?, Int) -> Int32 = { rPtr, rLen in
                                        contentRef.withUnsafeMutableBufferPointer { cBuf in
                                            signingDomain.withUnsafeMutableBufferPointer { sBuf in
                                                onix_mesh_lease_signing_payload(
                                                    reqIdBuf.baseAddress,
                                                    reqIdBuf.count,
                                                    agentBuf.baseAddress,
                                                    agentBuf.count,
                                                    hostBuf.baseAddress,
                                                    hostBuf.count,
                                                    ptrsBuf.baseAddress,
                                                    lensBuf.baseAddress,
                                                    request.scopes.count,
                                                    request.requestedTtlSecs,
                                                    rPtr,
                                                    rLen,
                                                    outBuf,
                                                    outCap,
                                                    &canonicalLen,
                                                    cBuf.baseAddress,
                                                    sBuf.baseAddress
                                                )
                                            }
                                        }
                                    }
                                    if let reasonBytes {
                                        if reasonBytes.isEmpty {
                                            return callWithReason(nil, 0)
                                        }
                                        return reasonBytes.withUnsafeBufferPointer { rBuf in
                                            callWithReason(rBuf.baseAddress, rBuf.count)
                                        }
                                    } else {
                                        return callWithReason(nil, 0)
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        // Pass 1: query exact canonical packed Preserves length (`out_canonical_buf == NULL, cap == 0`).
        let probeStatus = invokeFFI(outBuf: nil, outCap: 0)
        guard probeStatus == ONIX_MESH_ERR_BUFFER_TOO_SMALL || probeStatus == ONIX_MESH_OK else {
            throw SecureEnclaveLeaseError.ffiError(
                function: "onix_mesh_lease_signing_payload(probe)",
                code: probeStatus
            )
        }

        // Pass 2: allocate exact canonical buffer and materialize wire bytes + both 32-byte BLAKE3 digests.
        var canonicalBuf = [UInt8](repeating: 0, count: canonicalLen)
        let writeStatus = canonicalBuf.withUnsafeMutableBufferPointer { outBuf in
            invokeFFI(outBuf: outBuf.baseAddress, outCap: outBuf.count)
        }
        guard writeStatus == ONIX_MESH_OK else {
            throw SecureEnclaveLeaseError.ffiError(
                function: "onix_mesh_lease_signing_payload(write)",
                code: writeStatus
            )
        }

        return try LeaseSigningPayload(
            canonicalBytes: Data(canonicalBuf),
            contentRefDigest: Data(contentRef),
            signingDomainDigest: Data(signingDomain)
        )
    }

    public func verifyQuorumAttestation(_ wireBytes: Data) throws -> AspenQuorumAuditRecord {
        var auditBuf = [UInt8](repeating: 0, count: OnixMeshLeaseConstants.aspenQuorumAuditLen)
        let rawCode: Int64 = wireBytes.withUnsafeBytes { rawReq in
            let reqPtr = rawReq.bindMemory(to: UInt8.self).baseAddress
            return auditBuf.withUnsafeMutableBufferPointer { outAudit in
                onix_mesh_verify_quorum_attestation(reqPtr, wireBytes.count, outAudit.baseAddress)
            }
        }
        let audit = try AspenQuorumAuditRecord.decodeWire(Data(auditBuf))
        guard audit.decision.rawValue == rawCode else {
            throw SecureEnclaveLeaseError.wireDecodeError(
                "FFI return code \(rawCode) disagreed with audit decision \(audit.decision.rawValue)"
            )
        }
        return audit
    }

    public func isDropTransitionAllowed(from: MeshDropState, to: MeshDropState) throws -> Bool {
        let rc = onix_mesh_drop_transition_allowed(from.rawValue, to.rawValue)
        switch rc {
        case 1:
            return true
        case 0:
            return false
        default:
            throw SecureEnclaveLeaseError.ffiError(
                function: "onix_mesh_drop_transition_allowed",
                code: rc
            )
        }
    }

    public func validateDropFilename(_ filename: String) throws {
        let utf8 = Array(filename.utf8)
        let rc: Int32 = utf8.withUnsafeBufferPointer { buf in
            // Passing an empty non-null pointer ensures ONIX_MESH_ERR_INVALID_INPUT rather than NULL_PTR.
            let dummy: UInt8 = 0
            if let base = buf.baseAddress {
                return onix_mesh_validate_drop_filename(base, buf.count)
            }
            return withUnsafePointer(to: dummy) { ptr in
                onix_mesh_validate_drop_filename(ptr, 0)
            }
        }
        guard rc == ONIX_MESH_OK else {
            throw SecureEnclaveLeaseError.ffiError(
                function: "onix_mesh_validate_drop_filename",
                code: rc
            )
        }
    }

    public func ffiVersion() -> String {
        guard let cStr = onix_mesh_version() else {
            return "unknown"
        }
        return String(cString: cStr)
    }
}

// MARK: - Fail-Closed Pre-Sign Policy & Face ID Prompt Formatting

/// Pure deterministic pre-sign policy evaluator and Face ID prompt formatter.
public enum LeasePolicyGate {
    /// Format the interactive Apple `LAContext` Face ID prompt displaying
    /// `agent`, `host`, `scopes`, and `approved_ttl_secs`.
    public static func formatFaceIDPrompt(
        request: UcanLeaseRequest,
        approvedTtlSecs: UInt64
    ) -> String {
        let scopesSummary = request.scopes.joined(separator: ", ")
        return "Approve \(OnixMeshLeaseConstants.fabricPortLeaseAuthority) lease for agent '\(request.requesterAgent)' on host '\(request.originHost)' [scopes: \(scopesSummary)] for \(approvedTtlSecs)s"
    }

    /// Enforce all 6 pre-sign fail-closed security gates strictly before invoking `LAContext`
    /// or `SecKeyCreateSignature`. Returns the validated `AspenQuorumRequestDescriptor` on success.
    public static func validatePreSignAndBuildDescriptor(
        keySpec: AppleSecureEnclaveKeySpec,
        request: UcanLeaseRequest,
        params: LeaseApprovalParams
    ) throws -> AspenQuorumRequestDescriptor {
        guard keySpec.isValidSecureEnclaveSpec, let primaryShard = keySpec.hardwareShardId else {
            throw SecureEnclaveLeaseError.invalidKeySpec
        }

        // Gate 1: Strict TTL non-escalation (1 <= approved <= requested <= max <= 86400).
        guard params.approvedTtlSecs >= 1
            && params.approvedTtlSecs <= request.requestedTtlSecs
            && request.requestedTtlSecs <= params.maxTtlSecs
            && params.maxTtlSecs <= OnixMeshLeaseConstants.aspenQuorumMaxTtlSecs
        else {
            throw SecureEnclaveLeaseError.ttlEscalationOrOutOfBounds(
                approved: params.approvedTtlSecs,
                requested: request.requestedTtlSecs,
                max: params.maxTtlSecs
            )
        }

        // Gate 2: Expiry window bounds (expires_at > now && expires_at - now <= max_ttl).
        let expiresAt: UInt64
        if let explicit = params.expiresAtSecs {
            expiresAt = explicit
        } else {
            let (sum, overflow) = params.nowEpochSecs.addingReportingOverflow(params.approvedTtlSecs)
            if overflow {
                throw SecureEnclaveLeaseError.expiredOrTtlOverflow(
                    nowEpoch: params.nowEpochSecs,
                    expiresAt: UInt64.max,
                    maxTtl: params.maxTtlSecs
                )
            }
            expiresAt = sum
        }
        guard expiresAt > params.nowEpochSecs && (expiresAt - params.nowEpochSecs) <= params.maxTtlSecs else {
            throw SecureEnclaveLeaseError.expiredOrTtlOverflow(
                nowEpoch: params.nowEpochSecs,
                expiresAt: expiresAt,
                maxTtl: params.maxTtlSecs
            )
        }

        // Gate 3: Monotonic anti-replay nonce (nonce_seq > last_seen_nonce).
        guard params.nonceSeq > params.lastSeenNonce else {
            throw SecureEnclaveLeaseError.replayNonce(
                nonceSeq: params.nonceSeq,
                lastSeenNonce: params.lastSeenNonce
            )
        }

        // Gate 4: Non-zero host binding tag equality.
        guard params.expectedHostTag != 0 && params.signedHostTag == params.expectedHostTag else {
            throw SecureEnclaveLeaseError.hostBindingMismatch(
                expected: params.expectedHostTag,
                signed: params.signedHostTag
            )
        }

        // Gate 5: Slot bounds, verified co-signers, and duplicate-shard rejection.
        let totalSlots = 1 + params.additionalVerifiedShards.count
        guard totalSlots <= OnixMeshLeaseConstants.aspenQuorumMaxSlots else {
            throw SecureEnclaveLeaseError.tooManySignatureSlots(count: totalSlots)
        }

        var shardMask: UInt64 = primaryShard.maskBit
        var slots: [VerifiedSignatureSlot] = [VerifiedSignatureSlot.verified(primaryShard)]
        slots.reserveCapacity(totalSlots)

        for slot in params.additionalVerifiedShards {
            guard slot.sigVerified else {
                throw SecureEnclaveLeaseError.unverifiedSignatureSlot(slot.shardId)
            }
            let bit = slot.shardId.maskBit
            if (shardMask & bit) != 0 {
                throw SecureEnclaveLeaseError.duplicateHardwareShard(slot.shardId)
            }
            shardMask |= bit
            slots.append(slot)
        }

        // Gate 6: Action-tier hardware quorum policy.
        let distinctCount = Int((shardMask & 0x0f).nonzeroBitCount)
        switch params.actionTier {
        case .continuity:
            if (shardMask & HardwareShardId.iphoneSecureEnclave.maskBit) == 0 {
                throw SecureEnclaveLeaseError.iphoneSeRequired
            }
        case .leaseApproval:
            let allowed = HardwareShardId.iphoneSecureEnclave.maskBit
                | HardwareShardId.yubiKeyFido2.maskBit
            if (shardMask & allowed) == 0 {
                throw SecureEnclaveLeaseError.approverNotAuthorized(shardMask: shardMask)
            }
        case .rootCritical:
            if distinctCount < 2 {
                throw SecureEnclaveLeaseError.quorumNotMet(distinctCount: distinctCount)
            }
        }

        return AspenQuorumRequestDescriptor(
            actionTier: params.actionTier,
            nowEpochSecs: params.nowEpochSecs,
            expiresAtSecs: expiresAt,
            requestedTtlSecs: request.requestedTtlSecs,
            approvedTtlSecs: params.approvedTtlSecs,
            maxTtlSecs: params.maxTtlSecs,
            nonceSeq: params.nonceSeq,
            lastSeenNonce: params.lastSeenNonce,
            expectedHostTag: params.expectedHostTag,
            signedHostTag: params.signedHostTag,
            slots: slots,
            reservedZero: 0
        )
    }
}

// MARK: - Signer Port & Real Apple Security.framework / LAContext Adapter

/// Hexagonal hardware-signer port implemented by [`AppleSecureEnclaveLeaseSigner`]
/// on iOS/macOS and deterministic test doubles in SwiftPM tests.
public protocol SecureEnclaveLeaseSignerPort: Sendable {
    var keySpec: AppleSecureEnclaveKeySpec { get }
    func signDigest(
        _ signingDigest: Data,
        promptReason: String
    ) async throws -> HardwareSignatureAttestation
}

/// Fail-closed orchestrator binding [`SecureEnclaveLeaseSignerPort`] directly to
/// `onix_mesh_ffi.h` (`onix_mesh_lease_signing_payload` + `onix_mesh_verify_quorum_attestation`).
public struct SecureEnclaveLeaseBridge: Sendable {
    public let signer: any SecureEnclaveLeaseSignerPort
    public let ffi: any OnixMeshFFIBackend

    public init(
        signer: any SecureEnclaveLeaseSignerPort,
        ffi: any OnixMeshFFIBackend = LiveOnixMeshFFIBridge()
    ) {
        self.signer = signer
        self.ffi = ffi
    }

    public func approveAndBuildQuorumBundle(
        request: UcanLeaseRequest,
        params: LeaseApprovalParams
    ) async throws -> SignedLeaseQuorumBundle {
        // 1. Validate all 6 fail-closed security gates strictly BEFORE Face ID / Secure Enclave.
        let descriptor = try LeasePolicyGate.validatePreSignAndBuildDescriptor(
            keySpec: signer.keySpec,
            request: request,
            params: params
        )

        // 2. Compute exact 88-byte canonical packed Preserves wire payload + BLAKE3 digests via FFI.
        let signingPayload = try ffi.computeLeaseSigningPayload(request)

        // 3. Invoke Apple Secure Enclave (Face ID) to sign the exact 32-byte domain-separated digest.
        let promptReason = LeasePolicyGate.formatFaceIDPrompt(
            request: request,
            approvedTtlSecs: params.approvedTtlSecs
        )
        let attestation = try await signer.signDigest(
            signingPayload.signingDomainDigest,
            promptReason: promptReason
        )

        guard attestation.biometricVerified,
            attestation.shardId == signer.keySpec.hardwareShardId,
            attestation.custodyPolicy == signer.keySpec.accessControl,
            attestation.signingDomainDigest == signingPayload.signingDomainDigest,
            !attestation.signatureBytes.isEmpty
        else {
            throw SecureEnclaveLeaseError.signatureVerificationFailed
        }

        // 4. Encode exact 128-byte aspen_quorum_auth wire descriptor & verify via FFI fail-closed.
        let wireBytes = descriptor.encodeWire()
        let audit = try ffi.verifyQuorumAttestation(wireBytes)
        guard audit.decision == .allow else {
            throw SecureEnclaveLeaseError.quorumKernelRejected(audit.decision)
        }

        return SignedLeaseQuorumBundle(
            request: request,
            signingPayload: signingPayload,
            keySpec: signer.keySpec,
            promptReason: promptReason,
            primaryAttestation: attestation,
            quorumDescriptor: descriptor,
            quorumWireBytes: wireBytes,
            quorumAudit: audit
        )
    }
}

/// Real Apple iOS / macOS Secure Enclave + Face ID (`LAContext`) signer using `Security.framework`.
///
/// Enforces:
/// - `SecAccessControlCreateWithFlags(..., .biometryCurrentSet, ...)` (or `.userPresence`)
/// - `SecKeyCreateRandomKey` with `kSecAttrTokenIDSecureEnclave` + `kSecAttrKeyTypeECSECPrimeRandom` (256-bit P-256)
/// - `LAContext` interactive Face ID prompt displaying `agent`, `host`, `scopes`, and `approved_ttl_secs`
/// - `SecKeyCreateSignature` + `SecKeyVerifySignature` with `.ecdsaSignatureMessageX962SHA256`
public final class AppleSecureEnclaveLeaseSigner: SecureEnclaveLeaseSignerPort {
    public let keySpec: AppleSecureEnclaveKeySpec

    public init(keySpec: AppleSecureEnclaveKeySpec = .iphoneFaceIDPrimary()) throws {
        guard keySpec.isValidSecureEnclaveSpec else {
            throw SecureEnclaveLeaseError.invalidKeySpec
        }
        self.keySpec = keySpec
    }

    public func signDigest(
        _ signingDigest: Data,
        promptReason: String
    ) async throws -> HardwareSignatureAttestation {
        guard signingDigest.count == OnixMeshLeaseConstants.blake3DigestLen else {
            throw SecureEnclaveLeaseError.invalidDigestLength(
                expected: OnixMeshLeaseConstants.blake3DigestLen,
                actual: signingDigest.count
            )
        }
        guard let shardId = keySpec.hardwareShardId else {
            throw SecureEnclaveLeaseError.invalidKeySpec
        }

        #if canImport(Security) && canImport(LocalAuthentication)
        let authContext = try await authenticateBiometrics(promptReason: promptReason)
        let privateKey = try loadOrCreateSecureEnclaveKey(authenticationContext: authContext)

        let algorithm: SecKeyAlgorithm = .ecdsaSignatureMessageX962SHA256
        guard SecKeyIsAlgorithmSupported(privateKey, .sign, algorithm) else {
            throw SecureEnclaveLeaseError.secureEnclaveKeyError(
                "Secure Enclave key does not support ecdsaSignatureMessageX962SHA256"
            )
        }

        var signError: Unmanaged<CFError>?
        guard let signatureCF = SecKeyCreateSignature(
            privateKey,
            algorithm,
            signingDigest as CFData,
            &signError
        ) else {
            let reason = signError?.takeRetainedValue().localizedDescription
                ?? "SecKeyCreateSignature failed"
            throw SecureEnclaveLeaseError.biometricDenied(reason)
        }
        let signatureBytes = signatureCF as Data

        guard let publicKey = SecKeyCopyPublicKey(privateKey) else {
            throw SecureEnclaveLeaseError.secureEnclaveKeyError("SecKeyCopyPublicKey returned nil")
        }

        var verifyError: Unmanaged<CFError>?
        let valid = SecKeyVerifySignature(
            publicKey,
            algorithm,
            signingDigest as CFData,
            signatureBytes as CFData,
            &verifyError
        )
        guard valid else {
            throw SecureEnclaveLeaseError.signatureVerificationFailed
        }

        var pubExportError: Unmanaged<CFError>?
        guard let pubKeyCF = SecKeyCopyExternalRepresentation(publicKey, &pubExportError) else {
            let reason = pubExportError?.takeRetainedValue().localizedDescription
                ?? "SecKeyCopyExternalRepresentation failed"
            throw SecureEnclaveLeaseError.secureEnclaveKeyError(reason)
        }

        return HardwareSignatureAttestation(
            shardId: shardId,
            custodyPolicy: keySpec.accessControl,
            publicKeyExternalRepresentation: pubKeyCF as Data,
            signingDomainDigest: signingDigest,
            signatureBytes: signatureBytes,
            biometricVerified: true
        )
        #else
        throw SecureEnclaveLeaseError.unsupportedPlatform
        #endif
    }

    #if canImport(Security) && canImport(LocalAuthentication)
    private func authenticateBiometrics(promptReason: String) async throws -> LAContext {
        let context = LAContext()
        context.localizedCancelTitle = "Deny Lease"
        context.localizedReason = promptReason

        let laPolicy: LAPolicy = (keySpec.accessControl == .biometryCurrentSet)
            ? .deviceOwnerAuthenticationWithBiometrics
            : .deviceOwnerAuthentication

        var canEvalError: NSError?
        guard context.canEvaluatePolicy(laPolicy, error: &canEvalError) else {
            throw SecureEnclaveLeaseError.biometricUnavailable(
                canEvalError?.localizedDescription ?? "Face ID / Touch ID unavailable"
            )
        }

        do {
            let authenticated = try await context.evaluatePolicy(
                laPolicy,
                localizedReason: promptReason
            )
            guard authenticated else {
                throw SecureEnclaveLeaseError.biometricDenied("LAContext returned false")
            }
            return context
        } catch let error as SecureEnclaveLeaseError {
            throw error
        } catch {
            throw SecureEnclaveLeaseError.biometricDenied(error.localizedDescription)
        }
    }

    private func createAccessControl() throws -> SecAccessControl {
        let flags: SecAccessControlCreateFlags = (keySpec.accessControl == .biometryCurrentSet)
            ? [.privateKeyUsage, .biometryCurrentSet]
            : [.privateKeyUsage, .userPresence]

        var cfError: Unmanaged<CFError>?
        guard let accessControl = SecAccessControlCreateWithFlags(
            kCFAllocatorDefault,
            kSecAttrAccessibleWhenUnlockedThisDeviceOnly,
            flags,
            &cfError
        ) else {
            let reason = cfError?.takeRetainedValue().localizedDescription
                ?? "SecAccessControlCreateWithFlags failed"
            throw SecureEnclaveLeaseError.secureEnclaveKeyError(reason)
        }
        return accessControl
    }

    private func loadOrCreateSecureEnclaveKey(
        authenticationContext: LAContext
    ) throws -> SecKey {
        let tagData = Data(keySpec.applicationTag.utf8)

        let lookupQuery: [String: Any] = [
            kSecClass as String: kSecClassKey,
            kSecAttrKeyType as String: kSecAttrKeyTypeECSECPrimeRandom,
            kSecAttrTokenID as String: kSecAttrTokenIDSecureEnclave,
            kSecAttrApplicationTag as String: tagData,
            kSecAttrLabel as String: keySpec.keyLabel,
            kSecReturnRef as String: true,
            kSecUseAuthenticationContext as String: authenticationContext,
        ]

        var existingItem: CFTypeRef?
        let lookupStatus = SecItemCopyMatching(lookupQuery as CFDictionary, &existingItem)
        if lookupStatus == errSecSuccess,
            let ref = existingItem,
            CFGetTypeID(ref) == SecKeyGetTypeID()
        {
            return unsafeBitCast(ref, to: SecKey.self)
        }
        if lookupStatus != errSecItemNotFound {
            throw SecureEnclaveLeaseError.secureEnclaveKeyError(
                "SecItemCopyMatching failed with OSStatus \(lookupStatus)"
            )
        }

        let accessControl = try createAccessControl()
        let privateKeyAttrs: [String: Any] = [
            kSecAttrIsPermanent as String: true,
            kSecAttrAccessControl as String: accessControl,
            kSecAttrApplicationTag as String: tagData,
            kSecUseAuthenticationContext as String: authenticationContext,
        ]
        let keyGenAttributes: [String: Any] = [
            kSecAttrKeyType as String: kSecAttrKeyTypeECSECPrimeRandom,
            kSecAttrKeySizeInBits as String: Int(keySpec.keySizeBits),
            kSecAttrTokenID as String: kSecAttrTokenIDSecureEnclave,
            kSecAttrLabel as String: keySpec.keyLabel,
            kSecAttrApplicationTag as String: tagData,
            kSecPrivateKeyAttrs as String: privateKeyAttrs,
        ]

        var createError: Unmanaged<CFError>?
        guard let createdKey = SecKeyCreateRandomKey(
            keyGenAttributes as CFDictionary,
            &createError
        ) else {
            let reason = createError?.takeRetainedValue().localizedDescription
                ?? "SecKeyCreateRandomKey failed"
            throw SecureEnclaveLeaseError.secureEnclaveKeyError(reason)
        }
        return createdKey
    }
    #endif
}
