//! Vulkan passthrough to the host GPU driver, with Android WSI (`VK_KHR_android_surface` and
//! `VK_KHR_swapchain`) backed by real host `VkImage`s and staged readback into `ANativeWindow`.
use crate::a64::ndk;
use crate::gfx::paint::{Bmp, Fmt};
use crate::vm::Vm;
use std::collections::HashMap;
use std::ffi::{c_char, c_void, CStr, CString};
use std::ptr;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

/// Host Vulkan loader (vulkan-1.dll on Windows, libvulkan.so.1 on Linux).
pub trait Driver: Send {
    fn addr(&mut self, name: &CStr) -> usize;
    /// Native host WSI surface extension (e.g. `"VK_KHR_win32_surface"` on Windows), if supported.
    fn surface_ext(&self) -> Option<&'static str> { None }
    /// Create a native host `VkSurfaceKHR` bound to a direct-present child window.
    /// Returns `Some((host_vk_surface, width, height))` if a host window is open and direct mode is enabled.
    fn create_surface(&mut self, _inst: u64, _gipa: usize) -> Option<(u64, u32, u32)> { None }
    /// Destroy a native host `VkSurfaceKHR` previously created by `create_surface`.
    fn destroy_surface(&mut self, _inst: u64, _gipa: usize, _surf: u64) {}
    /// Sync child window geometry/visibility for direct presentation; returns current `(w, h)`.
    fn present_sync(&mut self) -> Option<(u32, u32)> { None }
    /// Hide any direct-present Vulkan child window.
    fn hide(&mut self) {}
}

/// Arguments extracted from the ARM64 registers and stack.
#[derive(Default, Clone, Copy)]
pub struct Args {
    pub i: [u64; 16],
    pub f: [f32; 8],
}

pub const VK_SUCCESS: i32 = 0;
pub const VK_INCOMPLETE: i32 = 5;
pub const VK_ERROR_OUT_OF_HOST_MEMORY: i32 = -1;
pub const VK_ERROR_INITIALIZATION_FAILED: i32 = -3;
pub const VK_ERROR_EXTENSION_NOT_PRESENT: i32 = -7;
pub const VK_ERROR_INCOMPATIBLE_DRIVER: i32 = -9;

const VK_FORMAT_R8G8B8A8_UNORM: u32 = 37;
const VK_FORMAT_R8G8B8A8_SRGB: u32 = 43;
const VK_FORMAT_B8G8R8A8_UNORM: u32 = 44;
const VK_FORMAT_B8G8R8A8_SRGB: u32 = 50;

const VK_IMAGE_LAYOUT_UNDEFINED: u32 = 0;
const VK_IMAGE_LAYOUT_GENERAL: u32 = 1;
const VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL: u32 = 6;
const VK_IMAGE_LAYOUT_PRESENT_SRC_KHR: u32 = 1_000_001_002;

const VK_STYPE_IMAGE_CREATE_INFO: u32 = 14;
const VK_STYPE_BUFFER_CREATE_INFO: u32 = 12;
const VK_STYPE_MEMORY_ALLOCATE_INFO: u32 = 5;
const VK_STYPE_MAPPED_MEMORY_RANGE: u32 = 6;
const VK_STYPE_FENCE_CREATE_INFO: u32 = 8;
const VK_STYPE_COMMAND_POOL_CREATE_INFO: u32 = 39;
const VK_STYPE_COMMAND_BUFFER_ALLOCATE_INFO: u32 = 40;
const VK_STYPE_COMMAND_BUFFER_BEGIN_INFO: u32 = 42;
const VK_STYPE_IMAGE_MEMORY_BARRIER: u32 = 45;
const VK_STYPE_SUBMIT_INFO: u32 = 4;
const VK_STYPE_DEBUG_REPORT_CALLBACK_CREATE_INFO_EXT: u32 = 1_000_011_000;
const VK_STYPE_DEBUG_UTILS_MESSENGER_CREATE_INFO_EXT: u32 = 1_000_128_004;

fn res(r: i32) -> u64 { r as u32 as u64 }
fn disabled() -> bool { std::env::var("TINYDROID_VK").is_ok_and(|v| v == "0" || v.split(',').any(|x| x == "off")) }
fn verbose() -> bool { std::env::var("TINYDROID_VK").is_ok_and(|v| v.split(',').any(|x| x == "log")) }
fn allow_layers() -> bool { std::env::var("TINYDROID_VK").is_ok_and(|v| v.split(',').any(|x| x == "layers")) }

// ---- raw ABI invocation (ARM64 AAPCS64 args -> host x86-64 C ABI) ----

/// Bitmask of scalar float arguments for Vulkan functions that take `float` by value.
fn float_mask(n: &str) -> u16 {
    match n {
        "vkCmdSetLineWidth" => 1 << 1,
        "vkCmdSetDepthBias" => (1 << 1) | (1 << 2) | (1 << 3),
        "vkCmdSetDepthBounds" => (1 << 1) | (1 << 2),
        _ => 0,
    }
}

/// Position of `const VkAllocationCallbacks* pAllocator` so we pass NULL instead of ARM64 callbacks.
fn alloc_arg(n: &str) -> i8 {
    match n {
        "vkCreateInstance" | "vkDestroyInstance" | "vkDestroyDevice" => 1,
        "vkCreateGraphicsPipelines" | "vkCreateComputePipelines"
        | "vkCreateRayTracingPipelinesNV" => 4,
        "vkCreateRayTracingPipelinesKHR" => 5,
        "vkCreateSharedSwapchainsKHR" => 3,
        "vkAllocateMemory" | "vkFreeMemory" => 2,
        _ if n.starts_with("vkCreate") || n.starts_with("vkDestroy") => 2,
        _ => -1,
    }
}

#[cfg(all(target_pointer_width = "64", not(windows)))]
unsafe fn raw(at: usize, _fl: u16, a: &Args) -> u64 {
    let (i, f) = (&a.i, &a.f);
    std::mem::transmute::<usize, unsafe extern "C" fn(
        u64, u64, u64, u64, u64, u64, u64, u64, u64, u64, u64, u64, u64, u64, u64, u64,
        f32, f32, f32, f32, f32, f32, f32, f32,
    ) -> u64>(at)(
        i[0], i[1], i[2], i[3], i[4], i[5], i[6], i[7], i[8], i[9], i[10], i[11], i[12], i[13], i[14], i[15],
        f[0], f[1], f[2], f[3], f[4], f[5], f[6], f[7],
    )
}

#[cfg(all(target_pointer_width = "64", windows))]
unsafe fn raw(at: usize, fl: u16, a: &Args) -> u64 {
    let mut v = a.i;
    if fl != 0 {
        let (mut i, mut f) = (0, 0);
        for (k, slot) in v.iter_mut().enumerate() {
            if fl >> k & 1 != 0 { *slot = a.f[f].to_bits() as u64; f += 1; }
            else { *slot = a.i[i]; i += 1; }
        }
    }
    trait Slot { fn of(v: u64) -> Self; }
    impl Slot for u64 { fn of(v: u64) -> u64 { v } }
    impl Slot for f32 { fn of(v: u64) -> f32 { f32::from_bits(v as u32) } }
    macro_rules! go { ($a:ty, $b:ty, $c:ty, $d:ty) => {
        std::mem::transmute::<usize, unsafe extern "system" fn(
            $a, $b, $c, $d, u64, u64, u64, u64, u64, u64, u64, u64, u64, u64, u64, u64,
        ) -> u64>(at)(
            <$a as Slot>::of(v[0]), <$b as Slot>::of(v[1]), <$c as Slot>::of(v[2]), <$d as Slot>::of(v[3]),
            v[4], v[5], v[6], v[7], v[8], v[9], v[10], v[11], v[12], v[13], v[14], v[15],
        )
    } }
    match fl & 15 {
        0 => go!(u64, u64, u64, u64),
        2 => go!(u64, f32, u64, u64),
        6 => go!(u64, f32, f32, u64),
        14 => go!(u64, f32, f32, f32),
        _ => go!(u64, u64, u64, u64),
    }
}

#[cfg(not(target_pointer_width = "64"))]
unsafe fn raw(_at: usize, _fl: u16, _a: &Args) -> u64 { 0 }

// ---- C Vulkan structs for our host-side virtual swapchain ----

#[repr(C)] #[derive(Clone, Copy)]
struct VkExtensionProperties { name: [u8; 256], spec: u32 }
impl Default for VkExtensionProperties { fn default() -> Self { Self { name: [0; 256], spec: 0 } } }
impl VkExtensionProperties {
    fn from_name(s: &str, spec: u32) -> Self {
        let mut p = Self { name: [0; 256], spec };
        let b = s.as_bytes();
        let n = b.len().min(255);
        p.name[..n].copy_from_slice(&b[..n]);
        p
    }
    fn as_str(&self) -> &str {
        let n = self.name.iter().position(|c| *c == 0).unwrap_or(self.name.len());
        std::str::from_utf8(&self.name[..n]).unwrap_or("")
    }
}

#[repr(C)] #[derive(Clone, Copy)]
struct VkInstanceCreateInfo {
    s_type: u32, p_next: *const c_void, flags: u32, p_app_info: *const c_void,
    layer_count: u32, pp_layers: *const *const c_char,
    ext_count: u32, pp_exts: *const *const c_char,
}

#[repr(C)] #[derive(Clone, Copy)]
struct VkDeviceCreateInfo {
    s_type: u32, p_next: *const c_void, flags: u32,
    queue_count: u32, p_queues: *const c_void,
    layer_count: u32, pp_layers: *const *const c_char,
    ext_count: u32, pp_exts: *const *const c_char,
    p_features: *const c_void,
}

#[repr(C)] #[derive(Clone, Copy)]
struct VkAndroidSurfaceCreateInfoKHR { s_type: u32, p_next: *const c_void, flags: u32, window: u64 }

#[repr(C)] #[derive(Clone, Copy)]
struct VkSurfaceCapabilitiesKHR {
    min_image_count: u32, max_image_count: u32,
    current_extent: [u32; 2], min_extent: [u32; 2], max_extent: [u32; 2],
    max_layers: u32, supported_transforms: u32, current_transform: u32,
    supported_alpha: u32, supported_usage: u32,
}

#[repr(C)] #[derive(Clone, Copy)]
struct VkSurfaceFormatKHR { format: u32, color_space: u32 }

#[repr(C)] #[derive(Clone, Copy)]
struct VkSwapchainCreateInfoKHR {
    s_type: u32, p_next: *const c_void, flags: u32,
    surface: u64, min_image_count: u32, format: u32, color_space: u32,
    extent: [u32; 2], layers: u32, usage: u32, sharing_mode: u32,
    queue_family_count: u32, p_queue_families: *const u32,
    pre_transform: u32, composite_alpha: u32, present_mode: u32, clipped: u32, old_swapchain: u64,
}

#[repr(C)] #[derive(Clone, Copy)]
struct VkAcquireNextImageInfoKHR {
    s_type: u32, p_next: *const c_void, swapchain: u64, timeout: u64, semaphore: u64, fence: u64, device_mask: u32,
}

#[repr(C)] #[derive(Clone, Copy)]
struct VkPresentInfoKHR {
    s_type: u32, p_next: *const c_void,
    wait_sem_count: u32, p_wait_sems: *const u64,
    swapchain_count: u32, p_swapchains: *const u64, p_image_indices: *const u32,
    p_results: *mut i32,
}

#[repr(C)] #[derive(Clone, Copy, Default)]
struct VkMemoryType { flags: u32, heap_index: u32 }
#[repr(C)] #[derive(Clone, Copy, Default)]
struct VkMemoryHeap { size: u64, flags: u32 }
#[repr(C)] #[derive(Clone, Copy)]
struct VkPhysicalDeviceMemoryProperties {
    type_count: u32, types: [VkMemoryType; 32], heap_count: u32, heaps: [VkMemoryHeap; 16],
}
impl Default for VkPhysicalDeviceMemoryProperties {
    fn default() -> Self { Self { type_count: 0, types: [VkMemoryType::default(); 32], heap_count: 0, heaps: [VkMemoryHeap::default(); 16] } }
}

#[repr(C)] #[derive(Clone, Copy, Default)]
struct VkMemoryRequirements { size: u64, alignment: u64, type_bits: u32 }

#[repr(C)]
struct VkMemoryAllocateInfo { s_type: u32, p_next: *const c_void, size: u64, type_index: u32 }

#[repr(C)]
struct VkMappedMemoryRange { s_type: u32, p_next: *const c_void, mem: u64, offset: u64, size: u64 }

#[repr(C)]
struct VkPhysicalDeviceSurfaceInfo2KHR { s_type: u32, p_next: *const c_void, surface: u64 }

#[repr(C)]
struct VkImageCreateInfo {
    s_type: u32, p_next: *const c_void, flags: u32,
    image_type: u32, format: u32, extent: [u32; 3],
    mip_levels: u32, array_layers: u32, samples: u32,
    tiling: u32, usage: u32, sharing_mode: u32,
    queue_family_count: u32, p_queue_families: *const u32,
    initial_layout: u32,
}

#[repr(C)]
struct VkBufferCreateInfo {
    s_type: u32, p_next: *const c_void, flags: u32,
    size: u64, usage: u32, sharing_mode: u32,
    queue_family_count: u32, p_queue_families: *const u32,
}

#[repr(C)]
struct VkCommandPoolCreateInfo { s_type: u32, p_next: *const c_void, flags: u32, queue_family: u32 }

#[repr(C)]
struct VkCommandBufferAllocateInfo { s_type: u32, p_next: *const c_void, pool: u64, level: u32, count: u32 }

#[repr(C)]
struct VkCommandBufferBeginInfo { s_type: u32, p_next: *const c_void, flags: u32, p_inheritance: *const c_void }

#[repr(C)]
struct VkImageSubresourceRange { aspect: u32, base_mip: u32, mip_count: u32, base_layer: u32, layer_count: u32 }

#[repr(C)]
struct VkImageMemoryBarrier {
    s_type: u32, p_next: *const c_void,
    src_access: u32, dst_access: u32,
    old_layout: u32, new_layout: u32,
    src_family: u32, dst_family: u32,
    image: u64, subresource: VkImageSubresourceRange,
}

#[repr(C)]
struct VkImageSubresourceLayers { aspect: u32, mip_level: u32, base_layer: u32, layer_count: u32 }

#[repr(C)]
struct VkBufferImageCopy {
    buf_offset: u64, row_len: u32, img_height: u32,
    subresource: VkImageSubresourceLayers,
    img_offset: [i32; 3], img_extent: [u32; 3],
}

#[repr(C)]
struct VkSubmitInfo {
    s_type: u32, p_next: *const c_void,
    wait_sem_count: u32, p_wait_sems: *const u64, p_wait_stages: *const u32,
    cmd_count: u32, p_cmds: *const u64,
    signal_sem_count: u32, p_signal_sems: *const u64,
}

#[repr(C)]
struct VkFenceCreateInfo { s_type: u32, p_next: *const c_void, flags: u32 }

#[repr(C)] #[derive(Clone, Copy)]
struct VkQueueFamilyProperties { flags: u32, count: u32, timestamp_bits: u32, min_granularity: [u32; 3] }

#[repr(C)] #[derive(Clone, Copy)]
struct VkPipelineCacheCreateInfo {
    s_type: u32,
    p_next: *const c_void,
    flags: u32,
    initial_data_size: usize,
    p_initial_data: *const c_void,
}

#[repr(C)]
struct VkBaseIn { s_type: u32, p_next: *const VkBaseIn }

// ---- Host function pointer types used internally by our WSI swapchain ----

#[cfg(windows)]
macro_rules! vk_fn { (($($a:ty),*) -> $r:ty) => { unsafe extern "system" fn($($a),*) -> $r }; }
#[cfg(not(windows))]
macro_rules! vk_fn { (($($a:ty),*) -> $r:ty) => { unsafe extern "C" fn($($a),*) -> $r }; }

type PfnGetInstanceProcAddr = vk_fn!((u64, *const c_char) -> usize);
type PfnGetDeviceProcAddr = vk_fn!((u64, *const c_char) -> usize);
type PfnEnumInstExts = vk_fn!((*const c_char, *mut u32, *mut VkExtensionProperties) -> i32);
type PfnEnumPhysDevs = vk_fn!((u64, *mut u32, *mut u64) -> i32);
type PfnGetPhysProps = vk_fn!((u64, *mut u8) -> ());
type PfnEnumDevExts = vk_fn!((u64, *const c_char, *mut u32, *mut VkExtensionProperties) -> i32);
type PfnCreateInstance = vk_fn!((*const VkInstanceCreateInfo, *const c_void, *mut u64) -> i32);
type PfnDestroyInstance = vk_fn!((u64, *const c_void) -> ());
type PfnCreateDevice = vk_fn!((u64, *const VkDeviceCreateInfo, *const c_void, *mut u64) -> i32);
type PfnDestroyDevice = vk_fn!((u64, *const c_void) -> ());
type PfnGetPhysMemProps = vk_fn!((u64, *mut VkPhysicalDeviceMemoryProperties) -> ());
type PfnGetQueueFamilyProps = vk_fn!((u64, *mut u32, *mut VkQueueFamilyProperties) -> ());
type PfnGetDeviceQueue = vk_fn!((u64, u32, u32, *mut u64) -> ());
type PfnGetDeviceQueue2 = vk_fn!((u64, *const c_void, *mut u64) -> ());
type PfnSurfSupport = vk_fn!((u64, u32, u64, *mut u32) -> i32);
type PfnSurfCaps = vk_fn!((u64, u64, *mut VkSurfaceCapabilitiesKHR) -> i32);
type PfnSurfCaps2 = vk_fn!((u64, *const VkPhysicalDeviceSurfaceInfo2KHR, *mut c_void) -> i32);
type PfnSurfFormats = vk_fn!((u64, u64, *mut u32, *mut VkSurfaceFormatKHR) -> i32);
type PfnSurfFormats2 = vk_fn!((u64, *const VkPhysicalDeviceSurfaceInfo2KHR, *mut u32, *mut c_void) -> i32);
type PfnSurfModes = vk_fn!((u64, u64, *mut u32, *mut u32) -> i32);

struct DevFns {
    create_image: vk_fn!((u64, *const VkImageCreateInfo, *const c_void, *mut u64) -> i32),
    destroy_image: vk_fn!((u64, u64, *const c_void) -> ()),
    get_image_mem_req: vk_fn!((u64, u64, *mut VkMemoryRequirements) -> ()),
    bind_image_mem: vk_fn!((u64, u64, u64, u64) -> i32),
    create_buffer: vk_fn!((u64, *const VkBufferCreateInfo, *const c_void, *mut u64) -> i32),
    destroy_buffer: vk_fn!((u64, u64, *const c_void) -> ()),
    get_buffer_mem_req: vk_fn!((u64, u64, *mut VkMemoryRequirements) -> ()),
    bind_buffer_mem: vk_fn!((u64, u64, u64, u64) -> i32),
    alloc_mem: vk_fn!((u64, *const VkMemoryAllocateInfo, *const c_void, *mut u64) -> i32),
    free_mem: vk_fn!((u64, u64, *const c_void) -> ()),
    map_mem: vk_fn!((u64, u64, u64, u64, u32, *mut *mut u8) -> i32),
    unmap_mem: vk_fn!((u64, u64) -> ()),
    invalidate_mem: Option<vk_fn!((u64, u32, *const VkMappedMemoryRange) -> i32)>,
    create_pool: vk_fn!((u64, *const VkCommandPoolCreateInfo, *const c_void, *mut u64) -> i32),
    destroy_pool: vk_fn!((u64, u64, *const c_void) -> ()),
    alloc_cmds: vk_fn!((u64, *const VkCommandBufferAllocateInfo, *mut u64) -> i32),
    reset_cmd: vk_fn!((u64, u32) -> i32),
    begin_cmd: vk_fn!((u64, *const VkCommandBufferBeginInfo) -> i32),
    end_cmd: vk_fn!((u64) -> i32),
    cmd_barrier: vk_fn!((u64, u32, u32, u32, u32, *const c_void, u32, *const c_void, u32, *const VkImageMemoryBarrier) -> ()),
    cmd_copy_img_to_buf: vk_fn!((u64, u64, u32, u64, u32, *const VkBufferImageCopy) -> ()),
    create_fence: vk_fn!((u64, *const VkFenceCreateInfo, *const c_void, *mut u64) -> i32),
    destroy_fence: vk_fn!((u64, u64, *const c_void) -> ()),
    wait_fences: vk_fn!((u64, u32, *const u64, u32, u64) -> i32),
    reset_fences: vk_fn!((u64, u32, *const u64) -> i32),
    queue_submit: vk_fn!((u64, u32, *const VkSubmitInfo, u64) -> i32),
    device_wait_idle: vk_fn!((u64) -> i32),
    // Optional direct host WSI swapchain functions
    create_swapchain: Option<vk_fn!((u64, *const VkSwapchainCreateInfoKHR, *const c_void, *mut u64) -> i32)>,
    destroy_swapchain: Option<vk_fn!((u64, u64, *const c_void) -> ())>,
    get_swapchain_images: Option<vk_fn!((u64, u64, *mut u32, *mut u64) -> i32)>,
    acquire_next_image: Option<vk_fn!((u64, u64, u64, u64, u64, *mut u32) -> i32)>,
    acquire_next_image2: Option<vk_fn!((u64, *const VkAcquireNextImageInfoKHR, *mut u32) -> i32)>,
    queue_present: Option<vk_fn!((u64, *const VkPresentInfoKHR) -> i32)>,
    // Optional persistent disk pipeline cache & PSO creation functions
    create_pipeline_cache: Option<vk_fn!((u64, *const VkPipelineCacheCreateInfo, *const c_void, *mut u64) -> i32)>,
    destroy_pipeline_cache: Option<vk_fn!((u64, u64, *const c_void) -> ())>,
    get_pipeline_cache_data: Option<vk_fn!((u64, u64, *mut usize, *mut u8) -> i32)>,
    create_graphics_pipelines: Option<vk_fn!((u64, u64, u32, *const c_void, *const c_void, *mut u64) -> i32)>,
    create_compute_pipelines: Option<vk_fn!((u64, u64, u32, *const c_void, *const c_void, *mut u64) -> i32)>,
}

// ---- Tracked WSI and loader state ----

/// Number of pipelined staging slots in the fallback readback swapchain.
const RING: usize = 3;

struct Surf {
    instance: u64,
    nat: ndk::Held,
    /// Real host `VkSurfaceKHR` (e.g. from `VK_KHR_win32_surface`) when direct-to-window is active.
    host_surf: Option<u64>,
}

struct StagingSlot {
    buf: u64,
    mem: u64,
    ptr: *mut u8,
    cmd: u64,
    fence: u64,
    in_flight: bool,
}
unsafe impl Send for StagingSlot {}

struct ReadbackSwapchain {
    nat: ndk::Held,
    w: u32,
    h: u32,
    format: u32,
    coherent: bool,
    images: Vec<u64>,
    mems: Vec<u64>,
    pool: u64,
    slots: Vec<StagingSlot>,
    next: usize,
    ring_idx: usize,
    presented: u64,
}
unsafe impl Send for ReadbackSwapchain {}

enum SwapchainKind {
    Direct { host_sc: u64 },
    Readback(ReadbackSwapchain),
}

struct Swapchain {
    device: u64,
    _surface: u64,
    kind: SwapchainKind,
}
unsafe impl Send for Swapchain {}

struct Dev {
    instance: u64,
    phys: u64,
    host_swapchain: bool,
    cache_sig: u64,
    auto_cache: u64,
    guest_caches: Vec<u64>,
    mem_props: VkPhysicalDeviceMemoryProperties,
    queues: HashMap<u64, u32>,
    any_queue: u64,
    f: DevFns,
}

struct Entry {
    name: String,
    host: usize,
    fl: u16,
    alloc: i8,
    own: bool,
}

/// Static table of dynamically registered `vk*` function names (index = `hlt_id - a64::vk::FIRST`).
struct Table {
    entries: Vec<Entry>,
    by_name: HashMap<String, u16>,
}

const MAX_SLOTS: usize = 5000;
const META_OWN: u32 = 1 << 24;
const META_BLOCKING: u32 = 1 << 25;
const META_VALID: u32 = 1 << 26;

/// Lock-free hot-path dispatch tables mirrored from `Table` so `vk::call()` and worker hands
/// can invoke non-intercepted Vulkan functions without taking `TABLE` mutex or cloning `String`.
static FAST_HOST: [AtomicUsize; MAX_SLOTS] = [const { AtomicUsize::new(0) }; MAX_SLOTS];
static FAST_META: [AtomicU32; MAX_SLOTS] = [const { AtomicU32::new(0) }; MAX_SLOTS];

#[inline(always)]
fn pack_meta(fl: u16, alloc: i8, own: bool, blocking: bool) -> u32 {
    (fl as u32)
        | (((alloc as u8) as u32) << 16)
        | if own { META_OWN } else { 0 }
        | if blocking { META_BLOCKING } else { 0 }
        | META_VALID
}

/// Vulkan calls that may block waiting on the GPU or spend milliseconds compiling shaders/pipelines.
/// Running these under `hands::aside()` (or outside `BIG` on worker hands) prevents stalling other VM threads.
fn is_blocking(n: &str) -> bool {
    matches!(
        n,
        "vkWaitForFences"
            | "vkQueueWaitIdle"
            | "vkDeviceWaitIdle"
            | "vkWaitSemaphores"
            | "vkWaitSemaphoresKHR"
            | "vkCreateGraphicsPipelines"
            | "vkCreateComputePipelines"
            | "vkCreateRayTracingPipelinesKHR"
            | "vkCreateRayTracingPipelinesNV"
            | "vkCreateShaderModule"
            | "vkCreatePipelineCache"
            | "vkQueueSubmit"
            | "vkQueueSubmit2"
            | "vkQueueSubmit2KHR"
            | "vkAllocateMemory"
            | "vkMapMemory"
            | "vkFlushMappedMemoryRanges"
            | "vkInvalidateMappedMemoryRanges"
    )
}

/// Lock-free lookup for non-intercepted, already-resolved Vulkan functions.
/// Returns `Some((host_fn, float_mask, alloc_arg_idx, is_blocking))`.
#[inline(always)]
pub fn fast_entry(slot: u16) -> Option<(usize, u16, i8, bool)> {
    let idx = slot as usize;
    if idx >= MAX_SLOTS { return None; }
    let host = FAST_HOST[idx].load(Ordering::Acquire);
    if host == 0 { return None; }
    let meta = FAST_META[idx].load(Ordering::Relaxed);
    if (meta & (META_VALID | META_OWN)) != META_VALID { return None; }
    Some((host, meta as u16, ((meta >> 16) as u8) as i8, (meta & META_BLOCKING) != 0))
}

/// Invoke a resolved host Vulkan function pointer directly using ARM64->x86-64 ABI thunking.
#[inline(always)]
pub unsafe fn call_raw(host: usize, fl: u16, a: &Args) -> u64 {
    raw(host, fl, a)
}

/// Runtime Vulkan loader & WSI state (loaded lazily on first Vulkan call).
struct State {
    drv: Option<Box<dyn Driver>>,
    failed: bool,
    gipa: Option<PfnGetInstanceProcAddr>,
    gdpa: Option<PfnGetDeviceProcAddr>,
    instances: Vec<u64>,
    host_surface: bool,
    host_wsi_ext: Option<&'static str>,
    devs: HashMap<u64, Dev>,
    queue_dev: HashMap<u64, u64>,
    surfs: HashMap<u64, Surf>,
    swaps: HashMap<u64, Swapchain>,
    next_handle: u64,
}
unsafe impl Send for State {}

impl Default for State {
    fn default() -> Self {
        Self {
            drv: None, failed: false, gipa: None, gdpa: None,
            instances: vec![], host_surface: false, host_wsi_ext: None,
            devs: HashMap::new(), queue_dev: HashMap::new(),
            surfs: HashMap::new(), swaps: HashMap::new(),
            next_handle: 1,
        }
    }
}

static TABLE: OnceLock<Mutex<Table>> = OnceLock::new();
static STATE: OnceLock<Mutex<State>> = OnceLock::new();
static PCACHE_DIR: OnceLock<Mutex<Option<std::path::PathBuf>>> = OnceLock::new();
static PCACHE_HITS: AtomicU64 = AtomicU64::new(0);
static PCACHE_SAVES: AtomicU64 = AtomicU64::new(0);

const PCACHE_MAGIC: u64 = 0x5444_564b_5043_3031; // "TDVKPC01"
const PCACHE_HDR: usize = 24;
const PCACHE_MAX_BYTES: usize = 64 << 20;

/// Override the persistent disk Vulkan pipeline cache directory (used by tests or custom launchers).
pub fn set_pipeline_cache_dir(dir: Option<std::path::PathBuf>) {
    let lock = PCACHE_DIR.get_or_init(|| Mutex::new(None));
    *lock.lock().unwrap_or_else(|e| e.into_inner()) = dir;
}

/// Persistent Vulkan pipeline cache counters: `(disk_seed_hits, disk_saves)`.
pub fn pipeline_cache_stats() -> (u64, u64) {
    (PCACHE_HITS.load(Ordering::Relaxed), PCACHE_SAVES.load(Ordering::Relaxed))
}

fn pcache_file(sig: u64) -> Option<std::path::PathBuf> {
    if sig == 0 { return None; }
    if let Some(lock) = PCACHE_DIR.get() {
        if let Some(dir) = lock.lock().unwrap_or_else(|e| e.into_inner()).clone() {
            return Some(dir.join(format!("{sig:016x}.vkpc")));
        }
    }
    let data = std::env::var("TINYDROID_DATA").ok()?;
    if data.is_empty() { return None; }
    Some(std::path::PathBuf::from(data).join("data").join("cache").join("td_vk_pipelines").join(format!("{sig:016x}.vkpc")))
}

fn load_pcache_blob(sig: u64) -> Option<Vec<u8>> {
    let path = pcache_file(sig)?;
    let bytes = std::fs::read(&path).ok()?;
    if bytes.len() < PCACHE_HDR { return None; }
    let magic = u64::from_le_bytes(bytes[0..8].try_into().ok()?);
    let file_sig = u64::from_le_bytes(bytes[8..16].try_into().ok()?);
    let len = u64::from_le_bytes(bytes[16..24].try_into().ok()?) as usize;
    if magic != PCACHE_MAGIC || file_sig != sig || len == 0 || len > PCACHE_MAX_BYTES || bytes.len() != PCACHE_HDR + len {
        let _ = std::fs::remove_file(&path);
        return None;
    }
    Some(bytes[PCACHE_HDR..].to_vec())
}

fn save_pcache_blob(sig: u64, blob: &[u8]) -> bool {
    if blob.is_empty() || blob.len() > PCACHE_MAX_BYTES { return false; }
    let Some(path) = pcache_file(sig) else { return false };
    // Never overwrite a larger/warmer persisted cache with a smaller or header-only cache.
    if let Ok(meta) = std::fs::metadata(&path) {
        if meta.len() >= (PCACHE_HDR + blob.len()) as u64 {
            return false;
        }
    }
    if let Some(parent) = path.parent() {
        if std::fs::create_dir_all(parent).is_err() { return false; }
    }
    let mut out = Vec::with_capacity(PCACHE_HDR + blob.len());
    out.extend_from_slice(&PCACHE_MAGIC.to_le_bytes());
    out.extend_from_slice(&sig.to_le_bytes());
    out.extend_from_slice(&(blob.len() as u64).to_le_bytes());
    out.extend_from_slice(blob);
    let tmp = path.with_extension("tmp");
    if std::fs::write(&tmp, &out).is_ok() && std::fs::rename(&tmp, &path).is_ok() {
        PCACHE_SAVES.fetch_add(1, Ordering::Relaxed);
        return true;
    }
    let _ = std::fs::remove_file(&tmp);
    false
}

fn device_cache_sig(phys: u64) -> u64 {
    let gp = resolve_host(0, 0, "vkGetPhysicalDeviceProperties");
    if gp == 0 { return 0; }
    let gf: PfnGetPhysProps = unsafe { std::mem::transmute(gp) };
    let mut props = [0u8; 1024];
    unsafe { gf(phys, props.as_mut_ptr()); }
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    // Hash apiVersion, driverVersion, vendorID, deviceID (0..16) and pipelineCacheUUID (276..292)
    for &b in props[0..16].iter().chain(props[276..292].iter()) {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

fn persist_host_cache(
    dev_h: u64,
    cache: u64,
    sig: u64,
    get_data: vk_fn!((u64, u64, *mut usize, *mut u8) -> i32),
) {
    if cache == 0 || sig == 0 { return; }
    let mut sz = 0usize;
    let r = crate::hands::aside(|| unsafe { get_data(dev_h, cache, &mut sz, ptr::null_mut()) });
    if r != VK_SUCCESS || sz == 0 || sz > PCACHE_MAX_BYTES { return; }
    let mut buf = vec![0u8; sz];
    let r = crate::hands::aside(|| unsafe { get_data(dev_h, cache, &mut sz, buf.as_mut_ptr()) });
    if r == VK_SUCCESS && sz > 0 {
        buf.truncate(sz);
        save_pcache_blob(sig, &buf);
    }
}

/// Optional `TINYDROID_PACING` preference for direct Vulkan swapchain present modes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum VkPace { Auto, Unlocked, Vsync, Mailbox }
fn vk_pace() -> VkPace {
    static MODE: OnceLock<VkPace> = OnceLock::new();
    *MODE.get_or_init(|| {
        let Ok(v) = std::env::var("TINYDROID_PACING") else { return VkPace::Auto };
        match v.trim().to_ascii_lowercase().as_str() {
            "unlocked" | "off" | "0" => VkPace::Unlocked,
            "vsync" | "fifo" | "1" => VkPace::Vsync,
            "mailbox" | "paced" => VkPace::Mailbox,
            _ => VkPace::Auto,
        }
    })
}

fn table() -> &'static Mutex<Table> {
    TABLE.get_or_init(|| Mutex::new(Table { entries: vec![], by_name: HashMap::new() }))
}
fn state() -> &'static Mutex<State> {
    STATE.get_or_init(|| Mutex::new(State::default()))
}

/// Functions intercepted in Rust (WSI, extension filtering, proc lookup, ARM64 callback protection).
pub fn is_intercepted(n: &str) -> bool {
    matches!(
        n,
        "vkEnumerateInstanceVersion"
            | "vkEnumerateInstanceExtensionProperties"
            | "vkCreateInstance"
            | "vkDestroyInstance"
            | "vkEnumeratePhysicalDevices"
            | "vkEnumerateDeviceExtensionProperties"
            | "vkCreateDevice"
            | "vkDestroyDevice"
            | "vkGetDeviceQueue"
            | "vkGetDeviceQueue2"
            | "vkCreateAndroidSurfaceKHR"
            | "vkDestroySurfaceKHR"
            | "vkGetPhysicalDeviceSurfaceSupportKHR"
            | "vkGetPhysicalDeviceSurfaceCapabilitiesKHR"
            | "vkGetPhysicalDeviceSurfaceCapabilities2KHR"
            | "vkGetPhysicalDeviceSurfaceFormatsKHR"
            | "vkGetPhysicalDeviceSurfaceFormats2KHR"
            | "vkGetPhysicalDeviceSurfacePresentModesKHR"
            | "vkCreateSwapchainKHR"
            | "vkDestroySwapchainKHR"
            | "vkGetSwapchainImagesKHR"
            | "vkAcquireNextImageKHR"
            | "vkAcquireNextImage2KHR"
            | "vkQueuePresentKHR"
            | "vkGetRefreshCycleDurationGOOGLE"
            | "vkGetPastPresentationTimingGOOGLE"
            | "vkCreatePipelineCache"
            | "vkDestroyPipelineCache"
            | "vkCreateGraphicsPipelines"
            | "vkCreateComputePipelines"
            | "vkCreateDebugUtilsMessengerEXT"
            | "vkDestroyDebugUtilsMessengerEXT"
            | "vkCreateDebugReportCallbackEXT"
            | "vkDestroyDebugReportCallbackEXT"
    )
}

/// Register or look up a `vk*` function slot (`0..5000`).
pub fn register(name: &str) -> Option<u16> {
    if !name.starts_with("vk") { return None; }
    let mut t = table().lock().unwrap();
    if let Some(&k) = t.by_name.get(name) { return Some(k); }
    if t.entries.len() >= 4990 { return None; }
    let k = t.entries.len() as u16;
    let fl = float_mask(name);
    let alloc = alloc_arg(name);
    let own = is_intercepted(name);
    let blocking = is_blocking(name);
    t.entries.push(Entry {
        name: name.to_string(),
        host: 0,
        fl,
        alloc,
        own,
    });
    FAST_META[k as usize].store(pack_meta(fl, alloc, own, blocking), Ordering::Release);
    FAST_HOST[k as usize].store(0, Ordering::Release);
    t.by_name.insert(name.to_string(), k);
    Some(k)
}

pub fn name(slot: u16) -> String {
    table().lock().unwrap().entries.get(slot as usize).map_or("?".into(), |e| e.name.clone())
}

fn ensure_loader(vm: &mut Vm) -> bool {
    let st = state().lock().unwrap();
    if st.gipa.is_some() { return true; }
    if st.failed || disabled() { return false; }
    drop(st);
    let opened = vm.host.vk();
    let mut st = state().lock().unwrap();
    if st.gipa.is_some() { return true; }
    match opened {
        Ok(mut drv) => {
            let gipa = drv.addr(c"vkGetInstanceProcAddr");
            let gdpa = drv.addr(c"vkGetDeviceProcAddr");
            if gipa == 0 {
                st.failed = true;
                drop(st);
                vm.log(5, "vk", "host Vulkan library has no vkGetInstanceProcAddr");
                return false;
            }
            st.gipa = Some(unsafe { std::mem::transmute::<usize, PfnGetInstanceProcAddr>(gipa) });
            if gdpa != 0 { st.gdpa = Some(unsafe { std::mem::transmute::<usize, PfnGetDeviceProcAddr>(gdpa) }); }
            st.drv = Some(drv);
            drop(st);
            vm.log(4, "vk", "loaded host Vulkan driver");
            true
        }
        Err(e) => {
            st.failed = true;
            drop(st);
            vm.log(4, "vk", &format!("no host Vulkan driver: {e}"));
            false
        }
    }
}

fn resolve_host(instance: u64, device: u64, name: &str) -> usize {
    let Ok(cs) = CString::new(name) else { return 0 };
    let mut st = state().lock().unwrap();
    if device != 0 {
        if let Some(gdpa) = st.gdpa {
            let p = unsafe { gdpa(device, cs.as_ptr()) };
            if p != 0 { return p; }
        }
    }
    if let Some(gipa) = st.gipa {
        if instance != 0 {
            let p = unsafe { gipa(instance, cs.as_ptr()) };
            if p != 0 { return p; }
        }
        for &inst in &st.instances {
            let p = unsafe { gipa(inst, cs.as_ptr()) };
            if p != 0 { return p; }
        }
        let p = unsafe { gipa(0, cs.as_ptr()) };
        if p != 0 { return p; }
    }
    if device == 0 {
        if let Some(gdpa) = st.gdpa {
            for &dev in st.devs.keys() {
                let p = unsafe { gdpa(dev, cs.as_ptr()) };
                if p != 0 { return p; }
            }
        }
    }
    if let Some(drv) = st.drv.as_mut() {
        return drv.addr(&cs);
    }
    0
}

fn set_host_addr(slot: u16, addr: usize) {
    let mut t = table().lock().unwrap();
    if let Some(e) = t.entries.get_mut(slot as usize) {
        if addr != 0 {
            e.host = addr;
            if (slot as usize) < MAX_SLOTS {
                FAST_HOST[slot as usize].store(addr, Ordering::Release);
            }
        }
    }
}

fn clear_cached_host_addrs() {
    let mut t = table().lock().unwrap();
    for (i, e) in t.entries.iter_mut().enumerate() {
        e.host = 0;
        if i < MAX_SLOTS {
            FAST_HOST[i].store(0, Ordering::Release);
        }
    }
}

/// Resolve a function for `vkGetInstanceProcAddr` or `vkGetDeviceProcAddr`.
/// Returns `Some(slot)` if the function is available (either intercepted or provided by host).
pub fn proc_addr(vm: &mut Vm, instance: u64, device: u64, name: &str) -> Option<u16> {
    if !name.starts_with("vk") { return None; }
    // Vulkan spec: when instance == NULL (and device == NULL), only global commands are resolvable.
    if instance == 0 && device == 0 {
        return match name {
            "vkCreateInstance" | "vkEnumerateInstanceVersion" | "vkEnumerateInstanceExtensionProperties" | "vkEnumerateInstanceLayerProperties" => register(name),
            _ => None,
        };
    }
    if is_intercepted(name) {
        // Only advertise Android WSI / device functions once the host driver is usable
        if !ensure_loader(vm) { return None; }
        return register(name);
    }
    if !ensure_loader(vm) { return None; }
    let p = resolve_host(instance, device, name);
    if p == 0 { return None; }
    let slot = register(name)?;
    set_host_addr(slot, p);
    Some(slot)
}

/// Dispatch a Vulkan call from ARM64 (or tests).
pub fn call(vm: &mut Vm, slot: u16, a: &Args) -> u64 {
    // Lock-free hot path: zero mutexes, zero String clones, zero Args copy when no pAllocator needs zeroing.
    if let Some((host, fl, alloc, blocking)) = fast_entry(slot) {
        if alloc < 0 {
            return if blocking {
                crate::hands::aside(|| unsafe { raw(host, fl, a) })
            } else {
                unsafe { raw(host, fl, a) }
            };
        }
        let mut args = *a;
        if (alloc as usize) < args.i.len() {
            args.i[alloc as usize] = 0;
        }
        return if blocking {
            crate::hands::aside(|| unsafe { raw(host, fl, &args) })
        } else {
            unsafe { raw(host, fl, &args) }
        };
    }
    let (name, mut host, fl, alloc, own) = {
        let t = table().lock().unwrap();
        let Some(e) = t.entries.get(slot as usize) else { return res(VK_ERROR_INCOMPATIBLE_DRIVER) };
        (e.name.clone(), e.host, e.fl, e.alloc, e.own)
    };
    if own {
        return intercept(vm, &name, a);
    }
    if !ensure_loader(vm) { return res(VK_ERROR_INCOMPATIBLE_DRIVER); }
    if host == 0 {
        // If arg 0 is a known VkDevice, prefer vkGetDeviceProcAddr
        let dev = {
            let st = state().lock().unwrap();
            if st.devs.contains_key(&a.i[0]) { a.i[0] } else { *st.queue_dev.get(&a.i[0]).unwrap_or(&0) }
        };
        host = resolve_host(0, dev, &name);
        if host == 0 {
            vm.log(5, "vk", &format!("{name}: not available on host Vulkan driver"));
            return res(VK_ERROR_EXTENSION_NOT_PRESENT);
        }
        set_host_addr(slot, host);
    }
    let blocking = is_blocking(&name);
    let mut args = *a;
    if alloc >= 0 && (alloc as usize) < args.i.len() {
        args.i[alloc as usize] = 0;
    }
    if blocking {
        crate::hands::aside(|| unsafe { raw(host, fl, &args) })
    } else {
        unsafe { raw(host, fl, &args) }
    }
}

// ---- Intercepted Vulkan functions ----

fn intercept(vm: &mut Vm, name: &str, a: &Args) -> u64 {
    match name {
        "vkEnumerateInstanceVersion" => on_enum_version(vm, a),
        "vkEnumerateInstanceExtensionProperties" => on_enum_inst_exts(vm, a),
        "vkCreateInstance" => on_create_instance(vm, a),
        "vkDestroyInstance" => on_destroy_instance(a),
        "vkEnumeratePhysicalDevices" => on_enum_phys_devs(a),
        "vkEnumerateDeviceExtensionProperties" => on_enum_dev_exts(vm, a),
        "vkCreateDevice" => on_create_device(vm, a),
        "vkDestroyDevice" => on_destroy_device(a),
        "vkGetDeviceQueue" => on_get_device_queue(a),
        "vkGetDeviceQueue2" => on_get_device_queue2(a),
        "vkCreateAndroidSurfaceKHR" => on_create_android_surface(vm, a),
        "vkDestroySurfaceKHR" => on_destroy_surface(a),
        "vkGetPhysicalDeviceSurfaceSupportKHR" => on_surface_support(a),
        "vkGetPhysicalDeviceSurfaceCapabilitiesKHR" => on_surface_caps(a),
        "vkGetPhysicalDeviceSurfaceCapabilities2KHR" => on_surface_caps2(a),
        "vkGetPhysicalDeviceSurfaceFormatsKHR" => on_surface_formats(a),
        "vkGetPhysicalDeviceSurfaceFormats2KHR" => on_surface_formats2(a),
        "vkGetPhysicalDeviceSurfacePresentModesKHR" => on_surface_present_modes(a),
        "vkCreateSwapchainKHR" => on_create_swapchain(vm, a),
        "vkDestroySwapchainKHR" => on_destroy_swapchain(a),
        "vkGetSwapchainImagesKHR" => on_get_swapchain_images(a),
        "vkAcquireNextImageKHR" => on_acquire_next_image(a),
        "vkAcquireNextImage2KHR" => on_acquire_next_image2(a),
        "vkQueuePresentKHR" => on_queue_present(vm, a),
        // Android Frame Pacing / Swappy (`VK_GOOGLE_display_timing`)
        "vkGetRefreshCycleDurationGOOGLE" => {
            if a.i[2] >= 4096 {
                // Report actual monitor/Choreographer refresh duration (e.g. 8.33ms @ 120Hz, 6.94ms @ 144Hz, 16.67ms @ 60Hz)
                let dur = {
                    let _ = crate::fw::pulse::next(vm);
                    vm.ext.fw.pulse.every().clamp(1_000_000, 100_000_000)
                };
                unsafe { (a.i[2] as usize as *mut u64).write_unaligned(dur); }
            }
            res(VK_SUCCESS)
        }
        "vkGetPastPresentationTimingGOOGLE" => {
            if a.i[2] >= 4096 {
                unsafe { (a.i[2] as usize as *mut u32).write_unaligned(0); }
            }
            res(VK_SUCCESS)
        }
        "vkCreatePipelineCache" => on_create_pipeline_cache(a),
        "vkDestroyPipelineCache" => on_destroy_pipeline_cache(a),
        "vkCreateGraphicsPipelines" => on_create_pipelines(a, false),
        "vkCreateComputePipelines" => on_create_pipelines(a, true),
        // Debug callbacks contain ARM64 function pointers; return a harmless dummy handle
        "vkCreateDebugUtilsMessengerEXT" | "vkCreateDebugReportCallbackEXT" => {
            if a.i[3] >= 4096 {
                let mut st = state().lock().unwrap();
                let h = 0x7d00_0000 + st.next_handle;
                st.next_handle += 1;
                unsafe { (a.i[3] as usize as *mut u64).write_unaligned(h); }
            }
            res(VK_SUCCESS)
        }
        "vkDestroyDebugUtilsMessengerEXT" | "vkDestroyDebugReportCallbackEXT" => 0,
        _ => res(VK_ERROR_INCOMPATIBLE_DRIVER),
    }
}

fn on_enum_version(vm: &mut Vm, a: &Args) -> u64 {
    let out = a.i[0] as usize as *mut u32;
    if out.is_null() { return res(VK_SUCCESS); }
    if ensure_loader(vm) {
        let p = resolve_host(0, 0, "vkEnumerateInstanceVersion");
        if p != 0 { return unsafe { raw(p, 0, a) }; }
    }
    unsafe { out.write_unaligned(1 << 22 | 1 << 12); }
    res(VK_SUCCESS)
}

fn query_host_inst_exts(layer: *const c_char) -> Result<Vec<VkExtensionProperties>, i32> {
    let p = resolve_host(0, 0, "vkEnumerateInstanceExtensionProperties");
    if p == 0 { return Err(VK_ERROR_INCOMPATIBLE_DRIVER); }
    let f: PfnEnumInstExts = unsafe { std::mem::transmute(p) };
    let mut n = 0u32;
    let r = unsafe { f(layer, &mut n, ptr::null_mut()) };
    if r < 0 { return Err(r); }
    let mut v = vec![VkExtensionProperties::default(); n as usize];
    if n > 0 {
        let r = unsafe { f(layer, &mut n, v.as_mut_ptr()) };
        if r < 0 { return Err(r); }
        v.truncate(n as usize);
    }
    Ok(v)
}

fn write_ext_list(v: &[VkExtensionProperties], count_ptr: u64, out_ptr: u64) -> u64 {
    if count_ptr < 4096 { return res(VK_ERROR_INITIALIZATION_FAILED); }
    let cp = count_ptr as usize as *mut u32;
    if out_ptr < 4096 {
        unsafe { cp.write_unaligned(v.len() as u32); }
        return res(VK_SUCCESS);
    }
    let cap = unsafe { cp.read_unaligned() } as usize;
    let n = cap.min(v.len());
    let dst = out_ptr as usize as *mut VkExtensionProperties;
    for (i, e) in v.iter().take(n).enumerate() {
        unsafe { dst.add(i).write_unaligned(*e); }
    }
    unsafe { cp.write_unaligned(n as u32); }
    res(if n < v.len() { VK_INCOMPLETE } else { VK_SUCCESS })
}

fn on_enum_inst_exts(vm: &mut Vm, a: &Args) -> u64 {
    let layer = a.i[0] as usize as *const c_char;
    if !ensure_loader(vm) {
        if a.i[1] >= 4096 { unsafe { (a.i[1] as usize as *mut u32).write_unaligned(0); } }
        return res(VK_SUCCESS);
    }
    let mut exts = match query_host_inst_exts(layer) { Ok(v) => v, Err(e) => return res(e) };
    // Only inject WSI extensions for the default (null) layer
    if layer.is_null() {
        let has = |list: &[VkExtensionProperties], name: &str| list.iter().any(|e| e.as_str() == name);
        if !has(&exts, "VK_KHR_surface") { exts.push(VkExtensionProperties::from_name("VK_KHR_surface", 25)); }
        if !has(&exts, "VK_KHR_android_surface") { exts.push(VkExtensionProperties::from_name("VK_KHR_android_surface", 6)); }
    }
    write_ext_list(&exts, a.i[1], a.i[2])
}

/// Skip `pNext` entries that hold ARM64 function pointers (debug callbacks) on `vkCreateInstance`.
unsafe fn safe_pnext(mut p: *const c_void) -> *const c_void {
    while !p.is_null() {
        let h = &*(p as *const VkBaseIn);
        if matches!(h.s_type, VK_STYPE_DEBUG_UTILS_MESSENGER_CREATE_INFO_EXT | VK_STYPE_DEBUG_REPORT_CALLBACK_CREATE_INFO_EXT) {
            p = h.p_next as *const c_void;
        } else {
            break;
        }
    }
    p
}

fn on_create_instance(vm: &mut Vm, a: &Args) -> u64 {
    if a.i[0] < 4096 || a.i[2] < 4096 { return res(VK_ERROR_INITIALIZATION_FAILED); }
    if !ensure_loader(vm) { return res(VK_ERROR_INCOMPATIBLE_DRIVER); }
    let p = resolve_host(0, 0, "vkCreateInstance");
    if p == 0 { return res(VK_ERROR_INCOMPATIBLE_DRIVER); }
    let f: PfnCreateInstance = unsafe { std::mem::transmute(p) };
    let host_exts = query_host_inst_exts(ptr::null()).unwrap_or_default();
    let host_has_surface = host_exts.iter().any(|e| e.as_str() == "VK_KHR_surface");
    let drv_wsi_ext = state().lock().unwrap().drv.as_ref().and_then(|d| d.surface_ext());
    let host_wsi_ext = drv_wsi_ext.filter(|&wsi| host_has_surface && host_exts.iter().any(|e| e.as_str() == wsi));
    let wsi_cstr = host_wsi_ext.and_then(|s| CString::new(s).ok());

    let info = unsafe { (a.i[0] as usize as *const VkInstanceCreateInfo).read_unaligned() };
    let mut keep: Vec<*const c_char> = Vec::with_capacity(info.ext_count as usize + 1);
    let mut wants_android_surface = false;
    let mut has_wsi_already = false;
    let mut dropped_exts: Vec<String> = vec![];
    for i in 0..info.ext_count as usize {
        let s_ptr = unsafe { *info.pp_exts.add(i) };
        if s_ptr.is_null() { continue; }
        let s = unsafe { CStr::from_ptr(s_ptr) }.to_string_lossy();
        if s == "VK_KHR_android_surface" { wants_android_surface = true; continue; }
        if s == "VK_KHR_surface" && !host_has_surface { continue; }
        if !host_exts.iter().any(|e| e.as_str() == s) {
            dropped_exts.push(s.into_owned());
            continue;
        }
        if host_wsi_ext.is_some_and(|w| w == s) { has_wsi_already = true; }
        keep.push(s_ptr);
    }
    if wants_android_surface && !has_wsi_already {
        if let Some(ref c) = wsi_cstr {
            keep.push(c.as_ptr());
        }
    }
    if !dropped_exts.is_empty() && verbose() {
        vm.log(4, "vk", &format!("vkCreateInstance stripped unsupported extensions: {}", dropped_exts.join(", ")));
    }
    let keep_layers = allow_layers();
    let patched = VkInstanceCreateInfo {
        p_next: unsafe { safe_pnext(info.p_next) },
        layer_count: if keep_layers { info.layer_count } else { 0 },
        pp_layers: if keep_layers { info.pp_layers } else { ptr::null() },
        ext_count: keep.len() as u32,
        pp_exts: if keep.is_empty() { ptr::null() } else { keep.as_ptr() },
        ..info
    };
    let mut inst = 0u64;
    let r = unsafe { f(&patched, ptr::null(), &mut inst) };
    if r == VK_SUCCESS {
        if a.i[2] >= 4096 { unsafe { (a.i[2] as usize as *mut u64).write_unaligned(inst); } }
        let mut st = state().lock().unwrap();
        st.host_surface = host_has_surface;
        st.host_wsi_ext = if wants_android_surface { host_wsi_ext } else { None };
        if !st.instances.contains(&inst) { st.instances.push(inst); }
        if verbose() { drop(st); vm.log(4, "vk", &format!("vkCreateInstance -> {inst:#x} (host_surface={host_has_surface}, wsi={host_wsi_ext:?})")); }
    } else {
        vm.log(5, "vk", &format!("vkCreateInstance failed: {r}"));
    }
    res(r)
}

fn on_destroy_instance(a: &Args) -> u64 {
    let inst = a.i[0];
    if inst == 0 { return 0; }
    let p = resolve_host(inst, 0, "vkDestroyInstance");
    {
        let mut st = state().lock().unwrap();
        let gipa = st.gipa.map_or(0, |f| f as usize);
        let dead_surfs: Vec<u64> = st.surfs.values().filter(|s| s.instance == inst).filter_map(|s| s.host_surf).collect();
        if let Some(drv) = st.drv.as_mut() {
            for hs in dead_surfs { drv.destroy_surface(inst, gipa, hs); }
        }
        st.surfs.retain(|_, s| s.instance != inst);
        st.instances.retain(|&i| i != inst);
    }
    clear_cached_host_addrs();
    if p != 0 {
        let f: PfnDestroyInstance = unsafe { std::mem::transmute(p) };
        unsafe { f(inst, ptr::null()); }
    }
    0
}

fn query_host_dev_exts(phys: u64, layer: *const c_char) -> Result<Vec<VkExtensionProperties>, i32> {
    let p = resolve_host(0, 0, "vkEnumerateDeviceExtensionProperties");
    if p == 0 { return Err(VK_ERROR_INCOMPATIBLE_DRIVER); }
    let f: PfnEnumDevExts = unsafe { std::mem::transmute(p) };
    let mut n = 0u32;
    let r = unsafe { f(phys, layer, &mut n, ptr::null_mut()) };
    if r < 0 { return Err(r); }
    let mut v = vec![VkExtensionProperties::default(); n as usize];
    if n > 0 {
        let r = unsafe { f(phys, layer, &mut n, v.as_mut_ptr()) };
        if r < 0 { return Err(r); }
        v.truncate(n as usize);
    }
    Ok(v)
}

/// Sort host physical devices so mobile games picking `pdevs[0]` always get the best discrete GPU
/// (highest Vulkan API version first) instead of an integrated GPU or software renderer.
fn on_enum_phys_devs(a: &Args) -> u64 {
    let (inst, count_p, out_p) = (a.i[0], a.i[1], a.i[2]);
    if count_p < 4096 { return res(VK_ERROR_INITIALIZATION_FAILED); }
    let p = resolve_host(inst, 0, "vkEnumeratePhysicalDevices");
    if p == 0 { return res(VK_ERROR_INCOMPATIBLE_DRIVER); }
    let f: PfnEnumPhysDevs = unsafe { std::mem::transmute(p) };
    let mut n = 0u32;
    let r = unsafe { f(inst, &mut n, ptr::null_mut()) };
    if r < 0 { return res(r); }
    let cp = count_p as usize as *mut u32;
    if out_p < 4096 {
        unsafe { cp.write_unaligned(n); }
        return res(VK_SUCCESS);
    }
    let mut pdevs = vec![0u64; n as usize];
    if n > 0 {
        let r = unsafe { f(inst, &mut n, pdevs.as_mut_ptr()) };
        if r < 0 { return res(r); }
        pdevs.truncate(n as usize);
        if pdevs.len() > 1 {
            let gp = resolve_host(inst, 0, "vkGetPhysicalDeviceProperties");
            if gp != 0 {
                let gf: PfnGetPhysProps = unsafe { std::mem::transmute(gp) };
                let score = |pd: u64| -> (u8, std::cmp::Reverse<u32>) {
                    let mut props = [0u8; 1024];
                    unsafe { gf(pd, props.as_mut_ptr()); }
                    let api = u32::from_le_bytes(props[0..4].try_into().unwrap());
                    let dtype = u32::from_le_bytes(props[16..20].try_into().unwrap());
                    // 2=DISCRETE_GPU, 1=INTEGRATED_GPU, 3=VIRTUAL_GPU, 0=OTHER, 4=CPU
                    let rank = match dtype { 2 => 0, 1 => 1, 3 => 2, 0 => 3, _ => 4 };
                    (rank, std::cmp::Reverse(api))
                };
                pdevs.sort_by_key(|&pd| score(pd));
            }
        }
    }
    let cap = unsafe { cp.read_unaligned() } as usize;
    let take = cap.min(pdevs.len());
    let dst = out_p as usize as *mut u64;
    for (i, &pd) in pdevs.iter().take(take).enumerate() {
        unsafe { dst.add(i).write_unaligned(pd); }
    }
    unsafe { cp.write_unaligned(take as u32); }
    res(if take < pdevs.len() { VK_INCOMPLETE } else { VK_SUCCESS })
}

fn on_enum_dev_exts(vm: &mut Vm, a: &Args) -> u64 {
    if !ensure_loader(vm) { return res(VK_ERROR_INCOMPATIBLE_DRIVER); }
    let phys = a.i[0];
    let layer = a.i[1] as usize as *const c_char;
    let mut exts = match query_host_dev_exts(phys, layer) { Ok(v) => v, Err(e) => return res(e) };
    if layer.is_null() {
        if !exts.iter().any(|e| e.as_str() == "VK_KHR_swapchain") {
            exts.push(VkExtensionProperties::from_name("VK_KHR_swapchain", 70));
        }
        if !exts.iter().any(|e| e.as_str() == "VK_GOOGLE_display_timing") {
            exts.push(VkExtensionProperties::from_name("VK_GOOGLE_display_timing", 1));
        }
    }
    write_ext_list(&exts, a.i[2], a.i[3])
}

fn load_dev_fns(dev: u64) -> Option<DevFns> {
    macro_rules! ld { ($n:literal) => { { let p = resolve_host(0, dev, $n); if p == 0 { return None; } unsafe { std::mem::transmute(p) } } } }
    macro_rules! opt { ($n:literal) => { { let p = resolve_host(0, dev, $n); if p == 0 { None } else { Some(unsafe { std::mem::transmute(p) }) } } } }
    Some(DevFns {
        create_image: ld!("vkCreateImage"),
        destroy_image: ld!("vkDestroyImage"),
        get_image_mem_req: ld!("vkGetImageMemoryRequirements"),
        bind_image_mem: ld!("vkBindImageMemory"),
        create_buffer: ld!("vkCreateBuffer"),
        destroy_buffer: ld!("vkDestroyBuffer"),
        get_buffer_mem_req: ld!("vkGetBufferMemoryRequirements"),
        bind_buffer_mem: ld!("vkBindBufferMemory"),
        alloc_mem: ld!("vkAllocateMemory"),
        free_mem: ld!("vkFreeMemory"),
        map_mem: ld!("vkMapMemory"),
        unmap_mem: ld!("vkUnmapMemory"),
        invalidate_mem: opt!("vkInvalidateMappedMemoryRanges"),
        create_pool: ld!("vkCreateCommandPool"),
        destroy_pool: ld!("vkDestroyCommandPool"),
        alloc_cmds: ld!("vkAllocateCommandBuffers"),
        reset_cmd: ld!("vkResetCommandBuffer"),
        begin_cmd: ld!("vkBeginCommandBuffer"),
        end_cmd: ld!("vkEndCommandBuffer"),
        cmd_barrier: ld!("vkCmdPipelineBarrier"),
        cmd_copy_img_to_buf: ld!("vkCmdCopyImageToBuffer"),
        create_fence: ld!("vkCreateFence"),
        destroy_fence: ld!("vkDestroyFence"),
        wait_fences: ld!("vkWaitForFences"),
        reset_fences: ld!("vkResetFences"),
        queue_submit: ld!("vkQueueSubmit"),
        device_wait_idle: ld!("vkDeviceWaitIdle"),
        create_swapchain: opt!("vkCreateSwapchainKHR"),
        destroy_swapchain: opt!("vkDestroySwapchainKHR"),
        get_swapchain_images: opt!("vkGetSwapchainImagesKHR"),
        acquire_next_image: opt!("vkAcquireNextImageKHR"),
        acquire_next_image2: opt!("vkAcquireNextImage2KHR"),
        queue_present: opt!("vkQueuePresentKHR"),
        create_pipeline_cache: opt!("vkCreatePipelineCache"),
        destroy_pipeline_cache: opt!("vkDestroyPipelineCache"),
        get_pipeline_cache_data: opt!("vkGetPipelineCacheData"),
        create_graphics_pipelines: opt!("vkCreateGraphicsPipelines"),
        create_compute_pipelines: opt!("vkCreateComputePipelines"),
    })
}

fn on_create_device(vm: &mut Vm, a: &Args) -> u64 {
    if !ensure_loader(vm) { return res(VK_ERROR_INCOMPATIBLE_DRIVER); }
    let phys = a.i[0];
    let p = resolve_host(0, 0, "vkCreateDevice");
    if p == 0 { return res(VK_ERROR_INCOMPATIBLE_DRIVER); }
    let f: PfnCreateDevice = unsafe { std::mem::transmute(p) };

    let host_exts = query_host_dev_exts(phys, ptr::null()).unwrap_or_default();
    let host_surface = state().lock().unwrap().host_surface;
    let host_swapchain = host_surface && host_exts.iter().any(|e| e.as_str() == "VK_KHR_swapchain");

    let info = unsafe { (a.i[1] as usize as *const VkDeviceCreateInfo).read_unaligned() };
    let mut keep: Vec<*const c_char> = Vec::with_capacity(info.ext_count as usize);
    let mut dropped_exts: Vec<String> = vec![];
    for i in 0..info.ext_count as usize {
        let s_ptr = unsafe { *info.pp_exts.add(i) };
        if s_ptr.is_null() { continue; }
        let s = unsafe { CStr::from_ptr(s_ptr) }.to_string_lossy();
        if s == "VK_KHR_swapchain" && !host_swapchain { continue; }
        // Filter out Android-only / vendor-specific extensions unsupported by the desktop host driver
        if !host_exts.iter().any(|e| e.as_str() == s) {
            dropped_exts.push(s.into_owned());
            continue;
        }
        keep.push(s_ptr);
    }
    if !dropped_exts.is_empty() && verbose() {
        vm.log(4, "vk", &format!("vkCreateDevice stripped unsupported extensions: {}", dropped_exts.join(", ")));
    }
    let patched = VkDeviceCreateInfo {
        layer_count: 0,
        pp_layers: ptr::null(),
        ext_count: keep.len() as u32,
        pp_exts: if keep.is_empty() { ptr::null() } else { keep.as_ptr() },
        ..info
    };
    let mut dev = 0u64;
    let r = unsafe { f(phys, &patched, ptr::null(), &mut dev) };
    if r == VK_SUCCESS {
        if a.i[3] >= 4096 { unsafe { (a.i[3] as usize as *mut u64).write_unaligned(dev); } }
        let mut mem_props = VkPhysicalDeviceMemoryProperties::default();
        let mp = resolve_host(0, 0, "vkGetPhysicalDeviceMemoryProperties");
        if mp != 0 {
            let mf: PfnGetPhysMemProps = unsafe { std::mem::transmute(mp) };
            unsafe { mf(phys, &mut mem_props); }
        }
        if let Some(fns) = load_dev_fns(dev) {
            let mut any_queue = 0u64;
            let mut queues = HashMap::new();
            // Pre-fetch the first queue so vkAcquireNextImageKHR can signal semaphores/fences even before vkGetDeviceQueue
            if info.queue_count > 0 && !info.p_queues.is_null() {
                let fam = unsafe { ((info.p_queues as usize + 16) as *const u32).read_unaligned() };
                let gp = resolve_host(0, dev, "vkGetDeviceQueue");
                if gp != 0 {
                    let gf: PfnGetDeviceQueue = unsafe { std::mem::transmute(gp) };
                    unsafe { gf(dev, fam, 0, &mut any_queue); }
                    if any_queue != 0 { queues.insert(any_queue, fam); }
                }
            }
            let cache_sig = device_cache_sig(phys);
            let mut auto_cache = 0u64;
            if let Some(create_pc) = fns.create_pipeline_cache {
                let seed = load_pcache_blob(cache_sig);
                let ci = VkPipelineCacheCreateInfo {
                    s_type: 17, // VK_STRUCTURE_TYPE_PIPELINE_CACHE_CREATE_INFO
                    p_next: ptr::null(),
                    flags: 0,
                    initial_data_size: seed.as_ref().map_or(0, |b| b.len()),
                    p_initial_data: seed.as_ref().map_or(ptr::null(), |b| b.as_ptr() as *const c_void),
                };
                let r_pc = unsafe { create_pc(dev, &ci, ptr::null(), &mut auto_cache) };
                if r_pc == VK_SUCCESS && auto_cache != 0 && seed.is_some() {
                    PCACHE_HITS.fetch_add(1, Ordering::Relaxed);
                } else if r_pc != VK_SUCCESS && seed.is_some() {
                    if let Some(p) = pcache_file(cache_sig) { let _ = std::fs::remove_file(p); }
                    let empty = VkPipelineCacheCreateInfo { s_type: 17, p_next: ptr::null(), flags: 0, initial_data_size: 0, p_initial_data: ptr::null() };
                    let _ = unsafe { create_pc(dev, &empty, ptr::null(), &mut auto_cache) };
                }
            }
            let mut st = state().lock().unwrap();
            let inst = st.instances.last().copied().unwrap_or(0);
            if any_queue != 0 { st.queue_dev.insert(any_queue, dev); }
            st.devs.insert(dev, Dev { instance: inst, phys, host_swapchain, cache_sig, auto_cache, guest_caches: vec![], mem_props, queues, any_queue, f: fns });
        }
        if verbose() { vm.log(4, "vk", &format!("vkCreateDevice -> {dev:#x} (host_swapchain={host_swapchain})")); }
    } else {
        vm.log(5, "vk", &format!("vkCreateDevice failed: {r}"));
    }
    res(r)
}

fn free_swapchain_resources(dev: &Dev, sc: &mut Swapchain) {
    unsafe {
        (dev.f.device_wait_idle)(sc.device);
        match &mut sc.kind {
            SwapchainKind::Direct { host_sc } => {
                if *host_sc != 0 {
                    if let Some(destroy) = dev.f.destroy_swapchain {
                        destroy(sc.device, *host_sc, ptr::null());
                    }
                    *host_sc = 0;
                }
            }
            SwapchainKind::Readback(rb) => {
                for slot in rb.slots.drain(..) {
                    if slot.fence != 0 { (dev.f.destroy_fence)(sc.device, slot.fence, ptr::null()); }
                    if slot.mem != 0 {
                        if !slot.ptr.is_null() { (dev.f.unmap_mem)(sc.device, slot.mem); }
                        (dev.f.free_mem)(sc.device, slot.mem, ptr::null());
                    }
                    if slot.buf != 0 { (dev.f.destroy_buffer)(sc.device, slot.buf, ptr::null()); }
                }
                if rb.pool != 0 {
                    (dev.f.destroy_pool)(sc.device, rb.pool, ptr::null());
                    rb.pool = 0;
                }
                for img in rb.images.drain(..) { (dev.f.destroy_image)(sc.device, img, ptr::null()); }
                for mem in rb.mems.drain(..) { (dev.f.free_mem)(sc.device, mem, ptr::null()); }
            }
        }
    }
}

fn on_destroy_device(a: &Args) -> u64 {
    let dev_h = a.i[0];
    if dev_h == 0 { return 0; }
    let p = resolve_host(0, dev_h, "vkDestroyDevice");
    let removed = {
        let mut st = state().lock().unwrap();
        let swaps: Vec<u64> = st.swaps.iter().filter(|(_, s)| s.device == dev_h).map(|(&k, _)| k).collect();
        if let Some(dev) = st.devs.remove(&dev_h) {
            for k in swaps {
                if let Some(mut sc) = st.swaps.remove(&k) { free_swapchain_resources(&dev, &mut sc); }
            }
            for q in dev.queues.keys() { st.queue_dev.remove(q); }
            Some(dev)
        } else {
            None
        }
    };
    if let Some(dev) = removed {
        if let Some(get_data) = dev.f.get_pipeline_cache_data {
            persist_host_cache(dev_h, dev.auto_cache, dev.cache_sig, get_data);
            for c in &dev.guest_caches {
                persist_host_cache(dev_h, *c, dev.cache_sig, get_data);
            }
        }
        if dev.auto_cache != 0 {
            if let Some(destroy_pc) = dev.f.destroy_pipeline_cache {
                unsafe { destroy_pc(dev_h, dev.auto_cache, ptr::null()); }
            }
        }
    }
    clear_cached_host_addrs();
    if p != 0 {
        let f: PfnDestroyDevice = unsafe { std::mem::transmute(p) };
        unsafe { f(dev_h, ptr::null()); }
    }
    0
}

fn on_create_pipeline_cache(a: &Args) -> u64 {
    let (dev_h, info_p, out_p) = (a.i[0], a.i[1], a.i[3]);
    if info_p < 4096 || out_p < 4096 { return res(VK_ERROR_INITIALIZATION_FAILED); }
    let (create_pc, sig) = {
        let st = state().lock().unwrap();
        match st.devs.get(&dev_h) {
            Some(d) => (d.f.create_pipeline_cache, d.cache_sig),
            None => (None, 0),
        }
    };
    let create_pc = match create_pc {
        Some(f) => f,
        None => {
            let p = resolve_host(0, dev_h, "vkCreatePipelineCache");
            if p == 0 { return res(VK_ERROR_EXTENSION_NOT_PRESENT); }
            unsafe { std::mem::transmute(p) }
        }
    };
    let orig = unsafe { (info_p as usize as *const VkPipelineCacheCreateInfo).read_unaligned() };
    let guest_empty = orig.initial_data_size == 0 || orig.p_initial_data.is_null();
    let mut cache = 0u64;
    let mut r = VK_ERROR_INITIALIZATION_FAILED;
    if guest_empty {
        if let Some(seed) = load_pcache_blob(sig) {
            let seeded = VkPipelineCacheCreateInfo {
                initial_data_size: seed.len(),
                p_initial_data: seed.as_ptr() as *const c_void,
                ..orig
            };
            r = crate::hands::aside(|| unsafe { create_pc(dev_h, &seeded, ptr::null(), &mut cache) });
            if r == VK_SUCCESS && cache != 0 {
                PCACHE_HITS.fetch_add(1, Ordering::Relaxed);
            } else {
                // Stale/corrupt disk cache: remove and transparently fall back to guest's empty create info.
                if let Some(p) = pcache_file(sig) { let _ = std::fs::remove_file(p); }
                cache = 0;
            }
        }
    }
    if cache == 0 {
        r = crate::hands::aside(|| unsafe { create_pc(dev_h, &orig, ptr::null(), &mut cache) });
    }
    if r == VK_SUCCESS {
        unsafe { (out_p as usize as *mut u64).write_unaligned(cache); }
        let mut st = state().lock().unwrap();
        if let Some(d) = st.devs.get_mut(&dev_h) {
            if cache != 0 && !d.guest_caches.contains(&cache) {
                d.guest_caches.push(cache);
            }
        }
    }
    res(r)
}

fn on_destroy_pipeline_cache(a: &Args) -> u64 {
    let (dev_h, cache) = (a.i[0], a.i[1]);
    if cache == 0 { return 0; }
    let (destroy_pc, get_data, sig) = {
        let mut st = state().lock().unwrap();
        match st.devs.get_mut(&dev_h) {
            Some(d) => {
                d.guest_caches.retain(|&c| c != cache);
                (d.f.destroy_pipeline_cache, d.f.get_pipeline_cache_data, d.cache_sig)
            }
            None => (None, None, 0),
        }
    };
    if let Some(gd) = get_data {
        persist_host_cache(dev_h, cache, sig, gd);
    }
    let destroy_pc = destroy_pc.or_else(|| {
        let p = resolve_host(0, dev_h, "vkDestroyPipelineCache");
        (p != 0).then(|| unsafe { std::mem::transmute(p) })
    });
    if let Some(f) = destroy_pc {
        unsafe { f(dev_h, cache, ptr::null()); }
    }
    0
}

fn on_create_pipelines(a: &Args, compute: bool) -> u64 {
    let (dev_h, mut cache, count, infos_p, out_p) = (a.i[0], a.i[1], a.i[2] as u32, a.i[3], a.i[5]);
    let (func, auto_cache) = {
        let st = state().lock().unwrap();
        match st.devs.get(&dev_h) {
            Some(d) => (if compute { d.f.create_compute_pipelines } else { d.f.create_graphics_pipelines }, d.auto_cache),
            None => (None, 0),
        }
    };
    let func = match func {
        Some(f) => f,
        None => {
            let p = resolve_host(0, dev_h, if compute { "vkCreateComputePipelines" } else { "vkCreateGraphicsPipelines" });
            if p == 0 { return res(VK_ERROR_EXTENSION_NOT_PRESENT); }
            unsafe { std::mem::transmute(p) }
        }
    };
    // Games passing VK_NULL_HANDLE automatically benefit from the persistent disk pipeline cache.
    if cache == 0 && auto_cache != 0 {
        cache = auto_cache;
    }
    let _perf = crate::perf::Scope::new(crate::perf::Source::Shader);
    let r = crate::hands::aside(|| unsafe {
        func(dev_h, cache, count, infos_p as usize as *const c_void, ptr::null(), out_p as usize as *mut u64)
    });
    res(r)
}

fn on_get_device_queue(a: &Args) -> u64 {
    let (dev, fam, idx, out) = (a.i[0], a.i[1] as u32, a.i[2] as u32, a.i[3]);
    let p = resolve_host(0, dev, "vkGetDeviceQueue");
    if p == 0 { return 0; }
    let f: PfnGetDeviceQueue = unsafe { std::mem::transmute(p) };
    let mut q = 0u64;
    unsafe { f(dev, fam, idx, &mut q); }
    if out >= 4096 { unsafe { (out as usize as *mut u64).write_unaligned(q); } }
    if q != 0 {
        let mut st = state().lock().unwrap();
        if let Some(d) = st.devs.get_mut(&dev) {
            d.queues.insert(q, fam);
            if d.any_queue == 0 { d.any_queue = q; }
        }
        st.queue_dev.insert(q, dev);
    }
    0
}

fn on_get_device_queue2(a: &Args) -> u64 {
    let (dev, info_p, out) = (a.i[0], a.i[1], a.i[2]);
    let p = resolve_host(0, dev, "vkGetDeviceQueue2");
    if p == 0 { return 0; }
    let f: PfnGetDeviceQueue2 = unsafe { std::mem::transmute(p) };
    let mut q = 0u64;
    unsafe { f(dev, info_p as usize as *const c_void, &mut q); }
    if out >= 4096 { unsafe { (out as usize as *mut u64).write_unaligned(q); } }
    if q != 0 && info_p >= 4096 {
        let fam = unsafe { ((info_p + 20) as usize as *const u32).read_unaligned() };
        let mut st = state().lock().unwrap();
        if let Some(d) = st.devs.get_mut(&dev) {
            d.queues.insert(q, fam);
            if d.any_queue == 0 { d.any_queue = q; }
        }
        st.queue_dev.insert(q, dev);
    }
    0
}

// ---- Android WSI (`VK_KHR_android_surface` + `VK_KHR_surface`) ----

fn on_create_android_surface(vm: &mut Vm, a: &Args) -> u64 {
    let (inst, info_p, out) = (a.i[0], a.i[1], a.i[3]);
    if info_p < 4096 || out < 4096 { return res(VK_ERROR_INITIALIZATION_FAILED); }
    let info = unsafe { (info_p as usize as *const VkAndroidSurfaceCreateInfoKHR).read_unaligned() };
    let mut st = state().lock().unwrap();
    let gipa = st.gipa.map_or(0, |f| f as usize);
    let host_surf = if st.host_wsi_ext.is_some() && gipa != 0 {
        st.drv.as_mut().and_then(|d| d.create_surface(inst, gipa)).map(|(s, _, _)| s)
    } else {
        None
    };
    let h = 0x7a00_0000 + st.next_handle;
    st.next_handle += 1;
    st.surfs.insert(h, Surf { instance: inst, nat: ndk::Held::new(info.window), host_surf });
    unsafe { (out as usize as *mut u64).write_unaligned(h); }
    if verbose() {
        let direct = host_surf.is_some();
        drop(st);
        vm.log(4, "vk", &format!("vkCreateAndroidSurfaceKHR(win={:#x}) -> {h:#x} (direct={direct})", info.window));
    }
    res(VK_SUCCESS)
}

fn on_destroy_surface(a: &Args) -> u64 {
    let (inst, h) = (a.i[0], a.i[1]);
    let mut st = state().lock().unwrap();
    let gipa = st.gipa.map_or(0, |f| f as usize);
    if let Some(s) = st.surfs.remove(&h) {
        if let Some(hs) = s.host_surf {
            if let Some(drv) = st.drv.as_mut() {
                drv.destroy_surface(if inst != 0 { inst } else { s.instance }, gipa, hs);
            }
        }
    }
    0
}

fn host_surface_of(surf_h: u64) -> Option<(u64, u64)> {
    let st = state().lock().unwrap();
    let s = st.surfs.get(&surf_h)?;
    s.host_surf.map(|hs| (s.instance, hs))
}

fn on_surface_support(a: &Args) -> u64 {
    let (phys, fam, surf_h, out) = (a.i[0], a.i[1] as u32, a.i[2], a.i[3]);
    if out < 4096 { return res(VK_ERROR_INITIALIZATION_FAILED); }
    if let Some((inst, hs)) = host_surface_of(surf_h) {
        let p = resolve_host(inst, 0, "vkGetPhysicalDeviceSurfaceSupportKHR");
        if p != 0 {
            let f: PfnSurfSupport = unsafe { std::mem::transmute(p) };
            let mut sup = 0u32;
            let r = unsafe { f(phys, fam, hs, &mut sup) };
            unsafe { (out as usize as *mut u32).write_unaligned(sup); }
            return res(r);
        }
    }
    let mut supported = 1u32;
    let p = resolve_host(0, 0, "vkGetPhysicalDeviceQueueFamilyProperties");
    if p != 0 {
        let f: PfnGetQueueFamilyProps = unsafe { std::mem::transmute(p) };
        let mut n = 0u32;
        unsafe { f(phys, &mut n, ptr::null_mut()); }
        if fam >= n { supported = 0; }
        else if n > 0 {
            let mut props = vec![VkQueueFamilyProperties { flags: 0, count: 0, timestamp_bits: 0, min_granularity: [0; 3] }; n as usize];
            unsafe { f(phys, &mut n, props.as_mut_ptr()); }
            // Any queue supporting graphics, compute, or transfer can run our copy-to-staging readback
            supported = ((props[fam as usize].flags & 0x7) != 0) as u32;
        }
    }
    unsafe { (out as usize as *mut u32).write_unaligned(supported); }
    res(VK_SUCCESS)
}

fn surface_caps(phys: u64, surf_h: u64) -> Option<VkSurfaceCapabilitiesKHR> {
    let (inst, hs, nat_w, nat_h) = {
        let st = state().lock().unwrap();
        let s = st.surfs.get(&surf_h)?;
        let (w, h) = if s.nat.get() != 0 { ndk::window_size(s.nat.get()) } else { (1280, 720) };
        (s.instance, s.host_surf, w.max(1) as u32, h.max(1) as u32)
    };
    if let Some(hs) = hs {
        let p = resolve_host(inst, 0, "vkGetPhysicalDeviceSurfaceCapabilitiesKHR");
        if p != 0 {
            let f: PfnSurfCaps = unsafe { std::mem::transmute(p) };
            let mut caps = VkSurfaceCapabilitiesKHR {
                min_image_count: 2, max_image_count: 8,
                current_extent: [nat_w, nat_h], min_extent: [1, 1], max_extent: [4096, 4096],
                max_layers: 1, supported_transforms: 1, current_transform: 1,
                supported_alpha: 1, supported_usage: 0x1f,
            };
            if unsafe { f(phys, hs, &mut caps) } == VK_SUCCESS {
                if caps.current_extent[0] == u32::MAX || caps.current_extent[0] == 0 {
                    caps.current_extent = [
                        nat_w.clamp(caps.min_extent[0], caps.max_extent[0]),
                        nat_h.clamp(caps.min_extent[1], caps.max_extent[1]),
                    ];
                }
                return Some(caps);
            }
        }
    }
    Some(VkSurfaceCapabilitiesKHR {
        min_image_count: 2,
        max_image_count: 8,
        current_extent: [nat_w, nat_h],
        min_extent: [1, 1],
        max_extent: [4096, 4096],
        max_layers: 1,
        supported_transforms: 1, // IDENTITY
        current_transform: 1,
        supported_alpha: 0x0f, // OPAQUE | PRE_MULTIPLIED | POST_MULTIPLIED | INHERIT
        supported_usage: 0x1f, // TRANSFER_SRC | TRANSFER_DST | SAMPLED | STORAGE | COLOR_ATTACHMENT
    })
}

fn on_surface_caps(a: &Args) -> u64 {
    let Some(caps) = surface_caps(a.i[0], a.i[1]) else { return res(VK_ERROR_INITIALIZATION_FAILED) };
    if a.i[2] >= 4096 { unsafe { (a.i[2] as usize as *mut VkSurfaceCapabilitiesKHR).write_unaligned(caps); } }
    res(VK_SUCCESS)
}

fn on_surface_caps2(a: &Args) -> u64 {
    if a.i[1] < 4096 || a.i[2] < 4096 { return res(VK_ERROR_INITIALIZATION_FAILED); }
    let info = unsafe { (a.i[1] as usize as *const VkPhysicalDeviceSurfaceInfo2KHR).read_unaligned() };
    if let Some((inst, hs)) = host_surface_of(info.surface) {
        let p = resolve_host(inst, 0, "vkGetPhysicalDeviceSurfaceCapabilities2KHR");
        if p != 0 {
            let f: PfnSurfCaps2 = unsafe { std::mem::transmute(p) };
            let patched = VkPhysicalDeviceSurfaceInfo2KHR { surface: hs, ..info };
            return res(unsafe { f(a.i[0], &patched, a.i[2] as usize as *mut c_void) });
        }
    }
    let Some(caps) = surface_caps(a.i[0], info.surface) else { return res(VK_ERROR_INITIALIZATION_FAILED) };
    unsafe { ((a.i[2] + 16) as usize as *mut VkSurfaceCapabilitiesKHR).write_unaligned(caps); }
    res(VK_SUCCESS)
}

const SURFACE_FORMATS: [VkSurfaceFormatKHR; 4] = [
    VkSurfaceFormatKHR { format: VK_FORMAT_R8G8B8A8_UNORM, color_space: 0 },
    VkSurfaceFormatKHR { format: VK_FORMAT_R8G8B8A8_SRGB, color_space: 0 },
    VkSurfaceFormatKHR { format: VK_FORMAT_B8G8R8A8_UNORM, color_space: 0 },
    VkSurfaceFormatKHR { format: VK_FORMAT_B8G8R8A8_SRGB, color_space: 0 },
];

fn on_surface_formats(a: &Args) -> u64 {
    if a.i[2] < 4096 { return res(VK_ERROR_INITIALIZATION_FAILED); }
    if let Some((inst, hs)) = host_surface_of(a.i[1]) {
        let p = resolve_host(inst, 0, "vkGetPhysicalDeviceSurfaceFormatsKHR");
        if p != 0 {
            let f: PfnSurfFormats = unsafe { std::mem::transmute(p) };
            let dst = if a.i[3] < 4096 { ptr::null_mut() } else { a.i[3] as usize as *mut VkSurfaceFormatKHR };
            return res(unsafe { f(a.i[0], hs, a.i[2] as usize as *mut u32, dst) });
        }
    }
    let cp = a.i[2] as usize as *mut u32;
    if a.i[3] < 4096 { unsafe { cp.write_unaligned(SURFACE_FORMATS.len() as u32); } return res(VK_SUCCESS); }
    let cap = unsafe { cp.read_unaligned() } as usize;
    let n = cap.min(SURFACE_FORMATS.len());
    let dst = a.i[3] as usize as *mut VkSurfaceFormatKHR;
    for (i, f) in SURFACE_FORMATS.iter().take(n).enumerate() { unsafe { dst.add(i).write_unaligned(*f); } }
    unsafe { cp.write_unaligned(n as u32); }
    res(if n < SURFACE_FORMATS.len() { VK_INCOMPLETE } else { VK_SUCCESS })
}

fn on_surface_formats2(a: &Args) -> u64 {
    if a.i[1] < 4096 || a.i[2] < 4096 { return res(VK_ERROR_INITIALIZATION_FAILED); }
    let info = unsafe { (a.i[1] as usize as *const VkPhysicalDeviceSurfaceInfo2KHR).read_unaligned() };
    if let Some((inst, hs)) = host_surface_of(info.surface) {
        let p = resolve_host(inst, 0, "vkGetPhysicalDeviceSurfaceFormats2KHR");
        if p != 0 {
            let f: PfnSurfFormats2 = unsafe { std::mem::transmute(p) };
            let patched = VkPhysicalDeviceSurfaceInfo2KHR { surface: hs, ..info };
            let dst = if a.i[3] < 4096 { ptr::null_mut() } else { a.i[3] as usize as *mut c_void };
            return res(unsafe { f(a.i[0], &patched, a.i[2] as usize as *mut u32, dst) });
        }
    }
    let cp = a.i[2] as usize as *mut u32;
    if a.i[3] < 4096 { unsafe { cp.write_unaligned(SURFACE_FORMATS.len() as u32); } return res(VK_SUCCESS); }
    let cap = unsafe { cp.read_unaligned() } as usize;
    let n = cap.min(SURFACE_FORMATS.len());
    for (i, f) in SURFACE_FORMATS.iter().take(n).enumerate() {
        // VkSurfaceFormat2KHR: stride 24 bytes, surfaceFormat at offset 16
        unsafe { ((a.i[3] + i as u64 * 24 + 16) as usize as *mut VkSurfaceFormatKHR).write_unaligned(*f); }
    }
    unsafe { cp.write_unaligned(n as u32); }
    res(if n < SURFACE_FORMATS.len() { VK_INCOMPLETE } else { VK_SUCCESS })
}

const PRESENT_MODES: [u32; 3] = [2, 1, 0]; // FIFO, MAILBOX, IMMEDIATE

fn on_surface_present_modes(a: &Args) -> u64 {
    if a.i[2] < 4096 { return res(VK_ERROR_INITIALIZATION_FAILED); }
    if let Some((inst, hs)) = host_surface_of(a.i[1]) {
        let p = resolve_host(inst, 0, "vkGetPhysicalDeviceSurfacePresentModesKHR");
        if p != 0 {
            let f: PfnSurfModes = unsafe { std::mem::transmute(p) };
            let dst = if a.i[3] < 4096 { ptr::null_mut() } else { a.i[3] as usize as *mut u32 };
            return res(unsafe { f(a.i[0], hs, a.i[2] as usize as *mut u32, dst) });
        }
    }
    let cp = a.i[2] as usize as *mut u32;
    if a.i[3] < 4096 { unsafe { cp.write_unaligned(PRESENT_MODES.len() as u32); } return res(VK_SUCCESS); }
    let cap = unsafe { cp.read_unaligned() } as usize;
    let n = cap.min(PRESENT_MODES.len());
    let dst = a.i[3] as usize as *mut u32;
    for (i, &m) in PRESENT_MODES.iter().take(n).enumerate() { unsafe { dst.add(i).write_unaligned(m); } }
    unsafe { cp.write_unaligned(n as u32); }
    res(if n < PRESENT_MODES.len() { VK_INCOMPLETE } else { VK_SUCCESS })
}

// ---- Swapchain (`VK_KHR_swapchain`: Direct Host WSI or Pipelined HOST_CACHED Readback) ----

fn find_mem_type_exact(props: &VkPhysicalDeviceMemoryProperties, bits: u32, req: u32) -> Option<u32> {
    for i in 0..props.type_count.min(32) {
        if (bits >> i) & 1 != 0 && (props.types[i as usize].flags & req) == req {
            return Some(i);
        }
    }
    None
}

fn find_mem_type(props: &VkPhysicalDeviceMemoryProperties, bits: u32, req: u32) -> Option<u32> {
    if let Some(i) = find_mem_type_exact(props, bits, req) { return Some(i); }
    // Fallback to any supported memory type if requested flags weren't found
    for i in 0..props.type_count.min(32) {
        if (bits >> i) & 1 != 0 { return Some(i); }
    }
    None
}

/// Prefer `HOST_VISIBLE | HOST_COHERENT | HOST_CACHED` (14) for staging readback so CPU reads hit
/// cached system RAM instead of uncached PCIe BAR (~100x faster for BGRA swizzle & 1080p copy).
fn find_readback_mem_type(props: &VkPhysicalDeviceMemoryProperties, bits: u32) -> Option<(u32, bool)> {
    // 1. HOST_VISIBLE (2) | HOST_COHERENT (4) | HOST_CACHED (8) = 14
    if let Some(i) = find_mem_type_exact(props, bits, 14) { return Some((i, true)); }
    // 2. HOST_VISIBLE (2) | HOST_CACHED (8) = 10 (needs vkInvalidateMappedMemoryRanges before CPU read)
    if let Some(i) = find_mem_type_exact(props, bits, 10) { return Some((i, false)); }
    // 3. HOST_VISIBLE (2) | HOST_COHERENT (4) = 6 (uncached WC fallback)
    if let Some(i) = find_mem_type_exact(props, bits, 6) { return Some((i, true)); }
    // 4. Any HOST_VISIBLE (2)
    find_mem_type_exact(props, bits, 2).map(|i| (i, false))
}

fn on_create_swapchain(vm: &mut Vm, a: &Args) -> u64 {
    let (dev_h, info_p, out) = (a.i[0], a.i[1], a.i[3]);
    if info_p < 4096 || out < 4096 { return res(VK_ERROR_INITIALIZATION_FAILED); }
    let info = unsafe { (info_p as usize as *const VkSwapchainCreateInfoKHR).read_unaligned() };
    let (w, h) = (info.extent[0].max(1), info.extent[1].max(1));

    // Check if this surface is backed by a real direct host VkSurfaceKHR
    let direct_ctx = {
        let st = state().lock().unwrap();
        let surf = st.surfs.get(&info.surface);
        let dev = st.devs.get(&dev_h);
        match (surf, dev) {
            (Some(s), Some(d)) if s.host_surf.is_some() && d.host_swapchain && d.f.create_swapchain.is_some() => {
                let old_host_sc = if info.old_swapchain != 0 {
                    st.swaps.get(&info.old_swapchain).and_then(|sc| match sc.kind {
                        SwapchainKind::Direct { host_sc } => Some(host_sc),
                        _ => None,
                    }).unwrap_or(0)
                } else { 0 };
                Some((d.instance, d.phys, s.host_surf.unwrap(), old_host_sc, d.f.create_swapchain.unwrap()))
            }
            _ => None,
        }
    };

    if let Some((inst, phys, host_surf, old_host_sc, create_sc)) = direct_ctx {
        let mut patched = info;
        patched.surface = host_surf;
        patched.old_swapchain = old_host_sc;
        // Clamp Android swapchain fields (composite_alpha, pre_transform, extent, present_mode) to desktop WSI caps
        if let Some(caps) = surface_caps(phys, info.surface) {
            if caps.min_image_count > 0 {
                patched.min_image_count = patched.min_image_count.max(caps.min_image_count);
            }
            if caps.max_image_count > 0 {
                patched.min_image_count = patched.min_image_count.min(caps.max_image_count);
            }
            if caps.current_extent[0] != u32::MAX && caps.current_extent[0] > 0 && caps.current_extent[1] > 0 {
                patched.extent = caps.current_extent;
            } else {
                patched.extent = [
                    w.clamp(caps.min_extent[0], caps.max_extent[0]),
                    h.clamp(caps.min_extent[1], caps.max_extent[1]),
                ];
            }
            if caps.supported_transforms != 0 && (patched.pre_transform & caps.supported_transforms) == 0 {
                patched.pre_transform = caps.current_transform;
            }
            if caps.supported_alpha != 0 && (patched.composite_alpha & caps.supported_alpha) == 0 {
                patched.composite_alpha = if caps.supported_alpha & 1 != 0 { 1 } else { 1 << caps.supported_alpha.trailing_zeros() };
            }
            if caps.supported_usage != 0 {
                let u = patched.usage & caps.supported_usage;
                if u != 0 { patched.usage = u; }
            }
        }
        // Validate and optimize present_mode according to host caps, Game Mode, and TINYDROID_PACING
        let pm_fn = resolve_host(inst, 0, "vkGetPhysicalDeviceSurfacePresentModesKHR");
        if pm_fn != 0 {
            let f: PfnSurfModes = unsafe { std::mem::transmute(pm_fn) };
            let mut n = 0u32;
            if unsafe { f(phys, host_surf, &mut n, ptr::null_mut()) } == VK_SUCCESS && n > 0 {
                let mut modes = vec![0u32; n as usize];
                if unsafe { f(phys, host_surf, &mut n, modes.as_mut_ptr()) } == VK_SUCCESS {
                    let desired = match vk_pace() {
                        VkPace::Vsync => if modes.contains(&2) { 2 } else { modes[0] },
                        VkPace::Unlocked => if modes.contains(&0) { 0 } else if modes.contains(&1) { 1 } else if modes.contains(&2) { 2 } else { modes[0] },
                        VkPace::Mailbox => if modes.contains(&1) { 1 } else if modes.contains(&3) { 3 } else if modes.contains(&2) { 2 } else { modes[0] },
                        VkPace::Auto => {
                            // In Game Mode, upgrade guest FIFO (2) to MAILBOX (1) or FIFO_RELAXED (3) when supported
                            // to prevent VSync half-rate drops while keeping low-latency delivery.
                            if vm.ext.fw.pulse.game && patched.present_mode == 2 {
                                if modes.contains(&1) { 1 } else if modes.contains(&3) { 3 } else { 2 }
                            } else if modes.contains(&patched.present_mode) {
                                patched.present_mode
                            } else if modes.contains(&2) {
                                2
                            } else {
                                modes[0]
                            }
                        }
                    };
                    patched.present_mode = desired;
                }
            }
        }
        let mut host_sc = 0u64;
        let r = unsafe { create_sc(dev_h, &patched, ptr::null(), &mut host_sc) };
        if r == VK_SUCCESS {
            let mut st = state().lock().unwrap();
            let h_sc = 0x7b00_0000 + st.next_handle;
            st.next_handle += 1;
            st.swaps.insert(h_sc, Swapchain {
                device: dev_h,
                _surface: info.surface,
                kind: SwapchainKind::Direct { host_sc },
            });
            unsafe { (out as usize as *mut u64).write_unaligned(h_sc); }
            if verbose() {
                drop(st);
                vm.log(4, "vk", &format!(
                    "vkCreateSwapchainKHR DIRECT ({}x{}, fmt={}, mode={}) -> {h_sc:#x} (host={host_sc:#x})",
                    patched.extent[0], patched.extent[1], patched.format, patched.present_mode
                ));
            }
            return res(VK_SUCCESS);
        }
        vm.log(5, "vk", &format!("direct vkCreateSwapchainKHR failed ({r}), falling back to readback"));
    }

    // ---- Fallback: Pipelined HOST_CACHED Ring Staging Swapchain ----
    let count = info.min_image_count.clamp(2, 8) as usize;
    let mut st = state().lock().unwrap();
    let nat = match st.surfs.get(&info.surface) {
        Some(s) => ndk::Held::new(s.nat.get()),
        None => return res(VK_ERROR_INITIALIZATION_FAILED),
    };
    let Some(dev) = st.devs.get(&dev_h) else { return res(VK_ERROR_INITIALIZATION_FAILED) };

    let mut images = Vec::with_capacity(count);
    let mut mems = Vec::with_capacity(count);
    let img_ci = VkImageCreateInfo {
        s_type: VK_STYPE_IMAGE_CREATE_INFO, p_next: ptr::null(), flags: 0,
        image_type: 1, format: info.format, extent: [w, h, 1],
        mip_levels: 1, array_layers: info.layers.max(1), samples: 1,
        tiling: 0, // OPTIMAL
        usage: info.usage | 1, // ensure TRANSFER_SRC_BIT for readback
        sharing_mode: info.sharing_mode,
        queue_family_count: info.queue_family_count,
        p_queue_families: info.p_queue_families,
        initial_layout: VK_IMAGE_LAYOUT_UNDEFINED,
    };
    for _ in 0..count {
        let mut img = 0u64;
        let r = unsafe { (dev.f.create_image)(dev_h, &img_ci, ptr::null(), &mut img) };
        if r != VK_SUCCESS { return res(r); }
        let mut req = VkMemoryRequirements::default();
        unsafe { (dev.f.get_image_mem_req)(dev_h, img, &mut req); }
        let Some(ty) = find_mem_type(&dev.mem_props, req.type_bits, 1) else {
            unsafe { (dev.f.destroy_image)(dev_h, img, ptr::null()); }
            return res(VK_ERROR_OUT_OF_HOST_MEMORY);
        };
        let ai = VkMemoryAllocateInfo { s_type: VK_STYPE_MEMORY_ALLOCATE_INFO, p_next: ptr::null(), size: req.size, type_index: ty };
        let mut mem = 0u64;
        let r = unsafe { (dev.f.alloc_mem)(dev_h, &ai, ptr::null(), &mut mem) };
        if r != VK_SUCCESS {
            unsafe { (dev.f.destroy_image)(dev_h, img, ptr::null()); }
            return res(r);
        }
        let r = unsafe { (dev.f.bind_image_mem)(dev_h, img, mem, 0) };
        if r != VK_SUCCESS {
            unsafe { (dev.f.free_mem)(dev_h, mem, ptr::null()); (dev.f.destroy_image)(dev_h, img, ptr::null()); }
            return res(r);
        }
        images.push(img);
        mems.push(mem);
    }

    // Create RING persistently mapped HOST_CACHED staging buffers for pipelined readback
    let byte_size = w as u64 * h as u64 * 4;
    let buf_ci = VkBufferCreateInfo {
        s_type: VK_STYPE_BUFFER_CREATE_INFO, p_next: ptr::null(), flags: 0,
        size: byte_size, usage: 2, // TRANSFER_DST_BIT
        sharing_mode: 0, queue_family_count: 0, p_queue_families: ptr::null(),
    };
    let mut slots = Vec::with_capacity(RING);
    let mut coherent = true;
    for _ in 0..RING {
        let mut buf = 0u64;
        let r = unsafe { (dev.f.create_buffer)(dev_h, &buf_ci, ptr::null(), &mut buf) };
        if r != VK_SUCCESS { return res(r); }
        let mut breq = VkMemoryRequirements::default();
        unsafe { (dev.f.get_buffer_mem_req)(dev_h, buf, &mut breq); }
        let Some((bty, is_coh)) = find_readback_mem_type(&dev.mem_props, breq.type_bits) else {
            unsafe { (dev.f.destroy_buffer)(dev_h, buf, ptr::null()); }
            return res(VK_ERROR_OUT_OF_HOST_MEMORY);
        };
        coherent &= is_coh;
        let bai = VkMemoryAllocateInfo { s_type: VK_STYPE_MEMORY_ALLOCATE_INFO, p_next: ptr::null(), size: breq.size, type_index: bty };
        let mut mem = 0u64;
        let r = unsafe { (dev.f.alloc_mem)(dev_h, &bai, ptr::null(), &mut mem) };
        if r != VK_SUCCESS { return res(r); }
        let r = unsafe { (dev.f.bind_buffer_mem)(dev_h, buf, mem, 0) };
        if r != VK_SUCCESS { return res(r); }
        let mut ptr_mapped = ptr::null_mut();
        let r = unsafe { (dev.f.map_mem)(dev_h, mem, 0, byte_size, 0, &mut ptr_mapped) };
        if r != VK_SUCCESS { return res(r); }
        slots.push(StagingSlot { buf, mem, ptr: ptr_mapped, cmd: 0, fence: 0, in_flight: false });
    }

    let h_sc = 0x7b00_0000 + st.next_handle;
    st.next_handle += 1;
    st.swaps.insert(h_sc, Swapchain {
        device: dev_h,
        _surface: info.surface,
        kind: SwapchainKind::Readback(ReadbackSwapchain {
            nat, w, h, format: info.format, coherent,
            images, mems, pool: 0, slots, next: 0, ring_idx: 0, presented: 0,
        }),
    });
    unsafe { (out as usize as *mut u64).write_unaligned(h_sc); }
    if verbose() {
        drop(st);
        vm.log(4, "vk", &format!("vkCreateSwapchainKHR READBACK({w}x{h}, fmt={}, imgs={count}, ring={RING}, coherent={coherent}) -> {h_sc:#x}", info.format));
    }
    res(VK_SUCCESS)
}

fn on_destroy_swapchain(a: &Args) -> u64 {
    let (dev_h, sc_h) = (a.i[0], a.i[1]);
    if sc_h == 0 { return 0; }
    let mut st = state().lock().unwrap();
    if let Some(mut sc) = st.swaps.remove(&sc_h) {
        if let Some(dev) = st.devs.get(&dev_h) {
            free_swapchain_resources(dev, &mut sc);
        }
    }
    0
}

fn on_get_swapchain_images(a: &Args) -> u64 {
    let (dev_h, sc_h, count_p, out_p) = (a.i[0], a.i[1], a.i[2], a.i[3]);
    if count_p < 4096 { return res(VK_ERROR_INITIALIZATION_FAILED); }
    let direct = {
        let st = state().lock().unwrap();
        match (st.swaps.get(&sc_h), st.devs.get(&dev_h)) {
            (Some(Swapchain { kind: SwapchainKind::Direct { host_sc }, .. }), Some(dev)) => {
                dev.f.get_swapchain_images.map(|f| (*host_sc, f))
            }
            _ => None,
        }
    };
    if let Some((host_sc, f)) = direct {
        let dst = if out_p < 4096 { ptr::null_mut() } else { out_p as usize as *mut u64 };
        return res(unsafe { f(dev_h, host_sc, count_p as usize as *mut u32, dst) });
    }
    let st = state().lock().unwrap();
    let Some(Swapchain { kind: SwapchainKind::Readback(rb), .. }) = st.swaps.get(&sc_h) else {
        return res(VK_ERROR_INITIALIZATION_FAILED);
    };
    let cp = count_p as usize as *mut u32;
    if out_p < 4096 { unsafe { cp.write_unaligned(rb.images.len() as u32); } return res(VK_SUCCESS); }
    let cap = unsafe { cp.read_unaligned() } as usize;
    let n = cap.min(rb.images.len());
    let dst = out_p as usize as *mut u64;
    for (i, &img) in rb.images.iter().take(n).enumerate() { unsafe { dst.add(i).write_unaligned(img); } }
    unsafe { cp.write_unaligned(n as u32); }
    res(if n < rb.images.len() { VK_INCOMPLETE } else { VK_SUCCESS })
}

fn acquire_impl(dev_h: u64, sc_h: u64, timeout: u64, sem: u64, fence: u64, idx_out: u64) -> u64 {
    if idx_out < 4096 { return res(VK_ERROR_INITIALIZATION_FAILED); }
    let direct = {
        let st = state().lock().unwrap();
        match (st.swaps.get(&sc_h), st.devs.get(&dev_h)) {
            (Some(Swapchain { kind: SwapchainKind::Direct { host_sc }, .. }), Some(dev)) => {
                dev.f.acquire_next_image.map(|f| (*host_sc, f))
            }
            _ => None,
        }
    };
    if let Some((host_sc, f)) = direct {
        let mut idx = 0u32;
        let r = crate::hands::aside(|| unsafe { f(dev_h, host_sc, timeout, sem, fence, &mut idx) });
        if r >= 0 {
            unsafe { (idx_out as usize as *mut u32).write_unaligned(idx); }
        }
        return res(r);
    }
    let mut st = state().lock().unwrap();
    let idx = {
        let Some(Swapchain { kind: SwapchainKind::Readback(rb), .. }) = st.swaps.get_mut(&sc_h) else {
            return res(VK_ERROR_INITIALIZATION_FAILED);
        };
        let i = rb.next % rb.images.len();
        rb.next = (rb.next + 1) % rb.images.len();
        i as u32
    };
    unsafe { (idx_out as usize as *mut u32).write_unaligned(idx); }
    // Signal the semaphore and/or fence on the host GPU queue so subsequent vkQueueSubmit / vkWaitForFences never deadlock
    if sem != 0 || fence != 0 {
        if let Some(dev) = st.devs.get(&dev_h) {
            if dev.any_queue != 0 {
                let si = VkSubmitInfo {
                    s_type: VK_STYPE_SUBMIT_INFO, p_next: ptr::null(),
                    wait_sem_count: 0, p_wait_sems: ptr::null(), p_wait_stages: ptr::null(),
                    cmd_count: 0, p_cmds: ptr::null(),
                    signal_sem_count: if sem != 0 { 1 } else { 0 },
                    p_signal_sems: if sem != 0 { &sem } else { ptr::null() },
                };
                let cnt = if sem != 0 { 1 } else { 0 };
                let r = unsafe { (dev.f.queue_submit)(dev.any_queue, cnt, if cnt > 0 { &si } else { ptr::null() }, fence) };
                if r != VK_SUCCESS { return res(r); }
            }
        }
    }
    res(VK_SUCCESS)
}

fn on_acquire_next_image(a: &Args) -> u64 { acquire_impl(a.i[0], a.i[1], a.i[2], a.i[3], a.i[4], a.i[5]) }

fn on_acquire_next_image2(a: &Args) -> u64 {
    if a.i[1] < 4096 || a.i[2] < 4096 { return res(VK_ERROR_INITIALIZATION_FAILED); }
    let info = unsafe { (a.i[1] as usize as *const VkAcquireNextImageInfoKHR).read_unaligned() };
    let direct = {
        let st = state().lock().unwrap();
        match (st.swaps.get(&info.swapchain), st.devs.get(&a.i[0])) {
            (Some(Swapchain { kind: SwapchainKind::Direct { host_sc }, .. }), Some(dev)) => {
                dev.f.acquire_next_image2.map(|f| (*host_sc, f))
            }
            _ => None,
        }
    };
    if let Some((host_sc, f)) = direct {
        let patched = VkAcquireNextImageInfoKHR { swapchain: host_sc, ..info };
        let mut idx = 0u32;
        let r = crate::hands::aside(|| unsafe { f(a.i[0], &patched, &mut idx) });
        if r >= 0 {
            unsafe { (a.i[2] as usize as *mut u32).write_unaligned(idx); }
        }
        return res(r);
    }
    acquire_impl(a.i[0], info.swapchain, info.timeout, info.semaphore, info.fence, a.i[2])
}

/// Convert staging pixels into a `Bmp` without zero-filling first, using fast 32-bit BGRA->RGBA swizzle.
unsafe fn build_bmp(w: u32, h: u32, format: u32, src_ptr: *const u8) -> Bmp {
    let pixels = w as usize * h as usize;
    let n = pixels * 4;
    let mut dst = Vec::<u8>::with_capacity(n);
    dst.set_len(n);
    if matches!(format, VK_FORMAT_B8G8R8A8_UNORM | VK_FORMAT_B8G8R8A8_SRGB) {
        let src32 = std::slice::from_raw_parts(src_ptr as *const u32, pixels);
        let dst32 = std::slice::from_raw_parts_mut(dst.as_mut_ptr() as *mut u32, pixels);
        for (d, &p) in dst32.iter_mut().zip(src32) {
            *d = (p & 0xff00_ff00) | ((p & 0x00ff_0000) >> 16) | ((p & 0x0000_00ff) << 16);
        }
    } else {
        ptr::copy_nonoverlapping(src_ptr, dst.as_mut_ptr(), n);
    }
    Bmp::with(w as i32, h as i32, Fmt::Rgba, dst)
}

fn on_queue_present(vm: &mut Vm, a: &Args) -> u64 {
    let (queue, info_p) = (a.i[0], a.i[1]);
    if info_p < 4096 { return res(VK_ERROR_INITIALIZATION_FAILED); }
    let info = unsafe { (info_p as usize as *const VkPresentInfoKHR).read_unaligned() };
    let count = info.swapchain_count as usize;
    if count == 0 || info.p_swapchains.is_null() || info.p_image_indices.is_null() {
        return res(VK_SUCCESS);
    }

    // ---- Fast path: Direct Host WSI Swapchain (zero readback, zero wait_fences!) ----
    let direct_req = {
        let mut st = state().lock().unwrap();
        let dev_h = st.queue_dev.get(&queue).copied().unwrap_or(0);
        let qp_fn = st.devs.get(&dev_h).and_then(|d| d.f.queue_present);
        let mut host_scs = Vec::with_capacity(count);
        let mut all_direct = qp_fn.is_some();
        if all_direct {
            for i in 0..count {
                let sc_h = unsafe { *info.p_swapchains.add(i) };
                match st.swaps.get(&sc_h) {
                    Some(Swapchain { kind: SwapchainKind::Direct { host_sc }, .. }) => host_scs.push(*host_sc),
                    _ => { all_direct = false; break; }
                }
            }
        }
        if all_direct {
            if let Some(drv) = st.drv.as_mut() {
                let _ = drv.present_sync();
            }
            Some((qp_fn.unwrap(), host_scs))
        } else {
            None
        }
    };
    if let Some((queue_present, host_scs)) = direct_req {
        let patched = VkPresentInfoKHR {
            p_swapchains: host_scs.as_ptr(),
            ..info
        };
        let r = crate::hands::aside(|| unsafe { queue_present(queue, &patched) });
        crate::perf::frame_presented();
        return res(r);
    }

    // ---- Fallback path: Pipelined HOST_CACHED Ring Staging Readback ----
    let wait_sems: Vec<u64> = if info.wait_sem_count > 0 && !info.p_wait_sems.is_null() {
        unsafe { std::slice::from_raw_parts(info.p_wait_sems, info.wait_sem_count as usize) }.to_vec()
    } else { vec![] };

    struct PendingRead {
        dev_h: u64,
        sc_h: u64,
        slot_idx: usize,
        fence: u64,
        mem: u64,
        ptr: *const u8,
        nat: u64,
        w: u32,
        h: u32,
        format: u32,
        coherent: bool,
        wait_fences: vk_fn!((u64, u32, *const u64, u32, u64) -> i32),
        invalidate_mem: Option<vk_fn!((u64, u32, *const VkMappedMemoryRange) -> i32)>,
    }

    let mut to_read: Vec<PendingRead> = vec![];
    let mut final_res = VK_SUCCESS;

    for i in 0..count {
        let sc_h = unsafe { *info.p_swapchains.add(i) };
        let img_idx = unsafe { *info.p_image_indices.add(i) } as usize;

        // If the target ring slot is still in flight from RING frames ago, wait on it outside state() lock
        let pre_wait = {
            let st = state().lock().unwrap();
            let Some(&dev_h) = st.queue_dev.get(&queue) else { return res(VK_ERROR_INITIALIZATION_FAILED) };
            let Some(dev) = st.devs.get(&dev_h) else { return res(VK_ERROR_INITIALIZATION_FAILED) };
            match st.swaps.get(&sc_h) {
                Some(Swapchain { kind: SwapchainKind::Readback(rb), .. }) => {
                    let cur = rb.ring_idx % rb.slots.len();
                    if rb.slots[cur].in_flight && rb.slots[cur].fence != 0 {
                        Some((dev_h, rb.slots[cur].fence, dev.f.wait_fences))
                    } else { None }
                }
                _ => None,
            }
        };
        if let Some((dev_h, fence, wait_fences)) = pre_wait {
            let _ = crate::hands::aside(|| unsafe { wait_fences(dev_h, 1, &fence, 1, 5_000_000_000) });
        }

        let mut st = state().lock().unwrap();
        let Some(&dev_h) = st.queue_dev.get(&queue) else { return res(VK_ERROR_INITIALIZATION_FAILED) };
        let Some(dev) = st.devs.get(&dev_h) else { return res(VK_ERROR_INITIALIZATION_FAILED) };
        let fam = *dev.queues.get(&queue).unwrap_or(&0);
        let present_layout = if dev.host_swapchain { VK_IMAGE_LAYOUT_PRESENT_SRC_KHR } else { VK_IMAGE_LAYOUT_GENERAL };
        let (create_pool, alloc_cmds, create_fence, reset_fences, reset_cmd, begin_cmd, cmd_barrier, cmd_copy, end_cmd, queue_submit, wait_fences, invalidate_mem) = (
            dev.f.create_pool, dev.f.alloc_cmds, dev.f.create_fence, dev.f.reset_fences, dev.f.reset_cmd,
            dev.f.begin_cmd, dev.f.cmd_barrier, dev.f.cmd_copy_img_to_buf, dev.f.end_cmd, dev.f.queue_submit, dev.f.wait_fences, dev.f.invalidate_mem,
        );

        let Some(Swapchain { kind: SwapchainKind::Readback(rb), .. }) = st.swaps.get_mut(&sc_h) else {
            final_res = VK_ERROR_INITIALIZATION_FAILED;
            if !info.p_results.is_null() { unsafe { info.p_results.add(i).write_unaligned(final_res); } }
            continue;
        };
        if img_idx >= rb.images.len() {
            final_res = VK_ERROR_INITIALIZATION_FAILED;
            if !info.p_results.is_null() { unsafe { info.p_results.add(i).write_unaligned(final_res); } }
            continue;
        }

        // Lazily create command pool, RING command buffers, and RING fences on the presenting queue family
        if rb.pool == 0 {
            let pci = VkCommandPoolCreateInfo { s_type: VK_STYPE_COMMAND_POOL_CREATE_INFO, p_next: ptr::null(), flags: 2, queue_family: fam };
            let mut pool = 0u64;
            let r = unsafe { create_pool(dev_h, &pci, ptr::null(), &mut pool) };
            if r != VK_SUCCESS { final_res = r; continue; }
            let n_slots = rb.slots.len();
            let mut cmds = vec![0u64; n_slots];
            let cai = VkCommandBufferAllocateInfo { s_type: VK_STYPE_COMMAND_BUFFER_ALLOCATE_INFO, p_next: ptr::null(), pool, level: 0, count: n_slots as u32 };
            let r = unsafe { alloc_cmds(dev_h, &cai, cmds.as_mut_ptr()) };
            if r != VK_SUCCESS { final_res = r; continue; }
            let fci = VkFenceCreateInfo { s_type: VK_STYPE_FENCE_CREATE_INFO, p_next: ptr::null(), flags: 0 };
            for (slot, cmd) in rb.slots.iter_mut().zip(cmds) {
                let mut fence = 0u64;
                let r = unsafe { create_fence(dev_h, &fci, ptr::null(), &mut fence) };
                if r != VK_SUCCESS { final_res = r; break; }
                slot.cmd = cmd;
                slot.fence = fence;
            }
            if final_res != VK_SUCCESS { continue; }
            rb.pool = pool;
        }

        let n_slots = rb.slots.len();
        let cur = rb.ring_idx % n_slots;
        rb.ring_idx = (rb.ring_idx + 1) % n_slots;
        let is_first = rb.presented == 0;
        rb.presented += 1;

        let img = rb.images[img_idx];
        let (w, h, format, coherent, nat) = (rb.w, rb.h, rb.format, rb.coherent, rb.nat.get());
        let (cur_cmd, cur_fence, cur_buf) = (rb.slots[cur].cmd, rb.slots[cur].fence, rb.slots[cur].buf);

        let sub = VkImageSubresourceRange { aspect: 1, base_mip: 0, mip_count: 1, base_layer: 0, layer_count: 1 };
        let to_src = VkImageMemoryBarrier {
            s_type: VK_STYPE_IMAGE_MEMORY_BARRIER, p_next: ptr::null(),
            src_access: 0x0100 | 0x10000, dst_access: 0x0800,
            old_layout: present_layout, new_layout: VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
            src_family: u32::MAX, dst_family: u32::MAX, image: img, subresource: sub,
        };
        let to_back = VkImageMemoryBarrier {
            s_type: VK_STYPE_IMAGE_MEMORY_BARRIER, p_next: ptr::null(),
            src_access: 0x0800, dst_access: 0x0100,
            old_layout: VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL, new_layout: present_layout,
            src_family: u32::MAX, dst_family: u32::MAX, image: img,
            subresource: VkImageSubresourceRange { aspect: 1, base_mip: 0, mip_count: 1, base_layer: 0, layer_count: 1 },
        };
        let region = VkBufferImageCopy {
            buf_offset: 0, row_len: 0, img_height: 0,
            subresource: VkImageSubresourceLayers { aspect: 1, mip_level: 0, base_layer: 0, layer_count: 1 },
            img_offset: [0, 0, 0], img_extent: [w, h, 1],
        };
        let bi = VkCommandBufferBeginInfo { s_type: VK_STYPE_COMMAND_BUFFER_BEGIN_INFO, p_next: ptr::null(), flags: 1, p_inheritance: ptr::null() };
        let r = unsafe {
            let _ = reset_fences(dev_h, 1, &cur_fence);
            let _ = reset_cmd(cur_cmd, 0);
            let r = begin_cmd(cur_cmd, &bi);
            if r == VK_SUCCESS {
                cmd_barrier(cur_cmd, 0x10000, 0x1000, 0, 0, ptr::null(), 0, ptr::null(), 1, &to_src);
                cmd_copy(cur_cmd, img, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL, cur_buf, 1, &region);
                cmd_barrier(cur_cmd, 0x1000, 0x10000, 0, 0, ptr::null(), 0, ptr::null(), 1, &to_back);
                end_cmd(cur_cmd)
            } else { r }
        };
        if r != VK_SUCCESS { final_res = r; continue; }
        let stages = vec![0x1000u32; wait_sems.len()]; // TRANSFER_BIT
        let si = VkSubmitInfo {
            s_type: VK_STYPE_SUBMIT_INFO, p_next: ptr::null(),
            wait_sem_count: if i == 0 { wait_sems.len() as u32 } else { 0 },
            p_wait_sems: if i == 0 && !wait_sems.is_empty() { wait_sems.as_ptr() } else { ptr::null() },
            p_wait_stages: if i == 0 && !stages.is_empty() { stages.as_ptr() } else { ptr::null() },
            cmd_count: 1, p_cmds: &cur_cmd,
            signal_sem_count: 0, p_signal_sems: ptr::null(),
        };
        let r = unsafe { queue_submit(queue, 1, &si, cur_fence) };
        if r != VK_SUCCESS { final_res = r; continue; }
        rb.slots[cur].in_flight = true;

        // Frame 0: wait synchronously so single-frame tests & splash frames show immediately.
        // Frame >= 1: pipeline — read the PREVIOUS frame's slot (already finished on GPU!) while GPU copies `cur`.
        let read_idx = if is_first { cur } else { (cur + n_slots - 1) % n_slots };
        if rb.slots[read_idx].in_flight {
            let slot = &rb.slots[read_idx];
            to_read.push(PendingRead {
                dev_h, sc_h, slot_idx: read_idx, fence: slot.fence, mem: slot.mem,
                ptr: slot.ptr, nat, w, h, format, coherent, wait_fences, invalidate_mem,
            });
        }
        if !info.p_results.is_null() { unsafe { info.p_results.add(i).write_unaligned(VK_SUCCESS); } }
    }

    // Wait on finished ring slots & copy cached pixels OUTSIDE state() lock + BIG lock
    let mut posts: Vec<(u64, Bmp)> = Vec::with_capacity(to_read.len());
    for pr in to_read {
        let r = crate::hands::aside(|| unsafe { (pr.wait_fences)(pr.dev_h, 1, &pr.fence, 1, 5_000_000_000) });
        if r == VK_SUCCESS {
            if !pr.coherent {
                if let Some(inv) = pr.invalidate_mem {
                    let range = VkMappedMemoryRange {
                        s_type: VK_STYPE_MAPPED_MEMORY_RANGE, p_next: ptr::null(),
                        mem: pr.mem, offset: 0, size: u64::MAX, // VK_WHOLE_SIZE
                    };
                    unsafe { let _ = inv(pr.dev_h, 1, &range); }
                }
            }
            if pr.nat != 0 && !pr.ptr.is_null() {
                let bmp = unsafe { build_bmp(pr.w, pr.h, pr.format, pr.ptr) };
                posts.push((pr.nat, bmp));
            }
            let mut st = state().lock().unwrap();
            if let Some(Swapchain { kind: SwapchainKind::Readback(rb), .. }) = st.swaps.get_mut(&pr.sc_h) {
                if let Some(s) = rb.slots.get_mut(pr.slot_idx) { s.in_flight = false; }
            }
        } else {
            final_res = r;
        }
    }
    for (nat, bmp) in posts {
        ndk::window_post(vm, nat, bmp);
    }
    res(final_res)
}

#[cfg(test)]
pub fn reset_for_test() {
    *state().lock().unwrap() = State::default();
    clear_cached_host_addrs();
    for m in &FAST_META { m.store(0, Ordering::Release); }
}
