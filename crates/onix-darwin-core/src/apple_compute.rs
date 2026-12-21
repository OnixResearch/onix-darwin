// SPDX-License-Identifier: Apache-2.0

//! Pure deterministic Functional Core for Apple Silicon compute acceleration
//! past stock Asahi Linux (Stage 1 `omarchy-mlx-vulkan` CoopMat ICD on `linux-asahi`
//! and Stage 2 `aurora-silicon` `linux-aurora` + Borealis `27.0-devel` + `ane_t6021`).
//!
//! Zero filesystem, network, clock, environment, or GPU side effects live here.
//! All hardware capability bounds, kernel-ICD ABI compatibility rules, Honeykrisp
//! vs Borealis storage-buffer limits, UMA GPU heap sizing, and `drirc` generation
//! are encoded with exhaustive typed enums so invalid pairings fail closed.

use serde::{Deserialize, Serialize};

pub const HONEYKRISP_MAX_STORAGE_BUFFER_BYTES: u64 = (1u64 << 31) - 1;
pub const BOREALIS_MAX_STORAGE_BUFFER_BYTES: u64 = u32::MAX as u64;
pub const ASAHI_LEGACY_GPU_VA_CAP_BYTES: u64 = 62u64 * 1024 * 1024 * 1024;
pub const MIN_HEAP_MEMORY_PERCENT: u8 = 25;
pub const MAX_HEAP_MEMORY_PERCENT: u8 = 92;

pub const OMARCHY_MLX_VULKAN_VERSION: &str = "0.7.40-5";
pub const OMARCHY_MLX_VULKAN_GIT_SHA: &str = "439dc032d7";
pub const OMARCHY_MLX_VULKAN_PKG_SHA256: &str =
    "a1ed1771880d4568c3af124a77157ebb2e89265e40e85460eb0d56476b113562";

pub const VULKAN_AURORA_VERSION: &str = "1:27.0.0_devel.20261220.243657.d3ab9bb2a08-3";
pub const VULKAN_AURORA_GIT_SHA: &str = "d3ab9bb2a0";
pub const VULKAN_AURORA_PKG_SHA256: &str =
    "6515134dc43a7976983a8b16355f7aeebb80068f96975eeeeda98e6324ca3cbc";

pub const LINUX_AURORA_VERSION: &str = "7.3.0.aurora21-1";
pub const LINUX_AURORA_PKG_SHA256: &str =
    "b492fab323211c1d738b1204f46868e7246340618629a21e2bc41f3622a3be4c";

pub const OMARCHY_ANE_VERSION: &str = "0.5.14-1";
pub const OMARCHY_ANE_PKG_SHA256: &str =
    "0a5414923e8aa820b273f3d89497c5d9d235d075ec8d01a1540464f9ea5d8481";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AppleSiliconChip {
    M1,
    M1Pro,
    M1Max,
    M1Ultra,
    M2,
    M2Pro,
    M2Max,
    M2Ultra,
    M3,
    M3Pro,
    M3Max,
    M4,
    M4Pro,
    M4Max,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AgxIsaGeneration {
    Agx2G13,
    Agx2G14,
    Agx3G15,
    Agx3G16,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct ChipHardwareSpec {
    pub chip: AppleSiliconChip,
    pub soc_code: &'static str,
    pub gpu_code: &'static str,
    pub isa: AgxIsaGeneration,
    pub agx_cores: u16,
    pub cpu_cores: u16,
    pub theoretical_bw_gbs: f64,
    pub fp16_silicon_tflops: f64,
    pub ane_tops: f64,
    pub pcie_gen4_slots: u8,
    pub ane_linux_supported: bool,
}

impl AppleSiliconChip {
    #[must_use]
    pub fn parse_slug(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "m1" => Some(Self::M1),
            "m1-pro" | "m1pro" => Some(Self::M1Pro),
            "m1-max" | "m1max" => Some(Self::M1Max),
            "m1-ultra" | "m1ultra" => Some(Self::M1Ultra),
            "m2" => Some(Self::M2),
            "m2-pro" | "m2pro" => Some(Self::M2Pro),
            "m2-max" | "m2max" => Some(Self::M2Max),
            "m2-ultra" | "m2ultra" | "t6022" | "g14d" => Some(Self::M2Ultra),
            "m3" => Some(Self::M3),
            "m3-pro" | "m3pro" => Some(Self::M3Pro),
            "m3-max" | "m3max" => Some(Self::M3Max),
            "m4" => Some(Self::M4),
            "m4-pro" | "m4pro" => Some(Self::M4Pro),
            "m4-max" | "m4max" => Some(Self::M4Max),
            _ => None,
        }
    }

    #[must_use]
    pub const fn spec(self) -> ChipHardwareSpec {
        match self {
            Self::M1 => ChipHardwareSpec {
                chip: self,
                soc_code: "t8103",
                gpu_code: "G13G",
                isa: AgxIsaGeneration::Agx2G13,
                agx_cores: 8,
                cpu_cores: 8,
                theoretical_bw_gbs: 68.25,
                fp16_silicon_tflops: 5.2,
                ane_tops: 11.0,
                pcie_gen4_slots: 0,
                ane_linux_supported: true,
            },
            Self::M1Pro => ChipHardwareSpec {
                chip: self,
                soc_code: "t6000",
                gpu_code: "G13S",
                isa: AgxIsaGeneration::Agx2G13,
                agx_cores: 16,
                cpu_cores: 10,
                theoretical_bw_gbs: 200.0,
                fp16_silicon_tflops: 10.6,
                ane_tops: 11.0,
                pcie_gen4_slots: 0,
                ane_linux_supported: true,
            },
            Self::M1Max => ChipHardwareSpec {
                chip: self,
                soc_code: "t6001",
                gpu_code: "G13C",
                isa: AgxIsaGeneration::Agx2G13,
                agx_cores: 32,
                cpu_cores: 10,
                theoretical_bw_gbs: 400.0,
                fp16_silicon_tflops: 21.2,
                ane_tops: 11.0,
                pcie_gen4_slots: 0,
                ane_linux_supported: true,
            },
            Self::M1Ultra => ChipHardwareSpec {
                chip: self,
                soc_code: "t6002",
                gpu_code: "G13D",
                isa: AgxIsaGeneration::Agx2G13,
                agx_cores: 64,
                cpu_cores: 20,
                theoretical_bw_gbs: 800.0,
                fp16_silicon_tflops: 42.4,
                ane_tops: 22.0,
                pcie_gen4_slots: 0,
                ane_linux_supported: true,
            },
            Self::M2 => ChipHardwareSpec {
                chip: self,
                soc_code: "t8112",
                gpu_code: "G14G",
                isa: AgxIsaGeneration::Agx2G14,
                agx_cores: 10,
                cpu_cores: 8,
                theoretical_bw_gbs: 100.0,
                fp16_silicon_tflops: 7.1,
                ane_tops: 15.8,
                pcie_gen4_slots: 0,
                ane_linux_supported: true,
            },
            Self::M2Pro => ChipHardwareSpec {
                chip: self,
                soc_code: "t6020",
                gpu_code: "G14S",
                isa: AgxIsaGeneration::Agx2G14,
                agx_cores: 19,
                cpu_cores: 12,
                theoretical_bw_gbs: 200.0,
                fp16_silicon_tflops: 13.6,
                ane_tops: 15.8,
                pcie_gen4_slots: 0,
                ane_linux_supported: true,
            },
            Self::M2Max => ChipHardwareSpec {
                chip: self,
                soc_code: "t6021",
                gpu_code: "G14C",
                isa: AgxIsaGeneration::Agx2G14,
                agx_cores: 38,
                cpu_cores: 12,
                theoretical_bw_gbs: 400.0,
                fp16_silicon_tflops: 27.2,
                ane_tops: 15.8,
                pcie_gen4_slots: 0,
                ane_linux_supported: true,
            },
            Self::M2Ultra => ChipHardwareSpec {
                chip: self,
                soc_code: "t6022",
                gpu_code: "G14D",
                isa: AgxIsaGeneration::Agx2G14,
                agx_cores: 76,
                cpu_cores: 24,
                theoretical_bw_gbs: 800.0,
                fp16_silicon_tflops: 54.4,
                ane_tops: 31.6,
                pcie_gen4_slots: 6,
                ane_linux_supported: true,
            },
            Self::M3 => ChipHardwareSpec {
                chip: self,
                soc_code: "t8122",
                gpu_code: "G15G",
                isa: AgxIsaGeneration::Agx3G15,
                agx_cores: 10,
                cpu_cores: 8,
                theoretical_bw_gbs: 100.0,
                fp16_silicon_tflops: 8.2,
                ane_tops: 18.0,
                pcie_gen4_slots: 0,
                ane_linux_supported: false,
            },
            Self::M3Pro => ChipHardwareSpec {
                chip: self,
                soc_code: "t6030",
                gpu_code: "G15S",
                isa: AgxIsaGeneration::Agx3G15,
                agx_cores: 18,
                cpu_cores: 12,
                theoretical_bw_gbs: 150.0,
                fp16_silicon_tflops: 14.8,
                ane_tops: 18.0,
                pcie_gen4_slots: 0,
                ane_linux_supported: false,
            },
            Self::M3Max => ChipHardwareSpec {
                chip: self,
                soc_code: "t6031",
                gpu_code: "G15C",
                isa: AgxIsaGeneration::Agx3G15,
                agx_cores: 40,
                cpu_cores: 16,
                theoretical_bw_gbs: 400.0,
                fp16_silicon_tflops: 32.8,
                ane_tops: 18.0,
                pcie_gen4_slots: 0,
                ane_linux_supported: false,
            },
            Self::M4 => ChipHardwareSpec {
                chip: self,
                soc_code: "t8132",
                gpu_code: "G16G",
                isa: AgxIsaGeneration::Agx3G16,
                agx_cores: 10,
                cpu_cores: 10,
                theoretical_bw_gbs: 120.0,
                fp16_silicon_tflops: 9.2,
                ane_tops: 38.0,
                pcie_gen4_slots: 0,
                ane_linux_supported: false,
            },
            Self::M4Pro => ChipHardwareSpec {
                chip: self,
                soc_code: "t6040",
                gpu_code: "G16S",
                isa: AgxIsaGeneration::Agx3G16,
                agx_cores: 20,
                cpu_cores: 14,
                theoretical_bw_gbs: 273.0,
                fp16_silicon_tflops: 18.4,
                ane_tops: 38.0,
                pcie_gen4_slots: 0,
                ane_linux_supported: false,
            },
            Self::M4Max => ChipHardwareSpec {
                chip: self,
                soc_code: "t6041",
                gpu_code: "G16C",
                isa: AgxIsaGeneration::Agx3G16,
                agx_cores: 40,
                cpu_cores: 16,
                theoretical_bw_gbs: 546.0,
                fp16_silicon_tflops: 36.8,
                ane_tops: 38.0,
                pcie_gen4_slots: 0,
                ane_linux_supported: false,
            },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AppleKernelStack {
    LinuxAsahi73,
    LinuxAurora73,
    MacOsMetal,
}

impl AppleKernelStack {
    #[must_use]
    pub fn parse_slug(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "linux-asahi" | "linux-asahi-7.3" | "asahi" => Some(Self::LinuxAsahi73),
            "linux-aurora" | "linux-aurora-7.3" | "aurora" => Some(Self::LinuxAurora73),
            "macos-metal" | "macos" | "darwin" | "metal" => Some(Self::MacOsMetal),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AppleGpuDriverStack {
    StockMesaHoneykrisp262,
    OmarchyCoopMatHoneykrisp263,
    AuroraBorealis270,
    NativeMetal,
}

impl AppleGpuDriverStack {
    #[must_use]
    pub fn parse_slug(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "stock-mesa" | "honeykrisp-26.2" | "stock" => Some(Self::StockMesaHoneykrisp262),
            "omarchy-coopmat" | "omarchy-mlx-vulkan" | "coopmat-26.3" | "stage1" => {
                Some(Self::OmarchyCoopMatHoneykrisp263)
            }
            "aurora-borealis" | "vulkan-aurora" | "borealis-27.0" | "stage2" => {
                Some(Self::AuroraBorealis270)
            }
            "native-metal" | "metal" => Some(Self::NativeMetal),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StackAbiCompatibility {
    CompatibleStockAsahi,
    CompatibleStage1ZeroRebootCoopMat,
    CompatibleStage2FullAuroraPastAsahi,
    CompatibleNativeMetal,
    IncompatibleSubmitIoctlEinval,
    IncompatibleOsDriverMismatch,
}

impl StackAbiCompatibility {
    #[must_use]
    pub const fn is_compatible(self) -> bool {
        match self {
            Self::CompatibleStockAsahi
            | Self::CompatibleStage1ZeroRebootCoopMat
            | Self::CompatibleStage2FullAuroraPastAsahi
            | Self::CompatibleNativeMetal => true,
            Self::IncompatibleSubmitIoctlEinval | Self::IncompatibleOsDriverMismatch => false,
        }
    }
}

/// Exhaustive compile-time kernel <-> GPU driver ABI compatibility matrix.
/// Encodes the physical-hardware finding that `vulkan-aurora` Borealis 27.0-devel
/// fails `vkQueueSubmit` with `EINVAL` on stock `linux-asahi 7.3.7` `drm/asahi`.
#[must_use]
pub const fn validate_stack_compatibility(
    kernel: AppleKernelStack,
    driver: AppleGpuDriverStack,
) -> StackAbiCompatibility {
    match (kernel, driver) {
        (AppleKernelStack::LinuxAsahi73, AppleGpuDriverStack::StockMesaHoneykrisp262) => {
            StackAbiCompatibility::CompatibleStockAsahi
        }
        (AppleKernelStack::LinuxAsahi73, AppleGpuDriverStack::OmarchyCoopMatHoneykrisp263) => {
            StackAbiCompatibility::CompatibleStage1ZeroRebootCoopMat
        }
        (AppleKernelStack::LinuxAsahi73, AppleGpuDriverStack::AuroraBorealis270) => {
            StackAbiCompatibility::IncompatibleSubmitIoctlEinval
        }
        (AppleKernelStack::LinuxAsahi73, AppleGpuDriverStack::NativeMetal) => {
            StackAbiCompatibility::IncompatibleOsDriverMismatch
        }
        (AppleKernelStack::LinuxAurora73, AppleGpuDriverStack::StockMesaHoneykrisp262) => {
            StackAbiCompatibility::CompatibleStockAsahi
        }
        (AppleKernelStack::LinuxAurora73, AppleGpuDriverStack::OmarchyCoopMatHoneykrisp263) => {
            StackAbiCompatibility::CompatibleStage1ZeroRebootCoopMat
        }
        (AppleKernelStack::LinuxAurora73, AppleGpuDriverStack::AuroraBorealis270) => {
            StackAbiCompatibility::CompatibleStage2FullAuroraPastAsahi
        }
        (AppleKernelStack::LinuxAurora73, AppleGpuDriverStack::NativeMetal) => {
            StackAbiCompatibility::IncompatibleOsDriverMismatch
        }
        (AppleKernelStack::MacOsMetal, AppleGpuDriverStack::NativeMetal) => {
            StackAbiCompatibility::CompatibleNativeMetal
        }
        (
            AppleKernelStack::MacOsMetal,
            AppleGpuDriverStack::StockMesaHoneykrisp262
            | AppleGpuDriverStack::OmarchyCoopMatHoneykrisp263
            | AppleGpuDriverStack::AuroraBorealis270,
        ) => StackAbiCompatibility::IncompatibleOsDriverMismatch,
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AppleComputePlan {
    pub chip: ChipHardwareSpec,
    pub kernel: AppleKernelStack,
    pub driver: AppleGpuDriverStack,
    pub abi_status: StackAbiCompatibility,
    pub compatible: bool,
    pub heap_memory_percent: u8,
    pub cooperative_matrix_8x8: bool,
    pub shader_bfloat16_coopmat: bool,
    pub shader_float8: bool,
    pub cooperative_matrix2_nv: bool,
    pub max_storage_buffer_bytes: u64,
    pub usable_gpu_working_set_gib: f64,
    pub ane_ready_on_stack: bool,
    pub dsv41_unsharded_gate_fits_ssbo: bool,
    pub dsv41_400b_3bpw_fits_single_node: bool,
    pub recommended_env: Vec<(String, String)>,
    pub blockers: Vec<String>,
}

/// Evaluate a deterministic Apple Silicon compute stack plan.
pub fn evaluate_compute_plan(
    chip: AppleSiliconChip,
    system_ram_gib: f64,
    kernel: AppleKernelStack,
    driver: AppleGpuDriverStack,
    heap_memory_percent: u8,
) -> Result<AppleComputePlan, String> {
    if !system_ram_gib.is_finite() || !(8.0..=1024.0).contains(&system_ram_gib) {
        return Err(format!(
            "system_ram_gib must be finite and within 8..=1024 GiB, got {system_ram_gib}"
        ));
    }
    if !(MIN_HEAP_MEMORY_PERCENT..=MAX_HEAP_MEMORY_PERCENT).contains(&heap_memory_percent) {
        return Err(format!(
            "heap_memory_percent must be in {MIN_HEAP_MEMORY_PERCENT}..={MAX_HEAP_MEMORY_PERCENT}, got {heap_memory_percent}"
        ));
    }

    let spec = chip.spec();
    let abi_status = validate_stack_compatibility(kernel, driver);
    let compatible = abi_status.is_compatible();

    let (coopmat, bf16_cm, fp8, cmat2, max_ssbo) = match driver {
        AppleGpuDriverStack::StockMesaHoneykrisp262 => (
            false,
            false,
            false,
            false,
            HONEYKRISP_MAX_STORAGE_BUFFER_BYTES,
        ),
        AppleGpuDriverStack::OmarchyCoopMatHoneykrisp263 => (
            true,
            true,
            false,
            false,
            HONEYKRISP_MAX_STORAGE_BUFFER_BYTES,
        ),
        AppleGpuDriverStack::AuroraBorealis270 => {
            let ssbo = match spec.isa {
                AgxIsaGeneration::Agx2G13 | AgxIsaGeneration::Agx2G14 => {
                    BOREALIS_MAX_STORAGE_BUFFER_BYTES
                }
                AgxIsaGeneration::Agx3G15 | AgxIsaGeneration::Agx3G16 => {
                    HONEYKRISP_MAX_STORAGE_BUFFER_BYTES
                }
            };
            (true, true, true, true, ssbo)
        }
        AppleGpuDriverStack::NativeMetal => (true, true, false, false, u64::MAX),
    };

    let usable_gpu_working_set_gib = match (kernel, driver) {
        (AppleKernelStack::LinuxAsahi73, _) => {
            let cap_gib = (ASAHI_LEGACY_GPU_VA_CAP_BYTES as f64) / (1024.0 * 1024.0 * 1024.0);
            system_ram_gib.min(cap_gib)
        }
        (AppleKernelStack::LinuxAurora73, AppleGpuDriverStack::AuroraBorealis270)
        | (AppleKernelStack::MacOsMetal, AppleGpuDriverStack::NativeMetal) => {
            system_ram_gib * (f64::from(heap_memory_percent) / 100.0)
        }
        (
            AppleKernelStack::LinuxAurora73,
            AppleGpuDriverStack::StockMesaHoneykrisp262
            | AppleGpuDriverStack::OmarchyCoopMatHoneykrisp263
            | AppleGpuDriverStack::NativeMetal,
        )
        | (
            AppleKernelStack::MacOsMetal,
            AppleGpuDriverStack::StockMesaHoneykrisp262
            | AppleGpuDriverStack::OmarchyCoopMatHoneykrisp263
            | AppleGpuDriverStack::AuroraBorealis270,
        ) => {
            let cap_gib = (ASAHI_LEGACY_GPU_VA_CAP_BYTES as f64) / (1024.0 * 1024.0 * 1024.0);
            system_ram_gib.min(cap_gib)
        }
    };

    let ane_ready_on_stack = match kernel {
        AppleKernelStack::LinuxAsahi73 => false,
        AppleKernelStack::LinuxAurora73 => spec.ane_linux_supported,
        AppleKernelStack::MacOsMetal => true,
    };

    // DeepSeek-V4.1-Flash-1214 unsharded gate_proj [384, 2304, 5120] @ 4-bit = 2,264,924,160 B.
    let dsv41_gate_bytes: u64 = 384u64 * 2304 * 5120 / 2;
    let dsv41_unsharded_gate_fits_ssbo = dsv41_gate_bytes <= max_ssbo;
    // DeepSeek-V4.1 3.0bpw weights (~150 GB) + shared/attn (~4 GB) + 12 GB KV headroom = ~166 GB (~155 GiB).
    let dsv41_400b_3bpw_fits_single_node = usable_gpu_working_set_gib >= 155.0;

    let mut recommended_env = vec![
        ("MLX_OMARCHY_SDPA_ONLINE_ROPE".to_string(), "1".to_string()),
        ("MLX_OMARCHY_BATCH_WORK".to_string(), "100000".to_string()),
        ("MLX_SERVE_PREFILL_STEP_SIZE".to_string(), "2048".to_string()),
    ];
    if matches!(
        driver,
        AppleGpuDriverStack::AuroraBorealis270 | AppleGpuDriverStack::OmarchyCoopMatHoneykrisp263
    ) {
        recommended_env.push((
            "MLX_SERVE_MAX_KV_BYTES".to_string(),
            (16u64 * 1024 * 1024 * 1024).to_string(),
        ));
        recommended_env.push(("MLX_SERVE_MAX_KV_ENTRIES".to_string(), "8".to_string()));
    }

    let mut blockers = Vec::new();
    match abi_status {
        StackAbiCompatibility::IncompatibleSubmitIoctlEinval => {
            blockers.push(
                "vulkan-aurora Borealis 27.0 requires linux-aurora (drm/aurora); stock linux-asahi 7.3.7 rejects vkQueueSubmit with EINVAL"
                    .to_string(),
            );
        }
        StackAbiCompatibility::IncompatibleOsDriverMismatch => {
            blockers.push("OS kernel and GPU driver stack belong to different platforms".to_string());
        }
        StackAbiCompatibility::CompatibleStockAsahi => {
            blockers.push(
                "stock Mesa 26.2.6 lacks VK_KHR_cooperative_matrix (2.09 TFLOPS BF16 vs 15.17 TFLOPS on Stage 1)"
                    .to_string(),
            );
        }
        StackAbiCompatibility::CompatibleStage1ZeroRebootCoopMat => {
            if system_ram_gib > 64.0 {
                blockers.push(
                    "linux-asahi 7.3.7 caps GPU working set at 62.00 GiB; upgrade to Stage 2 (linux-aurora + Borealis 27.0) to unlock >160 GiB"
                        .to_string(),
                );
            }
        }
        StackAbiCompatibility::CompatibleStage2FullAuroraPastAsahi
        | StackAbiCompatibility::CompatibleNativeMetal => {}
    }

    Ok(AppleComputePlan {
        chip: spec,
        kernel,
        driver,
        abi_status,
        compatible,
        heap_memory_percent,
        cooperative_matrix_8x8: coopmat,
        shader_bfloat16_coopmat: bf16_cm,
        shader_float8: fp8,
        cooperative_matrix2_nv: cmat2,
        max_storage_buffer_bytes: max_ssbo,
        usable_gpu_working_set_gib,
        ane_ready_on_stack,
        dsv41_unsharded_gate_fits_ssbo,
        dsv41_400b_3bpw_fits_single_node,
        recommended_env,
        blockers,
    })
}

/// Render a deterministic Borealis `drirc` snippet unlocking UMA GPU heap capacity
/// up to `heap_memory_percent` of unified physical RAM on `linux-aurora`.
pub fn render_borealis_drirc(heap_memory_percent: u8) -> Result<String, String> {
    if !(MIN_HEAP_MEMORY_PERCENT..=MAX_HEAP_MEMORY_PERCENT).contains(&heap_memory_percent) {
        return Err(format!(
            "heap_memory_percent must be in {MIN_HEAP_MEMORY_PERCENT}..={MAX_HEAP_MEMORY_PERCENT}, got {heap_memory_percent}"
        ));
    }
    Ok(format!(
        "<?xml version=\"1.0\"?>\n\
<driconf>\n\
    <device driver=\"hk\">\n\
        <application name=\"OnixOS Apple Silicon Compute\" executable=\"python3.14\">\n\
            <option name=\"heap_memory_percent\" value=\"{heap_memory_percent}\" />\n\
        </application>\n\
        <application name=\"OnixOS MLX Serve\" executable=\"mac-pro-mlx-serve\">\n\
            <option name=\"heap_memory_percent\" value=\"{heap_memory_percent}\" />\n\
        </application>\n\
    </device>\n\
</driconf>\n"
    ))
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MacProM2UltraAudit {
    pub schema: &'static str,
    pub host: &'static str,
    pub stage0_stock_asahi: AppleComputePlan,
    pub stage1_zero_reboot_coopmat: AppleComputePlan,
    pub stage2_full_aurora_past_asahi: AppleComputePlan,
    pub invalid_asahi_plus_borealis: AppleComputePlan,
    pub passed: bool,
}

/// Run the deterministic M2 Ultra (189 GiB) 3-stage progression + negative-control audit.
pub fn audit_britton_mac_pro_m2_ultra() -> Result<MacProM2UltraAudit, String> {
    let stage0 = evaluate_compute_plan(
        AppleSiliconChip::M2Ultra,
        189.0,
        AppleKernelStack::LinuxAsahi73,
        AppleGpuDriverStack::StockMesaHoneykrisp262,
        90,
    )?;
    let stage1 = evaluate_compute_plan(
        AppleSiliconChip::M2Ultra,
        189.0,
        AppleKernelStack::LinuxAsahi73,
        AppleGpuDriverStack::OmarchyCoopMatHoneykrisp263,
        90,
    )?;
    let stage2 = evaluate_compute_plan(
        AppleSiliconChip::M2Ultra,
        189.0,
        AppleKernelStack::LinuxAurora73,
        AppleGpuDriverStack::AuroraBorealis270,
        90,
    )?;
    let invalid = evaluate_compute_plan(
        AppleSiliconChip::M2Ultra,
        189.0,
        AppleKernelStack::LinuxAsahi73,
        AppleGpuDriverStack::AuroraBorealis270,
        90,
    )?;

    let passed = stage0.compatible
        && !stage0.cooperative_matrix_8x8
        && stage1.compatible
        && stage1.cooperative_matrix_8x8
        && stage1.abi_status == StackAbiCompatibility::CompatibleStage1ZeroRebootCoopMat
        && stage2.compatible
        && stage2.cooperative_matrix_8x8
        && stage2.shader_float8
        && stage2.cooperative_matrix2_nv
        && stage2.dsv41_unsharded_gate_fits_ssbo
        && stage2.dsv41_400b_3bpw_fits_single_node
        && stage2.ane_ready_on_stack
        && !invalid.compatible
        && invalid.abi_status == StackAbiCompatibility::IncompatibleSubmitIoctlEinval;

    Ok(MacProM2UltraAudit {
        schema: "onix-darwin-apple-compute-audit-v1",
        host: "britton-mac-pro",
        stage0_stock_asahi: stage0,
        stage1_zero_reboot_coopmat: stage1,
        stage2_full_aurora_past_asahi: stage2,
        invalid_asahi_plus_borealis: invalid,
        passed,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn m2_ultra_three_stage_audit_and_abi_negative_control_pass() {
        let audit = audit_britton_mac_pro_m2_ultra().expect("audit must succeed");
        assert!(audit.passed);
        assert!(!audit.stage0_stock_asahi.cooperative_matrix_8x8);
        assert!(audit.stage1_zero_reboot_coopmat.cooperative_matrix_8x8);
        assert!(!audit.stage1_zero_reboot_coopmat.dsv41_unsharded_gate_fits_ssbo);
        assert!(audit.stage2_full_aurora_past_asahi.dsv41_unsharded_gate_fits_ssbo);
        assert!(audit.stage2_full_aurora_past_asahi.dsv41_400b_3bpw_fits_single_node);
        assert!(audit.stage2_full_aurora_past_asahi.usable_gpu_working_set_gib > 170.0);
        assert!(!audit.invalid_asahi_plus_borealis.compatible);
        assert_eq!(
            audit.invalid_asahi_plus_borealis.abi_status,
            StackAbiCompatibility::IncompatibleSubmitIoctlEinval
        );
    }

    #[test]
    fn drirc_generator_enforces_bounds() {
        let xml = render_borealis_drirc(90).expect("valid pct");
        assert!(xml.contains("heap_memory_percent\" value=\"90\""));
        assert!(render_borealis_drirc(10).is_err());
        assert!(render_borealis_drirc(99).is_err());
    }

    #[test]
    fn slug_parsers_cover_m2_ultra_and_stacks() {
        assert_eq!(AppleSiliconChip::parse_slug("m2-ultra"), Some(AppleSiliconChip::M2Ultra));
        assert_eq!(AppleSiliconChip::parse_slug("g14d"), Some(AppleSiliconChip::M2Ultra));
        assert_eq!(AppleKernelStack::parse_slug("linux-aurora"), Some(AppleKernelStack::LinuxAurora73));
        assert_eq!(
            AppleGpuDriverStack::parse_slug("stage1"),
            Some(AppleGpuDriverStack::OmarchyCoopMatHoneykrisp263)
        );
        assert_eq!(
            AppleGpuDriverStack::parse_slug("stage2"),
            Some(AppleGpuDriverStack::AuroraBorealis270)
        );
    }
}
