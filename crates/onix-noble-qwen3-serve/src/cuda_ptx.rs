// SPDX-License-Identifier: Apache-2.0

//! Native NVIDIA Blackwell PTX 8.8 (`sm_121a`) Universal Transformer Backend & Pure-Core ABI
//! Contracts for 100% Cryptographically Admitted Noble `.npkg` v3 + `NFAT` v3 PTX Kernels.
//!
//! - **Pure-core layer (all targets):** maps every one of the 53 universal GPU slices
//!   (`arch_id = 2006..=2058`, `ptx_arch_id(spirv_id) = 2000 + spirv_id`) to its exact entry name,
//!   storage buffer count, and `.reqntid` threadblock geometry.
//! - **Native Linux CUDA Driver host layer (`#[cfg(target_os = "linux")]`):** zero-dependency
//!   `dlopen("libcuda.so.1")` loader (`cuInit`, `cuDeviceGet`, `cuCtxCreate_v2`, `cuModuleLoadData`,
//!   `cuModuleGetFunction`, `cuMemAlloc_v2`, `cuMemcpyHtoD_v2`, `cuMemcpyDtoH_v2`, `cuLaunchKernel`,
//!   `cuCtxSynchronize`) executing Lean-4.35/LMS-admitted Noble PTX 8.8 slices directly on
//!   physical NVIDIA Blackwell (`GB10` / `sm_121a`) GPUs straight out of the Noble Store!

use onix_darwin_core::noble_npkg_amx::{ptx_arch_id, NFAT_ARCH_PTX_OFFSET};
use serde::Serialize;

use crate::metal::{MetalKernelContract, METAL_UNIVERSAL_SLICE_CONTRACTS};

/// Pure-core ABI contract for one cryptographically admitted Blackwell PTX 8.8 `NFAT` v3 slice.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct PtxKernelContract {
    pub ptx_arch_id: u32,
    pub spirv_arch_id: u32,
    pub entry_name: &'static str,
    pub storage_buffers: usize,
    pub local_size: [u32; 3],
}

/// Build the complete 53-slice Blackwell PTX 8.8 contract list (`arch_id = 2006..=2058`)
/// directly from the canonical single-source 53-slice universal GPU table.
pub fn ptx_universal_53_contracts() -> Vec<PtxKernelContract> {
    METAL_UNIVERSAL_SLICE_CONTRACTS
        .iter()
        .map(|c: &MetalKernelContract| PtxKernelContract {
            ptx_arch_id: ptx_arch_id(c.spirv_arch_id),
            spirv_arch_id: c.spirv_arch_id,
            entry_name: c.entry_name,
            storage_buffers: c.storage_buffers,
            local_size: c.local_size,
        })
        .collect()
}

pub fn lookup_ptx_contract(ptx_id: u32) -> Option<PtxKernelContract> {
    if ptx_id < NFAT_ARCH_PTX_OFFSET {
        return None;
    }
    let spirv_id = ptx_id - NFAT_ARCH_PTX_OFFSET;
    METAL_UNIVERSAL_SLICE_CONTRACTS
        .iter()
        .find(|c| c.spirv_arch_id == spirv_id)
        .map(|c| PtxKernelContract {
            ptx_arch_id: ptx_id,
            spirv_arch_id: c.spirv_arch_id,
            entry_name: c.entry_name,
            storage_buffers: c.storage_buffers,
            local_size: c.local_size,
        })
}

/// Live NVIDIA Blackwell GPU silicon verification receipt returned when `--verify-ptx-bundle`
/// runs on a host with `libcuda.so.1` (e.g. `spark-e442` `NVIDIA GB10`).
#[derive(Clone, Debug, Serialize)]
pub struct BlackwellSiliconReceipt {
    pub cuda_driver_available: bool,
    pub device_name: String,
    pub compute_capability: String,
    pub ptx_modules_loaded: usize,
    pub swiglu_arch2013_max_abs_err: f32,
    pub q2_gemv_arch2035_max_abs_err: f32,
    pub batch16_q4_arch2048_max_abs_err: f32,
    pub coopmat_q4_arch2053_max_abs_err: f32,
}

#[cfg(target_os = "linux")]
#[allow(non_snake_case, non_camel_case_types)]
pub mod linux_cuda {
    use std::collections::BTreeMap;
    use std::ffi::{c_char, c_int, c_uint, c_void, CStr, CString};

    use super::{lookup_ptx_contract, BlackwellSiliconReceipt};

    type CUresult = c_int;
    type CUdevice = c_int;
    type CUcontext = *mut c_void;
    type CUmodule = *mut c_void;
    type CUfunction = *mut c_void;
    type CUstream = *mut c_void;
    type CUdeviceptr = u64;

    const CUDA_SUCCESS: CUresult = 0;
    const CU_DEVICE_ATTRIBUTE_COMPUTE_CAPABILITY_MAJOR: c_int = 75;
    const CU_DEVICE_ATTRIBUTE_COMPUTE_CAPABILITY_MINOR: c_int = 76;

    unsafe extern "C" {
        fn dlopen(filename: *const c_char, flag: c_int) -> *mut c_void;
        fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    }

    struct CudaApi {
        cuInit: unsafe extern "C" fn(c_uint) -> CUresult,
        cuDeviceGet: unsafe extern "C" fn(*mut CUdevice, c_int) -> CUresult,
        cuDeviceGetName: unsafe extern "C" fn(*mut c_char, c_int, CUdevice) -> CUresult,
        cuDeviceGetAttribute: unsafe extern "C" fn(*mut c_int, c_int, CUdevice) -> CUresult,
        cuCtxCreate_v2: unsafe extern "C" fn(*mut CUcontext, c_uint, CUdevice) -> CUresult,
        cuCtxDestroy_v2: unsafe extern "C" fn(CUcontext) -> CUresult,
        cuModuleLoadData: unsafe extern "C" fn(*mut CUmodule, *const c_void) -> CUresult,
        cuModuleUnload: unsafe extern "C" fn(CUmodule) -> CUresult,
        cuModuleGetFunction:
            unsafe extern "C" fn(*mut CUfunction, CUmodule, *const c_char) -> CUresult,
        cuMemAlloc_v2: unsafe extern "C" fn(*mut CUdeviceptr, usize) -> CUresult,
        cuMemFree_v2: unsafe extern "C" fn(CUdeviceptr) -> CUresult,
        cuMemcpyHtoD_v2: unsafe extern "C" fn(CUdeviceptr, *const c_void, usize) -> CUresult,
        cuMemcpyDtoH_v2: unsafe extern "C" fn(*mut c_void, CUdeviceptr, usize) -> CUresult,
        cuLaunchKernel: unsafe extern "C" fn(
            CUfunction,
            c_uint,
            c_uint,
            c_uint,
            c_uint,
            c_uint,
            c_uint,
            c_uint,
            CUstream,
            *mut *mut c_void,
            *mut *mut c_void,
        ) -> CUresult,
        cuCtxSynchronize: unsafe extern "C" fn() -> CUresult,
    }

    impl CudaApi {
        fn load() -> Option<Self> {
            let candidates = [
                c"/run/opengl-driver/lib/libcuda.so.1",
                c"libcuda.so.1",
                c"libcuda.so",
            ];
            let mut handle = std::ptr::null_mut();
            for cand in candidates {
                handle = unsafe { dlopen(cand.as_ptr(), 2) };
                if !handle.is_null() {
                    break;
                }
            }
            if handle.is_null() {
                return None;
            }
            macro_rules! sym {
                ($name:expr, $ty:ty) => {{
                    let p = unsafe { dlsym(handle, $name.as_ptr()) };
                    if p.is_null() {
                        return None;
                    }
                    unsafe { std::mem::transmute::<*mut c_void, $ty>(p) }
                }};
            }
            Some(Self {
                cuInit: sym!(c"cuInit", unsafe extern "C" fn(c_uint) -> CUresult),
                cuDeviceGet: sym!(c"cuDeviceGet", unsafe extern "C" fn(*mut CUdevice, c_int) -> CUresult),
                cuDeviceGetName: sym!(c"cuDeviceGetName", unsafe extern "C" fn(*mut c_char, c_int, CUdevice) -> CUresult),
                cuDeviceGetAttribute: sym!(c"cuDeviceGetAttribute", unsafe extern "C" fn(*mut c_int, c_int, CUdevice) -> CUresult),
                cuCtxCreate_v2: sym!(c"cuCtxCreate_v2", unsafe extern "C" fn(*mut CUcontext, c_uint, CUdevice) -> CUresult),
                cuCtxDestroy_v2: sym!(c"cuCtxDestroy_v2", unsafe extern "C" fn(CUcontext) -> CUresult),
                cuModuleLoadData: sym!(c"cuModuleLoadData", unsafe extern "C" fn(*mut CUmodule, *const c_void) -> CUresult),
                cuModuleUnload: sym!(c"cuModuleUnload", unsafe extern "C" fn(CUmodule) -> CUresult),
                cuModuleGetFunction: sym!(c"cuModuleGetFunction", unsafe extern "C" fn(*mut CUfunction, CUmodule, *const c_char) -> CUresult),
                cuMemAlloc_v2: sym!(c"cuMemAlloc_v2", unsafe extern "C" fn(*mut CUdeviceptr, usize) -> CUresult),
                cuMemFree_v2: sym!(c"cuMemFree_v2", unsafe extern "C" fn(CUdeviceptr) -> CUresult),
                cuMemcpyHtoD_v2: sym!(c"cuMemcpyHtoD_v2", unsafe extern "C" fn(CUdeviceptr, *const c_void, usize) -> CUresult),
                cuMemcpyDtoH_v2: sym!(c"cuMemcpyDtoH_v2", unsafe extern "C" fn(*mut c_void, CUdeviceptr, usize) -> CUresult),
                cuLaunchKernel: sym!(
                    c"cuLaunchKernel",
                    unsafe extern "C" fn(
                        CUfunction, c_uint, c_uint, c_uint, c_uint, c_uint, c_uint,
                        c_uint, CUstream, *mut *mut c_void, *mut *mut c_void
                    ) -> CUresult
                ),
                cuCtxSynchronize: sym!(c"cuCtxSynchronize", unsafe extern "C" fn() -> CUresult),
            })
        }
    }

    fn cu_ok(rc: CUresult, what: &str) -> Result<(), String> {
        if rc == CUDA_SUCCESS {
            Ok(())
        } else {
            Err(format!("CUDA driver {what} failed (CUresult={rc})"))
        }
    }

    fn pack_bf16_pair(a: f32, b: f32) -> u32 {
        let ha = (a.to_bits() >> 16) & 0xFFFF;
        let hb = (b.to_bits() >> 16) & 0xFFFF;
        ha | (hb << 16)
    }

    fn bf16_trunc(v: f32) -> f32 {
        f32::from_bits(v.to_bits() & 0xFFFF_0000)
    }

    /// Execute Lean-4.35/LMS-admitted Blackwell PTX 8.8 kernels live on physical NVIDIA GPU
    /// silicon via `libcuda.so.1`, checking exact parity against pure-Rust math references!
    pub fn run_blackwell_silicon_self_test(
        ptx_by_arch: &BTreeMap<u32, String>,
    ) -> Result<BlackwellSiliconReceipt, String> {
        let Some(api) = CudaApi::load() else {
            return Ok(BlackwellSiliconReceipt {
                cuda_driver_available: false,
                device_name: "unavailable (no libcuda.so.1)".to_string(),
                compute_capability: "none".to_string(),
                ptx_modules_loaded: 0,
                swiglu_arch2013_max_abs_err: 0.0,
                q2_gemv_arch2035_max_abs_err: 0.0,
                batch16_q4_arch2048_max_abs_err: 0.0,
                coopmat_q4_arch2053_max_abs_err: 0.0,
            });
        };

        cu_ok(unsafe { (api.cuInit)(0) }, "cuInit")?;
        let mut dev: CUdevice = 0;
        cu_ok(unsafe { (api.cuDeviceGet)(&mut dev, 0) }, "cuDeviceGet")?;
        let mut name_buf = [0 as c_char; 256];
        cu_ok(
            unsafe { (api.cuDeviceGetName)(name_buf.as_mut_ptr(), 256, dev) },
            "cuDeviceGetName",
        )?;
        let device_name = unsafe { CStr::from_ptr(name_buf.as_ptr()) }
            .to_string_lossy()
            .into_owned();
        let mut cc_maj: c_int = 0;
        let mut cc_min: c_int = 0;
        cu_ok(
            unsafe {
                (api.cuDeviceGetAttribute)(
                    &mut cc_maj,
                    CU_DEVICE_ATTRIBUTE_COMPUTE_CAPABILITY_MAJOR,
                    dev,
                )
            },
            "cuDeviceGetAttribute(MAJOR)",
        )?;
        cu_ok(
            unsafe {
                (api.cuDeviceGetAttribute)(
                    &mut cc_min,
                    CU_DEVICE_ATTRIBUTE_COMPUTE_CAPABILITY_MINOR,
                    dev,
                )
            },
            "cuDeviceGetAttribute(MINOR)",
        )?;
        let mut ctx: CUcontext = std::ptr::null_mut();
        cu_ok(unsafe { (api.cuCtxCreate_v2)(&mut ctx, 0, dev) }, "cuCtxCreate_v2")?;

        let result = (|| -> Result<BlackwellSiliconReceipt, String> {
            // Load ALL admitted PTX modules directly onto the GPU driver JIT!
            let mut loaded: BTreeMap<u32, (CUmodule, CUfunction)> = BTreeMap::new();
            for (&arch_id, ptx_src) in ptx_by_arch {
                let contract = lookup_ptx_contract(arch_id)
                    .ok_or_else(|| format!("unknown PTX arch_id={arch_id}"))?;
                let c_ptx = CString::new(ptx_src.as_str())
                    .map_err(|_| format!("PTX arch_id={arch_id} contains NUL"))?;
                let c_entry = CString::new(contract.entry_name)
                    .map_err(|_| "invalid entry name".to_string())?;
                let mut module: CUmodule = std::ptr::null_mut();
                cu_ok(
                    unsafe { (api.cuModuleLoadData)(&mut module, c_ptx.as_ptr().cast::<c_void>()) },
                    &format!("cuModuleLoadData(arch={arch_id} {})", contract.entry_name),
                )?;
                let mut func: CUfunction = std::ptr::null_mut();
                cu_ok(
                    unsafe { (api.cuModuleGetFunction)(&mut func, module, c_entry.as_ptr()) },
                    &format!("cuModuleGetFunction({})", contract.entry_name),
                )?;
                loaded.insert(arch_id, (module, func));
            }
            let ptx_modules_loaded = loaded.len();

            let alloc_upload = |bytes: &[u8]| -> Result<CUdeviceptr, String> {
                let mut d: CUdeviceptr = 0;
                cu_ok(unsafe { (api.cuMemAlloc_v2)(&mut d, bytes.len().max(16)) }, "cuMemAlloc")?;
                cu_ok(
                    unsafe { (api.cuMemcpyHtoD_v2)(d, bytes.as_ptr().cast::<c_void>(), bytes.len()) },
                    "cuMemcpyHtoD",
                )?;
                Ok(d)
            };
            let download = |d: CUdeviceptr, out: &mut [u8]| -> Result<(), String> {
                cu_ok(
                    unsafe { (api.cuMemcpyDtoH_v2)(out.as_mut_ptr().cast::<c_void>(), d, out.len()) },
                    "cuMemcpyDtoH",
                )
            };
            let launch = |arch_id: u32,
                          grid: [u32; 3],
                          mut bufs: Vec<CUdeviceptr>,
                          mut pc: [u32; 4]|
             -> Result<(), String> {
                let contract = lookup_ptx_contract(arch_id).ok_or("missing contract")?;
                let &(_, func) = loaded.get(&arch_id).ok_or("module not loaded")?;
                let mut block = contract.local_size;
                if let Some(src) = ptx_by_arch.get(&arch_id)
                    && let Some(line) = src.lines().find(|l| l.trim_start().starts_with(".reqntid "))
                {
                    let nums: Vec<u32> = line
                        .trim_start()
                        .trim_start_matches(".reqntid ")
                        .split(',')
                        .filter_map(|t| t.trim().parse::<u32>().ok())
                        .collect();
                    if nums.len() == 3 {
                        block = [nums[0], nums[1], nums[2]];
                    }
                }
                let mut params: Vec<*mut c_void> = Vec::with_capacity(bufs.len() + 4);
                for ptr in &mut bufs {
                    params.push((ptr as *mut CUdeviceptr).cast::<c_void>());
                }
                for w in &mut pc {
                    params.push((w as *mut u32).cast::<c_void>());
                }
                cu_ok(
                    unsafe {
                        (api.cuLaunchKernel)(
                            func,
                            grid[0],
                            grid[1],
                            grid[2],
                            block[0],
                            block[1],
                            block[2],
                            0,
                            std::ptr::null_mut(),
                            params.as_mut_ptr(),
                            std::ptr::null_mut(),
                        )
                    },
                    &format!("cuLaunchKernel(arch={arch_id})"),
                )?;
                cu_ok(unsafe { (api.cuCtxSynchronize)() }, "cuCtxSynchronize")
            };

            // Live GPU test 1: arch 2013 (noble_swiglu) on 1024 floats
            let swiglu_n = 1024usize;
            let gate: Vec<f32> = (0..swiglu_n).map(|i| ((i as f32) * 0.031).sin() * 2.0).collect();
            let up: Vec<f32> = (0..swiglu_n).map(|i| ((i as f32) * 0.017).cos() * 1.5).collect();
            let mut out_sw = vec![0.0_f32; swiglu_n];
            let d_g = alloc_upload(bytemuck_slice(&gate))?;
            let d_u = alloc_upload(bytemuck_slice(&up))?;
            let d_o = alloc_upload(bytemuck_slice(&out_sw))?;
            launch(2013, [(swiglu_n as u32).div_ceil(256), 1, 1], vec![d_g, d_u, d_o], [swiglu_n as u32, 0, 0, 0])?;
            download(d_o, bytemuck_slice_mut(&mut out_sw))?;
            unsafe {
                let _ = (api.cuMemFree_v2)(d_g);
                let _ = (api.cuMemFree_v2)(d_u);
                let _ = (api.cuMemFree_v2)(d_o);
            }
            let mut swiglu_err = 0.0_f32;
            for i in 0..swiglu_n {
                let exp = (gate[i] / (1.0 + (-gate[i]).exp())) * up[i];
                swiglu_err = swiglu_err.max((out_sw[i] - exp).abs());
            }
            if swiglu_err > 1e-4 {
                return Err(format!("Blackwell arch 2013 SwiGLU max_abs_err={swiglu_err} > 1e-4"));
            }

            // Live GPU test 2: arch 2035 (noble_q2_gemv_uvec4_bf16) N=16, K=128
            let n = 16usize;
            let k = 128usize;
            let x: Vec<f32> = (0..k).map(|i| ((i as f32) * 0.073).sin()).collect();
            let k_u32_q2 = k / 16;
            let k_groups = k / 64;
            let mut w_q2 = vec![0u32; n * k_u32_q2];
            let mut s_f32 = vec![0.0_f32; n * k_groups];
            let mut b_f32 = vec![0.0_f32; n * k_groups];
            for r in 0..n {
                for g in 0..k_groups {
                    s_f32[r * k_groups + g] = 0.04 + 0.01 * ((r + g) as f32);
                    b_f32[r * k_groups + g] = -0.1 + 0.02 * (r as f32);
                }
                for wi in 0..k_u32_q2 {
                    let mut word = 0u32;
                    for j in 0..16 {
                        word |= (((r * 3 + wi * 5 + j) & 3) as u32) << (j * 2);
                    }
                    w_q2[r * k_u32_q2 + wi] = word;
                }
            }
            let s_p: Vec<u32> = s_f32.chunks_exact(2).map(|c| pack_bf16_pair(c[0], c[1])).collect();
            let b_p: Vec<u32> = b_f32.chunks_exact(2).map(|c| pack_bf16_pair(c[0], c[1])).collect();
            let mut y_q2 = vec![0.0_f32; n];
            let d_x = alloc_upload(bytemuck_slice(&x))?;
            let d_wq2 = alloc_upload(bytemuck_u32(&w_q2))?;
            let d_s = alloc_upload(bytemuck_u32(&s_p))?;
            let d_b = alloc_upload(bytemuck_u32(&b_p))?;
            let d_y = alloc_upload(bytemuck_slice(&y_q2))?;
            launch(2035, [1, (n as u32).div_ceil(8), 1], vec![d_x, d_wq2, d_s, d_b, d_y], [n as u32, k as u32, 0, 0])?;
            download(d_y, bytemuck_slice_mut(&mut y_q2))?;
            unsafe {
                let _ = (api.cuMemFree_v2)(d_x);
                let _ = (api.cuMemFree_v2)(d_wq2);
                let _ = (api.cuMemFree_v2)(d_y);
            }
            let mut q2_err = 0.0_f32;
            for r in 0..n {
                let mut exp = 0.0_f32;
                for c in 0..k {
                    let code = (w_q2[r * k_u32_q2 + c / 16] >> ((c % 16) * 2)) & 3;
                    let sc = bf16_trunc(s_f32[r * k_groups + c / 64]);
                    let bi = bf16_trunc(b_f32[r * k_groups + c / 64]);
                    exp += x[c] * ((code as f32) * sc + bi);
                }
                q2_err = q2_err.max((y_q2[r] - exp).abs());
            }
            if q2_err > 1e-4 {
                return Err(format!("Blackwell arch 2035 Q2 GEMV max_abs_err={q2_err} > 1e-4"));
            }

            // Live GPU test 3: arch 2048 (noble_q4_gemm_batch16_uvec4_bf16) B=5, N=16, K=128
            let batch = 5usize;
            let k_u32_q4 = k / 8;
            let mut w_q4 = vec![0u32; n * k_u32_q4];
            for r in 0..n {
                for wi in 0..k_u32_q4 {
                    let mut word = 0u32;
                    for j in 0..8 {
                        word |= (((r * 7 + wi * 3 + j) & 15) as u32) << (j * 4);
                    }
                    w_q4[r * k_u32_q4 + wi] = word;
                }
            }
            let xb: Vec<f32> = (0..batch * k).map(|i| ((i as f32) * 0.051).cos()).collect();
            let mut yb = vec![0.0_f32; batch * n];
            let d_xb = alloc_upload(bytemuck_slice(&xb))?;
            let d_wq4 = alloc_upload(bytemuck_u32(&w_q4))?;
            let d_yb = alloc_upload(bytemuck_slice(&yb))?;
            launch(
                2048,
                [1, (n as u32).div_ceil(4), (batch as u32).div_ceil(16)],
                vec![d_xb, d_wq4, d_s, d_b, d_yb],
                [n as u32, k as u32, (batch as u32) << 1, 0],
            )?;
            download(d_yb, bytemuck_slice_mut(&mut yb))?;
            // Test 4: Wave 14 Blackwell 4-warp 64x64 Tensor-Core Q4->BF16 GEMM (arch 2053, mma.sync.aligned.m16n8k16)
            let mut yc = vec![0.0_f32; batch * n];
            let d_yc = alloc_upload(bytemuck_slice(&yc))?;
            launch(
                2053,
                [1, (n as u32).div_ceil(64), (batch as u32).div_ceil(64)],
                vec![d_xb, d_wq4, d_s, d_b, d_yc],
                [n as u32, k as u32, (batch as u32) << 1, 0],
            )?;
            download(d_yc, bytemuck_slice_mut(&mut yc))?;
            unsafe {
                let _ = (api.cuMemFree_v2)(d_yc);
                let _ = (api.cuMemFree_v2)(d_xb);
                let _ = (api.cuMemFree_v2)(d_wq4);
                let _ = (api.cuMemFree_v2)(d_yb);
                let _ = (api.cuMemFree_v2)(d_s);
                let _ = (api.cuMemFree_v2)(d_b);
            }
            let bf16_rn = |v: f32| -> f32 {
                let bits = v.to_bits();
                let lsb = (bits >> 16) & 1;
                let rounded = bits.wrapping_add(0x7FFF + lsb) & 0xFFFF_0000;
                f32::from_bits(rounded)
            };
            let mut b16_err = 0.0_f32;
            let mut tc_err = 0.0_f32;
            for t in 0..batch {
                for r in 0..n {
                    let mut exp = 0.0_f32;
                    let mut exp_bf16 = 0.0_f32;
                    for c in 0..k {
                        let nib = (w_q4[r * k_u32_q4 + c / 8] >> ((c % 8) * 4)) & 15;
                        let sc = bf16_trunc(s_f32[r * k_groups + c / 64]);
                        let bi = bf16_trunc(b_f32[r * k_groups + c / 64]);
                        let wv = (nib as f32) * sc + bi;
                        exp += xb[t * k + c] * wv;
                        exp_bf16 += bf16_rn(xb[t * k + c]) * bf16_rn(wv);
                    }
                    b16_err = b16_err.max((yb[t * n + r] - exp).abs());
                    tc_err = tc_err.max((yc[t * n + r] - exp_bf16).abs());
                }
            }
            // Test 4b: Full 64x64 multi-warp tile verification (N=64, B=64, K=128) on physical GB10!
            {
                let (n64, b64, k64) = (64usize, 64usize, 128usize);
                let kw64 = k64 / 8;
                let kg64 = k64 / 64;
                let mut w64 = vec![0u32; n64 * kw64];
                let mut s64_f = vec![0.0_f32; n64 * kg64];
                let mut b64_f = vec![0.0_f32; n64 * kg64];
                for r in 0..n64 {
                    for g in 0..kg64 {
                        s64_f[r * kg64 + g] = 0.0625 + ((r + g * 3) % 5) as f32 * 0.03125;
                        b64_f[r * kg64 + g] = -0.25 + ((r * 3 + g) % 4) as f32 * 0.125;
                    }
                    for wi in 0..kw64 {
                        let mut word = 0u32;
                        for j in 0..8 {
                            word |= (((r * 5 + wi * 7 + j * 3) & 15) as u32) << (j * 4);
                        }
                        w64[r * kw64 + wi] = word;
                    }
                }
                let mut s64_p = vec![0u32; (n64 * kg64) / 2];
                let mut b64_p = vec![0u32; (n64 * kg64) / 2];
                for i in 0..s64_p.len() {
                    s64_p[i] = pack_bf16_pair(s64_f[2 * i], s64_f[2 * i + 1]);
                    b64_p[i] = pack_bf16_pair(b64_f[2 * i], b64_f[2 * i + 1]);
                }
                let x64: Vec<f32> = (0..b64 * k64).map(|i| ((i as f32) * 0.037).sin()).collect();
                let mut y64 = vec![0.0_f32; b64 * n64];
                let d_x64 = alloc_upload(bytemuck_slice(&x64))?;
                let d_w64 = alloc_upload(bytemuck_u32(&w64))?;
                let d_s64 = alloc_upload(bytemuck_u32(&s64_p))?;
                let d_b64 = alloc_upload(bytemuck_u32(&b64_p))?;
                let d_y64 = alloc_upload(bytemuck_slice(&y64))?;
                launch(
                    2053,
                    [1, 1, 1],
                    vec![d_x64, d_w64, d_s64, d_b64, d_y64],
                    [n64 as u32, k64 as u32, (b64 as u32) << 1, 0],
                )?;
                download(d_y64, bytemuck_slice_mut(&mut y64))?;
                unsafe {
                    let _ = (api.cuMemFree_v2)(d_x64);
                    let _ = (api.cuMemFree_v2)(d_w64);
                    let _ = (api.cuMemFree_v2)(d_s64);
                    let _ = (api.cuMemFree_v2)(d_b64);
                    let _ = (api.cuMemFree_v2)(d_y64);
                }
                for t in 0..b64 {
                    for r in 0..n64 {
                        let mut exp_bf16 = 0.0_f32;
                        for c in 0..k64 {
                            let nib = (w64[r * kw64 + c / 8] >> ((c % 8) * 4)) & 15;
                            let sc = bf16_trunc(s64_f[r * kg64 + c / 64]);
                            let bi = bf16_trunc(b64_f[r * kg64 + c / 64]);
                            let wv = (nib as f32) * sc + bi;
                            exp_bf16 += bf16_rn(x64[t * k64 + c]) * bf16_rn(wv);
                        }
                        tc_err = tc_err.max((y64[t * n64 + r] - exp_bf16).abs());
                    }
                }
            }
            if b16_err > 1e-4 {
                return Err(format!("Blackwell arch 2048 Batch16 Q4 GEMM max_abs_err={b16_err} > 1e-4"));
            }
            if tc_err > 1e-3 {
                return Err(format!("Blackwell arch 2053 Tensor-Core Q4->BF16 GEMM max_abs_err={tc_err} > 1e-3"));
            }

            for (_, (m, _)) in loaded {
                unsafe {
                    let _ = (api.cuModuleUnload)(m);
                }
            }

            Ok(BlackwellSiliconReceipt {
                cuda_driver_available: true,
                device_name,
                compute_capability: format!("sm_{cc_maj}{cc_min}"),
                ptx_modules_loaded,
                swiglu_arch2013_max_abs_err: swiglu_err,
                q2_gemv_arch2035_max_abs_err: q2_err,
                batch16_q4_arch2048_max_abs_err: b16_err,
                coopmat_q4_arch2053_max_abs_err: tc_err,
            })
        })();

        unsafe {
            let _ = (api.cuCtxDestroy_v2)(ctx);
        }
        result
    }

    fn bytemuck_slice(s: &[f32]) -> &[u8] {
        // SAFETY: `f32` has no padding bytes and is POD.
        unsafe { std::slice::from_raw_parts(s.as_ptr().cast::<u8>(), std::mem::size_of_val(s)) }
    }
    fn bytemuck_slice_mut(s: &mut [f32]) -> &mut [u8] {
        // SAFETY: `f32` has no padding bytes and is POD.
        unsafe {
            std::slice::from_raw_parts_mut(s.as_mut_ptr().cast::<u8>(), std::mem::size_of_val(s))
        }
    }
    fn bytemuck_u32(s: &[u32]) -> &[u8] {
        // SAFETY: `u32` has no padding bytes and is POD.
        unsafe { std::slice::from_raw_parts(s.as_ptr().cast::<u8>(), std::mem::size_of_val(s)) }
    }
}

#[cfg(not(target_os = "linux"))]
pub mod linux_cuda {
    use std::collections::BTreeMap;
    use super::BlackwellSiliconReceipt;

    pub fn run_blackwell_silicon_self_test(
        _ptx_by_arch: &BTreeMap<u32, String>,
    ) -> Result<BlackwellSiliconReceipt, String> {
        Ok(BlackwellSiliconReceipt {
            cuda_driver_available: false,
            device_name: "non-linux host".to_string(),
            compute_capability: "none".to_string(),
            ptx_modules_loaded: 0,
            swiglu_arch2013_max_abs_err: 0.0,
            q2_gemv_arch2035_max_abs_err: 0.0,
            batch16_q4_arch2048_max_abs_err: 0.0,
            coopmat_q4_arch2053_max_abs_err: 0.0,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ptx_universal_71_slice_contract_invariants() {
        let contracts = ptx_universal_53_contracts();
        assert_eq!(contracts.len(), 71);
        let mut prev = 0u32;
        for c in contracts {
            assert!(c.ptx_arch_id >= NFAT_ARCH_PTX_OFFSET);
            assert_eq!(c.ptx_arch_id, ptx_arch_id(c.spirv_arch_id));
            assert!(c.ptx_arch_id > prev);
            prev = c.ptx_arch_id;
            assert_eq!(lookup_ptx_contract(c.ptx_arch_id), Some(c));
        }
        assert!(lookup_ptx_contract(1053).is_none());
        assert_eq!(
            lookup_ptx_contract(2035).map(|c| c.entry_name),
            Some("noble_q2_gemv_uvec4_bf16")
        );
    }
}
