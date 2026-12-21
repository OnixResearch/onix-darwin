// SPDX-License-Identifier: Apache-2.0

//! Apple AMX v2 `MATINT` (`op=20`) INT8 Matrix Coprocessor Compute Engine.
//!
//! Hardware-verified Apple M2 Ultra AMX v2 integer outer-product kernels:
//! - `INT8 -> INT32` (`MATINT` ALU mode 8, lane width mode 10, `16x64` tile):
//!   1,024 MACs (2,048 INT8 OPS) per `MATINT`, bit-exact `i32` accumulation
//!   (zero overflow up to `K = 131,072`) with 4-`k`-step packed `Y` registers
//!   (only 1 pair `LDY` + 4 pair `LDX` per 8 `k`-steps = 16,384 INT8 OPS).
//! - `INT8 -> INT16` (`MATINT` ALU mode 8, lane width mode 0, `32x64` tile):
//!   2,048 MACs (4,096 INT8 OPS) per `MATINT`, 2-`k`-step packed `Y` registers
//!   (only 2 pair `LDY` + 4 pair `LDX` per 8 `k`-steps = 32,768 INT8 OPS).
//!
//! Pure functional core: zero filesystem or wall-clock I/O.

use crate::apple_amx::{AmxBackend, GemmDims, partition_rows, pin_current_thread_to_cpu};

/// 128-byte aligned pair of 64-byte `i8` vectors (for AMX `LDX`/`LDY` pair loads).
#[cfg(target_arch = "aarch64")]
#[repr(align(128))]
#[derive(Clone, Copy)]
struct AlignedI8Pair([i8; 128]);

/// 64-byte aligned 16-element `i32` row (for AMX `STZ` stores).
#[cfg(target_arch = "aarch64")]
#[repr(align(64))]
#[derive(Clone, Copy)]
struct AlignedI32Row([i32; 16]);

/// 64-byte aligned 32-element `i16` row (for AMX `STZ` stores).
#[cfg(target_arch = "aarch64")]
#[repr(align(64))]
#[derive(Clone, Copy)]
struct AlignedI16Row([i16; 32]);

/// 128-byte aligned 64-row Z-register dump buffer (enables `PAIR_BIT` `STZ`).
#[cfg(target_arch = "aarch64")]
#[repr(align(128))]
struct AlignedZ64<T>([T; 64]);

/// Deterministic bounded `i8` matrix generator (`[-max_abs, max_abs]`).
pub fn deterministic_i8_matrix(rows: usize, cols: usize, seed: u64, max_abs: i8) -> Vec<i8> {
    let bound = i32::from(max_abs.max(1));
    let span = (2 * bound + 1) as u64;
    let mut state = seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut out = Vec::with_capacity(rows * cols);
    for _ in 0..(rows * cols) {
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        let v = (((state >> 32) % span) as i32) - bound;
        out.push(v as i8);
    }
    out
}

/// Portable scalar reference `C[m, n] = A[m, k] * B[k, n]` (`i8 x i8 -> i32`).
pub fn gemm_i8_i32_scalar(a: &[i8], b: &[i8], c: &mut [i32], m: usize, n: usize, k: usize) {
    assert_eq!(a.len(), m * k);
    assert_eq!(b.len(), k * n);
    assert_eq!(c.len(), m * n);
    c.fill(0);
    for i in 0..m {
        let a_row = &a[i * k..(i + 1) * k];
        let c_row = &mut c[i * n..(i + 1) * n];
        for (p, &a_ip) in a_row.iter().enumerate() {
            let a_v = i32::from(a_ip);
            let b_row = &b[p * n..(p + 1) * n];
            for (dst, &b_pj) in c_row.iter_mut().zip(b_row.iter()) {
                *dst += a_v * i32::from(b_pj);
            }
        }
    }
}

/// Portable scalar reference `C[m, n] = A[m, k] * B[k, n]` (`i8 x i8 -> i16`, wrapping).
pub fn gemm_i8_i16_scalar(a: &[i8], b: &[i8], c: &mut [i16], m: usize, n: usize, k: usize) {
    assert_eq!(a.len(), m * k);
    assert_eq!(b.len(), k * n);
    assert_eq!(c.len(), m * n);
    c.fill(0);
    for i in 0..m {
        let a_row = &a[i * k..(i + 1) * k];
        let c_row = &mut c[i * n..(i + 1) * n];
        for (p, &a_ip) in a_row.iter().enumerate() {
            let a_v = i16::from(a_ip);
            let b_row = &b[p * n..(p + 1) * n];
            for (dst, &b_pj) in c_row.iter_mut().zip(b_row.iter()) {
                *dst = dst.wrapping_add(a_v.wrapping_mul(i16::from(b_pj)));
            }
        }
    }
}

/// Maximum absolute difference between two `i32` matrices.
pub fn max_abs_diff_i32(lhs: &[i32], rhs: &[i32]) -> u64 {
    lhs.iter()
        .zip(rhs.iter())
        .map(|(&x, &y)| x.abs_diff(y) as u64)
        .fold(0u64, u64::max)
}

/// Maximum absolute difference between two `i16` matrices.
pub fn max_abs_diff_i16(lhs: &[i16], rhs: &[i16]) -> u64 {
    lhs.iter()
        .zip(rhs.iter())
        .map(|(&x, &y)| x.abs_diff(y) as u64)
        .fold(0u64, u64::max)
}

/// Pack `A[m, k]` (`i8`) into 16-row panels of 8-`k`-step 128B pairs for `MATINT` `i8->i32`.
/// Within each 64-byte half (`4` `k`-steps), byte `4*r + s` holds `A[m0 + r, k4 + s]`.
#[cfg(target_arch = "aarch64")]
fn pack_all_a_i8_16x8(a: &[i8], m: usize, k: usize) -> Vec<AlignedI8Pair> {
    let m_tiles = m.div_ceil(16);
    let k_octs = k.div_ceil(8);
    let mut out = vec![AlignedI8Pair([0i8; 128]); m_tiles * k_octs];
    const OCT_BLOCK: usize = 32;
    for mt in 0..m_tiles {
        let m0 = mt * 16;
        let rows = (m - m0).min(16);
        let panel = &mut out[mt * k_octs..(mt + 1) * k_octs];
        let mut o0 = 0usize;
        while o0 < k_octs {
            let o_end = (o0 + OCT_BLOCK).min(k_octs);
            for r in 0..rows {
                let src = &a[(m0 + r) * k..(m0 + r + 1) * k];
                for (o, slot) in panel[o0..o_end].iter_mut().enumerate() {
                    let p0 = (o0 + o) * 8;
                    let dst = &mut slot.0;
                    let rem = k.saturating_sub(p0);
                    if rem >= 8 {
                        let lo = 4 * r;
                        dst[lo] = src[p0];
                        dst[lo + 1] = src[p0 + 1];
                        dst[lo + 2] = src[p0 + 2];
                        dst[lo + 3] = src[p0 + 3];
                        let hi = 64 + 4 * r;
                        dst[hi] = src[p0 + 4];
                        dst[hi + 1] = src[p0 + 5];
                        dst[hi + 2] = src[p0 + 6];
                        dst[hi + 3] = src[p0 + 7];
                    } else {
                        for s in 0..rem {
                            let idx = if s < 4 { 4 * r + s } else { 64 + 4 * r + (s - 4) };
                            dst[idx] = src[p0 + s];
                        }
                    }
                }
            }
            o0 = o_end;
        }
    }
    out
}

/// Pack `A[m, k]` (`i8`) into 32-row panels of 4-`k`-step 128B pairs for `MATINT` `i8->i16`.
/// Within each 64-byte half (`2` `k`-steps), byte `2*r + s` holds `A[m0 + r, k2 + s]`.
#[cfg(target_arch = "aarch64")]
fn pack_all_a_i8_32x4(a: &[i8], m: usize, k: usize) -> Vec<AlignedI8Pair> {
    let m_tiles = m.div_ceil(32);
    let k_quads = k.div_ceil(4);
    let mut out = vec![AlignedI8Pair([0i8; 128]); m_tiles * k_quads];
    const QUAD_BLOCK: usize = 32;
    for mt in 0..m_tiles {
        let m0 = mt * 32;
        let rows = (m - m0).min(32);
        let panel = &mut out[mt * k_quads..(mt + 1) * k_quads];
        let mut q0 = 0usize;
        while q0 < k_quads {
            let q_end = (q0 + QUAD_BLOCK).min(k_quads);
            for r in 0..rows {
                let src = &a[(m0 + r) * k..(m0 + r + 1) * k];
                for (q, slot) in panel[q0..q_end].iter_mut().enumerate() {
                    let p0 = (q0 + q) * 4;
                    let dst = &mut slot.0;
                    let rem = k.saturating_sub(p0);
                    if rem >= 4 {
                        let lo = 2 * r;
                        dst[lo] = src[p0];
                        dst[lo + 1] = src[p0 + 1];
                        let hi = 64 + 2 * r;
                        dst[hi] = src[p0 + 2];
                        dst[hi + 1] = src[p0 + 3];
                    } else {
                        for s in 0..rem {
                            let idx = if s < 2 { 2 * r + s } else { 64 + 2 * r + (s - 2) };
                            dst[idx] = src[p0 + s];
                        }
                    }
                }
            }
            q0 = q_end;
        }
    }
    out
}

/// Pack `B[k, n]` (`i8`) into 64-col panels of 2-`k`-step 128B pairs (`[0..64]=k0`, `[64..128]=k1`).
#[cfg(target_arch = "aarch64")]
fn pack_all_b_i8_64_pairs(b: &[i8], n: usize, k: usize) -> Vec<AlignedI8Pair> {
    let n_tiles = n.div_ceil(64);
    let k_pairs = k.div_ceil(2);
    let mut out = vec![AlignedI8Pair([0i8; 128]); n_tiles * k_pairs];
    for nt in 0..n_tiles {
        let n0 = nt * 64;
        let cols = (n - n0).min(64);
        let dst_panel = &mut out[nt * k_pairs..(nt + 1) * k_pairs];
        for (kp, slot) in dst_panel.iter_mut().enumerate() {
            let p0 = kp * 2;
            slot.0[..cols].copy_from_slice(&b[p0 * n + n0..p0 * n + n0 + cols]);
            if p0 + 1 < k {
                slot.0[64..64 + cols]
                    .copy_from_slice(&b[(p0 + 1) * n + n0..(p0 + 1) * n + n0 + cols]);
            }
        }
    }
    out
}

#[cfg(target_arch = "aarch64")]
fn pack_all_b_i8_64_pairs_parallel(
    b: &[i8],
    n: usize,
    k: usize,
    cluster_cpus: &[usize],
) -> Vec<AlignedI8Pair> {
    let n_tiles = n.div_ceil(64);
    let k_pairs = k.div_ceil(2);
    let mut out = vec![AlignedI8Pair([0i8; 128]); n_tiles * k_pairs];
    let workers = cluster_cpus.len().max(1).min(n_tiles.max(1));
    if workers <= 1 {
        return pack_all_b_i8_64_pairs(b, n, k);
    }
    let tiles_per = n_tiles.div_ceil(workers);
    std::thread::scope(|scope| {
        for (idx, chunk) in out.chunks_mut(tiles_per * k_pairs).enumerate() {
            let nt_start = idx * tiles_per;
            let nt_count = chunk.len() / k_pairs;
            let cpu = cluster_cpus[idx % cluster_cpus.len()];
            scope.spawn(move || {
                pin_current_thread_to_cpu(cpu);
                for local_nt in 0..nt_count {
                    let nt = nt_start + local_nt;
                    let n0 = nt * 64;
                    let cols = (n - n0).min(64);
                    let dst_panel = &mut chunk[local_nt * k_pairs..(local_nt + 1) * k_pairs];
                    for (kp, slot) in dst_panel.iter_mut().enumerate() {
                        let p0 = kp * 2;
                        slot.0[..cols]
                            .copy_from_slice(&b[p0 * n + n0..p0 * n + n0 + cols]);
                        if p0 + 1 < k {
                            slot.0[64..64 + cols]
                                .copy_from_slice(&b[(p0 + 1) * n + n0..(p0 + 1) * n + n0 + cols]);
                        }
                    }
                }
            });
        }
    });
    out
}

/// Pre-packed 64-col `i8` weight matrix `B` shared by both `INT8->INT32` and `INT8->INT16`.
pub struct PackedI8B {
    n: usize,
    k: usize,
    #[cfg(target_arch = "aarch64")]
    panels: Vec<AlignedI8Pair>,
    #[cfg(not(target_arch = "aarch64"))]
    raw: Vec<i8>,
}

impl PackedI8B {
    pub fn pack(b: &[i8], n: usize, k: usize, cluster_cpus: &[usize]) -> Self {
        assert_eq!(b.len(), k * n);
        #[cfg(target_arch = "aarch64")]
        {
            Self {
                n,
                k,
                panels: pack_all_b_i8_64_pairs_parallel(b, n, k, cluster_cpus),
            }
        }
        #[cfg(not(target_arch = "aarch64"))]
        {
            let _ = cluster_cpus;
            Self {
                n,
                k,
                raw: b.to_vec(),
            }
        }
    }
}

#[cfg(target_arch = "aarch64")]
mod hw {
    use super::{AlignedI8Pair, AlignedI16Row, AlignedI32Row, AlignedZ64};
    use core::arch::asm;

    const PAIR_BIT: u64 = 1u64 << 62;
    const ZERO_Z_FMA32: u64 = (1u64 << 27) | (1u64 << 28) | (1u64 << 29);

    // MATINT (op=20): 0x00201280 | gpr
    // ALU mode 8 (bit 47..52 = 8), X signed (bit 63), Y signed (bit 26).
    const MATINT_I8_I32_BASE: u64 = (1u64 << 63) | (8u64 << 47) | (10u64 << 42) | (1u64 << 26);
    const MATINT_I8_I16_BASE: u64 = (1u64 << 63) | (8u64 << 47) | (1u64 << 26);

    const fn matint_op(base: u64, y_off: u64, x_off: u64) -> u64 {
        base | ((x_off & 0x1FF) << 10) | (y_off & 0x1FF)
    }

    #[inline(always)]
    unsafe fn amx_zero_z() {
        const Z0: u64 = ZERO_Z_FMA32;
        const Z1: u64 = ZERO_Z_FMA32 | (1u64 << 20);
        const Z2: u64 = ZERO_Z_FMA32 | (2u64 << 20);
        const Z3: u64 = ZERO_Z_FMA32 | (3u64 << 20);
        // SAFETY: Caller has active AMX state (`AMX_SET`).
        unsafe {
            asm!(
                ".inst 0x00201184",
                ".inst 0x00201185",
                ".inst 0x00201186",
                ".inst 0x00201187",
                in("x4") Z0,
                in("x5") Z1,
                in("x6") Z2,
                in("x7") Z3,
                options(nostack)
            );
        }
    }

    /// Tight 8-`k`-step register-pipelined `MATINT` `INT8 x INT8 -> INT32` (`16x64` tile).
    /// Each loop iteration issues 1 pair `LDY` + 4 pair `LDX` + 8 `MATINT` = 16,384 INT8 OPS.
    ///
    /// # Safety
    /// Caller must verify `apple_amx` CPU support before calling.
    #[inline(never)]
    pub unsafe fn amx_gemm_i8_i32_packed(
        a_packed: &[AlignedI8Pair],
        b_packed: &[AlignedI8Pair],
        c: &mut [i32],
        m: usize,
        n: usize,
        k: usize,
    ) {
        let m_tiles = m.div_ceil(16);
        let n_tiles = n.div_ceil(64);
        let k_octs = k.div_ceil(8);
        let k_pairs = k.div_ceil(2);
        let mut out_z = AlignedZ64([AlignedI32Row([0i32; 16]); 64]);

        const OP0: u64 = matint_op(MATINT_I8_I32_BASE, 0, 0);
        const OP1: u64 = matint_op(MATINT_I8_I32_BASE, 1, 64);
        const OP2: u64 = matint_op(MATINT_I8_I32_BASE, 2, 128);
        const OP3: u64 = matint_op(MATINT_I8_I32_BASE, 3, 192);
        const OP4: u64 = matint_op(MATINT_I8_I32_BASE, 64, 256);
        const OP5: u64 = matint_op(MATINT_I8_I32_BASE, 65, 320);
        const OP6: u64 = matint_op(MATINT_I8_I32_BASE, 66, 384);
        const OP7: u64 = matint_op(MATINT_I8_I32_BASE, 67, 448);

        // SAFETY: Caller verified `apple_amx`; all buffers are 128-byte aligned.
        unsafe {
            asm!(".inst 0x00201220", options(nostack)); // AMX_SET once

            const NT_BLOCK: usize = 8;
            let mut nt0 = 0usize;
            while nt0 < n_tiles {
                let nt_end = (nt0 + NT_BLOCK).min(n_tiles);
                for mt in 0..m_tiles {
                    let m0 = mt * 16;
                    let rows = (m - m0).min(16);
                    let a_base = a_packed.as_ptr().add(mt * k_octs) as u64;

                    for nt in nt0..nt_end {
                        let n0 = nt * 64;
                        let cols = (n - n0).min(64);
                        let b_base = b_packed.as_ptr().add(nt * k_pairs) as u64;

                        amx_zero_z();

                        let octs = k / 8;
                        if octs > 0 {
                            let y0 = PAIR_BIT | a_base;
                            let x0 = PAIR_BIT | b_base;
                            let x1 = PAIR_BIT | (2u64 << 56) | (b_base + 128);
                            let x2 = PAIR_BIT | (4u64 << 56) | (b_base + 256);
                            let x3 = PAIR_BIT | (6u64 << 56) | (b_base + 384);
                            asm!(
                                "2:",
                                ".inst 0x00201020", // LDY x0 (Y0,Y1 = 8 k-steps)
                                ".inst 0x00201001", // LDX x1 (X0,X1)
                                ".inst 0x00201002", // LDX x2 (X2,X3)
                                "add x0, x0, #128",
                                "add x1, x1, #512",
                                ".inst 0x00201289", // MATINT x9  (k+0)
                                ".inst 0x0020128A", // MATINT x10 (k+1)
                                ".inst 0x00201003", // LDX x3 (X4,X5)
                                "add x2, x2, #512",
                                ".inst 0x0020128B", // MATINT x11 (k+2)
                                ".inst 0x0020128C", // MATINT x12 (k+3)
                                ".inst 0x00201004", // LDX x4 (X6,X7)
                                "add x3, x3, #512",
                                ".inst 0x0020128D", // MATINT x13 (k+4)
                                ".inst 0x0020128E", // MATINT x14 (k+5)
                                "add x4, x4, #512",
                                ".inst 0x0020128F", // MATINT x15 (k+6)
                                ".inst 0x00201290", // MATINT x16 (k+7)
                                "subs x17, x17, #1",
                                "b.ne 2b",
                                inout("x0") y0 => _,
                                inout("x1") x0 => _,
                                inout("x2") x1 => _,
                                inout("x3") x2 => _,
                                inout("x4") x3 => _,
                                in("x9") OP0,
                                in("x10") OP1,
                                in("x11") OP2,
                                in("x12") OP3,
                                in("x13") OP4,
                                in("x14") OP5,
                                in("x15") OP6,
                                in("x16") OP7,
                                inout("x17") octs => _,
                                options(nostack)
                            );
                        }

                        let tail_start = octs * 8;
                        if tail_start < k {
                            let y_tail = PAIR_BIT | (a_base + (octs as u64) * 128);
                            asm!(".inst 0x00201020", in("x0") y_tail, options(nostack));
                            for p in tail_start..k {
                                let s = (p - tail_start) as u64;
                                let y_off = if s < 4 { s } else { 64 + (s - 4) };
                                let b_ptr = (b_base + ((p / 2) as u64) * 128) + ((p & 1) as u64) * 64;
                                let op = matint_op(MATINT_I8_I32_BASE, y_off, 0);
                                asm!(
                                    ".inst 0x00201001", // LDX x1 (X0)
                                    ".inst 0x00201289", // MATINT x9
                                    in("x1") b_ptr,
                                    in("x9") op,
                                    options(nostack)
                                );
                            }
                        }

                        for pair in 0..32usize {
                            let row = pair * 2;
                            let stz_op = PAIR_BIT
                                | ((row as u64) << 56)
                                | (out_z.0[row].0.as_mut_ptr() as u64);
                            asm!(".inst 0x002010A9", in("x9") stz_op, options(nostack));
                        }

                        for r in 0..rows {
                            let dst = &mut c[(m0 + r) * n + n0..(m0 + r) * n + n0 + cols];
                            let z0 = &out_z.0[4 * r].0;
                            let z1 = &out_z.0[4 * r + 1].0;
                            let z2 = &out_z.0[4 * r + 2].0;
                            let z3 = &out_z.0[4 * r + 3].0;
                            let groups = cols / 4;
                            for g in 0..groups {
                                let base = g * 4;
                                dst[base] = z0[g];
                                dst[base + 1] = z1[g];
                                dst[base + 2] = z2[g];
                                dst[base + 3] = z3[g];
                            }
                            for (idx, dst_val) in dst[(groups * 4)..cols].iter_mut().enumerate() {
                                let col = groups * 4 + idx;
                                *dst_val = out_z.0[4 * r + (col & 3)].0[col >> 2];
                            }
                        }
                    }
                }
                nt0 = nt_end;
            }

            asm!(".inst 0x00201221", options(nostack)); // AMX_CLR once
        }
    }

    /// Tight 8-`k`-step register-pipelined `MATINT` `INT8 x INT8 -> INT16` (`32x64` tile).
    /// Each loop iteration issues 2 pair `LDY` + 4 pair `LDX` + 8 `MATINT` = 32,768 INT8 OPS.
    ///
    /// # Safety
    /// Caller must verify `apple_amx` CPU support before calling.
    #[inline(never)]
    pub unsafe fn amx_gemm_i8_i16_packed(
        a_packed: &[AlignedI8Pair],
        b_packed: &[AlignedI8Pair],
        c: &mut [i16],
        m: usize,
        n: usize,
        k: usize,
    ) {
        let m_tiles = m.div_ceil(32);
        let n_tiles = n.div_ceil(64);
        let k_quads = k.div_ceil(4);
        let k_pairs = k.div_ceil(2);
        let mut out_z = AlignedZ64([AlignedI16Row([0i16; 32]); 64]);

        const OP0: u64 = matint_op(MATINT_I8_I16_BASE, 0, 0);
        const OP1: u64 = matint_op(MATINT_I8_I16_BASE, 1, 64);
        const OP2: u64 = matint_op(MATINT_I8_I16_BASE, 64, 128);
        const OP3: u64 = matint_op(MATINT_I8_I16_BASE, 65, 192);
        const OP4: u64 = matint_op(MATINT_I8_I16_BASE, 128, 256);
        const OP5: u64 = matint_op(MATINT_I8_I16_BASE, 129, 320);
        const OP6: u64 = matint_op(MATINT_I8_I16_BASE, 192, 384);
        const OP7: u64 = matint_op(MATINT_I8_I16_BASE, 193, 448);

        // SAFETY: Caller verified `apple_amx`; all buffers are 128-byte aligned.
        unsafe {
            asm!(".inst 0x00201220", options(nostack)); // AMX_SET once

            const NT_BLOCK: usize = 8;
            let mut nt0 = 0usize;
            while nt0 < n_tiles {
                let nt_end = (nt0 + NT_BLOCK).min(n_tiles);
                for mt in 0..m_tiles {
                    let m0 = mt * 32;
                    let rows = (m - m0).min(32);
                    let a_base = a_packed.as_ptr().add(mt * k_quads) as u64;

                    for nt in nt0..nt_end {
                        let n0 = nt * 64;
                        let cols = (n - n0).min(64);
                        let b_base = b_packed.as_ptr().add(nt * k_pairs) as u64;

                        amx_zero_z();

                        let octs = k / 8;
                        if octs > 0 {
                            let y0 = PAIR_BIT | a_base;
                            let y1 = PAIR_BIT | (2u64 << 56) | (a_base + 128);
                            let x0 = PAIR_BIT | b_base;
                            let x1 = PAIR_BIT | (2u64 << 56) | (b_base + 128);
                            let x2 = PAIR_BIT | (4u64 << 56) | (b_base + 256);
                            let x3 = PAIR_BIT | (6u64 << 56) | (b_base + 384);
                            asm!(
                                "2:",
                                ".inst 0x00201020", // LDY x0 (Y0,Y1 = k+0..3)
                                ".inst 0x00201001", // LDX x1 (X0,X1)
                                ".inst 0x00201025", // LDY x5 (Y2,Y3 = k+4..7)
                                ".inst 0x00201002", // LDX x2 (X2,X3)
                                "add x0, x0, #256",
                                "add x1, x1, #512",
                                ".inst 0x00201289", // MATINT x9  (k+0)
                                ".inst 0x0020128A", // MATINT x10 (k+1)
                                ".inst 0x00201003", // LDX x3 (X4,X5)
                                "add x5, x5, #256",
                                "add x2, x2, #512",
                                ".inst 0x0020128B", // MATINT x11 (k+2)
                                ".inst 0x0020128C", // MATINT x12 (k+3)
                                ".inst 0x00201004", // LDX x4 (X6,X7)
                                "add x3, x3, #512",
                                ".inst 0x0020128D", // MATINT x13 (k+4)
                                ".inst 0x0020128E", // MATINT x14 (k+5)
                                "add x4, x4, #512",
                                ".inst 0x0020128F", // MATINT x15 (k+6)
                                ".inst 0x00201290", // MATINT x16 (k+7)
                                "subs x17, x17, #1",
                                "b.ne 2b",
                                inout("x0") y0 => _,
                                inout("x5") y1 => _,
                                inout("x1") x0 => _,
                                inout("x2") x1 => _,
                                inout("x3") x2 => _,
                                inout("x4") x3 => _,
                                in("x9") OP0,
                                in("x10") OP1,
                                in("x11") OP2,
                                in("x12") OP3,
                                in("x13") OP4,
                                in("x14") OP5,
                                in("x15") OP6,
                                in("x16") OP7,
                                inout("x17") octs => _,
                                options(nostack)
                            );
                        }

                        let tail_start = octs * 8;
                        for p in tail_start..k {
                            let q = p / 4;
                            let s = (p % 4) as u64;
                            let y_ptr = (a_base + (q as u64) * 128) + if s >= 2 { 64 } else { 0 };
                            let y_off = s & 1;
                            let b_ptr = (b_base + ((p / 2) as u64) * 128) + ((p & 1) as u64) * 64;
                            let op = matint_op(MATINT_I8_I16_BASE, y_off, 0);
                            asm!(
                                ".inst 0x00201020", // LDY x0 (Y0)
                                ".inst 0x00201001", // LDX x1 (X0)
                                ".inst 0x00201289", // MATINT x9
                                in("x0") y_ptr,
                                in("x1") b_ptr,
                                in("x9") op,
                                options(nostack)
                            );
                        }

                        for pair in 0..32usize {
                            let row = pair * 2;
                            let stz_op = PAIR_BIT
                                | ((row as u64) << 56)
                                | (out_z.0[row].0.as_mut_ptr() as u64);
                            asm!(".inst 0x002010A9", in("x9") stz_op, options(nostack));
                        }

                        for r in 0..rows {
                            let dst = &mut c[(m0 + r) * n + n0..(m0 + r) * n + n0 + cols];
                            let even = &out_z.0[2 * r].0;
                            let odd = &out_z.0[2 * r + 1].0;
                            let pairs = cols / 2;
                            for g in 0..pairs {
                                dst[2 * g] = even[g];
                                dst[2 * g + 1] = odd[g];
                            }
                            if (cols & 1) == 1 {
                                dst[cols - 1] = even[pairs];
                            }
                        }
                    }
                }
                nt0 = nt_end;
            }

            asm!(".inst 0x00201221", options(nostack)); // AMX_CLR once
        }
    }
}

/// Single-cluster `i8 x i8 -> i32` (`MATINT` mode 10) GEMM.
pub fn gemm_i8_i32(
    a: &[i8],
    b: &[i8],
    c: &mut [i32],
    m: usize,
    n: usize,
    k: usize,
    backend: AmxBackend,
) {
    assert_eq!(a.len(), m * k);
    assert_eq!(b.len(), k * n);
    assert_eq!(c.len(), m * n);

    #[cfg(target_arch = "aarch64")]
    if backend == AmxBackend::AppleAmxHw {
        let a_packed = pack_all_a_i8_16x8(a, m, k);
        let b_packed = pack_all_b_i8_64_pairs(b, n, k);
        // SAFETY: Caller verified `apple_amx` support.
        unsafe {
            hw::amx_gemm_i8_i32_packed(&a_packed, &b_packed, c, m, n, k);
        }
        return;
    }

    let _ = backend;
    gemm_i8_i32_scalar(a, b, c, m, n, k);
}

/// Single-cluster `i8 x i8 -> i16` (`MATINT` mode 0) GEMM.
pub fn gemm_i8_i16(
    a: &[i8],
    b: &[i8],
    c: &mut [i16],
    m: usize,
    n: usize,
    k: usize,
    backend: AmxBackend,
) {
    assert_eq!(a.len(), m * k);
    assert_eq!(b.len(), k * n);
    assert_eq!(c.len(), m * n);

    #[cfg(target_arch = "aarch64")]
    if backend == AmxBackend::AppleAmxHw {
        let a_packed = pack_all_a_i8_32x4(a, m, k);
        let b_packed = pack_all_b_i8_64_pairs(b, n, k);
        // SAFETY: Caller verified `apple_amx` support.
        unsafe {
            hw::amx_gemm_i8_i16_packed(&a_packed, &b_packed, c, m, n, k);
        }
        return;
    }

    let _ = backend;
    gemm_i8_i16_scalar(a, b, c, m, n, k);
}

/// Multi-cluster parallel `i8 x i8 -> i32` GEMM using a pre-packed `PackedI8B`.
pub fn gemm_i8_i32_prepacked_b(
    a: &[i8],
    b_packed: &PackedI8B,
    c: &mut [i32],
    m: usize,
    cluster_cpus: &[usize],
    backend: AmxBackend,
) {
    let (n, k) = (b_packed.n, b_packed.k);
    assert_eq!(a.len(), m * k);
    assert_eq!(c.len(), m * n);

    #[cfg(target_arch = "aarch64")]
    if backend == AmxBackend::AppleAmxHw {
        let ranges = partition_rows(m, cluster_cpus.len().max(1), 16);
        std::thread::scope(|scope| {
            let mut rem_c = c;
            let mut cursor = 0usize;
            for (idx, &(r0, r1)) in ranges.iter().enumerate() {
                let skip = (r0 - cursor) * n;
                let (_, after_skip) = rem_c.split_at_mut(skip);
                let rows = r1 - r0;
                let (c_slice, tail) = after_skip.split_at_mut(rows * n);
                rem_c = tail;
                cursor = r1;

                let a_slice = &a[r0 * k..r1 * k];
                let b_ref = &b_packed.panels;
                let cpu = cluster_cpus[idx % cluster_cpus.len().max(1)];
                scope.spawn(move || {
                    pin_current_thread_to_cpu(cpu);
                    let a_packed = pack_all_a_i8_16x8(a_slice, rows, k);
                    // SAFETY: Caller verified `apple_amx` support.
                    unsafe {
                        hw::amx_gemm_i8_i32_packed(&a_packed, b_ref, c_slice, rows, n, k);
                    }
                });
            }
        });
        return;
    }

    #[cfg(not(target_arch = "aarch64"))]
    {
        gemm_i8_i32_parallel(a, &b_packed.raw, c, GemmDims::new(m, n, k), cluster_cpus, backend);
    }
    #[cfg(target_arch = "aarch64")]
    {
        let _ = backend;
        panic!("gemm_i8_i32_prepacked_b requires AmxBackend::AppleAmxHw on aarch64");
    }
}

/// Multi-cluster parallel `i8 x i8 -> i16` GEMM using a pre-packed `PackedI8B`.
pub fn gemm_i8_i16_prepacked_b(
    a: &[i8],
    b_packed: &PackedI8B,
    c: &mut [i16],
    m: usize,
    cluster_cpus: &[usize],
    backend: AmxBackend,
) {
    let (n, k) = (b_packed.n, b_packed.k);
    assert_eq!(a.len(), m * k);
    assert_eq!(c.len(), m * n);

    #[cfg(target_arch = "aarch64")]
    if backend == AmxBackend::AppleAmxHw {
        let ranges = partition_rows(m, cluster_cpus.len().max(1), 32);
        std::thread::scope(|scope| {
            let mut rem_c = c;
            let mut cursor = 0usize;
            for (idx, &(r0, r1)) in ranges.iter().enumerate() {
                let skip = (r0 - cursor) * n;
                let (_, after_skip) = rem_c.split_at_mut(skip);
                let rows = r1 - r0;
                let (c_slice, tail) = after_skip.split_at_mut(rows * n);
                rem_c = tail;
                cursor = r1;

                let a_slice = &a[r0 * k..r1 * k];
                let b_ref = &b_packed.panels;
                let cpu = cluster_cpus[idx % cluster_cpus.len().max(1)];
                scope.spawn(move || {
                    pin_current_thread_to_cpu(cpu);
                    let a_packed = pack_all_a_i8_32x4(a_slice, rows, k);
                    // SAFETY: Caller verified `apple_amx` support.
                    unsafe {
                        hw::amx_gemm_i8_i16_packed(&a_packed, b_ref, c_slice, rows, n, k);
                    }
                });
            }
        });
        return;
    }

    #[cfg(not(target_arch = "aarch64"))]
    {
        gemm_i8_i16_parallel(a, &b_packed.raw, c, GemmDims::new(m, n, k), cluster_cpus, backend);
    }
    #[cfg(target_arch = "aarch64")]
    {
        let _ = backend;
        panic!("gemm_i8_i16_prepacked_b requires AmxBackend::AppleAmxHw on aarch64");
    }
}

/// Multi-cluster parallel `i8 x i8 -> i32` GEMM across `cluster_cpus`.
pub fn gemm_i8_i32_parallel(
    a: &[i8],
    b: &[i8],
    c: &mut [i32],
    dims: GemmDims,
    cluster_cpus: &[usize],
    backend: AmxBackend,
) {
    let GemmDims { m, n, k } = dims;
    assert_eq!(a.len(), m * k);
    assert_eq!(b.len(), k * n);
    assert_eq!(c.len(), m * n);

    if cluster_cpus.len() <= 1 || m <= 16 {
        if let Some(&cpu) = cluster_cpus.first() {
            pin_current_thread_to_cpu(cpu);
        }
        gemm_i8_i32(a, b, c, m, n, k, backend);
        return;
    }

    #[cfg(target_arch = "aarch64")]
    if backend == AmxBackend::AppleAmxHw {
        let b_packed = PackedI8B::pack(b, n, k, cluster_cpus);
        gemm_i8_i32_prepacked_b(a, &b_packed, c, m, cluster_cpus, backend);
        return;
    }

    let ranges = partition_rows(m, cluster_cpus.len(), 16);
    std::thread::scope(|scope| {
        let mut rem_c = c;
        let mut cursor = 0usize;
        for (idx, &(r0, r1)) in ranges.iter().enumerate() {
            let skip = (r0 - cursor) * n;
            let (_, after_skip) = rem_c.split_at_mut(skip);
            let rows = r1 - r0;
            let (c_slice, tail) = after_skip.split_at_mut(rows * n);
            rem_c = tail;
            cursor = r1;

            let a_slice = &a[r0 * k..r1 * k];
            let cpu = cluster_cpus[idx % cluster_cpus.len()];
            scope.spawn(move || {
                pin_current_thread_to_cpu(cpu);
                gemm_i8_i32_scalar(a_slice, b, c_slice, rows, n, k);
            });
        }
    });
}

/// Multi-cluster parallel `i8 x i8 -> i16` GEMM across `cluster_cpus`.
pub fn gemm_i8_i16_parallel(
    a: &[i8],
    b: &[i8],
    c: &mut [i16],
    dims: GemmDims,
    cluster_cpus: &[usize],
    backend: AmxBackend,
) {
    let GemmDims { m, n, k } = dims;
    assert_eq!(a.len(), m * k);
    assert_eq!(b.len(), k * n);
    assert_eq!(c.len(), m * n);

    if cluster_cpus.len() <= 1 || m <= 32 {
        if let Some(&cpu) = cluster_cpus.first() {
            pin_current_thread_to_cpu(cpu);
        }
        gemm_i8_i16(a, b, c, m, n, k, backend);
        return;
    }

    #[cfg(target_arch = "aarch64")]
    if backend == AmxBackend::AppleAmxHw {
        let b_packed = PackedI8B::pack(b, n, k, cluster_cpus);
        gemm_i8_i16_prepacked_b(a, &b_packed, c, m, cluster_cpus, backend);
        return;
    }

    let ranges = partition_rows(m, cluster_cpus.len(), 32);
    std::thread::scope(|scope| {
        let mut rem_c = c;
        let mut cursor = 0usize;
        for (idx, &(r0, r1)) in ranges.iter().enumerate() {
            let skip = (r0 - cursor) * n;
            let (_, after_skip) = rem_c.split_at_mut(skip);
            let rows = r1 - r0;
            let (c_slice, tail) = after_skip.split_at_mut(rows * n);
            rem_c = tail;
            cursor = r1;

            let a_slice = &a[r0 * k..r1 * k];
            let cpu = cluster_cpus[idx % cluster_cpus.len()];
            scope.spawn(move || {
                pin_current_thread_to_cpu(cpu);
                gemm_i8_i16_scalar(a_slice, b, c_slice, rows, n, k);
            });
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::apple_amx::M2_ULTRA_AMX_CLUSTER_CPUS;

    #[test]
    fn parallel_i8_i32_and_i8_i16_match_scalar_reference() {
        let (m, n, k) = (96, 80, 53);
        let a = deterministic_i8_matrix(m, k, 17, 7);
        let b = deterministic_i8_matrix(k, n, 31, 7);

        let mut ref32 = vec![0i32; m * n];
        let mut par32 = vec![0i32; m * n];
        gemm_i8_i32_scalar(&a, &b, &mut ref32, m, n, k);
        gemm_i8_i32_parallel(
            &a,
            &b,
            &mut par32,
            GemmDims::new(m, n, k),
            &M2_ULTRA_AMX_CLUSTER_CPUS,
            AmxBackend::ScalarFallback,
        );
        assert_eq!(max_abs_diff_i32(&ref32, &par32), 0);

        let mut ref16 = vec![0i16; m * n];
        let mut par16 = vec![0i16; m * n];
        gemm_i8_i16_scalar(&a, &b, &mut ref16, m, n, k);
        gemm_i8_i16_parallel(
            &a,
            &b,
            &mut par16,
            GemmDims::new(m, n, k),
            &M2_ULTRA_AMX_CLUSTER_CPUS,
            AmxBackend::ScalarFallback,
        );
        assert_eq!(max_abs_diff_i16(&ref16, &par16), 0);
    }
}
