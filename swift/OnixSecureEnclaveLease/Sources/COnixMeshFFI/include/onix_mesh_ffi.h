#ifndef ONIX_MESH_FFI_H
#define ONIX_MESH_FFI_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/**
 * Status codes returned by onix-mesh C-ABI functions.
 */
#define ONIX_MESH_OK                    0
#define ONIX_MESH_ERR_NULL_PTR         -1
#define ONIX_MESH_ERR_INVALID_UTF8     -2
#define ONIX_MESH_ERR_INVALID_INPUT    -3
#define ONIX_MESH_ERR_BUFFER_TOO_SMALL -4
#define ONIX_MESH_ERR_INVALID_STATE    -5
#define ONIX_MESH_ERR_INTERNAL_PANIC   -99

/**
 * DropState discriminants for onix_mesh_drop_transition_allowed().
 */
#define ONIX_MESH_DROP_STATE_OFFERED    0u
#define ONIX_MESH_DROP_STATE_ACCEPTED   1u
#define ONIX_MESH_DROP_STATE_STREAMING  2u
#define ONIX_MESH_DROP_STATE_VERIFIED   3u
#define ONIX_MESH_DROP_STATE_REJECTED   4u
#define ONIX_MESH_DROP_STATE_CANCELLED  5u

/**
 * Fixed BLAKE3 digest size (32 bytes) and aspen_quorum_auth wire lengths.
 */
#define ONIX_MESH_BLAKE3_LEN            32u
#define ONIX_MESH_QUORUM_REQ_LEN        128u
#define ONIX_MESH_QUORUM_AUDIT_LEN      32u

/**
 * Compute the canonical packed Preserves wire bytes, 32-byte plain BLAKE3 content_ref,
 * and 32-byte domain-separated BLAKE3 signing_domain_ref (`onix.mesh.ucan.lease.signing.v1`)
 * for a UcanLeaseRequest — byte-for-byte identical to
 * `onix_mesh_protocol::preserves::ucan_lease_signing_payload`.
 *
 * Buffer sizing behavior:
 * - On success (`ONIX_MESH_OK`), writes the canonical Preserves bytes into `out_canonical_buf`,
 *   its exact byte length into `*out_canonical_len`, the 32-byte plain BLAKE3 digest into
 *   `out_content_ref_32`, and the 32-byte domain-separated BLAKE3 signing digest into
 *   `out_signing_domain_ref_32`.
 * - If `out_canonical_cap` is smaller than the required canonical length (including a size-query
 *   call with `out_canonical_buf == NULL && out_canonical_cap == 0`), writes the required byte
 *   length to `*out_canonical_len`, writes both 32-byte digests to `out_content_ref_32` and
 *   `out_signing_domain_ref_32`, does not write to `out_canonical_buf`, and returns
 *   `ONIX_MESH_ERR_BUFFER_TOO_SMALL`.
 * - Empty `reason` may pass `reason_ptr == NULL` only when `reason_len == 0`.
 * - All other pointer arguments must be non-NULL or `ONIX_MESH_ERR_NULL_PTR` is returned.
 */
int32_t onix_mesh_lease_signing_payload(
    const uint8_t *request_id_ptr,
    size_t request_id_len,
    const uint8_t *requester_agent_ptr,
    size_t requester_agent_len,
    const uint8_t *origin_host_ptr,
    size_t origin_host_len,
    const uint8_t *const *scope_ptrs,
    const size_t *scope_lens,
    size_t scope_count,
    uint64_t ttl_secs,
    const uint8_t *reason_ptr,
    size_t reason_len,
    uint8_t *out_canonical_buf,
    size_t out_canonical_cap,
    size_t *out_canonical_len,
    uint8_t *out_content_ref_32,
    uint8_t *out_signing_domain_ref_32
);

/**
 * Check whether a Mesh Drop state transition `from_state -> to_state` is legal.
 *
 * Returns:
 * -  1 if the transition is legal (one of the 7 legal edges out of 36 pairs)
 * -  0 if the transition is illegal (one of the 29 illegal edges)
 * - ONIX_MESH_ERR_INVALID_STATE (-5) if either discriminant is outside 0..=5
 */
int32_t onix_mesh_drop_transition_allowed(uint8_t from_state, uint8_t to_state);

/**
 * Validate a Mesh Drop filename fail-closed (single non-empty safe basename, <= 255 bytes,
 * no path separators, traversal, NUL, or control characters).
 *
 * Returns:
 * - ONIX_MESH_OK (0) if valid
 * - ONIX_MESH_ERR_NULL_PTR (-1) if `ptr == NULL`
 * - ONIX_MESH_ERR_INVALID_UTF8 (-2) if bytes are not valid UTF-8
 * - ONIX_MESH_ERR_INVALID_INPUT (-3) if the filename fails validation
 */
int32_t onix_mesh_validate_drop_filename(const uint8_t *ptr, size_t len);

/**
 * Return a static, NUL-terminated UTF-8 version string for `onix-mesh-ffi`.
 * The returned pointer is valid for the lifetime of the process and must not be freed.
 */
const char *onix_mesh_version(void);

/**
 * Verify an exact 128-byte `aspen_quorum_auth` attestation bundle and write the 32-byte
 * little-endian structured audit record to `out_audit_32`.
 *
 * Returns:
 * - 0 (ALLOW) or -1..-14 (exact `aspen_quorum_auth` DENY decision code)
 * - ONIX_MESH_ERR_NULL_PTR (-1) if `req_ptr == NULL` or `out_audit_32 == NULL`
 */
int64_t onix_mesh_verify_quorum_attestation(
    const uint8_t *req_ptr,
    size_t req_len,
    uint8_t *out_audit_32
);

#ifdef __cplusplus
}
#endif

#endif /* ONIX_MESH_FFI_H */
