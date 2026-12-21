// SPDX-License-Identifier: Apache-2.0

//! Pure-core Apple AMX Matrix Coprocessor Compute Engine (`apple_amx`) for
//! Apple Silicon Linux hosts (e.g. M2 Ultra J180d with 4 independent AMX
//! units across Avalanche P-core clusters `CPUs {4, 8, 16, 20}`).
//!
//! - Pure functional core: zero filesystem or wall-clock I/O; callers pass
//!   `/proc/cpuinfo` text to `parse_apple_amx_cpuinfo` and time calls in the
//!   imperative shell (`onix-darwin-ctl`).
//! - Exact tiled `C = A * B` GEMM in `f32` (`32x32` AMX micro-tile using
//!   `LDY`/`LDX` pair loads + 4x `FMA32`) and IEEE-754 `f16` (`32x64` AMX
//!   micro-tile using `LDY` + `LDX` pair + 2x `FMA16`).
//! - Pre-packed panels + 4x `k`-unrolled register-pipelined inner loops
//!   (saturating `X0..X7` and `Y0..Y7`) + single `AMX_SET`/`AMX_CLR` per
//!   worker thread with `FMA` `skip_z` on `k = 0`.
//! - Multi-cluster parallel dispatch across M2 Ultra's 4 AMX units via
//!   `sched_setaffinity` on Linux (`aarch64`) with portable scalar fallback
//!   on non-AMX hosts.

use serde::{Deserialize, Serialize};

/// Default Avalanche P-core cluster representatives on Apple M2 Ultra (4 AMX units).
pub const M2_ULTRA_AMX_CLUSTER_CPUS: [usize; 4] = [4, 8, 16, 20];

/// Execution backend selected for an AMX GEMM call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AmxBackend {
    AppleAmxHw,
    ScalarFallback,
}

impl AmxBackend {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AppleAmxHw => "apple-amx-hw",
            Self::ScalarFallback => "scalar-fallback",
        }
    }
}

/// Precision mode for AMX GEMM execution and benchmarks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AmxPrecision {
    Fp32,
    Fp16,
}

impl AmxPrecision {
    pub fn parse_slug(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "fp32" | "f32" => Some(Self::Fp32),
            "fp16" | "f16" => Some(Self::Fp16),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Fp32 => "fp32",
            Self::Fp16 => "fp16",
        }
    }
}

/// Matrix dimensions `(M, N, K)` for `C[M, N] = A[M, K] * B[K, N]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct GemmDims {
    pub m: usize,
    pub n: usize,
    pub k: usize,
}

impl GemmDims {
    pub const fn new(m: usize, n: usize, k: usize) -> Self {
        Self { m, n, k }
    }
}

/// Structured receipt emitted by `onix-darwin-ctl apple-compute bench-amx`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AmxBenchReceipt {
    pub backend: AmxBackend,
    pub precision: AmxPrecision,
    pub m: usize,
    pub n: usize,
    pub k: usize,
    pub iterations: usize,
    pub cluster_cpus: Vec<usize>,
    pub elapsed_s: f64,
    pub gflops: f64,
    pub tflops: f64,
    pub max_abs_err: Option<f64>,
    pub verified: bool,
}

/// Pure parser: returns `true` iff `/proc/cpuinfo` advertises `apple_amx`.
pub fn parse_apple_amx_cpuinfo(cpuinfo: &str) -> bool {
    cpuinfo.lines().any(|line| {
        line.starts_with("Features") && line.split_whitespace().any(|tok| tok == "apple_amx")
    })
}

/// Select the compute backend given parsed `has_apple_amx` capability.
pub const fn select_backend(has_apple_amx: bool) -> AmxBackend {
    #[cfg(target_arch = "aarch64")]
    {
        if has_apple_amx {
            AmxBackend::AppleAmxHw
        } else {
            AmxBackend::ScalarFallback
        }
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        let _ = has_apple_amx;
        AmxBackend::ScalarFallback
    }
}

/// Convert IEEE-754 binary16 (`u16`) to `f32`.
pub fn f16_to_f32(bits: u16) -> f32 {
    let sign = ((bits & 0x8000) as u32) << 16;
    let exp = ((bits >> 10) & 0x1F) as u32;
    let frac = (bits & 0x03FF) as u32;

    if exp == 0 {
        if frac == 0 {
            return f32::from_bits(sign);
        }
        let mut f = frac;
        let mut e: i32 = -14;
        while (f & 0x0400) == 0 {
            f <<= 1;
            e -= 1;
        }
        f &= 0x03FF;
        let f32_exp = ((e + 127) as u32) << 23;
        return f32::from_bits(sign | f32_exp | (f << 13));
    }
    if exp == 31 {
        return f32::from_bits(sign | 0x7F80_0000 | (frac << 13));
    }

    let f32_exp = (exp + 112) << 23;
    f32::from_bits(sign | f32_exp | (frac << 13))
}

/// Convert `f32` to IEEE-754 binary16 (`u16`, round-to-nearest-even).
pub fn f32_to_f16(val: f32) -> u16 {
    let bits = val.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xFF) as i32;
    let frac = bits & 0x007F_FFFF;

    if exp == 255 {
        if frac != 0 {
            return sign | 0x7E00 | ((frac >> 13) as u16);
        }
        return sign | 0x7C00;
    }

    let unbiased = exp - 127;
    if unbiased > 15 {
        return sign | 0x7C00;
    }
    if unbiased < -24 {
        return sign;
    }
    if unbiased < -14 {
        let mant = frac | 0x0080_0000;
        let shift = (-14 - unbiased + 13) as u32;
        return sign | ((mant >> shift) as u16);
    }

    let h_exp = ((unbiased + 15) as u16) << 10;
    let round_bit = (frac >> 12) & 1;
    let sticky = u32::from((frac & 0x0FFF) != 0);
    let mut h_frac = (frac >> 13) as u16;
    if round_bit == 1 && (sticky == 1 || (h_frac & 1) == 1) {
        h_frac = h_frac.wrapping_add(1);
    }
    sign | h_exp.wrapping_add(h_frac)
}

/// 128-byte aligned pair of 16-element `f32` vectors (for AMX `LDX`/`LDY` pair loads).
#[cfg(target_arch = "aarch64")]
#[repr(align(128))]
#[derive(Clone, Copy)]
struct AlignedF32Pair([f32; 32]);

/// 64-byte aligned 16-element `f32` row (for AMX `STZ` stores).
#[cfg(target_arch = "aarch64")]
#[repr(align(64))]
#[derive(Clone, Copy)]
struct AlignedF32Row([f32; 16]);

/// 128-byte aligned pair of 32-element `f16` (`u16`) vectors (for AMX `LDX` pair loads).
#[cfg(target_arch = "aarch64")]
#[repr(align(128))]
#[derive(Clone, Copy)]
struct AlignedF16Pair([u16; 64]);

/// 64-byte aligned 32-element `f16` (`u16`) row (for AMX `LDY` / `STZ`).
#[cfg(target_arch = "aarch64")]
#[repr(align(64))]
#[derive(Clone, Copy)]
struct AlignedF16Row([u16; 32]);

/// Portable scalar reference `C[m, n] = A[m, k] * B[k, n]` (row-major).
pub fn gemm_f32_scalar(a: &[f32], b: &[f32], c: &mut [f32], m: usize, n: usize, k: usize) {
    assert_eq!(a.len(), m * k);
    assert_eq!(b.len(), k * n);
    assert_eq!(c.len(), m * n);
    c.fill(0.0);
    for i in 0..m {
        let a_row = &a[i * k..(i + 1) * k];
        let c_row = &mut c[i * n..(i + 1) * n];
        for (p, &a_ip) in a_row.iter().enumerate() {
            let b_row = &b[p * n..(p + 1) * n];
            for (dst, &b_pj) in c_row.iter_mut().zip(b_row.iter()) {
                *dst += a_ip * b_pj;
            }
        }
    }
}

/// Portable scalar reference `C[m, n] = A[m, k] * B[k, n]` in binary16 (`u16`).
pub fn gemm_f16_scalar(a: &[u16], b: &[u16], c: &mut [u16], m: usize, n: usize, k: usize) {
    assert_eq!(a.len(), m * k);
    assert_eq!(b.len(), k * n);
    assert_eq!(c.len(), m * n);
    let mut acc = vec![0.0f32; m * n];
    for i in 0..m {
        for p in 0..k {
            let a_ip = f16_to_f32(a[i * k + p]);
            for j in 0..n {
                acc[i * n + j] += a_ip * f16_to_f32(b[p * n + j]);
            }
        }
    }
    for (dst, &val) in c.iter_mut().zip(acc.iter()) {
        *dst = f32_to_f16(val);
    }
}

#[cfg(target_arch = "aarch64")]
fn pack_all_a_f32(a: &[f32], m: usize, k: usize) -> Vec<AlignedF32Pair> {
    let m_tiles = m.div_ceil(32);
    let mut out = vec![AlignedF32Pair([0.0f32; 32]); m_tiles * k];
    for mt in 0..m_tiles {
        let m0 = mt * 32;
        let rows = (m - m0).min(32);
        let panel = &mut out[mt * k..(mt + 1) * k];
        for r in 0..rows {
            let src = &a[(m0 + r) * k..(m0 + r + 1) * k];
            for p in 0..k {
                panel[p].0[r] = src[p];
            }
        }
    }
    out
}

#[cfg(target_arch = "aarch64")]
fn pack_all_b_f32(b: &[f32], n: usize, k: usize) -> Vec<AlignedF32Pair> {
    let n_tiles = n.div_ceil(32);
    let mut out = vec![AlignedF32Pair([0.0f32; 32]); n_tiles * k];
    for p in 0..k {
        let b_row = &b[p * n..(p + 1) * n];
        for nt in 0..n_tiles {
            let n0 = nt * 32;
            let cols = (n - n0).min(32);
            out[nt * k + p].0[..cols].copy_from_slice(&b_row[n0..n0 + cols]);
        }
    }
    out
}

#[cfg(target_arch = "aarch64")]
fn pack_all_a_f16(a: &[u16], m: usize, k: usize) -> Vec<AlignedF16Row> {
    let m_tiles = m.div_ceil(32);
    let mut out = vec![AlignedF16Row([0u16; 32]); m_tiles * k];
    for mt in 0..m_tiles {
        let m0 = mt * 32;
        let rows = (m - m0).min(32);
        let panel = &mut out[mt * k..(mt + 1) * k];
        for r in 0..rows {
            let src = &a[(m0 + r) * k..(m0 + r + 1) * k];
            for p in 0..k {
                panel[p].0[r] = src[p];
            }
        }
    }
    out
}

#[cfg(target_arch = "aarch64")]
fn pack_all_b_f16(b: &[u16], n: usize, k: usize) -> Vec<AlignedF16Pair> {
    let n_tiles = n.div_ceil(64);
    let mut out = vec![AlignedF16Pair([0u16; 64]); n_tiles * k];
    for p in 0..k {
        let b_row = &b[p * n..(p + 1) * n];
        for nt in 0..n_tiles {
            let n0 = nt * 64;
            let cols = (n - n0).min(64);
            out[nt * k + p].0[..cols].copy_from_slice(&b_row[n0..n0 + cols]);
        }
    }
    out
}

#[cfg(target_arch = "aarch64")]
fn pack_all_b_f32_parallel(b: &[f32], n: usize, k: usize, cluster_cpus: &[usize]) -> Vec<AlignedF32Pair> {
    let n_tiles = n.div_ceil(32);
    let mut out = vec![AlignedF32Pair([0.0f32; 32]); n_tiles * k];
    let workers = cluster_cpus.len().max(1).min(n_tiles.max(1));
    if workers <= 1 {
        return pack_all_b_f32(b, n, k);
    }
    let tiles_per = n_tiles.div_ceil(workers);
    std::thread::scope(|scope| {
        for (idx, chunk) in out.chunks_mut(tiles_per * k).enumerate() {
            let nt_start = idx * tiles_per;
            let nt_count = chunk.len() / k;
            let cpu = cluster_cpus[idx % cluster_cpus.len()];
            scope.spawn(move || {
                pin_current_thread_to_cpu(cpu);
                for local_nt in 0..nt_count {
                    let nt = nt_start + local_nt;
                    let n0 = nt * 32;
                    let cols = (n - n0).min(32);
                    let dst_panel = &mut chunk[local_nt * k..(local_nt + 1) * k];
                    for p in 0..k {
                        dst_panel[p].0[..cols].copy_from_slice(&b[p * n + n0..p * n + n0 + cols]);
                    }
                }
            });
        }
    });
    out
}

#[cfg(target_arch = "aarch64")]
fn pack_all_b_f16_parallel(b: &[u16], n: usize, k: usize, cluster_cpus: &[usize]) -> Vec<AlignedF16Pair> {
    let n_tiles = n.div_ceil(64);
    let mut out = vec![AlignedF16Pair([0u16; 64]); n_tiles * k];
    let workers = cluster_cpus.len().max(1).min(n_tiles.max(1));
    if workers <= 1 {
        return pack_all_b_f16(b, n, k);
    }
    let tiles_per = n_tiles.div_ceil(workers);
    std::thread::scope(|scope| {
        for (idx, chunk) in out.chunks_mut(tiles_per * k).enumerate() {
            let nt_start = idx * tiles_per;
            let nt_count = chunk.len() / k;
            let cpu = cluster_cpus[idx % cluster_cpus.len()];
            scope.spawn(move || {
                pin_current_thread_to_cpu(cpu);
                for local_nt in 0..nt_count {
                    let nt = nt_start + local_nt;
                    let n0 = nt * 64;
                    let cols = (n - n0).min(64);
                    let dst_panel = &mut chunk[local_nt * k..(local_nt + 1) * k];
                    for p in 0..k {
                        dst_panel[p].0[..cols].copy_from_slice(&b[p * n + n0..p * n + n0 + cols]);
                    }
                }
            });
        }
    });
    out
}

/// Pre-packed weight matrix `B` (`f32`) for repeated zero-repack AMX GEMM calls.
pub struct PackedB32 {
    n: usize,
    k: usize,
    #[cfg(target_arch = "aarch64")]
    panels: Vec<AlignedF32Pair>,
    #[cfg(not(target_arch = "aarch64"))]
    raw: Vec<f32>,
}

impl PackedB32 {
    pub fn pack(b: &[f32], n: usize, k: usize, cluster_cpus: &[usize]) -> Self {
        assert_eq!(b.len(), k * n);
        #[cfg(target_arch = "aarch64")]
        {
            Self {
                n,
                k,
                panels: pack_all_b_f32_parallel(b, n, k, cluster_cpus),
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

/// Pre-packed weight matrix `B` (`f16` binary16) for repeated zero-repack AMX GEMM calls.
pub struct PackedB16 {
    n: usize,
    k: usize,
    #[cfg(target_arch = "aarch64")]
    panels: Vec<AlignedF16Pair>,
    #[cfg(not(target_arch = "aarch64"))]
    raw: Vec<u16>,
}

impl PackedB16 {
    pub fn pack(b: &[u16], n: usize, k: usize, cluster_cpus: &[usize]) -> Self {
        assert_eq!(b.len(), k * n);
        #[cfg(target_arch = "aarch64")]
        {
            Self {
                n,
                k,
                panels: pack_all_b_f16_parallel(b, n, k, cluster_cpus),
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
    use super::{AlignedF16Pair, AlignedF16Row, AlignedF32Pair, AlignedF32Row};
    use core::arch::asm;

    // Apple AMX instruction encodings (hardware-verified on Apple M2 Ultra J180d):
    //   AMX_OP(op, gpr) = 0x00201000 | ((op & 0x1F) << 5) | (gpr & 0x1F)
    //   SET  (op=17, imm=0): 0x00201220
    //   CLR  (op=17, imm=1): 0x00201221
    //   LDX  (op=0,  x9):    0x00201009  (bits [58:56]=reg, bit 62=pair 128B)
    //   LDY  (op=1,  x9):    0x00201029  (bits [58:56]=reg, bit 62=pair 128B)
    //   STZ  (op=5,  x9):    0x002010A9  (bits [61:56]=z_row 0..63)
    //   FMA32(op=12, x9):    0x00201189  (bits [9:0]=y_off, [19:10]=x_off, [25:20]=z_row, [27]=skip_z)
    //   FMA16(op=15, x9):    0x002011E9  (bits [9:0]=y_off, [19:10]=x_off, [25:20]=z_row, [27]=skip_z)

    const PAIR_BIT: u64 = 1u64 << 62;
    const SKIP_Z: u64 = 1u64 << 27;

    const fn fma_op(z_sub: u64, y_off: u64, x_off: u64, skip_z: bool) -> u64 {
        let base = (z_sub << 20) | (x_off << 10) | y_off;
        if skip_z { base | SKIP_Z } else { base }
    }

    /// Execute `C_slice[rows, n] = A_packed * B_packed` in `f32` with a single
    /// `AMX_SET` / `AMX_CLR` bracket and 4x register-pipelined `k`-unrolling
    /// across `X0..X7` and `Y0..Y7`.
    ///
    /// # Safety
    /// Caller must verify `apple_amx` CPU support before calling.
    #[inline(never)]
    pub unsafe fn amx_gemm_f32_packed(
        a_packed: &[AlignedF32Pair],
        b_packed: &[AlignedF32Pair],
        c: &mut [f32],
        m: usize,
        n: usize,
        k: usize,
    ) {
        let m_tiles = m.div_ceil(32);
        let n_tiles = n.div_ceil(32);
        let mut out_z = [AlignedF32Row([0.0f32; 16]); 64];

        // Precompute FMA32 control words for 4 register-pair slots (slot s uses regs 2s, 2s+1).
        const FMA_S0_TL: u64 = fma_op(0, 0, 0, false);
        const FMA_S0_TR: u64 = fma_op(1, 0, 64, false);
        const FMA_S0_BL: u64 = fma_op(2, 64, 0, false);
        const FMA_S0_BR: u64 = fma_op(3, 64, 64, false);

        const FMA_S0_TL_Z: u64 = fma_op(0, 0, 0, true);
        const FMA_S0_TR_Z: u64 = fma_op(1, 0, 64, true);
        const FMA_S0_BL_Z: u64 = fma_op(2, 64, 0, true);
        const FMA_S0_BR_Z: u64 = fma_op(3, 64, 64, true);

        const FMA_S1_TL: u64 = fma_op(0, 128, 128, false);
        const FMA_S1_TR: u64 = fma_op(1, 128, 192, false);
        const FMA_S1_BL: u64 = fma_op(2, 192, 128, false);
        const FMA_S1_BR: u64 = fma_op(3, 192, 192, false);

        const FMA_S2_TL: u64 = fma_op(0, 256, 256, false);
        const FMA_S2_TR: u64 = fma_op(1, 256, 320, false);
        const FMA_S2_BL: u64 = fma_op(2, 320, 256, false);
        const FMA_S2_BR: u64 = fma_op(3, 320, 320, false);

        const FMA_S3_TL: u64 = fma_op(0, 384, 384, false);
        const FMA_S3_TR: u64 = fma_op(1, 384, 448, false);
        const FMA_S3_BL: u64 = fma_op(2, 448, 384, false);
        const FMA_S3_BR: u64 = fma_op(3, 448, 448, false);

        // SAFETY: Caller verified `apple_amx`; all slice pointers are 128/64-byte aligned.
        unsafe {
            asm!(".inst 0x00201220", options(nostack)); // AMX_SET once for all tiles

            // Block over N-tiles (8 tiles = 256 cols) in single-pass K (zero LDZ/STZ
            // round-trips on C) so the active B slab stays hot in L2 across all M-tiles.
            const NT_BLOCK: usize = 8;
            let mut nt0 = 0usize;
            while nt0 < n_tiles {
                let nt_end = (nt0 + NT_BLOCK).min(n_tiles);
                for mt in 0..m_tiles {
                    let m0 = mt * 32;
                    let rows = (m - m0).min(32);
                    let a_panel = &a_packed[mt * k..(mt + 1) * k];

                    for nt in nt0..nt_end {
                        let n0 = nt * 32;
                        let cols = (n - n0).min(32);
                        let b_panel = &b_packed[nt * k..(nt + 1) * k];

                        let mut p = 0usize;
                        if k > 0 {
                            let ldy0 = PAIR_BIT | (a_panel[0].0.as_ptr() as u64);
                            let ldx0 = PAIR_BIT | (b_panel[0].0.as_ptr() as u64);
                            asm!(
                                "mov x9, {ldy0}",
                                ".inst 0x00201029",
                                "mov x9, {ldx0}",
                                ".inst 0x00201009",
                                "mov x9, {f0}",
                                ".inst 0x00201189",
                                "mov x9, {f1}",
                                ".inst 0x00201189",
                                "mov x9, {f2}",
                                ".inst 0x00201189",
                                "mov x9, {f3}",
                                ".inst 0x00201189",
                                ldy0 = in(reg) ldy0,
                                ldx0 = in(reg) ldx0,
                                f0 = in(reg) FMA_S0_TL_Z,
                                f1 = in(reg) FMA_S0_TR_Z,
                                f2 = in(reg) FMA_S0_BL_Z,
                                f3 = in(reg) FMA_S0_BR_Z,
                                out("x9") _,
                                options(nostack)
                            );
                            p = 1;
                        }

                        while p + 4 <= k {
                            let y0 = PAIR_BIT | (a_panel[p].0.as_ptr() as u64);
                            let x0 = PAIR_BIT | (b_panel[p].0.as_ptr() as u64);
                            let y1 = PAIR_BIT | (2u64 << 56) | (a_panel[p + 1].0.as_ptr() as u64);
                            let x1 = PAIR_BIT | (2u64 << 56) | (b_panel[p + 1].0.as_ptr() as u64);
                            let y2 = PAIR_BIT | (4u64 << 56) | (a_panel[p + 2].0.as_ptr() as u64);
                            let x2 = PAIR_BIT | (4u64 << 56) | (b_panel[p + 2].0.as_ptr() as u64);
                            let y3 = PAIR_BIT | (6u64 << 56) | (a_panel[p + 3].0.as_ptr() as u64);
                            let x3 = PAIR_BIT | (6u64 << 56) | (b_panel[p + 3].0.as_ptr() as u64);

                            asm!(
                                "mov x9, {y0}", ".inst 0x00201029",
                                "mov x9, {x0}", ".inst 0x00201009",
                                "mov x9, {y1}", ".inst 0x00201029",
                                "mov x9, {x1}", ".inst 0x00201009",
                                "mov x9, {s0_0}", ".inst 0x00201189",
                                "mov x9, {s0_1}", ".inst 0x00201189",
                                "mov x9, {s0_2}", ".inst 0x00201189",
                                "mov x9, {s0_3}", ".inst 0x00201189",
                                "mov x9, {y2}", ".inst 0x00201029",
                                "mov x9, {x2}", ".inst 0x00201009",
                                "mov x9, {s1_0}", ".inst 0x00201189",
                                "mov x9, {s1_1}", ".inst 0x00201189",
                                "mov x9, {s1_2}", ".inst 0x00201189",
                                "mov x9, {s1_3}", ".inst 0x00201189",
                                "mov x9, {y3}", ".inst 0x00201029",
                                "mov x9, {x3}", ".inst 0x00201009",
                                "mov x9, {s2_0}", ".inst 0x00201189",
                                "mov x9, {s2_1}", ".inst 0x00201189",
                                "mov x9, {s2_2}", ".inst 0x00201189",
                                "mov x9, {s2_3}", ".inst 0x00201189",
                                "mov x9, {s3_0}", ".inst 0x00201189",
                                "mov x9, {s3_1}", ".inst 0x00201189",
                                "mov x9, {s3_2}", ".inst 0x00201189",
                                "mov x9, {s3_3}", ".inst 0x00201189",
                                y0 = in(reg) y0, x0 = in(reg) x0,
                                y1 = in(reg) y1, x1 = in(reg) x1,
                                y2 = in(reg) y2, x2 = in(reg) x2,
                                y3 = in(reg) y3, x3 = in(reg) x3,
                                s0_0 = in(reg) FMA_S0_TL, s0_1 = in(reg) FMA_S0_TR,
                                s0_2 = in(reg) FMA_S0_BL, s0_3 = in(reg) FMA_S0_BR,
                                s1_0 = in(reg) FMA_S1_TL, s1_1 = in(reg) FMA_S1_TR,
                                s1_2 = in(reg) FMA_S1_BL, s1_3 = in(reg) FMA_S1_BR,
                                s2_0 = in(reg) FMA_S2_TL, s2_1 = in(reg) FMA_S2_TR,
                                s2_2 = in(reg) FMA_S2_BL, s2_3 = in(reg) FMA_S2_BR,
                                s3_0 = in(reg) FMA_S3_TL, s3_1 = in(reg) FMA_S3_TR,
                                s3_2 = in(reg) FMA_S3_BL, s3_3 = in(reg) FMA_S3_BR,
                                out("x9") _,
                                options(nostack)
                            );
                            p += 4;
                        }

                        while p < k {
                            let y0 = PAIR_BIT | (a_panel[p].0.as_ptr() as u64);
                            let x0 = PAIR_BIT | (b_panel[p].0.as_ptr() as u64);
                            asm!(
                                "mov x9, {y0}", ".inst 0x00201029",
                                "mov x9, {x0}", ".inst 0x00201009",
                                "mov x9, {f0}", ".inst 0x00201189",
                                "mov x9, {f1}", ".inst 0x00201189",
                                "mov x9, {f2}", ".inst 0x00201189",
                                "mov x9, {f3}", ".inst 0x00201189",
                                y0 = in(reg) y0,
                                x0 = in(reg) x0,
                                f0 = in(reg) FMA_S0_TL,
                                f1 = in(reg) FMA_S0_TR,
                                f2 = in(reg) FMA_S0_BL,
                                f3 = in(reg) FMA_S0_BR,
                                out("x9") _,
                                options(nostack)
                            );
                            p += 1;
                        }

                        for row in 0..64usize {
                            let stz_op = ((row as u64) << 56) | (out_z[row].0.as_mut_ptr() as u64);
                            asm!(".inst 0x002010A9", in("x9") stz_op, options(nostack));
                        }

                        let lo_rows = rows.min(16);
                        let lo_cols = cols.min(16);
                        for j in 0..lo_rows {
                            let dst = &mut c[(m0 + j) * n + n0..(m0 + j) * n + n0 + cols];
                            dst[..lo_cols].copy_from_slice(&out_z[4 * j].0[..lo_cols]);
                            if cols > 16 {
                                dst[16..cols].copy_from_slice(&out_z[4 * j + 1].0[..(cols - 16)]);
                            }
                        }
                        if rows > 16 {
                            for j in 0..(rows - 16) {
                                let dst = &mut c
                                    [(m0 + 16 + j) * n + n0..(m0 + 16 + j) * n + n0 + cols];
                                dst[..lo_cols].copy_from_slice(&out_z[4 * j + 2].0[..lo_cols]);
                                if cols > 16 {
                                    dst[16..cols]
                                        .copy_from_slice(&out_z[4 * j + 3].0[..(cols - 16)]);
                                }
                            }
                        }
                    }
                }
                nt0 = nt_end;
            }

            asm!(".inst 0x00201221", options(nostack)); // AMX_CLR once
        }
    }

    /// Execute `C_slice[rows, n] = A_packed * B_packed` in `f16` (`32x64` AMX
    /// micro-tile, 4x register-pipelined `k`-unrolling across `X0..X7` and `Y0..Y3`).
    ///
    /// # Safety
    /// Caller must verify `apple_amx` CPU support before calling.
    #[inline(never)]
    pub unsafe fn amx_gemm_f16_packed(
        a_packed: &[AlignedF16Row],
        b_packed: &[AlignedF16Pair],
        c: &mut [u16],
        m: usize,
        n: usize,
        k: usize,
    ) {
        let m_tiles = m.div_ceil(32);
        let n_tiles = n.div_ceil(64);
        let mut out_z = [AlignedF16Row([0u16; 32]); 64];

        const FMA_S0_L_Z: u64 = fma_op(0, 0, 0, true);
        const FMA_S0_R_Z: u64 = fma_op(1, 0, 64, true);

        const FMA_S0_L: u64 = fma_op(0, 0, 0, false);
        const FMA_S0_R: u64 = fma_op(1, 0, 64, false);
        const FMA_S1_L: u64 = fma_op(0, 64, 128, false);
        const FMA_S1_R: u64 = fma_op(1, 64, 192, false);
        const FMA_S2_L: u64 = fma_op(0, 128, 256, false);
        const FMA_S2_R: u64 = fma_op(1, 128, 320, false);
        const FMA_S3_L: u64 = fma_op(0, 192, 384, false);
        const FMA_S3_R: u64 = fma_op(1, 192, 448, false);

        // SAFETY: Caller verified `apple_amx`; all slice pointers are 128/64-byte aligned.
        unsafe {
            asm!(".inst 0x00201220", options(nostack)); // AMX_SET once

            // Block over N-tiles (4 tiles = 256 cols) in single-pass K (zero LDZ/STZ
            // round-trips on C) to keep the active B slab hot in L2.
            const NT_BLOCK: usize = 4;
            let mut nt0 = 0usize;
            while nt0 < n_tiles {
                let nt_end = (nt0 + NT_BLOCK).min(n_tiles);
                for mt in 0..m_tiles {
                    let m0 = mt * 32;
                    let rows = (m - m0).min(32);
                    let a_panel = &a_packed[mt * k..(mt + 1) * k];

                    for nt in nt0..nt_end {
                        let n0 = nt * 64;
                        let cols = (n - n0).min(64);
                        let b_panel = &b_packed[nt * k..(nt + 1) * k];

                        let mut p = 0usize;
                        if k > 0 {
                            let y0 = a_panel[0].0.as_ptr() as u64;
                            let x0 = PAIR_BIT | (b_panel[0].0.as_ptr() as u64);
                            asm!(
                                "mov x9, {y0}", ".inst 0x00201029",
                                "mov x9, {x0}", ".inst 0x00201009",
                                "mov x9, {f0}", ".inst 0x002011E9",
                                "mov x9, {f1}", ".inst 0x002011E9",
                                y0 = in(reg) y0,
                                x0 = in(reg) x0,
                                f0 = in(reg) FMA_S0_L_Z,
                                f1 = in(reg) FMA_S0_R_Z,
                                out("x9") _,
                                options(nostack)
                            );
                            p = 1;
                        }

                        while p + 4 <= k {
                            let y0 = a_panel[p].0.as_ptr() as u64;
                            let x0 = PAIR_BIT | (b_panel[p].0.as_ptr() as u64);
                            let y1 = (1u64 << 56) | (a_panel[p + 1].0.as_ptr() as u64);
                            let x1 = PAIR_BIT | (2u64 << 56) | (b_panel[p + 1].0.as_ptr() as u64);
                            let y2 = (2u64 << 56) | (a_panel[p + 2].0.as_ptr() as u64);
                            let x2 = PAIR_BIT | (4u64 << 56) | (b_panel[p + 2].0.as_ptr() as u64);
                            let y3 = (3u64 << 56) | (a_panel[p + 3].0.as_ptr() as u64);
                            let x3 = PAIR_BIT | (6u64 << 56) | (b_panel[p + 3].0.as_ptr() as u64);

                            asm!(
                                "mov x9, {y0}", ".inst 0x00201029",
                                "mov x9, {x0}", ".inst 0x00201009",
                                "mov x9, {y1}", ".inst 0x00201029",
                                "mov x9, {x1}", ".inst 0x00201009",
                                "mov x9, {s0_0}", ".inst 0x002011E9",
                                "mov x9, {s0_1}", ".inst 0x002011E9",
                                "mov x9, {y2}", ".inst 0x00201029",
                                "mov x9, {x2}", ".inst 0x00201009",
                                "mov x9, {s1_0}", ".inst 0x002011E9",
                                "mov x9, {s1_1}", ".inst 0x002011E9",
                                "mov x9, {y3}", ".inst 0x00201029",
                                "mov x9, {x3}", ".inst 0x00201009",
                                "mov x9, {s2_0}", ".inst 0x002011E9",
                                "mov x9, {s2_1}", ".inst 0x002011E9",
                                "mov x9, {s3_0}", ".inst 0x002011E9",
                                "mov x9, {s3_1}", ".inst 0x002011E9",
                                y0 = in(reg) y0, x0 = in(reg) x0,
                                y1 = in(reg) y1, x1 = in(reg) x1,
                                y2 = in(reg) y2, x2 = in(reg) x2,
                                y3 = in(reg) y3, x3 = in(reg) x3,
                                s0_0 = in(reg) FMA_S0_L, s0_1 = in(reg) FMA_S0_R,
                                s1_0 = in(reg) FMA_S1_L, s1_1 = in(reg) FMA_S1_R,
                                s2_0 = in(reg) FMA_S2_L, s2_1 = in(reg) FMA_S2_R,
                                s3_0 = in(reg) FMA_S3_L, s3_1 = in(reg) FMA_S3_R,
                                out("x9") _,
                                options(nostack)
                            );
                            p += 4;
                        }

                        while p < k {
                            let y0 = a_panel[p].0.as_ptr() as u64;
                            let x0 = PAIR_BIT | (b_panel[p].0.as_ptr() as u64);
                            asm!(
                                "mov x9, {y0}", ".inst 0x00201029",
                                "mov x9, {x0}", ".inst 0x00201009",
                                "mov x9, {f0}", ".inst 0x002011E9",
                                "mov x9, {f1}", ".inst 0x002011E9",
                                y0 = in(reg) y0,
                                x0 = in(reg) x0,
                                f0 = in(reg) FMA_S0_L,
                                f1 = in(reg) FMA_S0_R,
                                out("x9") _,
                                options(nostack)
                            );
                            p += 1;
                        }

                        for row in 0..64usize {
                            let stz_op = ((row as u64) << 56) | (out_z[row].0.as_mut_ptr() as u64);
                            asm!(".inst 0x002010A9", in("x9") stz_op, options(nostack));
                        }

                        let lo_cols = cols.min(32);
                        for j in 0..rows {
                            let dst = &mut c[(m0 + j) * n + n0..(m0 + j) * n + n0 + cols];
                            dst[..lo_cols].copy_from_slice(&out_z[2 * j].0[..lo_cols]);
                            if cols > 32 {
                                dst[32..cols].copy_from_slice(&out_z[2 * j + 1].0[..(cols - 32)]);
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

/// Single-cluster `f32` GEMM `C[m, n] = A[m, k] * B[k, n]`.
pub fn gemm_f32(
    a: &[f32],
    b: &[f32],
    c: &mut [f32],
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
        let a_packed = pack_all_a_f32(a, m, k);
        let b_packed = pack_all_b_f32(b, n, k);
        // SAFETY: Caller requested `AmxBackend::AppleAmxHw` after verifying CPU feature.
        unsafe {
            hw::amx_gemm_f32_packed(&a_packed, &b_packed, c, m, n, k);
        }
        return;
    }

    let _ = backend;
    gemm_f32_scalar(a, b, c, m, n, k);
}

/// Single-cluster `f16` (`u16` IEEE-754 binary16) GEMM `C[m, n] = A[m, k] * B[k, n]`.
pub fn gemm_f16(
    a: &[u16],
    b: &[u16],
    c: &mut [u16],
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
        let a_packed = pack_all_a_f16(a, m, k);
        let b_packed = pack_all_b_f16(b, n, k);
        // SAFETY: Caller requested `AmxBackend::AppleAmxHw` after verifying CPU feature.
        unsafe {
            hw::amx_gemm_f16_packed(&a_packed, &b_packed, c, m, n, k);
        }
        return;
    }

    let _ = backend;
    gemm_f16_scalar(a, b, c, m, n, k);
}

#[cfg(target_os = "linux")]
fn pin_current_thread_to_cpu(cpu: usize) {
    // SAFETY: Standard Linux sched_setaffinity on current thread (pid 0).
    unsafe {
        let mut set: libc::cpu_set_t = core::mem::zeroed();
        libc::CPU_ZERO(&mut set);
        if cpu < libc::CPU_SETSIZE as usize {
            libc::CPU_SET(cpu, &mut set);
            let _ = libc::sched_setaffinity(0, core::mem::size_of::<libc::cpu_set_t>(), &set);
        }
    }
}

#[cfg(not(target_os = "linux"))]
fn pin_current_thread_to_cpu(_cpu: usize) {}

/// Partition `m` rows cleanly into `workers` contiguous slices aligned to `align`.
pub fn partition_rows(m: usize, workers: usize, align: usize) -> Vec<(usize, usize)> {
    let w = workers.max(1);
    let step = align.max(1);
    let blocks = m.div_ceil(step);
    let mut ranges = Vec::with_capacity(w);
    let mut start_block = 0usize;
    for idx in 0..w {
        let rem_blocks = blocks.saturating_sub(start_block);
        let rem_workers = w - idx;
        let take_blocks = rem_blocks.div_ceil(rem_workers);
        let r0 = (start_block * step).min(m);
        let r1 = ((start_block + take_blocks) * step).min(m);
        if r0 < r1 {
            ranges.push((r0, r1));
        }
        start_block += take_blocks;
    }
    ranges
}

/// Multi-cluster parallel `f32` GEMM using a pre-packed `PackedB32` weight matrix
/// (zero per-call B packing overhead, matching inference/BLAS steady-state).
pub fn gemm_f32_prepacked_b(
    a: &[f32],
    b_packed: &PackedB32,
    c: &mut [f32],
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
                    let a_packed = pack_all_a_f32(a_slice, rows, k);
                    // SAFETY: Caller requested `AmxBackend::AppleAmxHw` after verifying CPU feature.
                    unsafe {
                        hw::amx_gemm_f32_packed(&a_packed, b_ref, c_slice, rows, n, k);
                    }
                });
            }
        });
        return;
    }

    #[cfg(not(target_arch = "aarch64"))]
    {
        gemm_f32_parallel(a, &b_packed.raw, c, GemmDims::new(m, n, k), cluster_cpus, backend);
    }
    #[cfg(target_arch = "aarch64")]
    {
        let _ = backend;
        panic!("gemm_f32_prepacked_b scalar fallback only supported when apple_amx is unavailable");
    }
}

/// Multi-cluster parallel `f16` GEMM using a pre-packed `PackedB16` weight matrix.
pub fn gemm_f16_prepacked_b(
    a: &[u16],
    b_packed: &PackedB16,
    c: &mut [u16],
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
                    let a_packed = pack_all_a_f16(a_slice, rows, k);
                    // SAFETY: Caller requested `AmxBackend::AppleAmxHw` after verifying CPU feature.
                    unsafe {
                        hw::amx_gemm_f16_packed(&a_packed, b_ref, c_slice, rows, n, k);
                    }
                });
            }
        });
        return;
    }

    #[cfg(not(target_arch = "aarch64"))]
    {
        gemm_f16_parallel(a, &b_packed.raw, c, GemmDims::new(m, n, k), cluster_cpus, backend);
    }
    #[cfg(target_arch = "aarch64")]
    {
        let _ = backend;
        panic!("gemm_f16_prepacked_b scalar fallback only supported when apple_amx is unavailable");
    }
}

/// Multi-cluster parallel `f32` GEMM across `cluster_cpus` (e.g. `[4, 8, 16, 20]`
/// for all 4 Apple M2 Ultra AMX coprocessors simultaneously).
/// Packs `B` in parallel across all AMX clusters and shares it read-only.
pub fn gemm_f32_parallel(
    a: &[f32],
    b: &[f32],
    c: &mut [f32],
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
        gemm_f32(a, b, c, m, n, k, backend);
        return;
    }

    #[cfg(target_arch = "aarch64")]
    if backend == AmxBackend::AppleAmxHw {
        let b_packed = PackedB32::pack(b, n, k, cluster_cpus);
        gemm_f32_prepacked_b(a, &b_packed, c, m, cluster_cpus, backend);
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
                gemm_f32_scalar(a_slice, b, c_slice, rows, n, k);
            });
        }
    });
}

/// Multi-cluster parallel `f16` GEMM across `cluster_cpus` (e.g. `[4, 8, 16, 20]`).
pub fn gemm_f16_parallel(
    a: &[u16],
    b: &[u16],
    c: &mut [u16],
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
        gemm_f16(a, b, c, m, n, k, backend);
        return;
    }

    #[cfg(target_arch = "aarch64")]
    if backend == AmxBackend::AppleAmxHw {
        let b_packed = PackedB16::pack(b, n, k, cluster_cpus);
        gemm_f16_prepacked_b(a, &b_packed, c, m, cluster_cpus, backend);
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
                gemm_f16_scalar(a_slice, b, c_slice, rows, n, k);
            });
        }
    });
}

/// Deterministic test matrix generator (small bounded values for exact f16/f32 verification).
pub fn deterministic_f32_matrix(rows: usize, cols: usize, seed: u64) -> Vec<f32> {
    let mut state = seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut out = Vec::with_capacity(rows * cols);
    for _ in 0..(rows * cols) {
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        let bucket = ((state >> 32) & 0xFF) as i32 - 128;
        out.push((bucket as f32) * 0.0078125); // exact powers of 2^-7
    }
    out
}

/// Compute maximum absolute difference between two `f32` matrices.
pub fn max_abs_diff_f32(lhs: &[f32], rhs: &[f32]) -> f64 {
    lhs.iter()
        .zip(rhs.iter())
        .map(|(&x, &y)| f64::from((x - y).abs()))
        .fold(0.0f64, f64::max)
}

/// Compute maximum absolute difference between two `f16` (`u16`) matrices (decoded to `f32`).
pub fn max_abs_diff_f16(lhs: &[u16], rhs: &[u16]) -> f64 {
    lhs.iter()
        .zip(rhs.iter())
        .map(|(&x, &y)| f64::from((f16_to_f32(x) - f16_to_f32(y)).abs()))
        .fold(0.0f64, f64::max)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpuinfo_parser_detects_apple_amx() {
        let m2_ultra = "processor\t: 0\nFeatures\t: fp asimd evtstrm aes pmull apple_amx\n";
        let x86_or_other = "processor\t: 0\nFeatures\t: fp asimd evtstrm aes\n";
        assert!(parse_apple_amx_cpuinfo(m2_ultra));
        assert!(!parse_apple_amx_cpuinfo(x86_or_other));
        assert!(!parse_apple_amx_cpuinfo("apple_amx without Features header\n"));
    }

    #[test]
    fn f16_roundtrip_handles_normal_zero_and_negatives() {
        for &v in &[0.0f32, -0.0, 1.0, -1.0, 0.5, -0.125, 3.25, -42.5, 1024.0] {
            let h = f32_to_f16(v);
            let back = f16_to_f32(h);
            assert!((back - v).abs() < 1e-3, "v={v} back={back}");
        }
    }

    #[test]
    fn partition_rows_covers_all_rows_cleanly() {
        let ranges = partition_rows(1024, 4, 32);
        assert_eq!(ranges, vec![(0, 256), (256, 512), (512, 768), (768, 1024)]);

        let odd = partition_rows(70, 4, 32);
        assert_eq!(odd.first().map(|r| r.0), Some(0));
        assert_eq!(odd.last().map(|r| r.1), Some(70));
        for w in odd.windows(2) {
            assert_eq!(w[0].1, w[1].0);
        }
    }

    #[test]
    fn parallel_f32_gemm_matches_scalar_reference() {
        let (m, n, k) = (96, 80, 48);
        let a = deterministic_f32_matrix(m, k, 11);
        let b = deterministic_f32_matrix(k, n, 29);
        let mut ref_c = vec![0.0f32; m * n];
        let mut par_c = vec![0.0f32; m * n];
        gemm_f32_scalar(&a, &b, &mut ref_c, m, n, k);
        gemm_f32_parallel(
            &a,
            &b,
            &mut par_c,
            GemmDims::new(m, n, k),
            &M2_ULTRA_AMX_CLUSTER_CPUS,
            AmxBackend::ScalarFallback,
        );
        let err = max_abs_diff_f32(&ref_c, &par_c);
        assert!(err < 1e-5, "max_abs_err={err}");
    }

    #[test]
    fn parallel_f16_gemm_matches_scalar_reference() {
        let (m, n, k) = (64, 96, 32);
        let a_f32 = deterministic_f32_matrix(m, k, 7);
        let b_f32 = deterministic_f32_matrix(k, n, 19);
        let a: Vec<u16> = a_f32.iter().map(|&v| f32_to_f16(v)).collect();
        let b: Vec<u16> = b_f32.iter().map(|&v| f32_to_f16(v)).collect();
        let mut ref_c = vec![0u16; m * n];
        let mut par_c = vec![0u16; m * n];
        gemm_f16_scalar(&a, &b, &mut ref_c, m, n, k);
        gemm_f16_parallel(
            &a,
            &b,
            &mut par_c,
            GemmDims::new(m, n, k),
            &M2_ULTRA_AMX_CLUSTER_CPUS,
            AmxBackend::ScalarFallback,
        );
        let err = max_abs_diff_f16(&ref_c, &par_c);
        assert!(err < 1e-3, "max_abs_err={err}");
    }
}
