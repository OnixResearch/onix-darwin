// SPDX-License-Identifier: Apache-2.0

//! Minimal, zero-crate Vulkan 1.3 compute backend targeting Apple M2 Ultra Borealis (`libvulkan.so.1`).

use std::ffi::{c_char, c_void, CStr, CString};
use std::ptr;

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
const VK_SHADER_STAGE_COMPUTE_BIT: VkFlags = 0x0000_0020;
const VK_PIPELINE_BIND_POINT_COMPUTE: u32 = 1;
const VK_COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER_BIT: VkFlags = 0x0000_0002;
const VK_COMMAND_BUFFER_LEVEL_PRIMARY: u32 = 0;
const VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT: VkFlags = 0x0000_0001;
const VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT: VkFlags = 0x0000_0800;
const VK_ACCESS_SHADER_READ_BIT: VkFlags = 0x0000_0020;
const VK_ACCESS_SHADER_WRITE_BIT: VkFlags = 0x0000_0040;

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

pub struct VulkanContext {
    fns: VkFns,
    pub device_name: String,
    pub coopmat_enabled: bool,
    _instance: VkInstance,
    pub device: VkDevice,
    queue: VkQueue,
    mem_props: VkPhysicalDeviceMemoryProperties,
    _cmd_pool: VkCommandPool,
    pub cmd_buf: VkCommandBuffer,
    fence: VkFence,
}

// SAFETY: VulkanContext is protected behind a Mutex inside the serving engine (single serialized GPU queue).
unsafe impl Send for VulkanContext {}

impl VulkanContext {
    pub fn new() -> Result<Self, String> {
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
            fns,
            device_name,
            coopmat_enabled,
            _instance: instance,
            device,
            queue,
            mem_props,
            _cmd_pool: cmd_pool,
            cmd_buf,
            fence,
        })
    }

    fn find_memory_type(&self, type_bits: u32, req: VkFlags) -> Result<u32, String> {
        for i in 0..self.mem_props.memory_type_count {
            if (type_bits & (1u32 << i)) != 0
                && (self.mem_props.memory_types[i as usize].property_flags & req) == req
            {
                return Ok(i);
            }
        }
        Err(format!("no Vulkan memory type matching flags 0x{req:x}"))
    }

    pub fn alloc_buffer(&self, size: u64) -> Result<GpuBuffer, String> {
        let bci = VkBufferCreateInfo {
            s_type: 12,
            p_next: ptr::null(),
            flags: 0,
            size,
            usage: VK_BUFFER_USAGE_STORAGE_BUFFER_BIT,
            sharing_mode: VK_SHARING_MODE_EXCLUSIVE,
            queue_family_index_count: 0,
            p_queue_family_indices: ptr::null(),
        };
        let mut buffer: VkBuffer = 0;
        let rc = unsafe { (self.fns.create_buffer)(self.device, &bci, ptr::null(), &mut buffer) };
        if rc != VK_SUCCESS {
            return Err(format!("vkCreateBuffer({size}) failed: {rc}"));
        }
        let mut req = VkMemoryRequirements::default();
        unsafe { (self.fns.get_buffer_memory_requirements)(self.device, buffer, &mut req) };
        let pref = VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT
            | VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT
            | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT;
        let fallback = VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT;
        let mem_idx = self
            .find_memory_type(req.memory_type_bits, pref)
            .or_else(|_| self.find_memory_type(req.memory_type_bits, fallback))?;
        let mai = VkMemoryAllocateInfo {
            s_type: 5,
            p_next: ptr::null(),
            allocation_size: req.size,
            memory_type_index: mem_idx,
        };
        let mut memory: VkDeviceMemory = 0;
        let rc = unsafe { (self.fns.allocate_memory)(self.device, &mai, ptr::null(), &mut memory) };
        if rc != VK_SUCCESS {
            return Err(format!("vkAllocateMemory({}) failed: {rc}", req.size));
        }
        let rc = unsafe { (self.fns.bind_buffer_memory)(self.device, buffer, memory, 0) };
        if rc != VK_SUCCESS {
            return Err(format!("vkBindBufferMemory failed: {rc}"));
        }
        let mut mapped: *mut c_void = ptr::null_mut();
        let rc = unsafe { (self.fns.map_memory)(self.device, memory, 0, size, 0, &mut mapped) };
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

    pub fn create_compute_pipeline(
        &self,
        spirv_bytes: &[u8],
        entry_name: &str,
        binding_count: u32,
        push_const_bytes: u32,
    ) -> Result<ComputePipeline, String> {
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
        let rc = unsafe { (self.fns.create_shader_module)(self.device, &smci, ptr::null(), &mut module) };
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
            (self.fns.create_descriptor_set_layout)(self.device, &dslci, ptr::null(), &mut set_layout)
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
        let rc = unsafe { (self.fns.create_pipeline_layout)(self.device, &plci, ptr::null(), &mut layout) };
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
            (self.fns.create_compute_pipelines)(self.device, 0, 1, &cpci, ptr::null(), &mut pipeline)
        };
        unsafe { (self.fns.destroy_shader_module)(self.device, module, ptr::null()) };
        if rc != VK_SUCCESS {
            return Err(format!("vkCreateComputePipelines({entry_name}) failed: {rc}"));
        }
        Ok(ComputePipeline {
            set_layout,
            layout,
            pipeline,
        })
    }

    pub fn create_descriptor_pool(&self, max_sets: u32, max_ssbos: u32) -> Result<VkDescriptorPool, String> {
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
        let rc = unsafe { (self.fns.create_descriptor_pool)(self.device, &dpci, ptr::null(), &mut pool) };
        if rc != VK_SUCCESS {
            return Err(format!("vkCreateDescriptorPool failed: {rc}"));
        }
        Ok(pool)
    }

    pub fn alloc_and_write_set(
        &self,
        pool: VkDescriptorPool,
        layout: VkDescriptorSetLayout,
        buffers: &[VkDescriptorBufferInfo],
    ) -> Result<VkDescriptorSet, String> {
        let dsai = VkDescriptorSetAllocateInfo {
            s_type: 34,
            p_next: ptr::null(),
            descriptor_pool: pool,
            descriptor_set_count: 1,
            p_set_layouts: &layout,
        };
        let mut set: VkDescriptorSet = 0;
        let rc = unsafe { (self.fns.allocate_descriptor_sets)(self.device, &dsai, &mut set) };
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
            (self.fns.update_descriptor_sets)(self.device, writes.len() as u32, writes.as_ptr(), 0, ptr::null());
        }
        Ok(set)
    }

    pub fn begin_cmd(&self) -> Result<(), String> {
        let rc = unsafe { (self.fns.reset_command_buffer)(self.cmd_buf, 0) };
        if rc != VK_SUCCESS {
            return Err(format!("vkResetCommandBuffer failed: {rc}"));
        }
        let bi = VkCommandBufferBeginInfo {
            s_type: 42,
            p_next: ptr::null(),
            flags: VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT,
            p_inheritance_info: ptr::null(),
        };
        let rc = unsafe { (self.fns.begin_command_buffer)(self.cmd_buf, &bi) };
        if rc != VK_SUCCESS {
            return Err(format!("vkBeginCommandBuffer failed: {rc}"));
        }
        Ok(())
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
        unsafe {
            (self.fns.cmd_bind_pipeline)(self.cmd_buf, VK_PIPELINE_BIND_POINT_COMPUTE, pipe.pipeline);
            (self.fns.cmd_bind_descriptor_sets)(
                self.cmd_buf,
                VK_PIPELINE_BIND_POINT_COMPUTE,
                pipe.layout,
                0,
                1,
                &set,
                0,
                ptr::null(),
            );
            (self.fns.cmd_push_constants)(
                self.cmd_buf,
                pipe.layout,
                VK_SHADER_STAGE_COMPUTE_BIT,
                0,
                16,
                pc.as_ptr().cast(),
            );
            (self.fns.cmd_dispatch)(self.cmd_buf, gx, gy, gz);
        }
    }

    pub fn cmd_barrier(&self) {
        let bar = VkMemoryBarrier {
            s_type: 46,
            p_next: ptr::null(),
            src_access_mask: VK_ACCESS_SHADER_WRITE_BIT,
            dst_access_mask: VK_ACCESS_SHADER_READ_BIT | VK_ACCESS_SHADER_WRITE_BIT,
        };
        unsafe {
            (self.fns.cmd_pipeline_barrier)(
                self.cmd_buf,
                VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT,
                VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT,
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

    pub fn end_and_submit(&self) -> Result<(), String> {
        let rc = unsafe { (self.fns.end_command_buffer)(self.cmd_buf) };
        if rc != VK_SUCCESS {
            return Err(format!("vkEndCommandBuffer failed: {rc}"));
        }
        let rc = unsafe { (self.fns.reset_fences)(self.device, 1, &self.fence) };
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
            p_command_buffers: &self.cmd_buf,
            signal_semaphore_count: 0,
            p_signal_semaphores: ptr::null(),
        };
        let rc = unsafe { (self.fns.queue_submit)(self.queue, 1, &si, self.fence) };
        if rc != VK_SUCCESS {
            return Err(format!("vkQueueSubmit failed: {rc}"));
        }
        let rc = unsafe { (self.fns.wait_for_fences)(self.device, 1, &self.fence, 1, u64::MAX) };
        if rc != VK_SUCCESS {
            return Err(format!("vkWaitForFences failed: {rc}"));
        }
        Ok(())
    }
}
