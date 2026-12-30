//! Vulkan passthrough to the host GPU driver, with Android WSI (`VK_KHR_android_surface` and
//! `VK_KHR_swapchain`) backed by real host `VkImage`s and staged readback into `ANativeWindow`.
use crate::a64::ndk;
use crate::gfx::paint::{Bmp, Fmt};
use crate::vm::Vm;
use std::collections::HashMap;
use std::ffi::{c_char, c_void, CStr, CString};
use std::ptr;
use std::sync::{Mutex, OnceLock};

/// Host Vulkan loader (vulkan-1.dll on Windows, libvulkan.so.1 on Linux).
pub trait Driver: Send {
    fn addr(&mut self, name: &CStr) -> usize;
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
        | "vkCreateRayTracingPipelinesKHR" | "vkCreateRayTracingPipelinesNV" => 4,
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
type PfnEnumDevExts = vk_fn!((u64, *const c_char, *mut u32, *mut VkExtensionProperties) -> i32);
type PfnCreateInstance = vk_fn!((*const VkInstanceCreateInfo, *const c_void, *mut u64) -> i32);
type PfnDestroyInstance = vk_fn!((u64, *const c_void) -> ());
type PfnCreateDevice = vk_fn!((u64, *const VkDeviceCreateInfo, *const c_void, *mut u64) -> i32);
type PfnDestroyDevice = vk_fn!((u64, *const c_void) -> ());
type PfnGetPhysMemProps = vk_fn!((u64, *mut VkPhysicalDeviceMemoryProperties) -> ());
type PfnGetQueueFamilyProps = vk_fn!((u64, *mut u32, *mut VkQueueFamilyProperties) -> ());
type PfnGetDeviceQueue = vk_fn!((u64, u32, u32, *mut u64) -> ());
type PfnGetDeviceQueue2 = vk_fn!((u64, *const c_void, *mut u64) -> ());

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
}

// ---- Tracked WSI and loader state ----

struct Surf {
    instance: u64,
    nat: ndk::Held,
}

struct Readback {
    _family: u32,
    pool: u64,
    cmd: u64,
    fence: u64,
}

struct Swapchain {
    device: u64,
    _surface: u64,
    nat: ndk::Held,
    w: u32,
    h: u32,
    format: u32,
    images: Vec<u64>,
    mems: Vec<u64>,
    staging_buf: u64,
    staging_mem: u64,
    staging_ptr: *mut u8,
    next: usize,
    readback: Option<Readback>,
}
unsafe impl Send for Swapchain {}

struct Dev {
    _instance: u64,
    _phys: u64,
    host_swapchain: bool,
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

/// Runtime Vulkan loader & WSI state (loaded lazily on first Vulkan call).
struct State {
    drv: Option<Box<dyn Driver>>,
    failed: bool,
    gipa: Option<PfnGetInstanceProcAddr>,
    gdpa: Option<PfnGetDeviceProcAddr>,
    instances: Vec<u64>,
    host_surface: bool,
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
            instances: vec![], host_surface: false,
            devs: HashMap::new(), queue_dev: HashMap::new(),
            surfs: HashMap::new(), swaps: HashMap::new(),
            next_handle: 1,
        }
    }
}

static TABLE: OnceLock<Mutex<Table>> = OnceLock::new();
static STATE: OnceLock<Mutex<State>> = OnceLock::new();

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
    t.entries.push(Entry {
        name: name.to_string(),
        host: 0,
        fl: float_mask(name),
        alloc: alloc_arg(name),
        own: is_intercepted(name),
    });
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
        if addr != 0 { e.host = addr; }
    }
}

fn clear_cached_host_addrs() {
    let mut t = table().lock().unwrap();
    for e in &mut t.entries { e.host = 0; }
}

/// Resolve a function for `vkGetInstanceProcAddr` or `vkGetDeviceProcAddr`.
/// Returns `Some(slot)` if the function is available (either intercepted or provided by host).
pub fn proc_addr(vm: &mut Vm, instance: u64, device: u64, name: &str) -> Option<u16> {
    if !name.starts_with("vk") { return None; }
    // Global commands allowed with instance == 0 even before driver load
    if instance == 0 && device == 0 && matches!(
        name,
        "vkCreateInstance" | "vkEnumerateInstanceVersion" | "vkEnumerateInstanceExtensionProperties" | "vkEnumerateInstanceLayerProperties"
    ) {
        return register(name);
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
    let mut args = *a;
    if alloc >= 0 && (alloc as usize) < args.i.len() {
        args.i[alloc as usize] = 0;
    }
    unsafe { raw(host, fl, &args) }
}

// ---- Intercepted Vulkan functions ----

fn intercept(vm: &mut Vm, name: &str, a: &Args) -> u64 {
    match name {
        "vkEnumerateInstanceVersion" => on_enum_version(vm, a),
        "vkEnumerateInstanceExtensionProperties" => on_enum_inst_exts(vm, a),
        "vkCreateInstance" => on_create_instance(vm, a),
        "vkDestroyInstance" => on_destroy_instance(a),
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
    if !ensure_loader(vm) { return res(VK_ERROR_INCOMPATIBLE_DRIVER); }
    let p = resolve_host(0, 0, "vkCreateInstance");
    if p == 0 { return res(VK_ERROR_INCOMPATIBLE_DRIVER); }
    let f: PfnCreateInstance = unsafe { std::mem::transmute(p) };
    let host_exts = query_host_inst_exts(ptr::null()).unwrap_or_default();
    let host_has_surface = host_exts.iter().any(|e| e.as_str() == "VK_KHR_surface");

    let info = unsafe { (a.i[0] as usize as *const VkInstanceCreateInfo).read_unaligned() };
    let mut keep: Vec<*const c_char> = Vec::with_capacity(info.ext_count as usize);
    for i in 0..info.ext_count as usize {
        let s_ptr = unsafe { *info.pp_exts.add(i) };
        if s_ptr.is_null() { continue; }
        let s = unsafe { CStr::from_ptr(s_ptr) }.to_string_lossy();
        if s == "VK_KHR_android_surface" { continue; }
        if s == "VK_KHR_surface" && !host_has_surface { continue; }
        keep.push(s_ptr);
    }
    let patched = VkInstanceCreateInfo {
        p_next: unsafe { safe_pnext(info.p_next) },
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
        if !st.instances.contains(&inst) { st.instances.push(inst); }
        if verbose() { drop(st); vm.log(4, "vk", &format!("vkCreateInstance -> {inst:#x} (host_surface={host_has_surface})")); }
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

fn on_enum_dev_exts(vm: &mut Vm, a: &Args) -> u64 {
    if !ensure_loader(vm) { return res(VK_ERROR_INCOMPATIBLE_DRIVER); }
    let phys = a.i[0];
    let layer = a.i[1] as usize as *const c_char;
    let mut exts = match query_host_dev_exts(phys, layer) { Ok(v) => v, Err(e) => return res(e) };
    if layer.is_null() && !exts.iter().any(|e| e.as_str() == "VK_KHR_swapchain") {
        exts.push(VkExtensionProperties::from_name("VK_KHR_swapchain", 70));
    }
    write_ext_list(&exts, a.i[2], a.i[3])
}

fn load_dev_fns(dev: u64) -> Option<DevFns> {
    macro_rules! ld { ($n:literal) => { { let p = resolve_host(0, dev, $n); if p == 0 { return None; } unsafe { std::mem::transmute(p) } } } }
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
    for i in 0..info.ext_count as usize {
        let s_ptr = unsafe { *info.pp_exts.add(i) };
        if s_ptr.is_null() { continue; }
        let s = unsafe { CStr::from_ptr(s_ptr) }.to_string_lossy();
        if s == "VK_KHR_swapchain" && !host_swapchain { continue; }
        keep.push(s_ptr);
    }
    let patched = VkDeviceCreateInfo {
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
            let mut st = state().lock().unwrap();
            let inst = st.instances.last().copied().unwrap_or(0);
            if any_queue != 0 { st.queue_dev.insert(any_queue, dev); }
            st.devs.insert(dev, Dev { _instance: inst, _phys: phys, host_swapchain, mem_props, queues, any_queue, f: fns });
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
        if let Some(rb) = sc.readback.take() {
            (dev.f.destroy_fence)(sc.device, rb.fence, ptr::null());
            (dev.f.destroy_pool)(sc.device, rb.pool, ptr::null());
        }
        if sc.staging_mem != 0 {
            if !sc.staging_ptr.is_null() { (dev.f.unmap_mem)(sc.device, sc.staging_mem); sc.staging_ptr = ptr::null_mut(); }
            (dev.f.free_mem)(sc.device, sc.staging_mem, ptr::null());
            sc.staging_mem = 0;
        }
        if sc.staging_buf != 0 { (dev.f.destroy_buffer)(sc.device, sc.staging_buf, ptr::null()); sc.staging_buf = 0; }
        for img in sc.images.drain(..) { (dev.f.destroy_image)(sc.device, img, ptr::null()); }
        for mem in sc.mems.drain(..) { (dev.f.free_mem)(sc.device, mem, ptr::null()); }
    }
}

fn on_destroy_device(a: &Args) -> u64 {
    let dev_h = a.i[0];
    if dev_h == 0 { return 0; }
    let p = resolve_host(0, dev_h, "vkDestroyDevice");
    {
        let mut st = state().lock().unwrap();
        let swaps: Vec<u64> = st.swaps.iter().filter(|(_, s)| s.device == dev_h).map(|(&k, _)| k).collect();
        if let Some(dev) = st.devs.remove(&dev_h) {
            for k in swaps {
                if let Some(mut sc) = st.swaps.remove(&k) { free_swapchain_resources(&dev, &mut sc); }
            }
            for q in dev.queues.keys() { st.queue_dev.remove(q); }
        }
    }
    clear_cached_host_addrs();
    if p != 0 {
        let f: PfnDestroyDevice = unsafe { std::mem::transmute(p) };
        unsafe { f(dev_h, ptr::null()); }
    }
    0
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
    let h = 0x7a00_0000 + st.next_handle;
    st.next_handle += 1;
    st.surfs.insert(h, Surf { instance: inst, nat: ndk::Held::new(info.window) });
    unsafe { (out as usize as *mut u64).write_unaligned(h); }
    if verbose() { drop(st); vm.log(4, "vk", &format!("vkCreateAndroidSurfaceKHR(win={:#x}) -> {h:#x}", info.window)); }
    res(VK_SUCCESS)
}

fn on_destroy_surface(a: &Args) -> u64 {
    let h = a.i[1];
    state().lock().unwrap().surfs.remove(&h);
    0
}

fn on_surface_support(a: &Args) -> u64 {
    let (phys, fam, _surf, out) = (a.i[0], a.i[1] as u32, a.i[2], a.i[3]);
    if out < 4096 { return res(VK_ERROR_INITIALIZATION_FAILED); }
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

fn surface_caps(surf_h: u64) -> Option<VkSurfaceCapabilitiesKHR> {
    let st = state().lock().unwrap();
    let s = st.surfs.get(&surf_h)?;
    let (w, h) = if s.nat.get() != 0 { ndk::window_size(s.nat.get()) } else { (1280, 720) };
    let (w, h) = (w.max(1) as u32, h.max(1) as u32);
    Some(VkSurfaceCapabilitiesKHR {
        min_image_count: 2,
        max_image_count: 8,
        current_extent: [w, h],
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
    let Some(caps) = surface_caps(a.i[1]) else { return res(VK_ERROR_INITIALIZATION_FAILED) };
    if a.i[2] >= 4096 { unsafe { (a.i[2] as usize as *mut VkSurfaceCapabilitiesKHR).write_unaligned(caps); } }
    res(VK_SUCCESS)
}

fn on_surface_caps2(a: &Args) -> u64 {
    if a.i[1] < 4096 || a.i[2] < 4096 { return res(VK_ERROR_INITIALIZATION_FAILED); }
    let surf_h = unsafe { ((a.i[1] + 16) as usize as *const u64).read_unaligned() };
    let Some(caps) = surface_caps(surf_h) else { return res(VK_ERROR_INITIALIZATION_FAILED) };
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
    if a.i[2] < 4096 { return res(VK_ERROR_INITIALIZATION_FAILED); }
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
    let cp = a.i[2] as usize as *mut u32;
    if a.i[3] < 4096 { unsafe { cp.write_unaligned(PRESENT_MODES.len() as u32); } return res(VK_SUCCESS); }
    let cap = unsafe { cp.read_unaligned() } as usize;
    let n = cap.min(PRESENT_MODES.len());
    let dst = a.i[3] as usize as *mut u32;
    for (i, &m) in PRESENT_MODES.iter().take(n).enumerate() { unsafe { dst.add(i).write_unaligned(m); } }
    unsafe { cp.write_unaligned(n as u32); }
    res(if n < PRESENT_MODES.len() { VK_INCOMPLETE } else { VK_SUCCESS })
}

// ---- Virtual Swapchain (`VK_KHR_swapchain`) ----

fn find_mem_type(props: &VkPhysicalDeviceMemoryProperties, bits: u32, req: u32) -> Option<u32> {
    for i in 0..props.type_count.min(32) {
        if (bits >> i) & 1 != 0 && (props.types[i as usize].flags & req) == req {
            return Some(i);
        }
    }
    // Fallback to any supported memory type if DEVICE_LOCAL wasn't found
    for i in 0..props.type_count.min(32) {
        if (bits >> i) & 1 != 0 { return Some(i); }
    }
    None
}

fn on_create_swapchain(vm: &mut Vm, a: &Args) -> u64 {
    let (dev_h, info_p, out) = (a.i[0], a.i[1], a.i[3]);
    if info_p < 4096 || out < 4096 { return res(VK_ERROR_INITIALIZATION_FAILED); }
    let info = unsafe { (info_p as usize as *const VkSwapchainCreateInfoKHR).read_unaligned() };
    let (w, h) = (info.extent[0].max(1), info.extent[1].max(1));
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

    // Create persistently mapped host-visible staging buffer for present readback
    let byte_size = w as u64 * h as u64 * 4;
    let buf_ci = VkBufferCreateInfo {
        s_type: VK_STYPE_BUFFER_CREATE_INFO, p_next: ptr::null(), flags: 0,
        size: byte_size, usage: 2, // TRANSFER_DST_BIT
        sharing_mode: 0, queue_family_count: 0, p_queue_families: ptr::null(),
    };
    let mut staging_buf = 0u64;
    let r = unsafe { (dev.f.create_buffer)(dev_h, &buf_ci, ptr::null(), &mut staging_buf) };
    if r != VK_SUCCESS { return res(r); }
    let mut breq = VkMemoryRequirements::default();
    unsafe { (dev.f.get_buffer_mem_req)(dev_h, staging_buf, &mut breq); }
    // HOST_VISIBLE (2) | HOST_COHERENT (4) = 6
    let Some(bty) = find_mem_type(&dev.mem_props, breq.type_bits, 6) else { return res(VK_ERROR_OUT_OF_HOST_MEMORY) };
    let bai = VkMemoryAllocateInfo { s_type: VK_STYPE_MEMORY_ALLOCATE_INFO, p_next: ptr::null(), size: breq.size, type_index: bty };
    let mut staging_mem = 0u64;
    let r = unsafe { (dev.f.alloc_mem)(dev_h, &bai, ptr::null(), &mut staging_mem) };
    if r != VK_SUCCESS { return res(r); }
    let r = unsafe { (dev.f.bind_buffer_mem)(dev_h, staging_buf, staging_mem, 0) };
    if r != VK_SUCCESS { return res(r); }
    let mut staging_ptr = ptr::null_mut();
    let r = unsafe { (dev.f.map_mem)(dev_h, staging_mem, 0, byte_size, 0, &mut staging_ptr) };
    if r != VK_SUCCESS { return res(r); }

    let h_sc = 0x7b00_0000 + st.next_handle;
    st.next_handle += 1;
    st.swaps.insert(h_sc, Swapchain {
        device: dev_h, _surface: info.surface, nat, w, h, format: info.format,
        images, mems, staging_buf, staging_mem, staging_ptr, next: 0, readback: None,
    });
    unsafe { (out as usize as *mut u64).write_unaligned(h_sc); }
    if verbose() { drop(st); vm.log(4, "vk", &format!("vkCreateSwapchainKHR({w}x{h}, fmt={}, imgs={count}) -> {h_sc:#x}", info.format)); }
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
    let (_dev_h, sc_h, count_p, out_p) = (a.i[0], a.i[1], a.i[2], a.i[3]);
    if count_p < 4096 { return res(VK_ERROR_INITIALIZATION_FAILED); }
    let st = state().lock().unwrap();
    let Some(sc) = st.swaps.get(&sc_h) else { return res(VK_ERROR_INITIALIZATION_FAILED) };
    let cp = count_p as usize as *mut u32;
    if out_p < 4096 { unsafe { cp.write_unaligned(sc.images.len() as u32); } return res(VK_SUCCESS); }
    let cap = unsafe { cp.read_unaligned() } as usize;
    let n = cap.min(sc.images.len());
    let dst = out_p as usize as *mut u64;
    for (i, &img) in sc.images.iter().take(n).enumerate() { unsafe { dst.add(i).write_unaligned(img); } }
    unsafe { cp.write_unaligned(n as u32); }
    res(if n < sc.images.len() { VK_INCOMPLETE } else { VK_SUCCESS })
}

fn acquire_impl(dev_h: u64, sc_h: u64, sem: u64, fence: u64, idx_out: u64) -> u64 {
    if idx_out < 4096 { return res(VK_ERROR_INITIALIZATION_FAILED); }
    let mut st = state().lock().unwrap();
    let idx = {
        let Some(sc) = st.swaps.get_mut(&sc_h) else { return res(VK_ERROR_INITIALIZATION_FAILED) };
        let i = sc.next % sc.images.len();
        sc.next = (sc.next + 1) % sc.images.len();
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

fn on_acquire_next_image(a: &Args) -> u64 { acquire_impl(a.i[0], a.i[1], a.i[3], a.i[4], a.i[5]) }

fn on_acquire_next_image2(a: &Args) -> u64 {
    if a.i[1] < 4096 { return res(VK_ERROR_INITIALIZATION_FAILED); }
    let info = unsafe { (a.i[1] as usize as *const VkAcquireNextImageInfoKHR).read_unaligned() };
    acquire_impl(a.i[0], info.swapchain, info.semaphore, info.fence, a.i[2])
}

fn on_queue_present(vm: &mut Vm, a: &Args) -> u64 {
    let (queue, info_p) = (a.i[0], a.i[1]);
    if info_p < 4096 { return res(VK_ERROR_INITIALIZATION_FAILED); }
    let info = unsafe { (info_p as usize as *const VkPresentInfoKHR).read_unaligned() };
    let wait_sems: Vec<u64> = if info.wait_sem_count > 0 && !info.p_wait_sems.is_null() {
        unsafe { std::slice::from_raw_parts(info.p_wait_sems, info.wait_sem_count as usize) }.to_vec()
    } else { vec![] };

    let mut posts: Vec<(u64, Bmp)> = vec![];
    let mut final_res = VK_SUCCESS;
    {
        let mut st = state().lock().unwrap();
        let Some(&dev_h) = st.queue_dev.get(&queue) else { return res(VK_ERROR_INITIALIZATION_FAILED) };
        let Some(dev) = st.devs.get(&dev_h) else { return res(VK_ERROR_INITIALIZATION_FAILED) };
        let fam = *dev.queues.get(&queue).unwrap_or(&0);
        let present_layout = if dev.host_swapchain { VK_IMAGE_LAYOUT_PRESENT_SRC_KHR } else { VK_IMAGE_LAYOUT_GENERAL };
        // Extract raw fn pointers before mutating st.swaps
        let (create_pool, alloc_cmds, create_fence, reset_fences, reset_cmd, begin_cmd, cmd_barrier, cmd_copy, end_cmd, queue_submit, wait_fences) = (
            dev.f.create_pool, dev.f.alloc_cmds, dev.f.create_fence, dev.f.reset_fences, dev.f.reset_cmd,
            dev.f.begin_cmd, dev.f.cmd_barrier, dev.f.cmd_copy_img_to_buf, dev.f.end_cmd, dev.f.queue_submit, dev.f.wait_fences,
        );

        for i in 0..info.swapchain_count as usize {
            let sc_h = unsafe { *info.p_swapchains.add(i) };
            let img_idx = unsafe { *info.p_image_indices.add(i) } as usize;
            let Some(sc) = st.swaps.get_mut(&sc_h) else {
                final_res = VK_ERROR_INITIALIZATION_FAILED;
                if !info.p_results.is_null() { unsafe { info.p_results.add(i).write_unaligned(final_res); } }
                continue;
            };
            if img_idx >= sc.images.len() {
                final_res = VK_ERROR_INITIALIZATION_FAILED;
                if !info.p_results.is_null() { unsafe { info.p_results.add(i).write_unaligned(final_res); } }
                continue;
            }
            // Lazily create a command pool, command buffer and fence for readback on this queue family
            if sc.readback.is_none() {
                let pci = VkCommandPoolCreateInfo { s_type: VK_STYPE_COMMAND_POOL_CREATE_INFO, p_next: ptr::null(), flags: 2, queue_family: fam };
                let mut pool = 0u64;
                let r = unsafe { create_pool(dev_h, &pci, ptr::null(), &mut pool) };
                if r != VK_SUCCESS { final_res = r; continue; }
                let cai = VkCommandBufferAllocateInfo { s_type: VK_STYPE_COMMAND_BUFFER_ALLOCATE_INFO, p_next: ptr::null(), pool, level: 0, count: 1 };
                let mut cmd = 0u64;
                let r = unsafe { alloc_cmds(dev_h, &cai, &mut cmd) };
                if r != VK_SUCCESS { final_res = r; continue; }
                let fci = VkFenceCreateInfo { s_type: VK_STYPE_FENCE_CREATE_INFO, p_next: ptr::null(), flags: 0 };
                let mut fence = 0u64;
                let r = unsafe { create_fence(dev_h, &fci, ptr::null(), &mut fence) };
                if r != VK_SUCCESS { final_res = r; continue; }
                sc.readback = Some(Readback { _family: fam, pool, cmd, fence });
            }
            let rb = sc.readback.as_ref().unwrap();
            let img = sc.images[img_idx];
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
                img_offset: [0, 0, 0], img_extent: [sc.w, sc.h, 1],
            };
            let bi = VkCommandBufferBeginInfo { s_type: VK_STYPE_COMMAND_BUFFER_BEGIN_INFO, p_next: ptr::null(), flags: 1, p_inheritance: ptr::null() };
            let r = unsafe {
                let _ = reset_fences(dev_h, 1, &rb.fence);
                let _ = reset_cmd(rb.cmd, 0);
                let r = begin_cmd(rb.cmd, &bi);
                if r == VK_SUCCESS {
                    cmd_barrier(rb.cmd, 0x10000, 0x1000, 0, 0, ptr::null(), 0, ptr::null(), 1, &to_src);
                    cmd_copy(rb.cmd, img, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL, sc.staging_buf, 1, &region);
                    cmd_barrier(rb.cmd, 0x1000, 0x10000, 0, 0, ptr::null(), 0, ptr::null(), 1, &to_back);
                    end_cmd(rb.cmd)
                } else { r }
            };
            if r != VK_SUCCESS { final_res = r; continue; }
            let stages = vec![0x1000u32; wait_sems.len()]; // TRANSFER_BIT
            let si = VkSubmitInfo {
                s_type: VK_STYPE_SUBMIT_INFO, p_next: ptr::null(),
                wait_sem_count: if i == 0 { wait_sems.len() as u32 } else { 0 },
                p_wait_sems: if i == 0 && !wait_sems.is_empty() { wait_sems.as_ptr() } else { ptr::null() },
                p_wait_stages: if i == 0 && !stages.is_empty() { stages.as_ptr() } else { ptr::null() },
                cmd_count: 1, p_cmds: &rb.cmd,
                signal_sem_count: 0, p_signal_sems: ptr::null(),
            };
            let r = unsafe { queue_submit(queue, 1, &si, rb.fence) };
            if r != VK_SUCCESS { final_res = r; continue; }
            let r = unsafe { wait_fences(dev_h, 1, &rb.fence, 1, 5_000_000_000) };
            if r != VK_SUCCESS { final_res = r; continue; }

            if sc.nat.get() != 0 && !sc.staging_ptr.is_null() {
                let b = Bmp::new(sc.w as i32, sc.h as i32, Fmt::Rgba);
                let n = sc.w as usize * sc.h as usize * 4;
                let src = unsafe { std::slice::from_raw_parts(sc.staging_ptr, n) };
                let mut dst = b.px.borrow_mut();
                if matches!(sc.format, VK_FORMAT_B8G8R8A8_UNORM | VK_FORMAT_B8G8R8A8_SRGB) {
                    for (s, d) in src.chunks_exact(4).zip(dst.chunks_exact_mut(4)) {
                        d[0] = s[2]; d[1] = s[1]; d[2] = s[0]; d[3] = s[3];
                    }
                } else {
                    dst.copy_from_slice(src);
                }
                drop(dst);
                posts.push((sc.nat.get(), b));
            }
            if !info.p_results.is_null() { unsafe { info.p_results.add(i).write_unaligned(VK_SUCCESS); } }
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
}
