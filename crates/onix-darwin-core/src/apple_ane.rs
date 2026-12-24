// SPDX-License-Identifier: Apache-2.0
#![forbid(unsafe_code)]

//! Pure-core Apple Neural Engine (ANE) MIL 1.3 Matmul & Fixed-Point Accumulator Binary-Point
//! Contracts (`ANEBinaryPoint`, 4..=31 fractional bits).
//!
//! Models the hardware fixed-point MAC accumulator tradeoff exposed by Apple's private MIL
//! program attribute `program(1.3) [ANEBinaryPoint = int32(B)]` (see `paoloanzn/ane-native#26`):
//! - Operands and outputs remain FP16.
//! - Each increment of `B ∈ 4..=31` halves both the accumulation quantum (`2^-B`) and the
//!   positive overflow headroom (`2^(31 - B)`).
//! - At `B = 20`, products down to `2^-20` accumulate cleanly with `2^11 = 2048` headroom;
//!   at `B = 31`, even a partial sum of `1.0` overflows before later terms can cancel it.
//! - Enforces valid `B ∈ 4..=31` and ANE matmul tile limits (`M * N * K <= 2^28`, `<= 32`
//!   row/width partitions) at construction time via sealed witness types (parse, don't validate).

use std::fmt;

/// Minimum supported ANE fixed-point accumulator fractional bit count.
pub const ANE_BINARY_POINT_MIN: u8 = 4;
/// Maximum supported ANE fixed-point accumulator fractional bit count.
pub const ANE_BINARY_POINT_MAX: u8 = 31;
/// Hardware ANE single-matmul MAC volume ceiling (`2^28`).
pub const ANE_MATMUL_MAX_MACS: u64 = 1u64 << 28;
/// Maximum number of row or width partitions permitted per ANE matmul graph.
pub const ANE_MATMUL_MAX_PARTITIONS: u32 = 32;

/// Fail-closed validation error for ANE matmul / binary-point contracts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AneContractError {
    BinaryPointOutOfRange(u8),
    ZeroDimension,
    MacVolumeExceeded { m: u32, n: u32, k: u32, macs: u64 },
    InvalidPartition { extent: u32, block: u32, blocks: u32 },
    InfeasibleDynamicRange { min_product_abs: u32, max_partial_sum_abs: u32 },
}

impl fmt::Display for AneContractError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BinaryPointOutOfRange(b) => write!(
                f,
                "ANE accumulator binary point {b} outside valid range {ANE_BINARY_POINT_MIN}..={ANE_BINARY_POINT_MAX}"
            ),
            Self::ZeroDimension => write!(f, "ANE matmul dimensions must be non-zero"),
            Self::MacVolumeExceeded { m, n, k, macs } => write!(
                f,
                "ANE matmul ({m}x{k}x{n} = {macs} MACs) exceeds ceiling {ANE_MATMUL_MAX_MACS}"
            ),
            Self::InvalidPartition { extent, block, blocks } => write!(
                f,
                "ANE matmul partition block={block} for extent={extent} produces {blocks} blocks (must be 1..={ANE_MATMUL_MAX_PARTITIONS})"
            ),
            Self::InfeasibleDynamicRange { .. } => write!(
                f,
                "ANE fixed-point 31-bit accumulator cannot simultaneously satisfy both min product resolution and max partial sum headroom"
            ),
        }
    }
}

impl std::error::Error for AneContractError {}

/// Sealed witness proving an ANE accumulator binary point lies in `4..=31`.
///
/// Constructible ONLY via [`AneBinaryPoint::try_new`] or [`AneBinaryPoint::recommend_for_bounds`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AneBinaryPoint {
    bits: u8,
}

impl AneBinaryPoint {
    /// Validate and seal an ANE accumulator binary point (`4..=31`).
    pub const fn try_new(bits: u8) -> Result<Self, AneContractError> {
        if bits < ANE_BINARY_POINT_MIN || bits > ANE_BINARY_POINT_MAX {
            return Err(AneContractError::BinaryPointOutOfRange(bits));
        }
        Ok(Self { bits })
    }

    /// Return the validated fractional bit count (`4..=31`).
    pub const fn bits(self) -> u8 {
        self.bits
    }

    /// Smallest positive accumulation increment representable at this binary point (`2^-B`).
    pub fn resolution_quantum(self) -> f64 {
        2.0_f64.powi(-(i32::from(self.bits)))
    }

    /// Positive overflow threshold of the signed 32-bit fixed-point accumulator (`2^(31 - B)`).
    pub fn positive_overflow_threshold(self) -> f64 {
        2.0_f64.powi(31 - i32::from(self.bits))
    }

    /// Choose the highest-precision `AneBinaryPoint` whose overflow threshold strictly exceeds
    /// `max_partial_sum_abs` while its quantum is `<= min_product_abs`.
    ///
    /// Useful for LLM projections (LoRA / attention / Q4-dequantized FP16 tiles) where small
    /// products (`~2^-20`) would underflow under default ANE accumulation.
    pub fn recommend_for_bounds(
        min_product_abs: f64,
        max_partial_sum_abs: f64,
    ) -> Result<Self, AneContractError> {
        if !(min_product_abs.is_finite()
            && max_partial_sum_abs.is_finite()
            && min_product_abs > 0.0
            && max_partial_sum_abs > 0.0)
        {
            return Err(AneContractError::InfeasibleDynamicRange {
                min_product_abs: min_product_abs.to_bits() as u32,
                max_partial_sum_abs: max_partial_sum_abs.to_bits() as u32,
            });
        }
        // Pick the largest B (maximum fractional precision) that still keeps headroom > max_partial_sum_abs.
        for bits in (ANE_BINARY_POINT_MIN..=ANE_BINARY_POINT_MAX).rev() {
            let cand = Self { bits };
            if cand.positive_overflow_threshold() > max_partial_sum_abs
                && cand.resolution_quantum() <= min_product_abs
            {
                return Ok(cand);
            }
        }
        Err(AneContractError::InfeasibleDynamicRange {
            min_product_abs: min_product_abs.to_bits() as u32,
            max_partial_sum_abs: max_partial_sum_abs.to_bits() as u32,
        })
    }
}

/// Partitioning strategy for an ANE matmul graph (`paoloanzn/ane-native#26`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AneMatmulPartition {
    /// Unpartitioned single matmul (`M * N * K <= 2^28`).
    Whole,
    /// Partition output rows `M` into blocks of at most `rows_per_block` (`1..=32` blocks).
    ByRows { rows_per_block: u32 },
    /// Partition output columns `N` into blocks of at most `cols_per_block` (`1..=32` blocks).
    ByWidth { cols_per_block: u32 },
}

/// Validated ANE matmul execution contract with optional sealed [`AneBinaryPoint`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AneMatmulContract {
    pub m: u32,
    pub n: u32,
    pub k: u32,
    pub partition: AneMatmulPartition,
    pub binary_point: Option<AneBinaryPoint>,
}

impl AneMatmulContract {
    /// Validate dimensions, partitioning, and per-block `2^28` MAC limit.
    pub const fn try_new(
        m: u32,
        n: u32,
        k: u32,
        partition: AneMatmulPartition,
        binary_point: Option<AneBinaryPoint>,
    ) -> Result<Self, AneContractError> {
        if m == 0 || n == 0 || k == 0 {
            return Err(AneContractError::ZeroDimension);
        }
        let (eff_m, eff_n) = match partition {
            AneMatmulPartition::Whole => (m, n),
            AneMatmulPartition::ByRows { rows_per_block } => {
                if rows_per_block == 0 || rows_per_block > m {
                    return Err(AneContractError::InvalidPartition {
                        extent: m,
                        block: rows_per_block,
                        blocks: 0,
                    });
                }
                let blocks = m.div_ceil(rows_per_block);
                if blocks == 0 || blocks > ANE_MATMUL_MAX_PARTITIONS {
                    return Err(AneContractError::InvalidPartition {
                        extent: m,
                        block: rows_per_block,
                        blocks,
                    });
                }
                (rows_per_block, n)
            }
            AneMatmulPartition::ByWidth { cols_per_block } => {
                if cols_per_block == 0 || cols_per_block > n {
                    return Err(AneContractError::InvalidPartition {
                        extent: n,
                        block: cols_per_block,
                        blocks: 0,
                    });
                }
                let blocks = n.div_ceil(cols_per_block);
                if blocks == 0 || blocks > ANE_MATMUL_MAX_PARTITIONS {
                    return Err(AneContractError::InvalidPartition {
                        extent: n,
                        block: cols_per_block,
                        blocks,
                    });
                }
                (m, cols_per_block)
            }
        };
        let macs = (eff_m as u64) * (eff_n as u64) * (k as u64);
        if macs > ANE_MATMUL_MAX_MACS {
            return Err(AneContractError::MacVolumeExceeded {
                m: eff_m,
                n: eff_n,
                k,
                macs,
            });
        }
        Ok(Self {
            m,
            n,
            k,
            partition,
            binary_point,
        })
    }

    /// Emit the canonical MIL 1.3 program header, attaching `[ANEBinaryPoint = int32(B)]`
    /// ONLY when an explicit [`AneBinaryPoint`] was requested.
    pub fn mil_program_header(&self) -> String {
        match self.binary_point {
            Some(bp) => format!("program(1.3) [ANEBinaryPoint = int32({})]", bp.bits()),
            None => "program(1.3)".to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn binary_point_bounds_and_mil_header() {
        assert!(AneBinaryPoint::try_new(3).is_err());
        assert!(AneBinaryPoint::try_new(32).is_err());
        for b in ANE_BINARY_POINT_MIN..=ANE_BINARY_POINT_MAX {
            let bp = AneBinaryPoint::try_new(b).expect("valid binary point");
            assert_eq!(bp.bits(), b);
        }

        // Exact paoloanzn/ane-native#26 examples:
        // - B=20 preserves 2^-20 products with 2^11 = 2048 headroom
        // - B=31 overflows at partial sum = 1.0 (threshold = 2^0 = 1.0)
        let bp20 = AneBinaryPoint::try_new(20).unwrap();
        assert!((bp20.resolution_quantum() - 2.0_f64.powi(-20)).abs() < 1e-18);
        assert!((bp20.positive_overflow_threshold() - 2048.0).abs() < 1e-9);

        let bp31 = AneBinaryPoint::try_new(31).unwrap();
        assert!((bp31.positive_overflow_threshold() - 1.0).abs() < 1e-9);

        // Automatic recommendation for 64 products of 2^-10 * 2^-10 (= 2^-20) with max sum 100.0
        let rec = AneBinaryPoint::recommend_for_bounds(2.0_f64.powi(-20), 100.0).unwrap();
        assert_eq!(rec.bits(), 24); // 2^(31-24) = 128 > 100, quantum = 2^-24 <= 2^-20

        let c_default = AneMatmulContract::try_new(64, 64, 64, AneMatmulPartition::Whole, None).unwrap();
        assert_eq!(c_default.mil_program_header(), "program(1.3)");

        let c_bp20 = AneMatmulContract::try_new(
            64,
            4096,
            4096,
            AneMatmulPartition::ByWidth { cols_per_block: 1024 },
            Some(bp20),
        )
        .unwrap();
        assert_eq!(
            c_bp20.mil_program_header(),
            "program(1.3) [ANEBinaryPoint = int32(20)]"
        );
        // Unpartitioned 64x4096x4096 = 2^30 exceeds 2^28 and fails closed!
        assert!(matches!(
            AneMatmulContract::try_new(64, 4096, 4096, AneMatmulPartition::Whole, Some(bp20)),
            Err(AneContractError::MacVolumeExceeded { .. })
        ));
    }
}
