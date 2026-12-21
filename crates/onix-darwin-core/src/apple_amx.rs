// SPDX-License-Identifier: Apache-2.0

//! Pure-core Apple AMX v2 Matrix Coprocessor Compute Engine (`apple_amx`) for
//! Apple Silicon Linux hosts (e.g. M2 Ultra J180d with 4 independent AMX
//! units across Avalanche P-core clusters `CPUs {4, 8, 16, 20}`).
//!
//! - Pure functional core: zero filesystem or wall-clock I/O; callers pass
//!   `/proc/cpuinfo` text to `parse_apple_amx_cpuinfo` and time calls in the
//!   imperative shell (`onix-darwin-ctl`).
//! - Hardware-verified M2 Ultra AMX v2 tight register-incremented AArch64
//!   assembly microkernels (zero inner-loop `mov`, direct GPR opcode encoding):
//!   - `FP32`: `FMA32` (`op=12`), `32x32` tile, 2x register-pipelined `k`-loop
//!   - `FP16`: `FMA16` (`op=15`), `32x64` tile, 4x register-pipelined `k`-loop
//!   - `BF16`: `MATFP` (`op=21`, mode 0), `32x64` tile, 4x register-pipelined `k`-loop
//!   - `BF16->FP32`: `MATFP` (`op=21`, mode 1), `32x32` tile with full IEEE-754
//!     FP32 accumulation (zero low-precision accumulator drift over large `K`)
//! - Parallel `PackedB*` weight prepacking + `sched_setaffinity` multi-cluster
//!   dispatch across all 4 M2 Ultra AMX units, with portable scalar fallback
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

/// Precision mode for AMX v2 GEMM execution and benchmarks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AmxPrecision {
    Fp32,
    Fp16,
    Bf16,
    Bf16F32,
    Int8,
    Int8I16,
    Int4Lut,
    Int4LutI16,
    #[serde(rename = "xnor-1bit")]
    Xnor1Bit,
    #[serde(rename = "xnor-1bit-i32")]
    Xnor1BitI32,
}

impl AmxPrecision {
    pub fn parse_slug(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "fp32" | "f32" => Some(Self::Fp32),
            "fp16" | "f16" => Some(Self::Fp16),
            "bf16" => Some(Self::Bf16),
            "bf16-f32" | "bf16f32" | "bf16_f32" => Some(Self::Bf16F32),
            "int8" | "i8" | "i8-i32" | "int8-i32" => Some(Self::Int8),
            "int8-i16" | "i8-i16" | "int8i16" => Some(Self::Int8I16),
            "int4-lut" | "int4" | "i4" | "int4-i32" => Some(Self::Int4Lut),
            "int4-lut-i16" | "int4-i16" | "i4-i16" => Some(Self::Int4LutI16),
            "xnor-1bit" | "xnor" | "xnor1b" | "1bit" => Some(Self::Xnor1Bit),
            "xnor-1bit-i32" | "xnor-i32" | "1bit-i32" => Some(Self::Xnor1BitI32),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Fp32 => "fp32",
            Self::Fp16 => "fp16",
            Self::Bf16 => "bf16",
            Self::Bf16F32 => "bf16-f32",
            Self::Int8 => "int8",
            Self::Int8I16 => "int8-i16",
            Self::Int4Lut => "int4-lut",
            Self::Int4LutI16 => "int4-lut-i16",
            Self::Xnor1Bit => "xnor-1bit",
            Self::Xnor1BitI32 => "xnor-1bit-i32",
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

/// Convert brain-float16 (`bf16`, stored in `u16`) to `f32`.
pub const fn bf16_to_f32(bits: u16) -> f32 {
    f32::from_bits((bits as u32) << 16)
}

/// Convert `f32` to brain-float16 (`u16`, round-to-nearest-even).
pub fn f32_to_bf16(val: f32) -> u16 {
    let bits = val.to_bits();
    if (bits & 0x7FFF_FFFF) > 0x7F80_0000 {
        return ((bits >> 16) as u16) | 0x0040;
    }
    let lsb = (bits >> 16) & 1;
    let rounded = bits.wrapping_add(0x7FFF + lsb);
    (rounded >> 16) as u16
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

/// 128-byte aligned pair of 32-element `u16` (`f16`/`bf16`) vectors (for AMX `LDX` pair loads).
#[cfg(target_arch = "aarch64")]
#[repr(align(128))]
#[derive(Clone, Copy)]
struct AlignedU16Pair([u16; 64]);

/// 64-byte aligned 32-element `u16` (`f16`/`bf16`) row (for AMX `STZ`).
#[cfg(target_arch = "aarch64")]
#[repr(align(64))]
#[derive(Clone, Copy)]
struct AlignedU16Row([u16; 32]);

/// 128-byte aligned 64-row Z-register dump buffer (enables `PAIR_BIT` `STZ`).
#[cfg(target_arch = "aarch64")]
#[repr(align(128))]
struct AlignedZ64<T>([T; 64]);

/// Portable scalar reference `C[m, n] = A[m, k] * B[k, n]` (`f32`).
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

/// Portable scalar reference `C[m, n] = A[m, k] * B[k, n]` in `bf16 -> bf16`.
pub fn gemm_bf16_scalar(a: &[u16], b: &[u16], c: &mut [u16], m: usize, n: usize, k: usize) {
    let mut acc = vec![0.0f32; m * n];
    gemm_bf16_f32_scalar(a, b, &mut acc, m, n, k);
    for (dst, &val) in c.iter_mut().zip(acc.iter()) {
        *dst = f32_to_bf16(val);
    }
}

/// Portable scalar reference `C[m, n] = A[m, k] * B[k, n]` in `bf16 -> f32`.
pub fn gemm_bf16_f32_scalar(a: &[u16], b: &[u16], c: &mut [f32], m: usize, n: usize, k: usize) {
    assert_eq!(a.len(), m * k);
    assert_eq!(b.len(), k * n);
    assert_eq!(c.len(), m * n);
    c.fill(0.0);
    for i in 0..m {
        for p in 0..k {
            let a_ip = bf16_to_f32(a[i * k + p]);
            for j in 0..n {
                c[i * n + j] += a_ip * bf16_to_f32(b[p * n + j]);
            }
        }
    }
}

#[cfg(target_arch = "aarch64")]
fn pack_all_a_f32(a: &[f32], m: usize, k: usize) -> Vec<AlignedF32Pair> {
    let m_tiles = m.div_ceil(32);
    let mut out = vec![AlignedF32Pair([0.0f32; 32]); m_tiles * k];
    const P_BLOCK: usize = 64;
    for mt in 0..m_tiles {
        let m0 = mt * 32;
        let rows = (m - m0).min(32);
        let panel = &mut out[mt * k..(mt + 1) * k];
        let mut p0 = 0usize;
        while p0 < k {
            let p_end = (p0 + P_BLOCK).min(k);
            for r in 0..rows {
                let src = &a[(m0 + r) * k..(m0 + r + 1) * k];
                for p in p0..p_end {
                    panel[p].0[r] = src[p];
                }
            }
            p0 = p_end;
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

/// Cache-blocked L1-resident pack of `A[m, k]` (`u16`) into 128B pairs (2 `k`-steps per pair)
/// so AMX `LDY` uses `PAIR_BIT` (2x fewer loads per inner loop iteration).
#[cfg(target_arch = "aarch64")]
fn pack_all_a_u16_32_pairs(a: &[u16], m: usize, k: usize) -> Vec<AlignedU16Pair> {
    let m_tiles = m.div_ceil(32);
    let k_pairs = k.div_ceil(2);
    let mut out = vec![AlignedU16Pair([0u16; 64]); m_tiles * k_pairs];
    const Q_BLOCK: usize = 32;
    for mt in 0..m_tiles {
        let m0 = mt * 32;
        let rows = (m - m0).min(32);
        let panel = &mut out[mt * k_pairs..(mt + 1) * k_pairs];
        let mut q0 = 0usize;
        while q0 < k_pairs {
            let q_end = (q0 + Q_BLOCK).min(k_pairs);
            for r in 0..rows {
                let src = &a[(m0 + r) * k..(m0 + r + 1) * k];
                for (q, slot) in panel[q0..q_end].iter_mut().enumerate() {
                    let p0 = (q0 + q) * 2;
                    slot.0[r] = src[p0];
                    if p0 + 1 < k {
                        slot.0[32 + r] = src[p0 + 1];
                    }
                }
            }
            q0 = q_end;
        }
    }
    out
}

#[cfg(target_arch = "aarch64")]
fn pack_all_b_u16_64(b: &[u16], n: usize, k: usize) -> Vec<AlignedU16Pair> {
    let n_tiles = n.div_ceil(64);
    let mut out = vec![AlignedU16Pair([0u16; 64]); n_tiles * k];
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
fn pack_all_b_u16_32_pairs(b: &[u16], n: usize, k: usize) -> Vec<AlignedU16Pair> {
    let n_tiles = n.div_ceil(32);
    let k_pairs = k.div_ceil(2);
    let mut out = vec![AlignedU16Pair([0u16; 64]); n_tiles * k_pairs];
    for nt in 0..n_tiles {
        let n0 = nt * 32;
        let cols = (n - n0).min(32);
        let panel = &mut out[nt * k_pairs..(nt + 1) * k_pairs];
        for (q, slot) in panel.iter_mut().enumerate() {
            let p0 = q * 2;
            slot.0[..cols].copy_from_slice(&b[p0 * n + n0..p0 * n + n0 + cols]);
            if p0 + 1 < k {
                slot.0[32..32 + cols]
                    .copy_from_slice(&b[(p0 + 1) * n + n0..(p0 + 1) * n + n0 + cols]);
            }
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
fn pack_all_b_u16_64_parallel(b: &[u16], n: usize, k: usize, cluster_cpus: &[usize]) -> Vec<AlignedU16Pair> {
    let n_tiles = n.div_ceil(64);
    let mut out = vec![AlignedU16Pair([0u16; 64]); n_tiles * k];
    let workers = cluster_cpus.len().max(1).min(n_tiles.max(1));
    if workers <= 1 {
        return pack_all_b_u16_64(b, n, k);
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

#[cfg(target_arch = "aarch64")]
fn pack_all_b_u16_32_pairs_parallel(
    b: &[u16],
    n: usize,
    k: usize,
    cluster_cpus: &[usize],
) -> Vec<AlignedU16Pair> {
    let n_tiles = n.div_ceil(32);
    let k_pairs = k.div_ceil(2);
    let mut out = vec![AlignedU16Pair([0u16; 64]); n_tiles * k_pairs];
    let workers = cluster_cpus.len().max(1).min(n_tiles.max(1));
    if workers <= 1 {
        return pack_all_b_u16_32_pairs(b, n, k);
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
                    let n0 = nt * 32;
                    let cols = (n - n0).min(32);
                    let dst_panel = &mut chunk[local_nt * k_pairs..(local_nt + 1) * k_pairs];
                    for (q, slot) in dst_panel.iter_mut().enumerate() {
                        let p0 = q * 2;
                        slot.0[..cols]
                            .copy_from_slice(&b[p0 * n + n0..p0 * n + n0 + cols]);
                        if p0 + 1 < k {
                            slot.0[32..32 + cols]
                                .copy_from_slice(&b[(p0 + 1) * n + n0..(p0 + 1) * n + n0 + cols]);
                        }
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

/// Pre-packed 64-col weight matrix `B` (`f16` or `bf16`) for `32x64` AMX microkernels.
pub struct PackedB16 {
    n: usize,
    k: usize,
    #[cfg(target_arch = "aarch64")]
    panels: Vec<AlignedU16Pair>,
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
                panels: pack_all_b_u16_64_parallel(b, n, k, cluster_cpus),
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

/// Pre-packed 32-col `bf16` weight matrix `B` for `MATFP` `BF16 -> FP32` (`32x32` tile).
pub struct PackedBf16ToF32B {
    n: usize,
    k: usize,
    #[cfg(target_arch = "aarch64")]
    panels: Vec<AlignedU16Pair>,
    #[cfg(not(target_arch = "aarch64"))]
    raw: Vec<u16>,
}

impl PackedBf16ToF32B {
    pub fn pack(b: &[u16], n: usize, k: usize, cluster_cpus: &[usize]) -> Self {
        assert_eq!(b.len(), k * n);
        #[cfg(target_arch = "aarch64")]
        {
            Self {
                n,
                k,
                panels: pack_all_b_u16_32_pairs_parallel(b, n, k, cluster_cpus),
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
    use super::{AlignedF32Pair, AlignedF32Row, AlignedU16Pair, AlignedU16Row, AlignedZ64};
    use core::arch::asm;

    // Hardware-verified Apple M2 Ultra AMX v2 instruction encodings:
    //   AMX_OP(op, gpr) = 0x00201000 | ((op & 0x1F) << 5) | (gpr & 0x1F)
    //   SET   (op=17, imm=0): 0x00201220
    //   CLR   (op=17, imm=1): 0x00201221
    //   LDX   (op=0):         0x00201000 | gpr
    //   LDY   (op=1):         0x00201020 | gpr
    //   STZ   (op=5):         0x002010A0 | gpr
    //   FMA32 (op=12):        0x00201180 | gpr  (bits [9:0]=y_off, [19:10]=x_off, [25:20]=z_row, [27]=skip_z)
    //   FMA16 (op=15):        0x002011E0 | gpr
    //   MATFP (op=21):        0x002012A0 | gpr  (bits [45:42]=0: BF16->BF16 32x32, =1: BF16->FP32 32x32)

    const PAIR_BIT: u64 = 1u64 << 62;
    const SKIP_Z: u64 = 1u64 << 27;
    const ZERO_Z_FMA32: u64 = (1u64 << 27) | (1u64 << 28) | (1u64 << 29);
    const MATFP_BF16_F32: u64 = 1u64 << 42;

    const fn fma_op(z_sub: u64, y_off: u64, x_off: u64, skip_z: bool) -> u64 {
        let base = (z_sub << 20) | (x_off << 10) | y_off;
        if skip_z { base | SKIP_Z } else { base }
    }

    const fn matfp_op(z_sub: u64, y_off: u64, x_off: u64, f32_acc: bool) -> u64 {
        let base = (z_sub << 20) | (x_off << 10) | y_off;
        if f32_acc { base | MATFP_BF16_F32 } else { base }
    }

    /// Zero all 64 Z-rows in 4 cycles using `FMA32` with `skip_z | skip_y | skip_x`
    /// (`Z = 0 * 0`) without exiting AMX state.
    #[inline(always)]
    unsafe fn amx_zero_z() {
        const Z0: u64 = ZERO_Z_FMA32;
        const Z1: u64 = ZERO_Z_FMA32 | (1u64 << 20);
        const Z2: u64 = ZERO_Z_FMA32 | (2u64 << 20);
        const Z3: u64 = ZERO_Z_FMA32 | (3u64 << 20);
        // SAFETY: Caller has active AMX state (`AMX_SET`).
        unsafe {
            asm!(
                ".inst 0x00201184", // FMA32 x4 -> zero Z[4*j+0]
                ".inst 0x00201185", // FMA32 x5 -> zero Z[4*j+1]
                ".inst 0x00201186", // FMA32 x6 -> zero Z[4*j+2]
                ".inst 0x00201187", // FMA32 x7 -> zero Z[4*j+3]
                in("x4") Z0,
                in("x5") Z1,
                in("x6") Z2,
                in("x7") Z3,
                options(nostack)
            );
        }
    }

    /// Tight zero-`mov` AArch64 `FMA32` kernel: `C[m, n] = A_packed * B_packed` (`f32`).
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
        let mut out_z = AlignedZ64([AlignedF32Row([0.0f32; 16]); 64]);

        const S0_TL_Z: u64 = fma_op(0, 0, 0, true);
        const S0_TR_Z: u64 = fma_op(1, 0, 64, true);
        const S0_BL_Z: u64 = fma_op(2, 64, 0, true);
        const S0_BR_Z: u64 = fma_op(3, 64, 64, true);

        const S0_TL: u64 = fma_op(0, 0, 0, false);
        const S0_TR: u64 = fma_op(1, 0, 64, false);
        const S0_BL: u64 = fma_op(2, 64, 0, false);
        const S0_BR: u64 = fma_op(3, 64, 64, false);

        const S1_TL: u64 = fma_op(0, 128, 128, false);
        const S1_TR: u64 = fma_op(1, 128, 192, false);
        const S1_BL: u64 = fma_op(2, 192, 128, false);
        const S1_BR: u64 = fma_op(3, 192, 192, false);

        // SAFETY: Caller verified `apple_amx`; all slice pointers are 128/64-byte aligned.
        unsafe {
            asm!(".inst 0x00201220", options(nostack)); // AMX_SET once

            const NT_BLOCK: usize = 8;
            let mut nt0 = 0usize;
            while nt0 < n_tiles {
                let nt_end = (nt0 + NT_BLOCK).min(n_tiles);
                for mt in 0..m_tiles {
                    let m0 = mt * 32;
                    let rows = (m - m0).min(32);
                    let a_base = a_packed.as_ptr().add(mt * k) as u64;

                    for nt in nt0..nt_end {
                        let n0 = nt * 32;
                        let cols = (n - n0).min(32);
                        let b_base = b_packed.as_ptr().add(nt * k) as u64;

                        if k > 0 {
                            let y_init = PAIR_BIT | a_base;
                            let x_init = PAIR_BIT | b_base;
                            asm!(
                                ".inst 0x00201020", // LDY x0
                                ".inst 0x00201001", // LDX x1
                                ".inst 0x00201184", // FMA32 x4 (S0 TL skip_z)
                                ".inst 0x00201185", // FMA32 x5 (S0 TR skip_z)
                                ".inst 0x00201186", // FMA32 x6 (S0 BL skip_z)
                                ".inst 0x00201187", // FMA32 x7 (S0 BR skip_z)
                                in("x0") y_init,
                                in("x1") x_init,
                                in("x4") S0_TL_Z,
                                in("x5") S0_TR_Z,
                                in("x6") S0_BL_Z,
                                in("x7") S0_BR_Z,
                                options(nostack)
                            );
                        }

                        let rem = k.saturating_sub(1);
                        let pairs = rem / 2;
                        if pairs > 0 {
                            let a1 = a_base + 128;
                            let b1 = b_base + 128;
                            let y0 = PAIR_BIT | a1;
                            let x0 = PAIR_BIT | b1;
                            let y1 = PAIR_BIT | (2u64 << 56) | (a1 + 128);
                            let x1 = PAIR_BIT | (2u64 << 56) | (b1 + 128);
                            asm!(
                                "2:",
                                ".inst 0x00201020", // LDY x0 (Y0,Y1)
                                ".inst 0x00201001", // LDX x1 (X0,X1)
                                ".inst 0x00201022", // LDY x2 (Y2,Y3)
                                ".inst 0x00201003", // LDX x3 (X2,X3)
                                "add x0, x0, #256",
                                "add x1, x1, #256",
                                ".inst 0x00201184", // FMA32 x4 (S0 TL)
                                ".inst 0x00201185", // FMA32 x5 (S0 TR)
                                ".inst 0x00201186", // FMA32 x6 (S0 BL)
                                ".inst 0x00201187", // FMA32 x7 (S0 BR)
                                "add x2, x2, #256",
                                "add x3, x3, #256",
                                ".inst 0x00201189", // FMA32 x9  (S1 TL)
                                ".inst 0x0020118A", // FMA32 x10 (S1 TR)
                                ".inst 0x0020118B", // FMA32 x11 (S1 BL)
                                ".inst 0x0020118C", // FMA32 x12 (S1 BR)
                                "subs x13, x13, #1",
                                "b.ne 2b",
                                inout("x0") y0 => _,
                                inout("x1") x0 => _,
                                inout("x2") y1 => _,
                                inout("x3") x1 => _,
                                in("x4") S0_TL,
                                in("x5") S0_TR,
                                in("x6") S0_BL,
                                in("x7") S0_BR,
                                in("x9") S1_TL,
                                in("x10") S1_TR,
                                in("x11") S1_BL,
                                in("x12") S1_BR,
                                inout("x13") pairs => _,
                                options(nostack)
                            );
                        }

                        if (rem & 1) == 1 {
                            let p_last = k - 1;
                            let yl = PAIR_BIT | (a_base + (p_last as u64) * 128);
                            let xl = PAIR_BIT | (b_base + (p_last as u64) * 128);
                            asm!(
                                ".inst 0x00201020",
                                ".inst 0x00201001",
                                ".inst 0x00201184",
                                ".inst 0x00201185",
                                ".inst 0x00201186",
                                ".inst 0x00201187",
                                in("x0") yl,
                                in("x1") xl,
                                in("x4") S0_TL,
                                in("x5") S0_TR,
                                in("x6") S0_BL,
                                in("x7") S0_BR,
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

                        let lo_rows = rows.min(16);
                        let lo_cols = cols.min(16);
                        for j in 0..lo_rows {
                            let dst = &mut c[(m0 + j) * n + n0..(m0 + j) * n + n0 + cols];
                            dst[..lo_cols].copy_from_slice(&out_z.0[4 * j].0[..lo_cols]);
                            if cols > 16 {
                                dst[16..cols].copy_from_slice(&out_z.0[4 * j + 1].0[..(cols - 16)]);
                            }
                        }
                        if rows > 16 {
                            for j in 0..(rows - 16) {
                                let dst = &mut c
                                    [(m0 + 16 + j) * n + n0..(m0 + 16 + j) * n + n0 + cols];
                                dst[..lo_cols].copy_from_slice(&out_z.0[4 * j + 2].0[..lo_cols]);
                                if cols > 16 {
                                    dst[16..cols]
                                        .copy_from_slice(&out_z.0[4 * j + 3].0[..(cols - 16)]);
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

    /// Tight zero-`mov` 4x register-pipelined `32x64` kernel for `FMA16` (`is_bf16=false`)
    /// or `MATFP BF16->BF16` (`is_bf16=true`). Uses `PAIR_BIT` on `LDY`, `LDX`, and `STZ`
    /// (only 2 `LDY` + 4 `LDX` per 8 `FMA16`/`MATFP` = 16,384 FLOPs per loop iteration).
    ///
    /// # Safety
    /// Caller must verify `apple_amx` CPU support before calling.
    #[inline(never)]
    pub unsafe fn amx_gemm_u16_32x64_packed<const IS_BF16: bool>(
        a_packed: &[AlignedU16Pair],
        b_packed: &[AlignedU16Pair],
        c: &mut [u16],
        m: usize,
        n: usize,
        k: usize,
    ) {
        let m_tiles = m.div_ceil(32);
        let n_tiles = n.div_ceil(64);
        let k_pairs = k.div_ceil(2);
        let mut out_z = AlignedZ64([AlignedU16Row([0u16; 32]); 64]);

        const S0_L: u64 = fma_op(0, 0, 0, false);
        const S0_R: u64 = fma_op(1, 0, 64, false);
        const S1_L: u64 = fma_op(0, 64, 128, false);
        const S1_R: u64 = fma_op(1, 64, 192, false);
        const S2_L: u64 = fma_op(0, 128, 256, false);
        const S2_R: u64 = fma_op(1, 128, 320, false);
        const S3_L: u64 = fma_op(0, 192, 384, false);
        const S3_R: u64 = fma_op(1, 192, 448, false);

        // SAFETY: Caller verified `apple_amx`; all slice pointers are 128-byte aligned.
        unsafe {
            asm!(".inst 0x00201220", options(nostack)); // AMX_SET once

            const NT_BLOCK: usize = 4;
            let mut nt0 = 0usize;
            while nt0 < n_tiles {
                let nt_end = (nt0 + NT_BLOCK).min(n_tiles);
                for mt in 0..m_tiles {
                    let m0 = mt * 32;
                    let rows = (m - m0).min(32);
                    let a_base = a_packed.as_ptr().add(mt * k_pairs) as u64;

                    for nt in nt0..nt_end {
                        let n0 = nt * 64;
                        let cols = (n - n0).min(64);
                        let b_base = b_packed.as_ptr().add(nt * k) as u64;

                        amx_zero_z();

                        let quads = k / 4;
                        if quads > 0 {
                            let y0 = PAIR_BIT | a_base;
                            let y1 = PAIR_BIT | (2u64 << 56) | (a_base + 128);
                            let x0 = PAIR_BIT | b_base;
                            let x1 = PAIR_BIT | (2u64 << 56) | (b_base + 128);
                            let x2 = PAIR_BIT | (4u64 << 56) | (b_base + 256);
                            let x3 = PAIR_BIT | (6u64 << 56) | (b_base + 384);

                            if IS_BF16 {
                                asm!(
                                    "2:",
                                    ".inst 0x00201020", // LDY x0 (Y0,Y1 = k+0,k+1)
                                    ".inst 0x00201001", // LDX x1 (X0,X1)
                                    ".inst 0x00201022", // LDY x2 (Y2,Y3 = k+2,k+3)
                                    ".inst 0x00201003", // LDX x3 (X2,X3)
                                    "add x0, x0, #256",
                                    "add x1, x1, #512",
                                    ".inst 0x002012A9", // MATFP x9  (S0 L)
                                    ".inst 0x002012AA", // MATFP x10 (S0 R)
                                    ".inst 0x00201005", // LDX x5 (X4,X5)
                                    "add x2, x2, #256",
                                    "add x3, x3, #512",
                                    ".inst 0x002012AB", // MATFP x11 (S1 L)
                                    ".inst 0x002012AC", // MATFP x12 (S1 R)
                                    ".inst 0x00201007", // LDX x7 (X6,X7)
                                    "add x5, x5, #512",
                                    ".inst 0x002012AD", // MATFP x13 (S2 L)
                                    ".inst 0x002012AE", // MATFP x14 (S2 R)
                                    "add x7, x7, #512",
                                    ".inst 0x002012AF", // MATFP x15 (S3 L)
                                    ".inst 0x002012B0", // MATFP x16 (S3 R)
                                    "subs x17, x17, #1",
                                    "b.ne 2b",
                                    inout("x0") y0 => _, inout("x1") x0 => _,
                                    inout("x2") y1 => _, inout("x3") x1 => _,
                                    inout("x5") x2 => _, inout("x7") x3 => _,
                                    in("x9") S0_L, in("x10") S0_R,
                                    in("x11") S1_L, in("x12") S1_R,
                                    in("x13") S2_L, in("x14") S2_R,
                                    in("x15") S3_L, in("x16") S3_R,
                                    inout("x17") quads => _,
                                    options(nostack)
                                );
                            } else {
                                asm!(
                                    "2:",
                                    ".inst 0x00201020", // LDY x0 (Y0,Y1 = k+0,k+1)
                                    ".inst 0x00201001", // LDX x1 (X0,X1)
                                    ".inst 0x00201022", // LDY x2 (Y2,Y3 = k+2,k+3)
                                    ".inst 0x00201003", // LDX x3 (X2,X3)
                                    "add x0, x0, #256",
                                    "add x1, x1, #512",
                                    ".inst 0x002011E9", // FMA16 x9  (S0 L)
                                    ".inst 0x002011EA", // FMA16 x10 (S0 R)
                                    ".inst 0x00201005", // LDX x5 (X4,X5)
                                    "add x2, x2, #256",
                                    "add x3, x3, #512",
                                    ".inst 0x002011EB", // FMA16 x11 (S1 L)
                                    ".inst 0x002011EC", // FMA16 x12 (S1 R)
                                    ".inst 0x00201007", // LDX x7 (X6,X7)
                                    "add x5, x5, #512",
                                    ".inst 0x002011ED", // FMA16 x13 (S2 L)
                                    ".inst 0x002011EE", // FMA16 x14 (S2 R)
                                    "add x7, x7, #512",
                                    ".inst 0x002011EF", // FMA16 x15 (S3 L)
                                    ".inst 0x002011F0", // FMA16 x16 (S3 R)
                                    "subs x17, x17, #1",
                                    "b.ne 2b",
                                    inout("x0") y0 => _, inout("x1") x0 => _,
                                    inout("x2") y1 => _, inout("x3") x1 => _,
                                    inout("x5") x2 => _, inout("x7") x3 => _,
                                    in("x9") S0_L, in("x10") S0_R,
                                    in("x11") S1_L, in("x12") S1_R,
                                    in("x13") S2_L, in("x14") S2_R,
                                    in("x15") S3_L, in("x16") S3_R,
                                    inout("x17") quads => _,
                                    options(nostack)
                                );
                            }
                        }

                        let tail_start = quads * 4;
                        for p in tail_start..k {
                            let yp = (a_base + ((p / 2) as u64) * 128) + ((p & 1) as u64) * 64;
                            let xp = PAIR_BIT | (b_base + (p as u64) * 128);
                            if IS_BF16 {
                                asm!(
                                    ".inst 0x00201020",
                                    ".inst 0x00201001",
                                    ".inst 0x002012A9",
                                    ".inst 0x002012AA",
                                    in("x0") yp,
                                    in("x1") xp,
                                    in("x9") S0_L,
                                    in("x10") S0_R,
                                    options(nostack)
                                );
                            } else {
                                asm!(
                                    ".inst 0x00201020",
                                    ".inst 0x00201001",
                                    ".inst 0x002011E9",
                                    ".inst 0x002011EA",
                                    in("x0") yp,
                                    in("x1") xp,
                                    in("x9") S0_L,
                                    in("x10") S0_R,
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

                        let lo_cols = cols.min(32);
                        for j in 0..rows {
                            let dst = &mut c[(m0 + j) * n + n0..(m0 + j) * n + n0 + cols];
                            dst[..lo_cols].copy_from_slice(&out_z.0[2 * j].0[..lo_cols]);
                            if cols > 32 {
                                dst[32..cols]
                                    .copy_from_slice(&out_z.0[2 * j + 1].0[..(cols - 32)]);
                            }
                        }
                    }
                }
                nt0 = nt_end;
            }

            asm!(".inst 0x00201221", options(nostack)); // AMX_CLR once
        }
    }

    /// Tight zero-`mov` 8x register-pipelined `MATFP BF16 -> FP32` (`32x32` tile,
    /// full IEEE-754 FP32 accumulation into even/odd Z-row pairs `Z[2*j]`, `Z[2*j+1]`).
    /// Uses `PAIR_BIT` on `LDY`, `LDX`, and `STZ` (4 `LDY` + 4 `LDX` per 8 `MATFP`).
    ///
    /// # Safety
    /// Caller must verify `apple_amx` CPU support before calling.
    #[inline(never)]
    pub unsafe fn amx_gemm_bf16_f32_packed(
        a_packed: &[AlignedU16Pair],
        b_packed: &[AlignedU16Pair],
        c: &mut [f32],
        m: usize,
        n: usize,
        k: usize,
    ) {
        let m_tiles = m.div_ceil(32);
        let n_tiles = n.div_ceil(32);
        let k_pairs = k.div_ceil(2);
        let mut out_z = AlignedZ64([AlignedF32Row([0.0f32; 16]); 64]);

        const S0: u64 = matfp_op(0, 0, 0, true);
        const S1: u64 = matfp_op(0, 64, 64, true);
        const S2: u64 = matfp_op(0, 128, 128, true);
        const S3: u64 = matfp_op(0, 192, 192, true);
        const S4: u64 = matfp_op(0, 256, 256, true);
        const S5: u64 = matfp_op(0, 320, 320, true);
        const S6: u64 = matfp_op(0, 384, 384, true);
        const S7: u64 = matfp_op(0, 448, 448, true);

        // SAFETY: Caller verified `apple_amx`; all slice pointers are 128-byte aligned.
        unsafe {
            asm!(".inst 0x00201220", options(nostack)); // AMX_SET once

            const NT_BLOCK: usize = 8;
            let mut nt0 = 0usize;
            while nt0 < n_tiles {
                let nt_end = (nt0 + NT_BLOCK).min(n_tiles);
                for mt in 0..m_tiles {
                    let m0 = mt * 32;
                    let rows = (m - m0).min(32);
                    let a_base = a_packed.as_ptr().add(mt * k_pairs) as u64;

                    for nt in nt0..nt_end {
                        let n0 = nt * 32;
                        let cols = (n - n0).min(32);
                        let b_base = b_packed.as_ptr().add(nt * k_pairs) as u64;

                        amx_zero_z();

                        let octs = k / 8;
                        if octs > 0 {
                            let y0 = PAIR_BIT | a_base;
                            let x0 = PAIR_BIT | b_base;
                            let y1 = PAIR_BIT | (2u64 << 56) | (a_base + 128);
                            let x1 = PAIR_BIT | (2u64 << 56) | (b_base + 128);
                            let y2 = PAIR_BIT | (4u64 << 56) | (a_base + 256);
                            let x2 = PAIR_BIT | (4u64 << 56) | (b_base + 256);
                            let y3 = PAIR_BIT | (6u64 << 56) | (a_base + 384);
                            let x3 = PAIR_BIT | (6u64 << 56) | (b_base + 384);
                            asm!(
                                "2:",
                                ".inst 0x00201020", // LDY x0 (Y0,Y1)
                                ".inst 0x00201001", // LDX x1 (X0,X1)
                                ".inst 0x00201022", // LDY x2 (Y2,Y3)
                                ".inst 0x00201003", // LDX x3 (X2,X3)
                                "add x0, x0, #512",
                                "add x1, x1, #512",
                                ".inst 0x002012A9", // MATFP x9  (S0)
                                ".inst 0x002012AA", // MATFP x10 (S1)
                                ".inst 0x00201024", // LDY x4 (Y4,Y5)
                                ".inst 0x00201005", // LDX x5 (X4,X5)
                                "add x2, x2, #512",
                                "add x3, x3, #512",
                                ".inst 0x002012AB", // MATFP x11 (S2)
                                ".inst 0x002012AC", // MATFP x12 (S3)
                                ".inst 0x00201026", // LDY x6 (Y6,Y7)
                                ".inst 0x00201007", // LDX x7 (X6,X7)
                                "add x4, x4, #512",
                                "add x5, x5, #512",
                                ".inst 0x002012AD", // MATFP x13 (S4)
                                ".inst 0x002012AE", // MATFP x14 (S5)
                                "add x6, x6, #512",
                                "add x7, x7, #512",
                                ".inst 0x002012AF", // MATFP x15 (S6)
                                ".inst 0x002012B0", // MATFP x16 (S7)
                                "subs x17, x17, #1",
                                "b.ne 2b",
                                inout("x0") y0 => _, inout("x1") x0 => _,
                                inout("x2") y1 => _, inout("x3") x1 => _,
                                inout("x4") y2 => _, inout("x5") x2 => _,
                                inout("x6") y3 => _, inout("x7") x3 => _,
                                in("x9") S0, in("x10") S1,
                                in("x11") S2, in("x12") S3,
                                in("x13") S4, in("x14") S5,
                                in("x15") S6, in("x16") S7,
                                inout("x17") octs => _,
                                options(nostack)
                            );
                        }

                        let tail_start = octs * 8;
                        for p in tail_start..k {
                            let yp = (a_base + ((p / 2) as u64) * 128) + ((p & 1) as u64) * 64;
                            let xp = (b_base + ((p / 2) as u64) * 128) + ((p & 1) as u64) * 64;
                            asm!(
                                ".inst 0x00201020",
                                ".inst 0x00201001",
                                ".inst 0x002012A9",
                                in("x0") yp,
                                in("x1") xp,
                                in("x9") S0,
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

                        // MATFP BF16->FP32 stores row j even cols in Z[2*j] and odd cols in Z[2*j+1].
                        for j in 0..rows {
                            let dst = &mut c[(m0 + j) * n + n0..(m0 + j) * n + n0 + cols];
                            let even = &out_z.0[2 * j].0;
                            let odd = &out_z.0[2 * j + 1].0;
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
        let a_packed = pack_all_a_u16_32_pairs(a, m, k);
        let b_packed = pack_all_b_u16_64(b, n, k);
        // SAFETY: Caller requested `AmxBackend::AppleAmxHw` after verifying CPU feature.
        unsafe {
            hw::amx_gemm_u16_32x64_packed::<false>(&a_packed, &b_packed, c, m, n, k);
        }
        return;
    }

    let _ = backend;
    gemm_f16_scalar(a, b, c, m, n, k);
}

/// Single-cluster `bf16 -> bf16` (`MATFP` mode 0) GEMM `C[m, n] = A[m, k] * B[k, n]`.
pub fn gemm_bf16(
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
        let a_packed = pack_all_a_u16_32_pairs(a, m, k);
        let b_packed = pack_all_b_u16_64(b, n, k);
        // SAFETY: Caller requested `AmxBackend::AppleAmxHw` after verifying CPU feature.
        unsafe {
            hw::amx_gemm_u16_32x64_packed::<true>(&a_packed, &b_packed, c, m, n, k);
        }
        return;
    }

    let _ = backend;
    gemm_bf16_scalar(a, b, c, m, n, k);
}

/// Single-cluster `bf16 -> f32` (`MATFP` mode 1, full FP32 accumulation) GEMM.
pub fn gemm_bf16_f32(
    a: &[u16],
    b: &[u16],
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
        let a_packed = pack_all_a_u16_32_pairs(a, m, k);
        let b_packed = pack_all_b_u16_32_pairs(b, n, k);
        // SAFETY: Caller requested `AmxBackend::AppleAmxHw` after verifying CPU feature.
        unsafe {
            hw::amx_gemm_bf16_f32_packed(&a_packed, &b_packed, c, m, n, k);
        }
        return;
    }

    let _ = backend;
    gemm_bf16_f32_scalar(a, b, c, m, n, k);
}

#[cfg(target_os = "linux")]
pub(crate) fn pin_current_thread_to_cpu(cpu: usize) {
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
pub(crate) fn pin_current_thread_to_cpu(_cpu: usize) {}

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

/// Multi-cluster parallel `f32` GEMM using a pre-packed `PackedB32` weight matrix.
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
        panic!("gemm_f32_prepacked_b requires AmxBackend::AppleAmxHw on aarch64");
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
                    let a_packed = pack_all_a_u16_32_pairs(a_slice, rows, k);
                    // SAFETY: Caller requested `AmxBackend::AppleAmxHw` after verifying CPU feature.
                    unsafe {
                        hw::amx_gemm_u16_32x64_packed::<false>(&a_packed, b_ref, c_slice, rows, n, k);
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
        panic!("gemm_f16_prepacked_b requires AmxBackend::AppleAmxHw on aarch64");
    }
}

/// Multi-cluster parallel `bf16 -> bf16` (`MATFP` mode 0) GEMM with pre-packed `PackedB16`.
pub fn gemm_bf16_prepacked_b(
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
                    let a_packed = pack_all_a_u16_32_pairs(a_slice, rows, k);
                    // SAFETY: Caller requested `AmxBackend::AppleAmxHw` after verifying CPU feature.
                    unsafe {
                        hw::amx_gemm_u16_32x64_packed::<true>(&a_packed, b_ref, c_slice, rows, n, k);
                    }
                });
            }
        });
        return;
    }

    #[cfg(not(target_arch = "aarch64"))]
    {
        gemm_bf16_parallel(a, &b_packed.raw, c, GemmDims::new(m, n, k), cluster_cpus, backend);
    }
    #[cfg(target_arch = "aarch64")]
    {
        let _ = backend;
        panic!("gemm_bf16_prepacked_b requires AmxBackend::AppleAmxHw on aarch64");
    }
}

/// Multi-cluster parallel `bf16 -> f32` (`MATFP` mode 1) GEMM with pre-packed `PackedBf16ToF32B`.
pub fn gemm_bf16_f32_prepacked_b(
    a: &[u16],
    b_packed: &PackedBf16ToF32B,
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
                    let a_packed = pack_all_a_u16_32_pairs(a_slice, rows, k);
                    // SAFETY: Caller requested `AmxBackend::AppleAmxHw` after verifying CPU feature.
                    unsafe {
                        hw::amx_gemm_bf16_f32_packed(&a_packed, b_ref, c_slice, rows, n, k);
                    }
                });
            }
        });
        return;
    }

    #[cfg(not(target_arch = "aarch64"))]
    {
        gemm_bf16_f32_parallel(a, &b_packed.raw, c, GemmDims::new(m, n, k), cluster_cpus, backend);
    }
    #[cfg(target_arch = "aarch64")]
    {
        let _ = backend;
        panic!("gemm_bf16_f32_prepacked_b requires AmxBackend::AppleAmxHw on aarch64");
    }
}

/// Multi-cluster parallel `f32` GEMM across `cluster_cpus`.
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

/// Multi-cluster parallel `f16` GEMM across `cluster_cpus`.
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

/// Multi-cluster parallel `bf16 -> bf16` (`MATFP` mode 0) GEMM across `cluster_cpus`.
pub fn gemm_bf16_parallel(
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
        gemm_bf16(a, b, c, m, n, k, backend);
        return;
    }

    #[cfg(target_arch = "aarch64")]
    if backend == AmxBackend::AppleAmxHw {
        let b_packed = PackedB16::pack(b, n, k, cluster_cpus);
        gemm_bf16_prepacked_b(a, &b_packed, c, m, cluster_cpus, backend);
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
                gemm_bf16_scalar(a_slice, b, c_slice, rows, n, k);
            });
        }
    });
}

/// Multi-cluster parallel `bf16 -> f32` (`MATFP` mode 1, full FP32 accumulation) GEMM.
pub fn gemm_bf16_f32_parallel(
    a: &[u16],
    b: &[u16],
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
        gemm_bf16_f32(a, b, c, m, n, k, backend);
        return;
    }

    #[cfg(target_arch = "aarch64")]
    if backend == AmxBackend::AppleAmxHw {
        let b_packed = PackedBf16ToF32B::pack(b, n, k, cluster_cpus);
        gemm_bf16_f32_prepacked_b(a, &b_packed, c, m, cluster_cpus, backend);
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
                gemm_bf16_f32_scalar(a_slice, b, c_slice, rows, n, k);
            });
        }
    });
}

/// Deterministic test matrix generator (small bounded values for exact verification).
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

/// Compute maximum absolute difference between two `f16` (`u16`) matrices.
pub fn max_abs_diff_f16(lhs: &[u16], rhs: &[u16]) -> f64 {
    lhs.iter()
        .zip(rhs.iter())
        .map(|(&x, &y)| f64::from((f16_to_f32(x) - f16_to_f32(y)).abs()))
        .fold(0.0f64, f64::max)
}

/// Compute maximum absolute difference between two `bf16` (`u16`) matrices.
pub fn max_abs_diff_bf16(lhs: &[u16], rhs: &[u16]) -> f64 {
    lhs.iter()
        .zip(rhs.iter())
        .map(|(&x, &y)| f64::from((bf16_to_f32(x) - bf16_to_f32(y)).abs()))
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
    fn f16_and_bf16_roundtrips_handle_normals_zero_and_negatives() {
        for &v in &[0.0f32, -0.0, 1.0, -1.0, 0.5, -0.125, 3.25, -42.5, 1024.0] {
            let h = f32_to_f16(v);
            assert!((f16_to_f32(h) - v).abs() < 1e-3);
            let bf = f32_to_bf16(v);
            assert!((bf16_to_f32(bf) - v).abs() < 1e-2);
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
    fn parallel_f32_f16_bf16_gemms_match_scalar_reference() {
        let (m, n, k) = (96, 80, 48);
        let a_f = deterministic_f32_matrix(m, k, 11);
        let b_f = deterministic_f32_matrix(k, n, 29);

        let mut ref_f32 = vec![0.0f32; m * n];
        let mut par_f32 = vec![0.0f32; m * n];
        gemm_f32_scalar(&a_f, &b_f, &mut ref_f32, m, n, k);
        gemm_f32_parallel(
            &a_f,
            &b_f,
            &mut par_f32,
            GemmDims::new(m, n, k),
            &M2_ULTRA_AMX_CLUSTER_CPUS,
            AmxBackend::ScalarFallback,
        );
        assert!(max_abs_diff_f32(&ref_f32, &par_f32) < 1e-5);

        let a_h: Vec<u16> = a_f.iter().map(|&v| f32_to_f16(v)).collect();
        let b_h: Vec<u16> = b_f.iter().map(|&v| f32_to_f16(v)).collect();
        let mut ref_h = vec![0u16; m * n];
        let mut par_h = vec![0u16; m * n];
        gemm_f16_scalar(&a_h, &b_h, &mut ref_h, m, n, k);
        gemm_f16_parallel(
            &a_h,
            &b_h,
            &mut par_h,
            GemmDims::new(m, n, k),
            &M2_ULTRA_AMX_CLUSTER_CPUS,
            AmxBackend::ScalarFallback,
        );
        assert!(max_abs_diff_f16(&ref_h, &par_h) < 1e-3);

        let a_bf: Vec<u16> = a_f.iter().map(|&v| f32_to_bf16(v)).collect();
        let b_bf: Vec<u16> = b_f.iter().map(|&v| f32_to_bf16(v)).collect();
        let mut ref_bf = vec![0u16; m * n];
        let mut par_bf = vec![0u16; m * n];
        gemm_bf16_scalar(&a_bf, &b_bf, &mut ref_bf, m, n, k);
        gemm_bf16_parallel(
            &a_bf,
            &b_bf,
            &mut par_bf,
            GemmDims::new(m, n, k),
            &M2_ULTRA_AMX_CLUSTER_CPUS,
            AmxBackend::ScalarFallback,
        );
        assert!(max_abs_diff_bf16(&ref_bf, &par_bf) < 1e-3);

        let mut ref_bf32 = vec![0.0f32; m * n];
        let mut par_bf32 = vec![0.0f32; m * n];
        gemm_bf16_f32_scalar(&a_bf, &b_bf, &mut ref_bf32, m, n, k);
        gemm_bf16_f32_parallel(
            &a_bf,
            &b_bf,
            &mut par_bf32,
            GemmDims::new(m, n, k),
            &M2_ULTRA_AMX_CLUSTER_CPUS,
            AmxBackend::ScalarFallback,
        );
        assert!(max_abs_diff_f32(&ref_bf32, &par_bf32) < 1e-5);
    }
}
