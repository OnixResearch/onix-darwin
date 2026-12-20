/* SPDX-License-Identifier: Apache-2.0 */

#include "onix_mesh_ffi.h"

/*
 * Static ABI anchor for SwiftPM C target validation.
 * The real C-ABI symbols declared in `onix_mesh_ffi.h` are linked from
 * `libonix_mesh_ffi.a` / `OnixMeshFFI.xcframework` built from `OnixResearch/onix-mesh`.
 */
int32_t onix_mesh_ffi_header_abi_anchor(void) {
    return ONIX_MESH_OK;
}
