// SPDX-License-Identifier: Apache-2.0

//! Single Witness-Gated W^X RX Reference Monitor for Noble `.npkg` v3 Apple AMX v2 Kernels.
//!
//! # Security Invariant (Compile-Time Enforced)
//! This module is the **ONLY** site in the entire `onix-darwin` workspace permitted to invoke
//! `libc::mprotect(..., PROT_READ | PROT_EXEC)`. Sealing executable pages requires BOTH:
//! 1. `&NpkgV3Admitted<'_>` — minted solely by `noble_verify_core::npkg_v3_core::verify_npkg_v3_and_admit`
//!    after full `#![no_std]` `NoStdLeanKernel` CIC proof replay + SP 800-208 LMS/HSS verification; and
//! 2. `SealPermit` — a linear, non-cloneable, private-constructor capability minted solely by
//!    `NpkgV3Admitted::mint_seal_permit`, cryptographically binding the exact executable image length
//!    and BLAKE3 digest.
//!
//! No raw `&[u8]` sealing entry point, `Default`, `Clone`, `Copy`, `pub fn new`, or `#[cfg(test)]`
//! backdoor exists.
//!
//! # Adversarial Forgery Rejection (`compile_fail` Proofs)
//!
//! Raw unverified bytes cannot be passed to `seal_rx`:
//! ```compile_fail
//! use onix_noble_qwen3_serve::rx_seal::NobleAdmittedAmxV2;
//! let raw: &[u8] = b"NPKG\x03\x00\x00\x00forged";
//! let _ = NobleAdmittedAmxV2::seal_rx(raw);
//! ```
//!
//! Callers cannot forge `NobleAdmittedAmxV2` via a struct literal (all fields are private):
//! ```compile_fail
//! use onix_noble_qwen3_serve::rx_seal::NobleAdmittedAmxV2;
//! let _ = NobleAdmittedAmxV2 {
//!     rx_base: std::ptr::null_mut(),
//!     map_len: 0,
//!     lut_offset: 0,
//!     xnor_offset: 0,
//! };
//! ```
//!
//! Linear `SealPermit` cannot be cloned or forged to reuse across seals:
//! ```compile_fail
//! use noble_verify_core::npkg_v3_core::{NpkgV3Admitted, SealPermit};
//! fn attempt_clone(admitted: &NpkgV3Admitted<'_>, permit: SealPermit) {
//!     let p2 = permit.clone();
//!     let _ = onix_noble_qwen3_serve::rx_seal::NobleAdmittedAmxV2::seal_rx(admitted, permit);
//!     let _ = onix_noble_qwen3_serve::rx_seal::NobleAdmittedAmxV2::seal_rx(admitted, p2);
//! }
//! ```

use noble_verify_core::npkg_v3_core::{NpkgV3Admitted, SealPermit};
use onix_darwin_core::noble_npkg_amx::{
    NobleNpkgAmxError, SYM_AMX_V2_INT4_LUT, SYM_AMX_V2_XNOR_1BIT,
};

/// W^X RX-sealed Apple M2 Ultra AMX v2 microkernel handle.
///
/// Constructible **only** via [`NobleAdmittedAmxV2::seal_rx`] from a cryptographically verified
/// [`NpkgV3Admitted`] witness and a consumed linear [`SealPermit`].
pub struct NobleAdmittedAmxV2 {
    #[cfg(target_arch = "aarch64")]
    rx_base: *mut libc::c_void,
    #[cfg(target_arch = "aarch64")]
    map_len: usize,
    #[cfg(target_arch = "aarch64")]
    lut_offset: usize,
    #[cfg(target_arch = "aarch64")]
    xnor_offset: usize,
    #[cfg(not(target_arch = "aarch64"))]
    _private: (),
}

// SAFETY: Sealed `PROT_READ | PROT_EXEC` mapping is immutable and both AMX v2 kernels are
// stateless 0-byte-stack pure functions safe to invoke concurrently across independent AMX clusters.
unsafe impl Send for NobleAdmittedAmxV2 {}
// SAFETY: See `Send` above.
unsafe impl Sync for NobleAdmittedAmxV2 {}

impl NobleAdmittedAmxV2 {
    /// Seal the verified AArch64 executable image from an [`NpkgV3Admitted`] witness and a
    /// consumed linear [`SealPermit`] into W^X `PROT_READ | PROT_EXEC` memory.
    ///
    /// Rejects fail-closed if `permit` is not `Admitted` provenance, if staged bytes do not match
    /// `permit` in constant time, or if required 0-stack AMX v2 symbols are missing/out-of-bounds.
    pub fn seal_rx(
        admitted: &NpkgV3Admitted<'_>,
        permit: SealPermit,
    ) -> Result<Self, NobleNpkgAmxError> {
        if !permit.is_admitted() {
            return Err(NobleNpkgAmxError::InvalidHeader(
                "SealPermit provenance must be Admitted".to_string(),
            ));
        }
        let structure = admitted.view().structure();
        let image = structure.native_exec_image().map_err(|e| {
            NobleNpkgAmxError::InvalidHeader(format!("admitted native_exec_image: {e}"))
        })?;
        if image.is_empty() || !permit.matches_staged_bytes(image.as_ref()) {
            return Err(NobleNpkgAmxError::InvalidHeader(
                "staged exec_text failed constant-time SealPermit digest/length check".to_string(),
            ));
        }

        let resolve_sym = |expected_name: &str| -> Result<usize, NobleNpkgAmxError> {
            let sym = structure
                .symbols()
                .iter()
                .find(|s| s.name() == expected_name && s.stack_bound_bytes() == 0)
                .ok_or_else(|| {
                    NobleNpkgAmxError::InvalidSymbol(format!("missing `{expected_name}`"))
                })?;
            let off = usize::try_from(sym.exec_offset()).map_err(|_| {
                NobleNpkgAmxError::InvalidSymbol(format!("`{expected_name}` offset overflow"))
            })?;
            let sz = usize::try_from(sym.size_bytes()).map_err(|_| {
                NobleNpkgAmxError::InvalidSymbol(format!("`{expected_name}` size overflow"))
            })?;
            if (off & 3) != 0
                || sz == 0
                || off.checked_add(sz).is_none_or(|end| end > image.len())
            {
                return Err(NobleNpkgAmxError::InvalidSymbol(format!(
                    "`{expected_name}` out of admitted exec_text bounds"
                )));
            }
            Ok(off)
        };
        let lut_offset = resolve_sym(SYM_AMX_V2_INT4_LUT)?;
        let xnor_offset = resolve_sym(SYM_AMX_V2_XNOR_1BIT)?;

        #[cfg(target_arch = "aarch64")]
        {
            let page_size = 16_384usize;
            let map_len = image.len().div_ceil(page_size) * page_size;
            // SAFETY: Anonymous private RW mapping followed by exact copy and W^X transition to RX.
            let mem = unsafe {
                libc::mmap(
                    std::ptr::null_mut(),
                    map_len,
                    libc::PROT_READ | libc::PROT_WRITE,
                    libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                    -1,
                    0,
                )
            };
            if mem == libc::MAP_FAILED {
                let err = std::io::Error::last_os_error().raw_os_error().unwrap_or(-1);
                return Err(NobleNpkgAmxError::OsMapFailed(err));
            }
            // SAFETY: `mem` has `map_len >= image.len()` writable bytes; immediately transitioned
            // W->X via `mprotect(PROT_READ | PROT_EXEC)` and followed by AArch64 I-cache barrier.
            unsafe {
                std::ptr::copy_nonoverlapping(image.as_ref().as_ptr(), mem.cast::<u8>(), image.len());
                if libc::mprotect(mem, map_len, libc::PROT_READ | libc::PROT_EXEC) != 0 {
                    let err = std::io::Error::last_os_error().raw_os_error().unwrap_or(-1);
                    libc::munmap(mem, map_len);
                    return Err(NobleNpkgAmxError::OsMapFailed(err));
                }
                std::arch::asm!("dsb ish", "isb", options(nostack, preserves_flags));
            }
            Ok(Self {
                rx_base: mem,
                map_len,
                lut_offset,
                xnor_offset,
            })
        }

        #[cfg(not(target_arch = "aarch64"))]
        {
            let _ = (lut_offset, xnor_offset);
            Err(NobleNpkgAmxError::InvalidHeader(
                "AArch64 Apple AMX v2 W^X execution requires target_arch = aarch64".to_string(),
            ))
        }
    }

    /// Invoke the W^X-sealed `amx_v2_int4_lut_i32_tile` (`16x64` `i32`) kernel.
    ///
    /// # Safety
    /// Caller must satisfy alignment (`a_panel` 128B, `b_panel` 256B, `lut_64b` 64B,
    /// `z_out_4096b` 128B) and buffer lengths for `k_octs`.
    #[cfg(target_arch = "aarch64")]
    pub unsafe fn call_int4_lut_i32_tile(
        &self,
        a_panel: *const i8,
        b_panel: *const u8,
        lut_64b: *const i8,
        z_out_4096b: *mut i32,
        k_octs: u64,
    ) -> Result<(), NobleNpkgAmxError> {
        type LutFn = unsafe extern "C" fn(*const i8, *const u8, *const i8, *mut i32, u64) -> i64;
        // SAFETY: `lut_offset` was validated 4-byte aligned within `rx_base[..map_len]`.
        let f: LutFn =
            unsafe { std::mem::transmute(self.rx_base.cast::<u8>().add(self.lut_offset)) };
        // SAFETY: Caller guarantees buffer alignment and lengths.
        let rc = unsafe { f(a_panel, b_panel, lut_64b, z_out_4096b, k_octs) };
        if rc == 0 {
            Ok(())
        } else {
            Err(NobleNpkgAmxError::RuntimeGuard(rc))
        }
    }

    /// Invoke the W^X-sealed `amx_v2_xnor_1bit_i32_tile` (`32x32` `i32`) kernel.
    ///
    /// # Safety
    /// Caller must satisfy alignment (`a_quads` 256B, `b_quads` 256B, `z_out_4096b` 128B)
    /// and buffer lengths for `k_quads`.
    #[cfg(target_arch = "aarch64")]
    pub unsafe fn call_xnor_1bit_i32_tile(
        &self,
        a_quads: *const u16,
        b_quads: *const u16,
        z_out_4096b: *mut i32,
        k_quads: u64,
    ) -> Result<(), NobleNpkgAmxError> {
        type XnorFn = unsafe extern "C" fn(*const u16, *const u16, *mut i32, u64) -> i64;
        // SAFETY: `xnor_offset` was validated 4-byte aligned within `rx_base[..map_len]`.
        let f: XnorFn =
            unsafe { std::mem::transmute(self.rx_base.cast::<u8>().add(self.xnor_offset)) };
        // SAFETY: Caller guarantees buffer alignment and lengths.
        let rc = unsafe { f(a_quads, b_quads, z_out_4096b, k_quads) };
        if rc == 0 {
            Ok(())
        } else {
            Err(NobleNpkgAmxError::RuntimeGuard(rc))
        }
    }
}

#[cfg(target_arch = "aarch64")]
impl Drop for NobleAdmittedAmxV2 {
    fn drop(&mut self) {
        // SAFETY: `rx_base` was returned by `mmap` with length `map_len`.
        unsafe {
            libc::munmap(self.rx_base, self.map_len);
        }
    }
}
