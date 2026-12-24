// SPDX-License-Identifier: Apache-2.0

//! Minimal, zero-crate dual-silicon compute backend targeting:
//! 1. Apple M2 Ultra Borealis Vulkan 1.3 (`libvulkan.so.1` + 53-slice SPIR-V 1.5 NFAT v3), and
//! 2. NVIDIA Blackwell `sm_121a` (`libcuda.so.1` + 53-slice Lean/LMS-admitted PTX 8.8 NFAT v3).

use std::collections::{BTreeMap, HashMap};
use std::ffi::{c_char, c_int, c_uint, c_void, CStr, CString};
use std::ptr;
use std::sync::Mutex;

use crate::cuda_ptx::ptx_universal_53_contracts;

pub type VkResult = i32;
pub type VkBool32 = u32;
pub type VkFlags = u32;
pub type VkDeviceSize = u64;

pub type VkInstance = *mut c_void;
pub type VkPhysicalDevice = *mut c_void;
pub type VkDevice = *mut c_void;
pub type VkQueue = *mut c_void;
pub type VkCommandBuffer = *mut c_void;

pub type VkBuffer = u64;
pub type VkDeviceMemory = u64;
pub type VkShaderModule = u64;
pub type VkDescriptorSetLayout = u64;
pub type VkPipelineLayout = u64;
pub type VkPipeline = u64;
pub type VkDescriptorPool = u64;
pub type VkDescriptorSet = u64;
pub type VkCommandPool = u64;
pub type VkFence = u64;

const VK_SUCCESS: VkResult = 0;
const VK_API_VERSION_1_3: u32 = (1 << 22) | (3 << 12);
const VK_QUEUE_COMPUTE_BIT: VkFlags = 0x0000_0002;
const VK_BUFFER_USAGE_STORAGE_BUFFER_BIT: VkFlags = 0x0000_0020;
const VK_SHARING_MODE_EXCLUSIVE: u32 = 0;
const VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT: VkFlags = 0x0000_0001;
const VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT: VkFlags = 0x0000_0002;
const VK_MEMORY_PROPERTY_HOST_COHERENT_BIT: VkFlags = 0x0000_0004;
const VK_DESCRIPTOR_TYPE_STORAGE_BUFFER: u32 = 7;
const VK_BUFFER_USAGE_TRANSFER_SRC_BIT: VkFlags = 0x0000_0001;
const VK_BUFFER_USAGE_TRANSFER_DST_BIT: VkFlags = 0x0000_0002;
const VK_SHADER_STAGE_COMPUTE_BIT: VkFlags = 0x0000_0020;
const VK_PIPELINE_BIND_POINT_COMPUTE: u32 = 1;
const VK_COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER_BIT: VkFlags = 0x0000_0002;
const VK_COMMAND_BUFFER_LEVEL_PRIMARY: u32 = 0;
const VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT: VkFlags = 0x0000_0001;
const VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT: VkFlags = 0x0000_0800;
const VK_PIPELINE_STAGE_ALL_COMMANDS_BIT: VkFlags = 0x0001_0000;
const VK_ACCESS_SHADER_READ_BIT: VkFlags = 0x0000_0020;
const VK_ACCESS_SHADER_WRITE_BIT: VkFlags = 0x0000_0040;
const VK_ACCESS_MEMORY_READ_BIT: VkFlags = 0x0000_8000;
const VK_ACCESS_MEMORY_WRITE_BIT: VkFlags = 0x0001_0000;

#[repr(C)]
#[derive(Clone, Copy)]
struct VkBufferCopy {
    src_offset: VkDeviceSize,
    dst_offset: VkDeviceSize,
    size: VkDeviceSize,
}

#[repr(C)]
struct VkApplicationInfo {
    s_type: u32,
    p_next: *const c_void,
    p_application_name: *const c_char,
    application_version: u32,
    p_engine_name: *const c_char,
    engine_version: u32,
    api_version: u32,
}

#[repr(C)]
struct VkInstanceCreateInfo {
    s_type: u32,
    p_next: *const c_void,
    flags: VkFlags,
    p_application_info: *const VkApplicationInfo,
    enabled_layer_count: u32,
    pp_enabled_layer_names: *const *const c_char,
    enabled_extension_count: u32,
    pp_enabled_extension_names: *const *const c_char,
}

#[repr(C)]
struct VkPhysicalDeviceProperties {
    api_version: u32,
    driver_version: u32,
    vendor_id: u32,
    device_id: u32,
    device_type: u32,
    device_name: [c_char; 256],
    pipeline_cache_uuid: [u8; 16],
    _limits_and_sparse: [u8; 1024],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct VkExtent3D {
    width: u32,
    height: u32,
    depth: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct VkQueueFamilyProperties {
    queue_flags: VkFlags,
    queue_count: u32,
    timestamp_valid_bits: u32,
    min_image_transfer_granularity: VkExtent3D,
}

#[repr(C)]
struct VkPhysicalDeviceVulkanMemoryModelFeatures {
    s_type: u32,
    p_next: *mut c_void,
    vulkan_memory_model: VkBool32,
    vulkan_memory_model_device_scope: VkBool32,
    vulkan_memory_model_availability_visibility_chains: VkBool32,
}

#[repr(C)]
struct VkPhysicalDeviceShaderFloat16Int8Features {
    s_type: u32,
    p_next: *mut c_void,
    shader_float16: VkBool32,
    shader_int8: VkBool32,
}

#[repr(C)]
struct VkPhysicalDevice16BitStorageFeatures {
    s_type: u32,
    p_next: *mut c_void,
    storage_buffer_16bit_access: VkBool32,
    uniform_and_storage_buffer_16bit_access: VkBool32,
    storage_push_constant_16: VkBool32,
    storage_input_output_16: VkBool32,
}

#[repr(C)]
struct VkPhysicalDeviceCooperativeMatrixFeaturesKHR {
    s_type: u32,
    p_next: *mut c_void,
    cooperative_matrix: VkBool32,
    cooperative_matrix_robust_buffer_access: VkBool32,
}

#[repr(C)]
struct VkDeviceQueueCreateInfo {
    s_type: u32,
    p_next: *const c_void,
    flags: VkFlags,
    queue_family_index: u32,
    queue_count: u32,
    p_queue_priorities: *const f32,
}

#[repr(C)]
struct VkDeviceCreateInfo {
    s_type: u32,
    p_next: *const c_void,
    flags: VkFlags,
    queue_create_info_count: u32,
    p_queue_create_infos: *const VkDeviceQueueCreateInfo,
    enabled_layer_count: u32,
    pp_enabled_layer_names: *const *const c_char,
    enabled_extension_count: u32,
    pp_enabled_extension_names: *const *const c_char,
    p_enabled_features: *const c_void,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct VkMemoryType {
    property_flags: VkFlags,
    heap_index: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct VkMemoryHeap {
    size: VkDeviceSize,
    flags: VkFlags,
}

#[repr(C)]
struct VkPhysicalDeviceMemoryProperties {
    memory_type_count: u32,
    memory_types: [VkMemoryType; 32],
    memory_heap_count: u32,
    memory_heaps: [VkMemoryHeap; 16],
}

#[repr(C)]
struct VkBufferCreateInfo {
    s_type: u32,
    p_next: *const c_void,
    flags: VkFlags,
    size: VkDeviceSize,
    usage: VkFlags,
    sharing_mode: u32,
    queue_family_index_count: u32,
    p_queue_family_indices: *const u32,
}

#[repr(C)]
#[derive(Default)]
struct VkMemoryRequirements {
    size: VkDeviceSize,
    alignment: VkDeviceSize,
    memory_type_bits: u32,
}

#[repr(C)]
struct VkMemoryAllocateInfo {
    s_type: u32,
    p_next: *const c_void,
    allocation_size: VkDeviceSize,
    memory_type_index: u32,
}

#[repr(C)]
struct VkShaderModuleCreateInfo {
    s_type: u32,
    p_next: *const c_void,
    flags: VkFlags,
    code_size: usize,
    p_code: *const u32,
}

#[repr(C)]
struct VkDescriptorSetLayoutBinding {
    binding: u32,
    descriptor_type: u32,
    descriptor_count: u32,
    stage_flags: VkFlags,
    p_immutable_samplers: *const c_void,
}

#[repr(C)]
struct VkDescriptorSetLayoutCreateInfo {
    s_type: u32,
    p_next: *const c_void,
    flags: VkFlags,
    binding_count: u32,
    p_bindings: *const VkDescriptorSetLayoutBinding,
}

#[repr(C)]
struct VkPushConstantRange {
    stage_flags: VkFlags,
    offset: u32,
    size: u32,
}

#[repr(C)]
struct VkPipelineLayoutCreateInfo {
    s_type: u32,
    p_next: *const c_void,
    flags: VkFlags,
    set_layout_count: u32,
    p_set_layouts: *const VkDescriptorSetLayout,
    push_constant_range_count: u32,
    p_push_constant_ranges: *const VkPushConstantRange,
}

#[repr(C)]
struct VkPipelineShaderStageCreateInfo {
    s_type: u32,
    p_next: *const c_void,
    flags: VkFlags,
    stage: VkFlags,
    module: VkShaderModule,
    p_name: *const c_char,
    p_specialization_info: *const c_void,
}

#[repr(C)]
struct VkComputePipelineCreateInfo {
    s_type: u32,
    p_next: *const c_void,
    flags: VkFlags,
    stage: VkPipelineShaderStageCreateInfo,
    layout: VkPipelineLayout,
    base_pipeline_handle: VkPipeline,
    base_pipeline_index: i32,
}

#[repr(C)]
struct VkDescriptorPoolSize {
    ty: u32,
    descriptor_count: u32,
}

#[repr(C)]
struct VkDescriptorPoolCreateInfo {
    s_type: u32,
    p_next: *const c_void,
    flags: VkFlags,
    max_sets: u32,
    pool_size_count: u32,
    p_pool_sizes: *const VkDescriptorPoolSize,
}

#[repr(C)]
struct VkDescriptorSetAllocateInfo {
    s_type: u32,
    p_next: *const c_void,
    descriptor_pool: VkDescriptorPool,
    descriptor_set_count: u32,
    p_set_layouts: *const VkDescriptorSetLayout,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkDescriptorBufferInfo {
    pub buffer: VkBuffer,
    pub offset: VkDeviceSize,
    pub range: VkDeviceSize,
}

#[repr(C)]
struct VkWriteDescriptorSet {
    s_type: u32,
    p_next: *const c_void,
    dst_set: VkDescriptorSet,
    dst_binding: u32,
    dst_array_element: u32,
    descriptor_count: u32,
    descriptor_type: u32,
    p_image_info: *const c_void,
    p_buffer_info: *const VkDescriptorBufferInfo,
    p_texel_buffer_view: *const c_void,
}

#[repr(C)]
struct VkCommandPoolCreateInfo {
    s_type: u32,
    p_next: *const c_void,
    flags: VkFlags,
    queue_family_index: u32,
}

#[repr(C)]
struct VkCommandBufferAllocateInfo {
    s_type: u32,
    p_next: *const c_void,
    command_pool: VkCommandPool,
    level: u32,
    command_buffer_count: u32,
}

#[repr(C)]
struct VkCommandBufferBeginInfo {
    s_type: u32,
    p_next: *const c_void,
    flags: VkFlags,
    p_inheritance_info: *const c_void,
}

#[repr(C)]
struct VkMemoryBarrier {
    s_type: u32,
    p_next: *const c_void,
    src_access_mask: VkFlags,
    dst_access_mask: VkFlags,
}

#[repr(C)]
struct VkSubmitInfo {
    s_type: u32,
    p_next: *const c_void,
    wait_semaphore_count: u32,
    p_wait_semaphores: *const u64,
    p_wait_dst_stage_mask: *const VkFlags,
    command_buffer_count: u32,
    p_command_buffers: *const VkCommandBuffer,
    signal_semaphore_count: u32,
    p_signal_semaphores: *const u64,
}

#[repr(C)]
struct VkFenceCreateInfo {
    s_type: u32,
    p_next: *const c_void,
    flags: VkFlags,
}

struct VkFns {
    _lib: *mut c_void,
    create_instance: unsafe extern "C" fn(*const VkInstanceCreateInfo, *const c_void, *mut VkInstance) -> VkResult,
    enumerate_physical_devices: unsafe extern "C" fn(VkInstance, *mut u32, *mut VkPhysicalDevice) -> VkResult,
    get_physical_device_properties: unsafe extern "C" fn(VkPhysicalDevice, *mut VkPhysicalDeviceProperties),
    get_physical_device_queue_family_properties: unsafe extern "C" fn(VkPhysicalDevice, *mut u32, *mut VkQueueFamilyProperties),
    get_physical_device_memory_properties: unsafe extern "C" fn(VkPhysicalDevice, *mut VkPhysicalDeviceMemoryProperties),
    create_device: unsafe extern "C" fn(VkPhysicalDevice, *const VkDeviceCreateInfo, *const c_void, *mut VkDevice) -> VkResult,
    get_device_queue: unsafe extern "C" fn(VkDevice, u32, u32, *mut VkQueue),
    create_buffer: unsafe extern "C" fn(VkDevice, *const VkBufferCreateInfo, *const c_void, *mut VkBuffer) -> VkResult,
    get_buffer_memory_requirements: unsafe extern "C" fn(VkDevice, VkBuffer, *mut VkMemoryRequirements),
    allocate_memory: unsafe extern "C" fn(VkDevice, *const VkMemoryAllocateInfo, *const c_void, *mut VkDeviceMemory) -> VkResult,
    bind_buffer_memory: unsafe extern "C" fn(VkDevice, VkBuffer, VkDeviceMemory, VkDeviceSize) -> VkResult,
    map_memory: unsafe extern "C" fn(VkDevice, VkDeviceMemory, VkDeviceSize, VkDeviceSize, VkFlags, *mut *mut c_void) -> VkResult,
    create_shader_module: unsafe extern "C" fn(VkDevice, *const VkShaderModuleCreateInfo, *const c_void, *mut VkShaderModule) -> VkResult,
    destroy_shader_module: unsafe extern "C" fn(VkDevice, VkShaderModule, *const c_void),
    create_descriptor_set_layout: unsafe extern "C" fn(VkDevice, *const VkDescriptorSetLayoutCreateInfo, *const c_void, *mut VkDescriptorSetLayout) -> VkResult,
    create_pipeline_layout: unsafe extern "C" fn(VkDevice, *const VkPipelineLayoutCreateInfo, *const c_void, *mut VkPipelineLayout) -> VkResult,
    create_compute_pipelines: unsafe extern "C" fn(VkDevice, u64, u32, *const VkComputePipelineCreateInfo, *const c_void, *mut VkPipeline) -> VkResult,
    create_descriptor_pool: unsafe extern "C" fn(VkDevice, *const VkDescriptorPoolCreateInfo, *const c_void, *mut VkDescriptorPool) -> VkResult,
    allocate_descriptor_sets: unsafe extern "C" fn(VkDevice, *const VkDescriptorSetAllocateInfo, *mut VkDescriptorSet) -> VkResult,
    update_descriptor_sets: unsafe extern "C" fn(VkDevice, u32, *const VkWriteDescriptorSet, u32, *const c_void),
    create_command_pool: unsafe extern "C" fn(VkDevice, *const VkCommandPoolCreateInfo, *const c_void, *mut VkCommandPool) -> VkResult,
    allocate_command_buffers: unsafe extern "C" fn(VkDevice, *const VkCommandBufferAllocateInfo, *mut VkCommandBuffer) -> VkResult,
    reset_command_buffer: unsafe extern "C" fn(VkCommandBuffer, VkFlags) -> VkResult,
    begin_command_buffer: unsafe extern "C" fn(VkCommandBuffer, *const VkCommandBufferBeginInfo) -> VkResult,
    end_command_buffer: unsafe extern "C" fn(VkCommandBuffer) -> VkResult,
    cmd_bind_pipeline: unsafe extern "C" fn(VkCommandBuffer, u32, VkPipeline),
    cmd_bind_descriptor_sets: unsafe extern "C" fn(VkCommandBuffer, u32, VkPipelineLayout, u32, u32, *const VkDescriptorSet, u32, *const u32),
    cmd_push_constants: unsafe extern "C" fn(VkCommandBuffer, VkPipelineLayout, VkFlags, u32, u32, *const c_void),
    cmd_dispatch: unsafe extern "C" fn(VkCommandBuffer, u32, u32, u32),
    cmd_copy_buffer: unsafe extern "C" fn(VkCommandBuffer, VkBuffer, VkBuffer, u32, *const VkBufferCopy),
    cmd_pipeline_barrier: unsafe extern "C" fn(VkCommandBuffer, VkFlags, VkFlags, VkFlags, u32, *const VkMemoryBarrier, u32, *const c_void, u32, *const c_void),
    create_fence: unsafe extern "C" fn(VkDevice, *const VkFenceCreateInfo, *const c_void, *mut VkFence) -> VkResult,
    reset_fences: unsafe extern "C" fn(VkDevice, u32, *const VkFence) -> VkResult,
    queue_submit: unsafe extern "C" fn(VkQueue, u32, *const VkSubmitInfo, VkFence) -> VkResult,
    wait_for_fences: unsafe extern "C" fn(VkDevice, u32, *const VkFence, VkBool32, u64) -> VkResult,
}

unsafe fn load_sym<T>(lib: *mut c_void, name: &[u8]) -> Result<T, String> {
    let ptr = unsafe { libc::dlsym(lib, name.as_ptr().cast()) };
    if ptr.is_null() {
        return Err(format!(
            "dlsym({}) failed",
            String::from_utf8_lossy(&name[..name.len().saturating_sub(1)])
        ));
    }
    Ok(unsafe { std::mem::transmute_copy(&ptr) })
}

pub struct GpuBuffer {
    pub buffer: VkBuffer,
    _memory: VkDeviceMemory,
    _size: u64,
    pub mapped: *mut u8,
}

pub struct ComputePipeline {
    pub set_layout: VkDescriptorSetLayout,
    pub layout: VkPipelineLayout,
    pub pipeline: VkPipeline,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GpuBackendKind {
    Auto,
    Vulkan,
    CudaPtx,
}

impl GpuBackendKind {
    pub fn parse(s: &str) -> Result<Self, String> {
        match s {
            "auto" => Ok(Self::Auto),
            "vulkan" | "spirv" => Ok(Self::Vulkan),
            "cuda" | "cuda-ptx" | "ptx" => Ok(Self::CudaPtx),
            other => Err(format!(
                "unknown --backend `{other}` (expected auto, vulkan, or cuda-ptx)"
            )),
        }
    }
}

struct VkState {
    fns: VkFns,
    _instance: VkInstance,
    device: VkDevice,
    queue: VkQueue,
    mem_props: VkPhysicalDeviceMemoryProperties,
    _cmd_pool: VkCommandPool,
    cmd_buf: VkCommandBuffer,
    fence: VkFence,
}

const CUDA_SUCCESS: c_int = 0;
const CU_MEM_ATTACH_GLOBAL: c_uint = 1;
const CU_STREAM_NON_BLOCKING: c_uint = 1;
const CU_DEVICE_ATTRIBUTE_COMPUTE_CAPABILITY_MAJOR: c_int = 75;
const CU_DEVICE_ATTRIBUTE_COMPUTE_CAPABILITY_MINOR: c_int = 76;

#[repr(C)]
struct CudaKernelNodeParams {
    func: *mut c_void,
    grid_dim_x: c_uint,
    grid_dim_y: c_uint,
    grid_dim_z: c_uint,
    block_dim_x: c_uint,
    block_dim_y: c_uint,
    block_dim_z: c_uint,
    shared_mem_bytes: c_uint,
    kernel_params: *mut *mut c_void,
    extra: *mut *mut c_void,
}

struct CudaGraphApi {
    cu_graph_create: unsafe extern "C" fn(*mut *mut c_void, c_uint) -> c_int,
    cu_graph_add_kernel_node: unsafe extern "C" fn(
        *mut *mut c_void,
        *mut c_void,
        *const *mut c_void,
        usize,
        *const CudaKernelNodeParams,
    ) -> c_int,
    cu_graph_instantiate_with_flags:
        unsafe extern "C" fn(*mut *mut c_void, *mut c_void, u64) -> c_int,
    cu_graph_exec_kernel_node_set_params:
        unsafe extern "C" fn(*mut c_void, *mut c_void, *const CudaKernelNodeParams) -> c_int,
    cu_graph_launch: unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int,
    cu_graph_destroy: unsafe extern "C" fn(*mut c_void) -> c_int,
    cu_graph_exec_destroy: unsafe extern "C" fn(*mut c_void) -> c_int,
}

#[derive(Clone, Copy)]
struct CudaRecordedDispatch {
    pipe_id: u64,
    set_id: u64,
    func: *mut c_void,
    grid: [u32; 3],
    block: [u32; 3],
    ptrs: [u64; 12],
    n_ptrs: usize,
    pc: [u32; 4],
}

struct CudaGraphNodeMeta {
    pipe_id: u64,
    set_id: u64,
    grid: [u32; 3],
    node: *mut c_void,
    last_pc: [u32; 4],
}

struct CudaCachedGraph {
    struct_hash: u64,
    graph: *mut c_void,
    exec: *mut c_void,
    nodes: Vec<CudaGraphNodeMeta>,
}

struct CudaDriverApi {
    _lib: *mut c_void,
    cu_init: unsafe extern "C" fn(c_uint) -> c_int,
    cu_device_get: unsafe extern "C" fn(*mut c_int, c_int) -> c_int,
    cu_device_get_name: unsafe extern "C" fn(*mut c_char, c_int, c_int) -> c_int,
    cu_device_get_attribute: unsafe extern "C" fn(*mut c_int, c_int, c_int) -> c_int,
    cu_ctx_create: unsafe extern "C" fn(*mut *mut c_void, c_uint, c_int) -> c_int,
    cu_ctx_set_current: unsafe extern "C" fn(*mut c_void) -> c_int,
    cu_stream_create: unsafe extern "C" fn(*mut *mut c_void, c_uint) -> c_int,
    cu_mem_alloc_managed: unsafe extern "C" fn(*mut u64, usize, c_uint) -> c_int,
    cu_mem_alloc: unsafe extern "C" fn(*mut u64, usize) -> c_int,
    cu_mem_free: unsafe extern "C" fn(u64) -> c_int,
    cu_memcpy_htod: unsafe extern "C" fn(u64, *const c_void, usize) -> c_int,
    cu_memcpy_dtoh: unsafe extern "C" fn(*mut c_void, u64, usize) -> c_int,
    cu_mem_prefetch_async: Option<unsafe extern "C" fn(u64, usize, c_int, *mut c_void) -> c_int>,
    cu_module_load_data: unsafe extern "C" fn(*mut *mut c_void, *const c_void) -> c_int,
    cu_module_get_function: unsafe extern "C" fn(*mut *mut c_void, *mut c_void, *const c_char) -> c_int,
    cu_launch_kernel: unsafe extern "C" fn(
        *mut c_void,
        c_uint,
        c_uint,
        c_uint,
        c_uint,
        c_uint,
        c_uint,
        c_uint,
        *mut c_void,
        *mut *mut c_void,
        *mut *mut c_void,
    ) -> c_int,
    cu_stream_synchronize: unsafe extern "C" fn(*mut c_void) -> c_int,
    graph: Option<CudaGraphApi>,
}

#[derive(Clone, Copy)]
struct CudaPipelineEntry {
    _module: *mut c_void,
    func: *mut c_void,
    local_size: [u32; 3],
}

#[derive(Clone, Copy)]
struct CudaDescriptorSet {
    ptrs: [u64; 12],
    len: usize,
}

struct CudaPtxState {
    api: CudaDriverApi,
    device: c_int,
    ctx: *mut c_void,
    stream: *mut c_void,
    use_cuda_graph: bool,
    ptx_by_entry: HashMap<String, (String, [u32; 3])>,
    pipelines: Mutex<Vec<CudaPipelineEntry>>,
    sets: Mutex<Vec<CudaDescriptorSet>>,
    recorded: Mutex<Vec<CudaRecordedDispatch>>,
    graph_cache: Mutex<Vec<CudaCachedGraph>>,
    last_err: Mutex<Option<String>>,
}

impl CudaPtxState {
    fn new(ptx_by_arch: &BTreeMap<u32, String>) -> Result<(Self, String), String> {
        if ptx_by_arch.is_empty() {
            return Err(
                "FAIL-CLOSED: cannot start CUDA PTX backend without Lean/LMS-admitted PTX 8.8 NFAT v3 slices"
                    .into(),
            );
        }
        let mut lib = ptr::null_mut();
        for candidate in ["libcuda.so.1", "/run/opengl-driver/lib/libcuda.so.1"] {
            if let Ok(c_name) = CString::new(candidate) {
                lib = unsafe { libc::dlopen(c_name.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
                if !lib.is_null() {
                    break;
                }
            }
        }
        if lib.is_null() {
            return Err("dlopen(libcuda.so.1) failed".into());
        }
        let prefetch_sym = unsafe { libc::dlsym(lib, c"cuMemPrefetchAsync".as_ptr()) };
        let cu_mem_prefetch_async = if prefetch_sym.is_null() {
            None
        } else {
            Some(unsafe {
                std::mem::transmute::<
                    *mut c_void,
                    unsafe extern "C" fn(u64, usize, c_int, *mut c_void) -> c_int,
                >(prefetch_sym)
            })
        };
        let graph = unsafe {
            let load_graph = || -> Result<CudaGraphApi, String> {
                Ok(CudaGraphApi {
                    cu_graph_create: load_sym(lib, b"cuGraphCreate\0")?,
                    cu_graph_add_kernel_node: load_sym(lib, b"cuGraphAddKernelNode\0")?,
                    cu_graph_instantiate_with_flags: load_sym(
                        lib,
                        b"cuGraphInstantiateWithFlags\0",
                    )?,
                    cu_graph_exec_kernel_node_set_params: load_sym(
                        lib,
                        b"cuGraphExecKernelNodeSetParams\0",
                    )?,
                    cu_graph_launch: load_sym(lib, b"cuGraphLaunch\0")?,
                    cu_graph_destroy: load_sym(lib, b"cuGraphDestroy\0")?,
                    cu_graph_exec_destroy: load_sym(lib, b"cuGraphExecDestroy\0")?,
                })
            };
            load_graph().ok()
        };
        let use_cuda_graph = graph.is_some() && std::env::var("NOBLE_CUDA_GRAPH").as_deref() != Ok("0");
        let api = unsafe {
            CudaDriverApi {
                _lib: lib,
                cu_init: load_sym(lib, b"cuInit\0")?,
                cu_device_get: load_sym(lib, b"cuDeviceGet\0")?,
                cu_device_get_name: load_sym(lib, b"cuDeviceGetName\0")?,
                cu_device_get_attribute: load_sym(lib, b"cuDeviceGetAttribute\0")?,
                cu_ctx_create: load_sym(lib, b"cuCtxCreate_v2\0")?,
                cu_ctx_set_current: load_sym(lib, b"cuCtxSetCurrent\0")?,
                cu_stream_create: load_sym(lib, b"cuStreamCreate\0")?,
                cu_mem_alloc_managed: load_sym(lib, b"cuMemAllocManaged\0")?,
                cu_mem_alloc: load_sym(lib, b"cuMemAlloc_v2\0")?,
                cu_mem_free: load_sym(lib, b"cuMemFree_v2\0")?,
                cu_memcpy_htod: load_sym(lib, b"cuMemcpyHtoD_v2\0")?,
                cu_memcpy_dtoh: load_sym(lib, b"cuMemcpyDtoH_v2\0")?,
                cu_mem_prefetch_async,
                cu_module_load_data: load_sym(lib, b"cuModuleLoadData\0")?,
                cu_module_get_function: load_sym(lib, b"cuModuleGetFunction\0")?,
                cu_launch_kernel: load_sym(lib, b"cuLaunchKernel\0")?,
                cu_stream_synchronize: load_sym(lib, b"cuStreamSynchronize\0")?,
                graph,
            }
        };

        let cu_ok = |rc: c_int, what: &str| -> Result<(), String> {
            if rc == CUDA_SUCCESS {
                Ok(())
            } else {
                Err(format!("CUDA {what} failed (CUresult={rc})"))
            }
        };
        cu_ok(unsafe { (api.cu_init)(0) }, "cuInit")?;
        let mut device: c_int = 0;
        cu_ok(unsafe { (api.cu_device_get)(&mut device, 0) }, "cuDeviceGet")?;
        let mut name_buf = [0 as c_char; 256];
        cu_ok(
            unsafe { (api.cu_device_get_name)(name_buf.as_mut_ptr(), 256, device) },
            "cuDeviceGetName",
        )?;
        let raw_name = unsafe { CStr::from_ptr(name_buf.as_ptr()) }
            .to_string_lossy()
            .into_owned();
        let mut maj: c_int = 0;
        let mut min: c_int = 0;
        let _ = unsafe {
            (api.cu_device_get_attribute)(&mut maj, CU_DEVICE_ATTRIBUTE_COMPUTE_CAPABILITY_MAJOR, device)
        };
        let _ = unsafe {
            (api.cu_device_get_attribute)(&mut min, CU_DEVICE_ATTRIBUTE_COMPUTE_CAPABILITY_MINOR, device)
        };
        let device_name = format!("{raw_name} (sm_{maj}{min} Noble PTX 8.8)");

        let mut ctx: *mut c_void = ptr::null_mut();
        cu_ok(unsafe { (api.cu_ctx_create)(&mut ctx, 0, device) }, "cuCtxCreate_v2")?;
        let mut stream: *mut c_void = ptr::null_mut();
        cu_ok(
            unsafe { (api.cu_stream_create)(&mut stream, CU_STREAM_NON_BLOCKING) },
            "cuStreamCreate",
        )?;

        let mut ptx_by_entry = HashMap::with_capacity(ptx_by_arch.len());
        for contract in ptx_universal_53_contracts() {
            if let Some(src) = ptx_by_arch.get(&contract.ptx_arch_id) {
                // Fail-closed cross-check: prefer the PTX `.reqntid X, Y, Z` directive emitted by
                // NSSA-GPU so host launch geometry can never disagree with Lean-verified shader IR.
                let mut local_size = contract.local_size;
                if let Some(line) = src.lines().find(|l| l.trim_start().starts_with(".reqntid ")) {
                    let nums: Vec<u32> = line
                        .trim_start()
                        .trim_start_matches(".reqntid ")
                        .split(',')
                        .filter_map(|t| t.trim().parse::<u32>().ok())
                        .collect();
                    if nums.len() == 3 {
                        local_size = [nums[0], nums[1], nums[2]];
                    }
                }
                ptx_by_entry.insert(contract.entry_name.to_string(), (src.clone(), local_size));
            }
        }
        Ok((
            Self {
                api,
                device,
                ctx,
                stream,
                use_cuda_graph,
                ptx_by_entry,
                pipelines: Mutex::new(Vec::new()),
                sets: Mutex::new(Vec::new()),
                recorded: Mutex::new(Vec::with_capacity(2048)),
                graph_cache: Mutex::new(Vec::with_capacity(8)),
                last_err: Mutex::new(None),
            },
            device_name,
        ))
    }

    fn bind_ctx(&self) -> Result<(), String> {
        let rc = unsafe { (self.api.cu_ctx_set_current)(self.ctx) };
        if rc != CUDA_SUCCESS {
            return Err(format!("cuCtxSetCurrent failed (CUresult={rc})"));
        }
        Ok(())
    }

    fn launch_one_direct(&self, rec: &CudaRecordedDispatch) -> Result<(), String> {
        let mut ptrs = rec.ptrs;
        let mut pc_local = rec.pc;
        let mut params: [*mut c_void; 16] = [ptr::null_mut(); 16];
        for i in 0..rec.n_ptrs {
            params[i] = (&mut ptrs[i] as *mut u64).cast::<c_void>();
        }
        for i in 0..4 {
            params[rec.n_ptrs + i] = (&mut pc_local[i] as *mut u32).cast::<c_void>();
        }
        let rc = unsafe {
            (self.api.cu_launch_kernel)(
                rec.func,
                rec.grid[0],
                rec.grid[1],
                rec.grid[2],
                rec.block[0],
                rec.block[1],
                rec.block[2],
                0,
                self.stream,
                params.as_mut_ptr(),
                ptr::null_mut(),
            )
        };
        if rc != CUDA_SUCCESS {
            return Err(format!(
                "cuLaunchKernel(pipe={}, grid={:?}, block={:?}) failed (CUresult={rc})",
                rec.pipe_id, rec.grid, rec.block
            ));
        }
        Ok(())
    }

    fn submit_recorded_graph(&self, recorded: &[CudaRecordedDispatch]) -> Result<(), String> {
        const MAX_CACHED_GRAPHS: usize = 8;
        let Some(ref gapi) = self.api.graph else {
            for rec in recorded {
                self.launch_one_direct(rec)?;
            }
            return Ok(());
        };
        if recorded.len() < 8 {
            for rec in recorded {
                self.launch_one_direct(rec)?;
            }
            return Ok(());
        }
        // FNV-1a structural fingerprint over (pipe_id, set_id, grid)
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for rec in recorded {
            for v in [
                rec.pipe_id,
                rec.set_id,
                u64::from(rec.grid[0]),
                u64::from(rec.grid[1]),
                u64::from(rec.grid[2]),
            ] {
                h ^= v;
                h = h.wrapping_mul(0x0000_0100_0000_01b3);
            }
        }
        let mut cache = self.graph_cache.lock().map_err(|_| "cuda graph cache lock")?;
        if let Some(pos) = cache.iter().position(|entry| {
            entry.struct_hash == h
                && entry.nodes.len() == recorded.len()
                && entry.nodes.iter().zip(recorded.iter()).all(|(n, r)| {
                    n.pipe_id == r.pipe_id && n.set_id == r.set_id && n.grid == r.grid
                })
        }) {
            let entry = &mut cache[pos];
            for (node_meta, rec) in entry.nodes.iter_mut().zip(recorded.iter()) {
                if node_meta.last_pc == rec.pc {
                    continue;
                }
                let mut ptrs = rec.ptrs;
                let mut pc_local = rec.pc;
                let mut params: [*mut c_void; 16] = [ptr::null_mut(); 16];
                for i in 0..rec.n_ptrs {
                    params[i] = (&mut ptrs[i] as *mut u64).cast::<c_void>();
                }
                for i in 0..4 {
                    params[rec.n_ptrs + i] = (&mut pc_local[i] as *mut u32).cast::<c_void>();
                }
                let kparams = CudaKernelNodeParams {
                    func: rec.func,
                    grid_dim_x: rec.grid[0],
                    grid_dim_y: rec.grid[1],
                    grid_dim_z: rec.grid[2],
                    block_dim_x: rec.block[0],
                    block_dim_y: rec.block[1],
                    block_dim_z: rec.block[2],
                    shared_mem_bytes: 0,
                    kernel_params: params.as_mut_ptr(),
                    extra: ptr::null_mut(),
                };
                let rc = unsafe {
                    (gapi.cu_graph_exec_kernel_node_set_params)(
                        entry.exec,
                        node_meta.node,
                        &kparams,
                    )
                };
                if rc != CUDA_SUCCESS {
                    return Err(format!("cuGraphExecKernelNodeSetParams failed (CUresult={rc})"));
                }
                node_meta.last_pc = rec.pc;
            }
            let rc = unsafe { (gapi.cu_graph_launch)(entry.exec, self.stream) };
            if rc != CUDA_SUCCESS {
                return Err(format!("cuGraphLaunch(cached) failed (CUresult={rc})"));
            }
            return Ok(());
        }

        // Cache miss: build & instantiate linear CUDA Graph once for this dispatch shape.
        let mut graph: *mut c_void = ptr::null_mut();
        let rc = unsafe { (gapi.cu_graph_create)(&mut graph, 0) };
        if rc != CUDA_SUCCESS {
            return Err(format!("cuGraphCreate failed (CUresult={rc})"));
        }
        let mut nodes = Vec::with_capacity(recorded.len());
        let mut prev_node: *mut c_void = ptr::null_mut();
        for rec in recorded {
            let mut ptrs = rec.ptrs;
            let mut pc_local = rec.pc;
            let mut params: [*mut c_void; 16] = [ptr::null_mut(); 16];
            for i in 0..rec.n_ptrs {
                params[i] = (&mut ptrs[i] as *mut u64).cast::<c_void>();
            }
            for i in 0..4 {
                params[rec.n_ptrs + i] = (&mut pc_local[i] as *mut u32).cast::<c_void>();
            }
            let kparams = CudaKernelNodeParams {
                func: rec.func,
                grid_dim_x: rec.grid[0],
                grid_dim_y: rec.grid[1],
                grid_dim_z: rec.grid[2],
                block_dim_x: rec.block[0],
                block_dim_y: rec.block[1],
                block_dim_z: rec.block[2],
                shared_mem_bytes: 0,
                kernel_params: params.as_mut_ptr(),
                extra: ptr::null_mut(),
            };
            let mut node: *mut c_void = ptr::null_mut();
            let dep_ptr = if prev_node.is_null() {
                ptr::null()
            } else {
                &prev_node as *const *mut c_void
            };
            let n_deps = usize::from(!prev_node.is_null());
            let rc = unsafe {
                (gapi.cu_graph_add_kernel_node)(&mut node, graph, dep_ptr, n_deps, &kparams)
            };
            if rc != CUDA_SUCCESS {
                let _ = unsafe { (gapi.cu_graph_destroy)(graph) };
                return Err(format!("cuGraphAddKernelNode failed (CUresult={rc})"));
            }
            nodes.push(CudaGraphNodeMeta {
                pipe_id: rec.pipe_id,
                set_id: rec.set_id,
                grid: rec.grid,
                node,
                last_pc: rec.pc,
            });
            prev_node = node;
        }
        let mut exec: *mut c_void = ptr::null_mut();
        let rc = unsafe { (gapi.cu_graph_instantiate_with_flags)(&mut exec, graph, 0) };
        if rc != CUDA_SUCCESS {
            let _ = unsafe { (gapi.cu_graph_destroy)(graph) };
            return Err(format!("cuGraphInstantiateWithFlags failed (CUresult={rc})"));
        }
        let rc = unsafe { (gapi.cu_graph_launch)(exec, self.stream) };
        if rc != CUDA_SUCCESS {
            let _ = unsafe { (gapi.cu_graph_exec_destroy)(exec) };
            let _ = unsafe { (gapi.cu_graph_destroy)(graph) };
            return Err(format!("cuGraphLaunch(new) failed (CUresult={rc})"));
        }
        if cache.len() >= MAX_CACHED_GRAPHS {
            let evicted = cache.remove(0);
            let _ = unsafe { (gapi.cu_graph_exec_destroy)(evicted.exec) };
            let _ = unsafe { (gapi.cu_graph_destroy)(evicted.graph) };
        }
        cache.push(CudaCachedGraph {
            struct_hash: h,
            graph,
            exec,
            nodes,
        });
        Ok(())
    }
}

enum GpuBackend {
    Vulkan(Box<VkState>),
    CudaPtx(Box<CudaPtxState>),
}

pub struct VulkanContext {
    backend: GpuBackend,
    pub device_name: String,
    pub coopmat_enabled: bool,
}

// SAFETY: VulkanContext is protected behind a Mutex inside the serving engine (single serialized GPU queue).
unsafe impl Send for VulkanContext {}

impl VulkanContext {
    pub fn new_with_backend(
        kind: GpuBackendKind,
        ptx_by_arch: &BTreeMap<u32, String>,
    ) -> Result<Self, String> {
        match kind {
            GpuBackendKind::Vulkan => Self::new_vulkan(),
            GpuBackendKind::CudaPtx => {
                let (cu, device_name) = CudaPtxState::new(ptx_by_arch)?;
                Ok(Self {
                    backend: GpuBackend::CudaPtx(Box::new(cu)),
                    device_name,
                    coopmat_enabled: true,
                })
            }
            GpuBackendKind::Auto => match Self::new_vulkan() {
                Ok(vk) => Ok(vk),
                Err(vk_err) => {
                    if !ptx_by_arch.is_empty() {
                        match CudaPtxState::new(ptx_by_arch) {
                            Ok((cu, device_name)) => Ok(Self {
                                backend: GpuBackend::CudaPtx(Box::new(cu)),
                                device_name,
                                coopmat_enabled: true,
                            }),
                            Err(cu_err) => Err(format!(
                                "auto backend failed: Vulkan=({vk_err}); CUDA-PTX=({cu_err})"
                            )),
                        }
                    } else {
                        Err(vk_err)
                    }
                }
            },
        }
    }

    pub fn backend_name(&self) -> &'static str {
        match self.backend {
            GpuBackend::Vulkan(_) => "vulkan-spirv15",
            GpuBackend::CudaPtx(_) => "cuda-ptx88-sm121a",
        }
    }

    pub fn is_cuda_ptx(&self) -> bool {
        matches!(self.backend, GpuBackend::CudaPtx(_))
    }

    pub fn prefetch_buffer_to_gpu(&self, buf: &GpuBuffer) {
        if let GpuBackend::CudaPtx(ref cu) = self.backend
            && cu.bind_ctx().is_ok()
            && let Some(prefetch) = cu.api.cu_mem_prefetch_async
            && buf._size > 0
        {
            let _ = unsafe { prefetch(buf.buffer, buf._size as usize, cu.device, cu.stream) };
            let _ = unsafe { (cu.api.cu_stream_synchronize)(cu.stream) };
        }
    }

    /// Migrate a read-only GPU buffer (weights / scales / biases / absorbed MLA matrices) from
    /// managed host+device staging memory onto pure Blackwell device memory (`cuMemAlloc_v2`) so
    /// every GEMV/GEMM load hits native device TLBs at full LPDDR5X bandwidth! No-op on Vulkan.
    pub fn migrate_readonly_to_device(&self, buf: &mut GpuBuffer) -> Result<(), String> {
        if let GpuBackend::CudaPtx(ref cu) = self.backend {
            if buf._size == 0 || buf.mapped.is_null() {
                return Ok(());
            }
            cu.bind_ctx()?;
            let sz = buf._size.max(16) as usize;
            let mut dev_ptr: u64 = 0;
            let rc = unsafe { (cu.api.cu_mem_alloc)(&mut dev_ptr, sz) };
            if rc != CUDA_SUCCESS {
                return Err(format!("cuMemAlloc_v2({sz}) failed (CUresult={rc})"));
            }
            let rc = unsafe {
                (cu.api.cu_memcpy_htod)(dev_ptr, buf.mapped.cast::<c_void>(), buf._size as usize)
            };
            if rc != CUDA_SUCCESS {
                let _ = unsafe { (cu.api.cu_mem_free)(dev_ptr) };
                return Err(format!("cuMemcpyHtoD_v2({sz}) failed (CUresult={rc})"));
            }
            let old_ptr = buf.buffer;
            let _ = unsafe { (cu.api.cu_mem_free)(old_ptr) };
            buf.buffer = dev_ptr;
            buf._memory = dev_ptr;
            buf.mapped = ptr::null_mut();
        }
        Ok(())
    }

    /// Read `dst.len()` bytes from `buf` at `offset` (coherent volatile load on Vulkan, `cuMemcpyDtoH_v2`
    /// on pure-device CUDA PTX buffers).
    pub fn read_buf_bytes(&self, buf: &GpuBuffer, offset: usize, dst: &mut [u8]) {
        if dst.is_empty() {
            return;
        }
        if !buf.mapped.is_null() {
            // SAFETY: caller guarantees `offset + dst.len() <= buf._size` on mapped coherent buffer.
            unsafe {
                ptr::copy_nonoverlapping(buf.mapped.add(offset), dst.as_mut_ptr(), dst.len());
            }
            return;
        }
        if let GpuBackend::CudaPtx(ref cu) = self.backend
            && cu.bind_ctx().is_ok()
        {
            let _ = unsafe {
                (cu.api.cu_memcpy_dtoh)(
                    dst.as_mut_ptr().cast::<c_void>(),
                    buf.buffer.wrapping_add(offset as u64),
                    dst.len(),
                )
            };
        }
    }

    /// Write `src` bytes into `buf` at `offset` (coherent store on Vulkan, `cuMemcpyHtoD_v2`
    /// on pure-device CUDA PTX buffers).
    pub fn write_buf_bytes(&self, buf: &GpuBuffer, offset: usize, src: &[u8]) {
        if src.is_empty() {
            return;
        }
        if !buf.mapped.is_null() {
            // SAFETY: caller guarantees `offset + src.len() <= buf._size` on mapped coherent buffer.
            unsafe {
                ptr::copy_nonoverlapping(src.as_ptr(), buf.mapped.add(offset), src.len());
            }
            return;
        }
        if let GpuBackend::CudaPtx(ref cu) = self.backend
            && cu.bind_ctx().is_ok()
        {
            let _ = unsafe {
                (cu.api.cu_memcpy_htod)(
                    buf.buffer.wrapping_add(offset as u64),
                    src.as_ptr().cast::<c_void>(),
                    src.len(),
                )
            };
        }
    }

    pub fn new_vulkan() -> Result<Self, String> {
        let lib_name = CString::new("libvulkan.so.1").map_err(|e| e.to_string())?;
        let lib = unsafe { libc::dlopen(lib_name.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
        if lib.is_null() {
            return Err("dlopen(libvulkan.so.1) failed".into());
        }
        let fns = unsafe {
            VkFns {
                _lib: lib,
                create_instance: load_sym(lib, b"vkCreateInstance\0")?,
                enumerate_physical_devices: load_sym(lib, b"vkEnumeratePhysicalDevices\0")?,
                get_physical_device_properties: load_sym(lib, b"vkGetPhysicalDeviceProperties\0")?,
                get_physical_device_queue_family_properties: load_sym(lib, b"vkGetPhysicalDeviceQueueFamilyProperties\0")?,
                get_physical_device_memory_properties: load_sym(lib, b"vkGetPhysicalDeviceMemoryProperties\0")?,
                create_device: load_sym(lib, b"vkCreateDevice\0")?,
                get_device_queue: load_sym(lib, b"vkGetDeviceQueue\0")?,
                create_buffer: load_sym(lib, b"vkCreateBuffer\0")?,
                get_buffer_memory_requirements: load_sym(lib, b"vkGetBufferMemoryRequirements\0")?,
                allocate_memory: load_sym(lib, b"vkAllocateMemory\0")?,
                bind_buffer_memory: load_sym(lib, b"vkBindBufferMemory\0")?,
                map_memory: load_sym(lib, b"vkMapMemory\0")?,
                create_shader_module: load_sym(lib, b"vkCreateShaderModule\0")?,
                destroy_shader_module: load_sym(lib, b"vkDestroyShaderModule\0")?,
                create_descriptor_set_layout: load_sym(lib, b"vkCreateDescriptorSetLayout\0")?,
                create_pipeline_layout: load_sym(lib, b"vkCreatePipelineLayout\0")?,
                create_compute_pipelines: load_sym(lib, b"vkCreateComputePipelines\0")?,
                create_descriptor_pool: load_sym(lib, b"vkCreateDescriptorPool\0")?,
                allocate_descriptor_sets: load_sym(lib, b"vkAllocateDescriptorSets\0")?,
                update_descriptor_sets: load_sym(lib, b"vkUpdateDescriptorSets\0")?,
                create_command_pool: load_sym(lib, b"vkCreateCommandPool\0")?,
                allocate_command_buffers: load_sym(lib, b"vkAllocateCommandBuffers\0")?,
                reset_command_buffer: load_sym(lib, b"vkResetCommandBuffer\0")?,
                begin_command_buffer: load_sym(lib, b"vkBeginCommandBuffer\0")?,
                end_command_buffer: load_sym(lib, b"vkEndCommandBuffer\0")?,
                cmd_bind_pipeline: load_sym(lib, b"vkCmdBindPipeline\0")?,
                cmd_bind_descriptor_sets: load_sym(lib, b"vkCmdBindDescriptorSets\0")?,
                cmd_push_constants: load_sym(lib, b"vkCmdPushConstants\0")?,
                cmd_dispatch: load_sym(lib, b"vkCmdDispatch\0")?,
                cmd_copy_buffer: load_sym(lib, b"vkCmdCopyBuffer\0")?,
                cmd_pipeline_barrier: load_sym(lib, b"vkCmdPipelineBarrier\0")?,
                create_fence: load_sym(lib, b"vkCreateFence\0")?,
                reset_fences: load_sym(lib, b"vkResetFences\0")?,
                queue_submit: load_sym(lib, b"vkQueueSubmit\0")?,
                wait_for_fences: load_sym(lib, b"vkWaitForFences\0")?,
            }
        };

        let app_name = CString::new("onix-noble-qwen3-serve").map_err(|e| e.to_string())?;
        let app_info = VkApplicationInfo {
            s_type: 0,
            p_next: ptr::null(),
            p_application_name: app_name.as_ptr(),
            application_version: 1,
            p_engine_name: app_name.as_ptr(),
            engine_version: 1,
            api_version: VK_API_VERSION_1_3,
        };
        let inst_ci = VkInstanceCreateInfo {
            s_type: 1,
            p_next: ptr::null(),
            flags: 0,
            p_application_info: &app_info,
            enabled_layer_count: 0,
            pp_enabled_layer_names: ptr::null(),
            enabled_extension_count: 0,
            pp_enabled_extension_names: ptr::null(),
        };
        let mut instance: VkInstance = ptr::null_mut();
        let rc = unsafe { (fns.create_instance)(&inst_ci, ptr::null(), &mut instance) };
        if rc != VK_SUCCESS {
            return Err(format!("vkCreateInstance failed: {rc}"));
        }

        let mut dev_count = 0u32;
        unsafe { (fns.enumerate_physical_devices)(instance, &mut dev_count, ptr::null_mut()) };
        if dev_count == 0 {
            return Err("no Vulkan physical devices found".into());
        }
        let mut devs = vec![ptr::null_mut(); dev_count as usize];
        let rc = unsafe { (fns.enumerate_physical_devices)(instance, &mut dev_count, devs.as_mut_ptr()) };
        if rc != VK_SUCCESS {
            return Err(format!("vkEnumeratePhysicalDevices failed: {rc}"));
        }
        let phys = devs[0];
        let mut props: VkPhysicalDeviceProperties = unsafe { std::mem::zeroed() };
        unsafe { (fns.get_physical_device_properties)(phys, &mut props) };
        let device_name = unsafe { CStr::from_ptr(props.device_name.as_ptr()) }
            .to_string_lossy()
            .into_owned();

        let mut qf_count = 0u32;
        unsafe { (fns.get_physical_device_queue_family_properties)(phys, &mut qf_count, ptr::null_mut()) };
        let mut qfs = vec![VkQueueFamilyProperties::default(); qf_count as usize];
        unsafe { (fns.get_physical_device_queue_family_properties)(phys, &mut qf_count, qfs.as_mut_ptr()) };
        let qf_idx = qfs
            .iter()
            .position(|q| (q.queue_flags & VK_QUEUE_COMPUTE_BIT) != 0)
            .ok_or("no compute queue family")? as u32;

        let mut coopmat_feat = VkPhysicalDeviceCooperativeMatrixFeaturesKHR {
            s_type: 1_000_506_000,
            p_next: ptr::null_mut(),
            cooperative_matrix: 1,
            cooperative_matrix_robust_buffer_access: 0,
        };
        let mut storage16_feat = VkPhysicalDevice16BitStorageFeatures {
            s_type: 1_000_083_000,
            p_next: (&mut coopmat_feat as *mut VkPhysicalDeviceCooperativeMatrixFeaturesKHR).cast(),
            storage_buffer_16bit_access: 1,
            uniform_and_storage_buffer_16bit_access: 0,
            storage_push_constant_16: 0,
            storage_input_output_16: 0,
        };
        let mut f16_feat = VkPhysicalDeviceShaderFloat16Int8Features {
            s_type: 1_000_082_000,
            p_next: (&mut storage16_feat as *mut VkPhysicalDevice16BitStorageFeatures).cast(),
            shader_float16: 1,
            shader_int8: 0,
        };
        let mut vmm = VkPhysicalDeviceVulkanMemoryModelFeatures {
            s_type: 1_000_211_000,
            p_next: (&mut f16_feat as *mut VkPhysicalDeviceShaderFloat16Int8Features).cast(),
            vulkan_memory_model: 1,
            vulkan_memory_model_device_scope: 1,
            vulkan_memory_model_availability_visibility_chains: 0,
        };
        let prio = 1.0_f32;
        let qci = VkDeviceQueueCreateInfo {
            s_type: 2,
            p_next: ptr::null(),
            flags: 0,
            queue_family_index: qf_idx,
            queue_count: 1,
            p_queue_priorities: &prio,
        };
        let ext_coopmat = CString::new("VK_KHR_cooperative_matrix").map_err(|e| e.to_string())?;
        let ext_ptrs = [ext_coopmat.as_ptr()];
        let dci_coop = VkDeviceCreateInfo {
            s_type: 3,
            p_next: (&mut vmm as *mut VkPhysicalDeviceVulkanMemoryModelFeatures).cast(),
            flags: 0,
            queue_create_info_count: 1,
            p_queue_create_infos: &qci,
            enabled_layer_count: 0,
            pp_enabled_layer_names: ptr::null(),
            enabled_extension_count: 1,
            pp_enabled_extension_names: ext_ptrs.as_ptr(),
            p_enabled_features: ptr::null(),
        };
        let mut device: VkDevice = ptr::null_mut();
        let rc_coop = unsafe { (fns.create_device)(phys, &dci_coop, ptr::null(), &mut device) };
        let coopmat_enabled = if rc_coop == VK_SUCCESS {
            true
        } else {
            vmm.p_next = ptr::null_mut();
            let dci_base = VkDeviceCreateInfo {
                s_type: 3,
                p_next: (&mut vmm as *mut VkPhysicalDeviceVulkanMemoryModelFeatures).cast(),
                flags: 0,
                queue_create_info_count: 1,
                p_queue_create_infos: &qci,
                enabled_layer_count: 0,
                pp_enabled_layer_names: ptr::null(),
                enabled_extension_count: 0,
                pp_enabled_extension_names: ptr::null(),
                p_enabled_features: ptr::null(),
            };
            let rc = unsafe { (fns.create_device)(phys, &dci_base, ptr::null(), &mut device) };
            if rc != VK_SUCCESS {
                return Err(format!("vkCreateDevice failed: {rc} (coopmat rc={rc_coop})"));
            }
            false
        };

        let mut queue: VkQueue = ptr::null_mut();
        unsafe { (fns.get_device_queue)(device, qf_idx, 0, &mut queue) };
        let mut mem_props: VkPhysicalDeviceMemoryProperties = unsafe { std::mem::zeroed() };
        unsafe { (fns.get_physical_device_memory_properties)(phys, &mut mem_props) };

        let cpci = VkCommandPoolCreateInfo {
            s_type: 39,
            p_next: ptr::null(),
            flags: VK_COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER_BIT,
            queue_family_index: qf_idx,
        };
        let mut cmd_pool: VkCommandPool = 0;
        let rc = unsafe { (fns.create_command_pool)(device, &cpci, ptr::null(), &mut cmd_pool) };
        if rc != VK_SUCCESS {
            return Err(format!("vkCreateCommandPool failed: {rc}"));
        }
        let cbai = VkCommandBufferAllocateInfo {
            s_type: 40,
            p_next: ptr::null(),
            command_pool: cmd_pool,
            level: VK_COMMAND_BUFFER_LEVEL_PRIMARY,
            command_buffer_count: 1,
        };
        let mut cmd_buf: VkCommandBuffer = ptr::null_mut();
        let rc = unsafe { (fns.allocate_command_buffers)(device, &cbai, &mut cmd_buf) };
        if rc != VK_SUCCESS {
            return Err(format!("vkAllocateCommandBuffers failed: {rc}"));
        }
        let fci = VkFenceCreateInfo {
            s_type: 8,
            p_next: ptr::null(),
            flags: 0,
        };
        let mut fence: VkFence = 0;
        let rc = unsafe { (fns.create_fence)(device, &fci, ptr::null(), &mut fence) };
        if rc != VK_SUCCESS {
            return Err(format!("vkCreateFence failed: {rc}"));
        }

        Ok(Self {
            backend: GpuBackend::Vulkan(Box::new(VkState {
                fns,
                _instance: instance,
                device,
                queue,
                mem_props,
                _cmd_pool: cmd_pool,
                cmd_buf,
                fence,
            })),
            device_name,
            coopmat_enabled,
        })
    }

    fn find_memory_type(vk: &VkState, type_bits: u32, req: VkFlags) -> Result<u32, String> {
        for i in 0..vk.mem_props.memory_type_count {
            if (type_bits & (1u32 << i)) != 0
                && (vk.mem_props.memory_types[i as usize].property_flags & req) == req
            {
                return Ok(i);
            }
        }
        Err(format!("no Vulkan memory type matching flags 0x{req:x}"))
    }

    pub fn alloc_buffer(&self, size: u64) -> Result<GpuBuffer, String> {
        match self.backend {
            GpuBackend::CudaPtx(ref cu) => {
                cu.bind_ctx()?;
                let alloc_sz = (size.max(16)) as usize;
                let mut dptr: u64 = 0;
                let rc = unsafe {
                    (cu.api.cu_mem_alloc_managed)(&mut dptr, alloc_sz, CU_MEM_ATTACH_GLOBAL)
                };
                if rc != CUDA_SUCCESS {
                    return Err(format!("cuMemAllocManaged({alloc_sz}) failed (CUresult={rc})"));
                }
                let mapped = dptr as *mut u8;
                // SAFETY: freshly allocated coherent unified memory of length `alloc_sz`.
                unsafe { ptr::write_bytes(mapped, 0, alloc_sz) };
                Ok(GpuBuffer {
                    buffer: dptr,
                    _memory: dptr,
                    _size: size,
                    mapped,
                })
            }
            GpuBackend::Vulkan(ref vk) => {
                let bci = VkBufferCreateInfo {
                    s_type: 12,
                    p_next: ptr::null(),
                    flags: 0,
                    size,
                    usage: VK_BUFFER_USAGE_STORAGE_BUFFER_BIT | VK_BUFFER_USAGE_TRANSFER_SRC_BIT | VK_BUFFER_USAGE_TRANSFER_DST_BIT,
                    sharing_mode: VK_SHARING_MODE_EXCLUSIVE,
                    queue_family_index_count: 0,
                    p_queue_family_indices: ptr::null(),
                };
                let mut buffer: VkBuffer = 0;
                let rc = unsafe { (vk.fns.create_buffer)(vk.device, &bci, ptr::null(), &mut buffer) };
                if rc != VK_SUCCESS {
                    return Err(format!("vkCreateBuffer({size}) failed: {rc}"));
                }
                let mut req = VkMemoryRequirements::default();
                unsafe { (vk.fns.get_buffer_memory_requirements)(vk.device, buffer, &mut req) };
                let pref = VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT
                    | VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT
                    | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT;
                let fallback = VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT;
                let mem_idx = Self::find_memory_type(vk, req.memory_type_bits, pref)
                    .or_else(|_| Self::find_memory_type(vk, req.memory_type_bits, fallback))?;
                let mai = VkMemoryAllocateInfo {
                    s_type: 5,
                    p_next: ptr::null(),
                    allocation_size: req.size,
                    memory_type_index: mem_idx,
                };
                let mut memory: VkDeviceMemory = 0;
                let rc = unsafe { (vk.fns.allocate_memory)(vk.device, &mai, ptr::null(), &mut memory) };
                if rc != VK_SUCCESS {
                    return Err(format!("vkAllocateMemory({}) failed: {rc}", req.size));
                }
                let rc = unsafe { (vk.fns.bind_buffer_memory)(vk.device, buffer, memory, 0) };
                if rc != VK_SUCCESS {
                    return Err(format!("vkBindBufferMemory failed: {rc}"));
                }
                let mut mapped: *mut c_void = ptr::null_mut();
                let rc = unsafe { (vk.fns.map_memory)(vk.device, memory, 0, size, 0, &mut mapped) };
                if rc != VK_SUCCESS {
                    return Err(format!("vkMapMemory failed: {rc}"));
                }
                Ok(GpuBuffer {
                    buffer,
                    _memory: memory,
                    _size: size,
                    mapped: mapped.cast(),
                })
            }
        }
    }

    pub fn create_compute_pipeline(
        &self,
        spirv_bytes: &[u8],
        entry_name: &str,
        binding_count: u32,
        push_const_bytes: u32,
    ) -> Result<ComputePipeline, String> {
        match self.backend {
            GpuBackend::CudaPtx(ref cu) => {
                cu.bind_ctx()?;
                let (ptx_src, local_size) = cu
                    .ptx_by_entry
                    .get(entry_name)
                    .ok_or_else(|| {
                        format!(
                            "FAIL-CLOSED: no Lean/LMS-admitted Blackwell PTX 8.8 slice for entry `{entry_name}`"
                        )
                    })?;
                let c_ptx = CString::new(ptx_src.as_str())
                    .map_err(|_| format!("PTX for `{entry_name}` contains NUL"))?;
                let c_entry = CString::new(entry_name).map_err(|e| e.to_string())?;
                let mut module: *mut c_void = ptr::null_mut();
                let rc = unsafe {
                    (cu.api.cu_module_load_data)(&mut module, c_ptx.as_ptr().cast::<c_void>())
                };
                if rc != CUDA_SUCCESS {
                    return Err(format!("cuModuleLoadData({entry_name}) failed (CUresult={rc})"));
                }
                let mut func: *mut c_void = ptr::null_mut();
                let rc = unsafe {
                    (cu.api.cu_module_get_function)(&mut func, module, c_entry.as_ptr())
                };
                if rc != CUDA_SUCCESS {
                    return Err(format!("cuModuleGetFunction({entry_name}) failed (CUresult={rc})"));
                }
                let mut pipes = cu
                    .pipelines
                    .lock()
                    .map_err(|_| "CUDA pipeline table lock poisoned".to_string())?;
                pipes.push(CudaPipelineEntry {
                    _module: module,
                    func,
                    local_size: *local_size,
                });
                let handle = pipes.len() as u64;
                Ok(ComputePipeline {
                    set_layout: 0,
                    layout: 0,
                    pipeline: handle,
                })
            }
            GpuBackend::Vulkan(ref vk) => {
                if spirv_bytes.len() < 20 || !spirv_bytes.len().is_multiple_of(4) {
                    return Err(format!("invalid SPIR-V byte length for {entry_name}"));
                }
                let words: Vec<u32> = spirv_bytes
                    .chunks_exact(4)
                    .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
                    .collect();
                let smci = VkShaderModuleCreateInfo {
                    s_type: 16,
                    p_next: ptr::null(),
                    flags: 0,
                    code_size: spirv_bytes.len(),
                    p_code: words.as_ptr(),
                };
                let mut module: VkShaderModule = 0;
                let rc = unsafe { (vk.fns.create_shader_module)(vk.device, &smci, ptr::null(), &mut module) };
                if rc != VK_SUCCESS {
                    return Err(format!("vkCreateShaderModule({entry_name}) failed: {rc}"));
                }

                let bindings: Vec<VkDescriptorSetLayoutBinding> = (0..binding_count)
                    .map(|b| VkDescriptorSetLayoutBinding {
                        binding: b,
                        descriptor_type: VK_DESCRIPTOR_TYPE_STORAGE_BUFFER,
                        descriptor_count: 1,
                        stage_flags: VK_SHADER_STAGE_COMPUTE_BIT,
                        p_immutable_samplers: ptr::null(),
                    })
                    .collect();
                let dslci = VkDescriptorSetLayoutCreateInfo {
                    s_type: 32,
                    p_next: ptr::null(),
                    flags: 0,
                    binding_count,
                    p_bindings: bindings.as_ptr(),
                };
                let mut set_layout: VkDescriptorSetLayout = 0;
                let rc = unsafe {
                    (vk.fns.create_descriptor_set_layout)(vk.device, &dslci, ptr::null(), &mut set_layout)
                };
                if rc != VK_SUCCESS {
                    return Err(format!("vkCreateDescriptorSetLayout({entry_name}) failed: {rc}"));
                }

                let pc_range = VkPushConstantRange {
                    stage_flags: VK_SHADER_STAGE_COMPUTE_BIT,
                    offset: 0,
                    size: push_const_bytes,
                };
                let plci = VkPipelineLayoutCreateInfo {
                    s_type: 30,
                    p_next: ptr::null(),
                    flags: 0,
                    set_layout_count: 1,
                    p_set_layouts: &set_layout,
                    push_constant_range_count: u32::from(push_const_bytes > 0),
                    p_push_constant_ranges: if push_const_bytes > 0 { &pc_range } else { ptr::null() },
                };
                let mut layout: VkPipelineLayout = 0;
                let rc = unsafe { (vk.fns.create_pipeline_layout)(vk.device, &plci, ptr::null(), &mut layout) };
                if rc != VK_SUCCESS {
                    return Err(format!("vkCreatePipelineLayout({entry_name}) failed: {rc}"));
                }

                let cname = CString::new(entry_name).map_err(|e| e.to_string())?;
                let cpci = VkComputePipelineCreateInfo {
                    s_type: 29,
                    p_next: ptr::null(),
                    flags: 0,
                    stage: VkPipelineShaderStageCreateInfo {
                        s_type: 18,
                        p_next: ptr::null(),
                        flags: 0,
                        stage: VK_SHADER_STAGE_COMPUTE_BIT,
                        module,
                        p_name: cname.as_ptr(),
                        p_specialization_info: ptr::null(),
                    },
                    layout,
                    base_pipeline_handle: 0,
                    base_pipeline_index: -1,
                };
                let mut pipeline: VkPipeline = 0;
                let rc = unsafe {
                    (vk.fns.create_compute_pipelines)(vk.device, 0, 1, &cpci, ptr::null(), &mut pipeline)
                };
                unsafe { (vk.fns.destroy_shader_module)(vk.device, module, ptr::null()) };
                if rc != VK_SUCCESS {
                    return Err(format!("vkCreateComputePipelines({entry_name}) failed: {rc}"));
                }
                Ok(ComputePipeline {
                    set_layout,
                    layout,
                    pipeline,
                })
            }
        }
    }

    /// Wave 15A Live Leaf Hot-Swap: compile a contract-preserving replacement SPIR-V (Vulkan) or
    /// PTX (Blackwell CUDA) shader directly into a live `ComputePipeline` with zero restart!
    pub fn create_compute_pipeline_hotswap(
        &self,
        payload_bytes: &[u8],
        entry_name: &str,
        binding_count: u32,
        push_const_bytes: u32,
    ) -> Result<ComputePipeline, String> {
        match self.backend {
            GpuBackend::Vulkan(_) => {
                self.create_compute_pipeline(payload_bytes, entry_name, binding_count, push_const_bytes)
            }
            GpuBackend::CudaPtx(ref cu) => {
                cu.bind_ctx()?;
                let ptx_src = std::str::from_utf8(payload_bytes)
                    .map_err(|e| format!("hot-swap PTX invalid UTF-8: {e}"))?;
                let mut local_size = [32u32, 1, 1];
                if let Some(line) = ptx_src.lines().find(|l| l.trim_start().starts_with(".reqntid ")) {
                    let nums: Vec<u32> = line
                        .trim_start()
                        .trim_start_matches(".reqntid ")
                        .split(',')
                        .filter_map(|t| t.trim().parse::<u32>().ok())
                        .collect();
                    if nums.len() == 3 {
                        local_size = [nums[0], nums[1], nums[2]];
                    }
                }
                let c_ptx = CString::new(ptx_src)
                    .map_err(|_| "hot-swap PTX contains NUL byte".to_string())?;
                let mut module: *mut c_void = ptr::null_mut();
                let rc = unsafe { (cu.api.cu_module_load_data)(&mut module, c_ptx.as_ptr().cast()) };
                if rc != CUDA_SUCCESS {
                    return Err(format!("cuModuleLoadData(hotswap {entry_name}) failed (CUresult={rc})"));
                }
                let c_name = CString::new(entry_name).map_err(|e| e.to_string())?;
                let mut func: *mut c_void = ptr::null_mut();
                let rc = unsafe { (cu.api.cu_module_get_function)(&mut func, module, c_name.as_ptr()) };
                if rc != CUDA_SUCCESS {
                    return Err(format!("cuModuleGetFunction(hotswap {entry_name}) failed (CUresult={rc})"));
                }
                // Invalidate cached CUDA graphs so subsequent executions use the hot-swapped leaf
                if let Ok(mut gc) = cu.graph_cache.lock() {
                    gc.clear();
                }
                let mut pipes = cu
                    .pipelines
                    .lock()
                    .map_err(|_| "CUDA pipeline table lock poisoned".to_string())?;
                pipes.push(CudaPipelineEntry {
                    _module: module,
                    func,
                    local_size,
                });
                let handle = pipes.len() as u64;
                Ok(ComputePipeline {
                    set_layout: 0,
                    layout: 0,
                    pipeline: handle,
                })
            }
        }
    }

    pub fn create_descriptor_pool(&self, max_sets: u32, max_ssbos: u32) -> Result<VkDescriptorPool, String> {
        match self.backend {
            GpuBackend::CudaPtx(_) => Ok(1),
            GpuBackend::Vulkan(ref vk) => {
                let ps = VkDescriptorPoolSize {
                    ty: VK_DESCRIPTOR_TYPE_STORAGE_BUFFER,
                    descriptor_count: max_ssbos,
                };
                let dpci = VkDescriptorPoolCreateInfo {
                    s_type: 33,
                    p_next: ptr::null(),
                    flags: 0,
                    max_sets,
                    pool_size_count: 1,
                    p_pool_sizes: &ps,
                };
                let mut pool: VkDescriptorPool = 0;
                let rc = unsafe { (vk.fns.create_descriptor_pool)(vk.device, &dpci, ptr::null(), &mut pool) };
                if rc != VK_SUCCESS {
                    return Err(format!("vkCreateDescriptorPool failed: {rc}"));
                }
                Ok(pool)
            }
        }
    }

    pub fn alloc_and_write_set(
        &self,
        pool: VkDescriptorPool,
        layout: VkDescriptorSetLayout,
        buffers: &[VkDescriptorBufferInfo],
    ) -> Result<VkDescriptorSet, String> {
        match self.backend {
            GpuBackend::CudaPtx(ref cu) => {
                if buffers.len() > 12 {
                    return Err(format!(
                        "CUDA descriptor set supports <= 12 bindings, got {}",
                        buffers.len()
                    ));
                }
                let mut ptrs = [0u64; 12];
                for (i, info) in buffers.iter().enumerate() {
                    ptrs[i] = info.buffer.wrapping_add(info.offset);
                }
                let mut sets = cu
                    .sets
                    .lock()
                    .map_err(|_| "CUDA descriptor set table lock poisoned".to_string())?;
                sets.push(CudaDescriptorSet {
                    ptrs,
                    len: buffers.len(),
                });
                Ok(sets.len() as VkDescriptorSet)
            }
            GpuBackend::Vulkan(ref vk) => {
                let dsai = VkDescriptorSetAllocateInfo {
                    s_type: 34,
                    p_next: ptr::null(),
                    descriptor_pool: pool,
                    descriptor_set_count: 1,
                    p_set_layouts: &layout,
                };
                let mut set: VkDescriptorSet = 0;
                let rc = unsafe { (vk.fns.allocate_descriptor_sets)(vk.device, &dsai, &mut set) };
                if rc != VK_SUCCESS {
                    return Err(format!("vkAllocateDescriptorSets failed: {rc}"));
                }
                let writes: Vec<VkWriteDescriptorSet> = buffers
                    .iter()
                    .enumerate()
                    .map(|(i, info)| VkWriteDescriptorSet {
                        s_type: 35,
                        p_next: ptr::null(),
                        dst_set: set,
                        dst_binding: i as u32,
                        dst_array_element: 0,
                        descriptor_count: 1,
                        descriptor_type: VK_DESCRIPTOR_TYPE_STORAGE_BUFFER,
                        p_image_info: ptr::null(),
                        p_buffer_info: info,
                        p_texel_buffer_view: ptr::null(),
                    })
                    .collect();
                unsafe {
                    (vk.fns.update_descriptor_sets)(vk.device, writes.len() as u32, writes.as_ptr(), 0, ptr::null());
                }
                Ok(set)
            }
        }
    }

    pub fn begin_cmd(&self) -> Result<(), String> {
        match self.backend {
            GpuBackend::CudaPtx(ref cu) => {
                cu.bind_ctx()?;
                if let Ok(mut err) = cu.last_err.lock() {
                    *err = None;
                }
                if let Ok(mut rec) = cu.recorded.lock() {
                    rec.clear();
                }
                Ok(())
            }
            GpuBackend::Vulkan(ref vk) => {
                let rc = unsafe { (vk.fns.reset_command_buffer)(vk.cmd_buf, 0) };
                if rc != VK_SUCCESS {
                    return Err(format!("vkResetCommandBuffer failed: {rc}"));
                }
                let bi = VkCommandBufferBeginInfo {
                    s_type: 42,
                    p_next: ptr::null(),
                    flags: VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT,
                    p_inheritance_info: ptr::null(),
                };
                let rc = unsafe { (vk.fns.begin_command_buffer)(vk.cmd_buf, &bi) };
                if rc != VK_SUCCESS {
                    return Err(format!("vkBeginCommandBuffer failed: {rc}"));
                }
                Ok(())
            }
        }
    }

    pub fn cmd_dispatch_pc4(
        &self,
        pipe: &ComputePipeline,
        set: VkDescriptorSet,
        pc: [u32; 4],
        gx: u32,
        gy: u32,
        gz: u32,
    ) {
        match self.backend {
            GpuBackend::CudaPtx(ref cu) => {
                let pipe_entry = {
                    let Ok(pipes) = cu.pipelines.lock() else {
                        return;
                    };
                    pipes.get((pipe.pipeline as usize).saturating_sub(1)).copied()
                };
                let set_entry = {
                    let Ok(sets) = cu.sets.lock() else {
                        return;
                    };
                    sets.get((set as usize).saturating_sub(1)).copied()
                };
                let (Some(p), Some(s)) = (pipe_entry, set_entry) else {
                    if let Ok(mut err) = cu.last_err.lock() {
                        *err = Some(format!(
                            "invalid CUDA pipeline ({}) or descriptor set ({set})",
                            pipe.pipeline
                        ));
                    }
                    return;
                };
                let rec = CudaRecordedDispatch {
                    pipe_id: pipe.pipeline,
                    set_id: set,
                    func: p.func,
                    grid: [gx, gy, gz],
                    block: p.local_size,
                    ptrs: s.ptrs,
                    n_ptrs: s.len,
                    pc,
                };
                if cu.use_cuda_graph {
                    if let Ok(mut list) = cu.recorded.lock() {
                        list.push(rec);
                    }
                    return;
                }
                if let Err(msg) = cu.launch_one_direct(&rec)
                    && let Ok(mut err) = cu.last_err.lock()
                    && err.is_none()
                {
                    *err = Some(msg);
                }
            }
            GpuBackend::Vulkan(ref vk) => unsafe {
                (vk.fns.cmd_bind_pipeline)(vk.cmd_buf, VK_PIPELINE_BIND_POINT_COMPUTE, pipe.pipeline);
                (vk.fns.cmd_bind_descriptor_sets)(
                    vk.cmd_buf,
                    VK_PIPELINE_BIND_POINT_COMPUTE,
                    pipe.layout,
                    0,
                    1,
                    &set,
                    0,
                    ptr::null(),
                );
                (vk.fns.cmd_push_constants)(
                    vk.cmd_buf,
                    pipe.layout,
                    VK_SHADER_STAGE_COMPUTE_BIT,
                    0,
                    16,
                    pc.as_ptr().cast(),
                );
                (vk.fns.cmd_dispatch)(vk.cmd_buf, gx, gy, gz);
            },
        }
    }

    pub fn cmd_copy_buffer(
        &self,
        src: &GpuBuffer,
        dst: &GpuBuffer,
        src_offset: u64,
        dst_offset: u64,
        size: u64,
    ) {
        if size == 0 {
            return;
        }
        match self.backend {
            GpuBackend::Vulkan(ref vk) => {
                let region = VkBufferCopy {
                    src_offset,
                    dst_offset,
                    size,
                };
                unsafe {
                    (vk.fns.cmd_copy_buffer)(vk.cmd_buf, src.buffer, dst.buffer, 1, &region);
                }
            }
            GpuBackend::CudaPtx(_) => {
                // SAFETY: Unified managed memory buffers allocated with at least `offset + size` bytes.
                unsafe {
                    ptr::copy_nonoverlapping(
                        src.mapped.add(src_offset as usize),
                        dst.mapped.add(dst_offset as usize),
                        size as usize,
                    );
                }
            }
        }
    }

    pub fn cmd_barrier(&self) {
        if let GpuBackend::Vulkan(ref vk) = self.backend {
            static COMPUTE_ONLY: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
            let compute_only = *COMPUTE_ONLY
                .get_or_init(|| std::env::var("NOBLE_BARRIER_COMPUTE_ONLY").as_deref() == Ok("1"));
            // Apple M2 Ultra (G14D dual-die UltraFusion) Borealis coherency invariant:
            // `VK_ACCESS_MEMORY_WRITE_BIT -> VK_ACCESS_MEMORY_READ_BIT | VK_ACCESS_MEMORY_WRITE_BIT`
            // guarantees cross-die L2/SLC visibility between high-occupancy batched compute dispatches.
            let bar = VkMemoryBarrier {
                s_type: 46,
                p_next: ptr::null(),
                src_access_mask: VK_ACCESS_MEMORY_WRITE_BIT | VK_ACCESS_SHADER_WRITE_BIT,
                dst_access_mask: VK_ACCESS_MEMORY_READ_BIT
                    | VK_ACCESS_MEMORY_WRITE_BIT
                    | VK_ACCESS_SHADER_READ_BIT
                    | VK_ACCESS_SHADER_WRITE_BIT,
            };
            let stage = if compute_only {
                VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT
            } else {
                VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT | VK_PIPELINE_STAGE_ALL_COMMANDS_BIT
            };
            unsafe {
                (vk.fns.cmd_pipeline_barrier)(
                    vk.cmd_buf,
                    stage,
                    stage,
                    0,
                    1,
                    &bar,
                    0,
                    ptr::null(),
                    0,
                    ptr::null(),
                );
            }
        }
    }

    pub fn end_and_submit(&self) -> Result<(), String> {
        match self.backend {
            GpuBackend::CudaPtx(ref cu) => {
                if let Ok(mut err) = cu.last_err.lock()
                    && let Some(msg) = err.take()
                {
                    return Err(msg);
                }
                if cu.use_cuda_graph {
                    let recorded = cu
                        .recorded
                        .lock()
                        .map_err(|_| "cuda recorded lock".to_string())?;
                    if !recorded.is_empty() {
                        cu.submit_recorded_graph(&recorded)?;
                    }
                }
                let rc = unsafe { (cu.api.cu_stream_synchronize)(cu.stream) };
                if rc != CUDA_SUCCESS {
                    return Err(format!("cuStreamSynchronize failed (CUresult={rc})"));
                }
                Ok(())
            }
            GpuBackend::Vulkan(ref vk) => {
                let rc = unsafe { (vk.fns.end_command_buffer)(vk.cmd_buf) };
                if rc != VK_SUCCESS {
                    return Err(format!("vkEndCommandBuffer failed: {rc}"));
                }
                let rc = unsafe { (vk.fns.reset_fences)(vk.device, 1, &vk.fence) };
                if rc != VK_SUCCESS {
                    return Err(format!("vkResetFences failed: {rc}"));
                }
                let si = VkSubmitInfo {
                    s_type: 4,
                    p_next: ptr::null(),
                    wait_semaphore_count: 0,
                    p_wait_semaphores: ptr::null(),
                    p_wait_dst_stage_mask: ptr::null(),
                    command_buffer_count: 1,
                    p_command_buffers: &vk.cmd_buf,
                    signal_semaphore_count: 0,
                    p_signal_semaphores: ptr::null(),
                };
                let rc = unsafe { (vk.fns.queue_submit)(vk.queue, 1, &si, vk.fence) };
                if rc != VK_SUCCESS {
                    return Err(format!("vkQueueSubmit failed: {rc}"));
                }
                let rc = unsafe { (vk.fns.wait_for_fences)(vk.device, 1, &vk.fence, 1, u64::MAX) };
                if rc != VK_SUCCESS {
                    return Err(format!("vkWaitForFences failed: {rc}"));
                }
                Ok(())
            }
        }
    }
}
