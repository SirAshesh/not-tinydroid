//! Host Vulkan loader on Windows: loads `vulkan-1.dll` lazily on first Vulkan use,
//! and provides a direct-to-window `VK_KHR_win32_surface` child HWND (zero CPU readback).
use super::api::*;
use std::ffi::{c_char, c_void, CStr};
use std::ptr;
use tinydroid_core::vk::Driver;

// Pass mouse clicks through to parent Tinydroid window and suppress GDI erase flicker over Vulkan
unsafe extern "system" fn still(w: H, m: u32, a: usize, b: isize) -> isize {
    match m {
        0x84 => -1, // WM_NCHITTEST -> HTTRANSPARENT
        0x14 => 1,  // WM_ERASEBKGND -> handled
        _ => DefWindowProcW(w, m, a, b),
    }
}

struct VkFront { wnd: H, at: [i32; 4], on: bool, reg: bool }
static mut VK_FRONT: VkFront = VkFront { wnd: 0, at: [0; 4], on: false, reg: false };

/// Hide the direct-present Vulkan child window whenever Android UI / compositor draws.
pub fn hide() {
    unsafe {
        let f = &mut *ptr::addr_of_mut!(VK_FRONT);
        if f.on && f.wnd != 0 {
            ShowWindow(f.wnd, 0);
            f.on = false;
        }
    }
}

#[repr(C)]
struct VkWin32SurfaceCreateInfoKHR {
    s_type: u32,
    p_next: *const c_void,
    flags: u32,
    hinstance: H,
    hwnd: H,
}

type PfnGipa = unsafe extern "system" fn(u64, *const c_char) -> usize;
type PfnCreateWin32Surf = unsafe extern "system" fn(u64, *const VkWin32SurfaceCreateInfoKHR, *const c_void, *mut u64) -> i32;
type PfnDestroySurf = unsafe extern "system" fn(u64, u64, *const c_void);

pub struct WinVk {
    m: H,
    /// Optional override HWND for headless/benchmark direct-swapchain tests.
    test_hwnd: Option<(H, u32, u32)>,
}
unsafe impl Send for WinVk {}

pub fn open() -> Result<Box<dyn Driver>, String> {
    unsafe {
        let m = LoadLibraryExW(wide("vulkan-1.dll").as_ptr(), 0, 0x800);
        if m == 0 { return Err("no vulkan-1.dll here".into()); }
        Ok(Box::new(WinVk { m, test_hwnd: None }))
    }
}

impl Driver for WinVk {
    fn addr(&mut self, name: &CStr) -> usize {
        unsafe { GetProcAddress(self.m, name.as_ptr() as *const u8) }
    }

    fn surface_ext(&self) -> Option<&'static str> {
        Some("VK_KHR_win32_surface")
    }

    fn create_surface(&mut self, inst: u64, gipa: usize) -> Option<(u64, u32, u32)> {
        if gipa == 0 { return None; }
        let (hwnd, w, h) = if let Some((h, w, hh)) = self.test_hwnd {
            (h, w, hh)
        } else {
            if !tinydroid_core::gl::host::direct() { return None; }
            let (up, r) = super::window::place()?;
            let at = [r.l, r.t, (r.r - r.l).max(1), (r.b - r.t).max(1)];
            unsafe {
                let f = &mut *ptr::addr_of_mut!(VK_FRONT);
                let cls = wide("Tinydroid Vulkan");
                if !f.reg {
                    RegisterClassExW(&WndClass {
                        size: std::mem::size_of::<WndClass>() as u32,
                        style: 0x20, // CS_OWNDC
                        f: still, cx: 0, wx: 0,
                        inst: GetModuleHandleW(ptr::null()),
                        icon: 0, cursor: 0, back: 0, menu: 0,
                        name: cls.as_ptr(), small: 0,
                    });
                    f.reg = true;
                }
                if f.wnd == 0 {
                    // WS_EX_NOPARENTNOTIFY (4), WS_CHILD | WS_CLIPSIBLINGS | WS_CLIPCHILDREN (0x4c000000)
                    f.wnd = CreateWindowExW(
                        4, cls.as_ptr(), ptr::null(), 0x4c00_0000,
                        at[0], at[1], at[2], at[3], up, 0, GetModuleHandleW(ptr::null()), 0,
                    );
                    if f.wnd == 0 { return None; }
                    f.at = at;
                } else if f.at != at {
                    SetWindowPos(f.wnd, 0, at[0], at[1], at[2], at[3], 0x14);
                    f.at = at;
                }
                (f.wnd, at[2] as u32, at[3] as u32)
            }
        };
        unsafe {
            let gipa_fn: PfnGipa = std::mem::transmute(gipa);
            let p = gipa_fn(inst, c"vkCreateWin32SurfaceKHR".as_ptr());
            if p == 0 { return None; }
            let create_fn: PfnCreateWin32Surf = std::mem::transmute(p);
            let ci = VkWin32SurfaceCreateInfoKHR {
                s_type: 1_000_009_000, // VK_STRUCTURE_TYPE_WIN32_SURFACE_CREATE_INFO_KHR
                p_next: ptr::null(),
                flags: 0,
                hinstance: GetModuleHandleW(ptr::null()),
                hwnd,
            };
            let mut surf = 0u64;
            if create_fn(inst, &ci, ptr::null(), &mut surf) != 0 || surf == 0 {
                return None;
            }
            Some((surf, w, h))
        }
    }

    fn destroy_surface(&mut self, inst: u64, gipa: usize, surf: u64) {
        if self.test_hwnd.is_none() { hide(); }
        if gipa == 0 || surf == 0 { return; }
        unsafe {
            let gipa_fn: PfnGipa = std::mem::transmute(gipa);
            let p = gipa_fn(inst, c"vkDestroySurfaceKHR".as_ptr());
            if p != 0 {
                let destroy_fn: PfnDestroySurf = std::mem::transmute(p);
                destroy_fn(inst, surf, ptr::null());
            }
        }
    }

    fn present_sync(&mut self) -> Option<(u32, u32)> {
        if let Some((_, w, h)) = self.test_hwnd {
            return Some((w, h));
        }
        let (_, r) = super::window::place()?;
        let at = [r.l, r.t, (r.r - r.l).max(1), (r.b - r.t).max(1)];
        unsafe {
            let f = &mut *ptr::addr_of_mut!(VK_FRONT);
            if f.wnd == 0 { return None; }
            if f.at != at {
                SetWindowPos(f.wnd, 0, at[0], at[1], at[2], at[3], 0x14);
                f.at = at;
            }
            if !f.on {
                ShowWindow(f.wnd, 8); // SW_SHOWNA
                f.on = true;
            }
        }
        super::window::drew();
        Some((at[2] as u32, at[3] as u32))
    }

    fn hide(&mut self) {
        if self.test_hwnd.is_none() { hide(); }
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use std::cell::RefCell;
    use std::ffi::{c_char, c_void, CStr, CString};
    use std::ptr;
    use std::rc::Rc;
    use tinydroid_core::a64::ndk;
    use tinydroid_core::fw::view::{Content, Surf};
    use tinydroid_core::vk::{self, Args};
    use tinydroid_core::vm::{Host, Vm};

    struct TestHost;
    impl Host for TestHost {
        fn now(&self) -> u64 { 1_000_000_000 }
        fn wall_ms(&self) -> i64 { 0 }
        fn log(&mut self, _p: i32, tag: &str, msg: &str) { eprintln!("[{tag}] {msg}"); }
        fn random(&mut self, b: &mut [u8]) { b.fill(0); }
        fn vk(&mut self) -> Result<Box<dyn Driver>, String> { open() }
    }

    fn call(vm: &mut Vm, inst: u64, dev: u64, name: &str, i: &[u64]) -> u64 {
        let slot = vk::proc_addr(vm, inst, dev, name).unwrap_or_else(|| panic!("proc_addr({name}) returned None"));
        let mut a = Args::default();
        for (k, &v) in i.iter().enumerate() { a.i[k] = v; }
        vk::call(vm, slot, &a)
    }

    #[test]
    fn vulkan_passthrough_clear_and_present() {
        if open().is_err() {
            eprintln!("skipping Vulkan test: vulkan-1.dll not available");
            return;
        }
        let mut vm = Vm::new(Box::new(TestHost));
        let tid = vm.new_thread("vk-test");
        vm.cur = &mut **vm.threads[tid as usize].as_mut().unwrap();

        // 1. Enumerate instance version & extensions (must advertise VK_KHR_surface + VK_KHR_android_surface)
        let mut api_ver = 0u32;
        assert_eq!(call(&mut vm, 0, 0, "vkEnumerateInstanceVersion", &[&mut api_ver as *mut u32 as u64]) as i32, 0);
        assert!(api_ver >= (1 << 22), "unexpected Vulkan version: {api_ver:#x}");

        let mut ext_count = 0u32;
        assert_eq!(call(&mut vm, 0, 0, "vkEnumerateInstanceExtensionProperties", &[0, &mut ext_count as *mut u32 as u64, 0]) as i32, 0);
        #[repr(C)] #[derive(Clone, Copy)] struct ExtProp { name: [u8; 256], spec: u32 }
        let mut exts = vec![ExtProp { name: [0; 256], spec: 0 }; ext_count as usize];
        assert_eq!(call(&mut vm, 0, 0, "vkEnumerateInstanceExtensionProperties", &[0, &mut ext_count as *mut u32 as u64, exts.as_mut_ptr() as u64]) as i32, 0);
        let names: Vec<String> = exts.iter().map(|e| unsafe { CStr::from_ptr(e.name.as_ptr() as *const c_char) }.to_string_lossy().into_owned()).collect();
        assert!(names.iter().any(|n| n == "VK_KHR_surface"), "missing VK_KHR_surface");
        assert!(names.iter().any(|n| n == "VK_KHR_android_surface"), "missing VK_KHR_android_surface");

        // 2. Create instance with Android WSI extensions + non-null bogus pAllocator (must be sanitized, not crash!)
        #[repr(C)] struct AppInfo { s_type: u32, p_next: *const c_void, app: *const c_char, app_v: u32, eng: *const c_char, eng_v: u32, api_v: u32 }
        #[repr(C)] struct InstInfo { s_type: u32, p_next: *const c_void, flags: u32, app: *const AppInfo, lc: u32, l: *const *const c_char, ec: u32, e: *const *const c_char }
        let app = AppInfo { s_type: 0, p_next: ptr::null(), app: c"tinydroid-test".as_ptr(), app_v: 1, eng: c"tinydroid".as_ptr(), eng_v: 1, api_v: 1 << 22 };
        let req_exts = [c"VK_KHR_surface".as_ptr(), c"VK_KHR_android_surface".as_ptr()];
        let ici = InstInfo { s_type: 1, p_next: ptr::null(), flags: 0, app: &app, lc: 0, l: ptr::null(), ec: 2, e: req_exts.as_ptr() };
        let mut inst = 0u64;
        let bogus_alloc = 0xdead_beef_u64;
        let r = call(&mut vm, 0, 0, "vkCreateInstance", &[&ici as *const InstInfo as u64, bogus_alloc, &mut inst as *mut u64 as u64]) as i32;
        assert_eq!(r, 0, "vkCreateInstance failed: {r}");
        assert_ne!(inst, 0);

        // 3. Pick physical device & check device extensions
        let mut pdev_count = 0u32;
        assert_eq!(call(&mut vm, inst, 0, "vkEnumeratePhysicalDevices", &[inst, &mut pdev_count as *mut u32 as u64, 0]) as i32, 0);
        if pdev_count == 0 {
            call(&mut vm, inst, 0, "vkDestroyInstance", &[inst, bogus_alloc]);
            eprintln!("skipping GPU draw part: no Vulkan physical device found on host");
            return;
        }
        let mut pdevs = vec![0u64; pdev_count as usize];
        assert_eq!(call(&mut vm, inst, 0, "vkEnumeratePhysicalDevices", &[inst, &mut pdev_count as *mut u32 as u64, pdevs.as_mut_ptr() as u64]) as i32, 0);
        let pdev = pdevs[0];

        // Log physical device name
        let mut props_buf = [0u8; 1024];
        call(&mut vm, inst, 0, "vkGetPhysicalDeviceProperties", &[pdev, props_buf.as_mut_ptr() as u64]);
        let dev_name = unsafe { CStr::from_ptr(props_buf[20..].as_ptr() as *const c_char) }.to_string_lossy();
        eprintln!("Vulkan physical device: {dev_name}");

        let mut dext_count = 0u32;
        assert_eq!(call(&mut vm, inst, 0, "vkEnumerateDeviceExtensionProperties", &[pdev, 0, &mut dext_count as *mut u32 as u64, 0]) as i32, 0);
        let mut dexts = vec![ExtProp { name: [0; 256], spec: 0 }; dext_count as usize];
        assert_eq!(call(&mut vm, inst, 0, "vkEnumerateDeviceExtensionProperties", &[pdev, 0, &mut dext_count as *mut u32 as u64, dexts.as_mut_ptr() as u64]) as i32, 0);
        assert!(dexts.iter().any(|e| unsafe { CStr::from_ptr(e.name.as_ptr() as *const c_char) }.to_string_lossy() == "VK_KHR_swapchain"));

        // Find a graphics queue family
        #[repr(C)] #[derive(Clone, Copy, Default)] struct QFam { flags: u32, count: u32, ts: u32, gran: [u32; 3] }
        let mut qf_count = 0u32;
        call(&mut vm, inst, 0, "vkGetPhysicalDeviceQueueFamilyProperties", &[pdev, &mut qf_count as *mut u32 as u64, 0]);
        let mut qfs = vec![QFam::default(); qf_count as usize];
        call(&mut vm, inst, 0, "vkGetPhysicalDeviceQueueFamilyProperties", &[pdev, &mut qf_count as *mut u32 as u64, qfs.as_mut_ptr() as u64]);
        let qfam = qfs.iter().position(|q| q.flags & 1 != 0).expect("no graphics queue family") as u32;

        // 4. Create logical device & queue
        #[repr(C)] struct QInfo { s_type: u32, p_next: *const c_void, flags: u32, family: u32, count: u32, prio: *const f32 }
        #[repr(C)] struct DevInfo { s_type: u32, p_next: *const c_void, flags: u32, qc: u32, q: *const QInfo, lc: u32, l: *const *const c_char, ec: u32, e: *const *const c_char, feat: *const c_void }
        let prio = 1.0f32;
        let qi = QInfo { s_type: 2, p_next: ptr::null(), flags: 0, family: qfam, count: 1, prio: &prio };
        let dev_exts = [c"VK_KHR_swapchain".as_ptr()];
        let dci = DevInfo { s_type: 3, p_next: ptr::null(), flags: 0, qc: 1, q: &qi, lc: 0, l: ptr::null(), ec: 1, e: dev_exts.as_ptr(), feat: ptr::null() };
        let mut dev = 0u64;
        assert_eq!(call(&mut vm, inst, 0, "vkCreateDevice", &[pdev, &dci as *const DevInfo as u64, bogus_alloc, &mut dev as *mut u64 as u64]) as i32, 0);
        let mut queue = 0u64;
        call(&mut vm, inst, dev, "vkGetDeviceQueue", &[dev, qfam as u64, 0, &mut queue as *mut u64 as u64]);
        assert_ne!(queue, 0);

        // 5. Create Tinydroid ANativeWindow + VkSurfaceKHR + VkSwapchainKHR
        let surf_rc = Rc::new(RefCell::new(Surf::aside(&mut vm, "vk-test", 64, 64)));
        let nat_win = ndk::window_on(surf_rc.clone());
        #[repr(C)] struct AndSurfInfo { s_type: u32, p_next: *const c_void, flags: u32, window: u64 }
        let asci = AndSurfInfo { s_type: 1_000_008_000, p_next: ptr::null(), flags: 0, window: nat_win };
        let mut vk_surf = 0u64;
        assert_eq!(call(&mut vm, inst, 0, "vkCreateAndroidSurfaceKHR", &[inst, &asci as *const AndSurfInfo as u64, bogus_alloc, &mut vk_surf as *mut u64 as u64]) as i32, 0);

        let mut supported = 0u32;
        assert_eq!(call(&mut vm, inst, 0, "vkGetPhysicalDeviceSurfaceSupportKHR", &[pdev, qfam as u64, vk_surf, &mut supported as *mut u32 as u64]) as i32, 0);
        assert_eq!(supported, 1);

        let mut caps = [0u32; 13];
        assert_eq!(call(&mut vm, inst, 0, "vkGetPhysicalDeviceSurfaceCapabilitiesKHR", &[pdev, vk_surf, caps.as_mut_ptr() as u64]) as i32, 0);
        assert_eq!((caps[2], caps[3]), (64, 64));

        // Verify both RGBA8 (37) and BGRA8 (44) swapchain formats produce identical RGBA pixels in Surf!
        for fmt in [37u32, 44u32] {
            #[repr(C)] struct ScInfo {
                s_type: u32, p_next: *const c_void, flags: u32, surface: u64, min_imgs: u32, fmt: u32, cs: u32,
                extent: [u32; 2], layers: u32, usage: u32, sharing: u32, qfc: u32, qfs: *const u32,
                transform: u32, alpha: u32, mode: u32, clipped: u32, old: u64,
            }
            let scci = ScInfo {
                s_type: 1_000_001_000, p_next: ptr::null(), flags: 0, surface: vk_surf, min_imgs: 2, fmt, cs: 0,
                extent: [64, 64], layers: 1, usage: 0x12, sharing: 0, qfc: 0, qfs: ptr::null(),
                transform: 1, alpha: 1, mode: 2, clipped: 1, old: 0,
            };
            let mut swapchain = 0u64;
            assert_eq!(call(&mut vm, inst, dev, "vkCreateSwapchainKHR", &[dev, &scci as *const ScInfo as u64, bogus_alloc, &mut swapchain as *mut u64 as u64]) as i32, 0);

            let mut img_count = 0u32;
            assert_eq!(call(&mut vm, inst, dev, "vkGetSwapchainImagesKHR", &[dev, swapchain, &mut img_count as *mut u32 as u64, 0]) as i32, 0);
            assert!(img_count >= 2);
            let mut imgs = vec![0u64; img_count as usize];
            assert_eq!(call(&mut vm, inst, dev, "vkGetSwapchainImagesKHR", &[dev, swapchain, &mut img_count as *mut u32 as u64, imgs.as_mut_ptr() as u64]) as i32, 0);

            // 6. Acquire image, clear it on the real GPU to RGBA(0.2, 0.8, 0.4, 1.0), and present!
            #[repr(C)] struct SemInfo { s_type: u32, p_next: *const c_void, flags: u32 }
            let sem_ci = SemInfo { s_type: 9, p_next: ptr::null(), flags: 0 };
            let (mut sem_acq, mut sem_done) = (0u64, 0u64);
            assert_eq!(call(&mut vm, inst, dev, "vkCreateSemaphore", &[dev, &sem_ci as *const SemInfo as u64, bogus_alloc, &mut sem_acq as *mut u64 as u64]) as i32, 0);
            assert_eq!(call(&mut vm, inst, dev, "vkCreateSemaphore", &[dev, &sem_ci as *const SemInfo as u64, bogus_alloc, &mut sem_done as *mut u64 as u64]) as i32, 0);

            let mut img_idx = 99u32;
            assert_eq!(call(&mut vm, inst, dev, "vkAcquireNextImageKHR", &[dev, swapchain, u64::MAX, sem_acq, 0, &mut img_idx as *mut u32 as u64]) as i32, 0);
            let target_img = imgs[img_idx as usize];

            #[repr(C)] struct PoolInfo { s_type: u32, p_next: *const c_void, flags: u32, fam: u32 }
            let pci = PoolInfo { s_type: 39, p_next: ptr::null(), flags: 0, fam: qfam };
            let mut pool = 0u64;
            assert_eq!(call(&mut vm, inst, dev, "vkCreateCommandPool", &[dev, &pci as *const PoolInfo as u64, bogus_alloc, &mut pool as *mut u64 as u64]) as i32, 0);

            #[repr(C)] struct CmdAlloc { s_type: u32, p_next: *const c_void, pool: u64, level: u32, count: u32 }
            let cai = CmdAlloc { s_type: 40, p_next: ptr::null(), pool, level: 0, count: 1 };
            let mut cmd = 0u64;
            assert_eq!(call(&mut vm, inst, dev, "vkAllocateCommandBuffers", &[dev, &cai as *const CmdAlloc as u64, &mut cmd as *mut u64 as u64]) as i32, 0);

            #[repr(C)] struct CmdBegin { s_type: u32, p_next: *const c_void, flags: u32, inh: *const c_void }
            let cbi = CmdBegin { s_type: 42, p_next: ptr::null(), flags: 1, inh: ptr::null() };
            assert_eq!(call(&mut vm, inst, dev, "vkBeginCommandBuffer", &[cmd, &cbi as *const CmdBegin as u64]) as i32, 0);

            // Exercise float-argument ABI thunking (vkCmdSetLineWidth) inside the command buffer
            let lw_slot = vk::proc_addr(&mut vm, inst, dev, "vkCmdSetLineWidth").unwrap();
            let fe = vk::fast_entry(lw_slot).expect("vkCmdSetLineWidth must be in lock-free fast table");
            assert!(!fe.3, "vkCmdSetLineWidth must be non-blocking");
            let wait_slot = vk::proc_addr(&mut vm, inst, dev, "vkDeviceWaitIdle").unwrap();
            assert!(vk::fast_entry(wait_slot).expect("vkDeviceWaitIdle fast_entry").3, "vkDeviceWaitIdle must be marked blocking");
            let pres_slot = vk::proc_addr(&mut vm, inst, dev, "vkQueuePresentKHR").unwrap();
            assert!(vk::fast_entry(pres_slot).is_none(), "intercepted vkQueuePresentKHR must not bypass intercept()");
            let mut lw_args = Args::default();
            lw_args.i[0] = cmd;
            lw_args.f[0] = 1.0;
            vk::call(&mut vm, lw_slot, &lw_args);

            #[repr(C)] #[derive(Clone, Copy)] struct SubRange { aspect: u32, base_mip: u32, mips: u32, base_layer: u32, layers: u32 }
            #[repr(C)] struct ImgBarrier { s_type: u32, p_next: *const c_void, src_a: u32, dst_a: u32, old_l: u32, new_l: u32, sf: u32, df: u32, img: u64, sub: SubRange }
            let sub = SubRange { aspect: 1, base_mip: 0, mips: 1, base_layer: 0, layers: 1 };
            let b1 = ImgBarrier { s_type: 45, p_next: ptr::null(), src_a: 0, dst_a: 0x1000, old_l: 0, new_l: 7, sf: u32::MAX, df: u32::MAX, img: target_img, sub };
            call(&mut vm, inst, dev, "vkCmdPipelineBarrier", &[cmd, 0x1, 0x1000, 0, 0, 0, 0, 0, 1, &b1 as *const ImgBarrier as u64]);

            let clear = [0.2f32, 0.8f32, 0.4f32, 1.0f32];
            call(&mut vm, inst, dev, "vkCmdClearColorImage", &[cmd, target_img, 7, clear.as_ptr() as u64, 1, &sub as *const SubRange as u64]);

            let b2 = ImgBarrier { s_type: 45, p_next: ptr::null(), src_a: 0x1000, dst_a: 0, old_l: 7, new_l: 1_000_001_002, sf: u32::MAX, df: u32::MAX, img: target_img, sub };
            call(&mut vm, inst, dev, "vkCmdPipelineBarrier", &[cmd, 0x1000, 0x2000, 0, 0, 0, 0, 0, 1, &b2 as *const ImgBarrier as u64]);
            assert_eq!(call(&mut vm, inst, dev, "vkEndCommandBuffer", &[cmd]) as i32, 0);

            #[repr(C)] struct Submit { s_type: u32, p_next: *const c_void, wc: u32, ws: *const u64, st: *const u32, cc: u32, c: *const u64, sc: u32, ss: *const u64 }
            let wait_stage = 0x1000u32;
            let si = Submit { s_type: 4, p_next: ptr::null(), wc: 1, ws: &sem_acq, st: &wait_stage, cc: 1, c: &cmd, sc: 1, ss: &sem_done };
            assert_eq!(call(&mut vm, inst, dev, "vkQueueSubmit", &[queue, 1, &si as *const Submit as u64, 0]) as i32, 0);

            #[repr(C)] struct Present { s_type: u32, p_next: *const c_void, wc: u32, ws: *const u64, sc: u32, s: *const u64, idx: *const u32, res: *mut i32 }
            let mut pres_res = -1i32;
            let pi = Present { s_type: 1_000_001_001, p_next: ptr::null(), wc: 1, ws: &sem_done, sc: 1, s: &swapchain, idx: &img_idx, res: &mut pres_res };
            assert_eq!(call(&mut vm, inst, dev, "vkQueuePresentKHR", &[queue, &pi as *const Present as u64]) as i32, 0);
            assert_eq!(pres_res, 0);

            // 7. Verify the GPU-rendered frame arrived in Tinydroid's ANativeWindow surface with exact RGBA pixels!
            let s = surf_rc.borrow();
            let Content::Buf(bmp) = &s.c else { panic!("expected presented Bmp in Surf") };
            assert_eq!((bmp.w, bmp.h), (64, 64));
            let px = bmp.px.borrow();
            let (r, g, b, a) = (px[0], px[1], px[2], px[3]);
            assert!((r as i32 - 51).abs() <= 2, "fmt={fmt} unexpected R={r}");
            assert!((g as i32 - 204).abs() <= 2, "fmt={fmt} unexpected G={g}");
            assert!((b as i32 - 102).abs() <= 2, "fmt={fmt} unexpected B={b}");
            assert_eq!(a, 255, "fmt={fmt} unexpected A={a}");
            drop(px);
            drop(s);

            call(&mut vm, inst, dev, "vkDeviceWaitIdle", &[dev]);
            call(&mut vm, inst, dev, "vkDestroyCommandPool", &[dev, pool, bogus_alloc]);
            call(&mut vm, inst, dev, "vkDestroySemaphore", &[dev, sem_acq, bogus_alloc]);
            call(&mut vm, inst, dev, "vkDestroySemaphore", &[dev, sem_done, bogus_alloc]);
            call(&mut vm, inst, dev, "vkDestroySwapchainKHR", &[dev, swapchain, bogus_alloc]);
        }

        // Verify HLE ID routing for statically linked libvulkan.so symbols
        let hle_id = tinydroid_core::a64::hle::id("vkCmdDraw").expect("vkCmdDraw must map in HLE");
        assert!(hle_id >= tinydroid_core::a64::vk::FIRST && hle_id < tinydroid_core::a64::hle::NAMED);
        assert!(vk::proc_addr(&mut vm, inst, dev, "vkNonExistentExtensionXYZ").is_none());

        // 8. Clean shutdown
        call(&mut vm, inst, 0, "vkDestroySurfaceKHR", &[inst, vk_surf, bogus_alloc]);
        ndk::window_release(nat_win);
        call(&mut vm, inst, dev, "vkDestroyDevice", &[dev, bogus_alloc]);
        call(&mut vm, inst, 0, "vkDestroyInstance", &[inst, bogus_alloc]);
    }

    #[test]
    fn vulkan_parity_and_pipeline_cache() {
        if open().is_err() { return; }
        let mut vm = Vm::new(Box::new(TestHost));
        let tid = vm.new_thread("vk-parity");
        vm.cur = &mut **vm.threads[tid as usize].as_mut().unwrap();

        // 1. Instance creation with Android-only extensions + nonexistent validation layer must succeed cleanly
        #[repr(C)] struct AppInfo { s_type: u32, p_next: *const c_void, app: *const c_char, app_v: u32, eng: *const c_char, eng_v: u32, api_v: u32 }
        #[repr(C)] struct InstInfo { s_type: u32, p_next: *const c_void, flags: u32, app: *const AppInfo, lc: u32, l: *const *const c_char, ec: u32, e: *const *const c_char }
        let app = AppInfo { s_type: 0, p_next: ptr::null(), app: c"tinydroid-parity".as_ptr(), app_v: 1, eng: c"tinydroid".as_ptr(), eng_v: 1, api_v: 1 << 22 | 1 << 12 };
        let bogus_layers = [c"VK_LAYER_ANDROID_NONEXISTENT".as_ptr()];
        let req_exts = [
            c"VK_KHR_surface".as_ptr(),
            c"VK_KHR_android_surface".as_ptr(),
            c"VK_EXT_nonexistent_mobile_ext".as_ptr(),
        ];
        let ici = InstInfo { s_type: 1, p_next: ptr::null(), flags: 0, app: &app, lc: 1, l: bogus_layers.as_ptr(), ec: req_exts.len() as u32, e: req_exts.as_ptr() };
        let mut inst = 0u64;
        assert_eq!(call(&mut vm, 0, 0, "vkCreateInstance", &[&ici as *const InstInfo as u64, 0xdead_beef, &mut inst as *mut u64 as u64]) as i32, 0);

        // 2. Physical device sorting: discrete GPU with highest API version must be first!
        let mut pc = 0u32;
        assert_eq!(call(&mut vm, inst, 0, "vkEnumeratePhysicalDevices", &[inst, &mut pc as *mut u32 as u64, 0]) as i32, 0);
        if pc == 0 {
            call(&mut vm, inst, 0, "vkDestroyInstance", &[inst, 0]);
            return;
        }
        let mut pdevs = vec![0u64; pc as usize];
        assert_eq!(call(&mut vm, inst, 0, "vkEnumeratePhysicalDevices", &[inst, &mut pc as *mut u32 as u64, pdevs.as_mut_ptr() as u64]) as i32, 0);
        let mut props0 = [0u8; 1024];
        call(&mut vm, inst, 0, "vkGetPhysicalDeviceProperties", &[pdevs[0], props0.as_mut_ptr() as u64]);
        let api0 = u32::from_le_bytes(props0[0..4].try_into().unwrap());
        let dtype0 = u32::from_le_bytes(props0[16..20].try_into().unwrap());
        let name0 = unsafe { CStr::from_ptr(props0[20..].as_ptr() as *const c_char) }.to_string_lossy();
        eprintln!("Sorted pdevs[0]: {name0} (type={dtype0}, api={}.{}.{})", api0 >> 22, (api0 >> 12) & 0x3ff, api0 & 0xfff);
        if pdevs.len() > 1 {
            let mut props1 = [0u8; 1024];
            call(&mut vm, inst, 0, "vkGetPhysicalDeviceProperties", &[pdevs[1], props1.as_mut_ptr() as u64]);
            let api1 = u32::from_le_bytes(props1[0..4].try_into().unwrap());
            let dtype1 = u32::from_le_bytes(props1[16..20].try_into().unwrap());
            if dtype0 == dtype1 {
                assert!(api0 >= api1, "same deviceType must be sorted by highest API version first");
            }
        }

        // 3. Device creation requesting Android-only / mobile vendor extensions + VK_GOOGLE_display_timing must succeed!
        let pdev = pdevs[0];
        #[repr(C)] #[derive(Clone, Copy, Default)] struct QFam { flags: u32, count: u32, ts: u32, gran: [u32; 3] }
        let mut qfc = 0u32;
        call(&mut vm, inst, 0, "vkGetPhysicalDeviceQueueFamilyProperties", &[pdev, &mut qfc as *mut u32 as u64, 0]);
        let mut qfs = vec![QFam::default(); qfc as usize];
        call(&mut vm, inst, 0, "vkGetPhysicalDeviceQueueFamilyProperties", &[pdev, &mut qfc as *mut u32 as u64, qfs.as_mut_ptr() as u64]);
        let qfam = qfs.iter().position(|q| q.flags & 1 != 0).unwrap() as u32;

        #[repr(C)] struct QInfo { s_type: u32, p_next: *const c_void, flags: u32, family: u32, count: u32, prio: *const f32 }
        #[repr(C)] struct DevInfo { s_type: u32, p_next: *const c_void, flags: u32, qc: u32, q: *const QInfo, lc: u32, l: *const *const c_char, ec: u32, e: *const *const c_char, feat: *const c_void }
        let prio = 1.0f32;
        let qi = QInfo { s_type: 2, p_next: ptr::null(), flags: 0, family: qfam, count: 1, prio: &prio };
        let dev_exts = [
            c"VK_KHR_swapchain".as_ptr(),
            c"VK_GOOGLE_display_timing".as_ptr(),
            c"VK_ANDROID_external_memory_android_hardware_buffer".as_ptr(),
            c"VK_QCOM_render_pass_transform".as_ptr(),
        ];
        let dci = DevInfo { s_type: 3, p_next: ptr::null(), flags: 0, qc: 1, q: &qi, lc: 1, l: bogus_layers.as_ptr(), ec: dev_exts.len() as u32, e: dev_exts.as_ptr(), feat: ptr::null() };
        let mut dev = 0u64;
        assert_eq!(call(&mut vm, inst, 0, "vkCreateDevice", &[pdev, &dci as *const DevInfo as u64, 0xdead_beef, &mut dev as *mut u64 as u64]) as i32, 0);

        // 4. Swappy / VK_GOOGLE_display_timing hooks must succeed
        let mut refresh_ns = 0u64;
        assert_eq!(call(&mut vm, inst, dev, "vkGetRefreshCycleDurationGOOGLE", &[dev, 1, &mut refresh_ns as *mut u64 as u64]) as i32, 0);
        assert!(refresh_ns > 0);
        let mut timing_cnt = 99u32;
        assert_eq!(call(&mut vm, inst, dev, "vkGetPastPresentationTimingGOOGLE", &[dev, 1, &mut timing_cnt as *mut u32 as u64, 0]) as i32, 0);
        assert_eq!(timing_cnt, 0);

        // 5. Pipeline Cache round-trip (UE4/Unity PSO cache) with bogus pAllocator
        #[repr(C)] struct PCacheCi { s_type: u32, p_next: *const c_void, flags: u32, size: usize, data: *const c_void }
        let pci = PCacheCi { s_type: 17, p_next: ptr::null(), flags: 0, size: 0, data: ptr::null() };
        let mut pcache = 0u64;
        assert_eq!(call(&mut vm, inst, dev, "vkCreatePipelineCache", &[dev, &pci as *const PCacheCi as u64, 0xdead_beef, &mut pcache as *mut u64 as u64]) as i32, 0);
        assert_ne!(pcache, 0);
        let mut data_sz = 0usize;
        assert_eq!(call(&mut vm, inst, dev, "vkGetPipelineCacheData", &[dev, pcache, &mut data_sz as *mut usize as u64, 0]) as i32, 0);
        assert!(data_sz > 0, "expected host Vulkan driver to produce non-empty pipeline cache header");
        let mut data = vec![0u8; data_sz];
        assert_eq!(call(&mut vm, inst, dev, "vkGetPipelineCacheData", &[dev, pcache, &mut data_sz as *mut usize as u64, data.as_mut_ptr() as u64]) as i32, 0);
        call(&mut vm, inst, dev, "vkDestroyPipelineCache", &[dev, pcache, 0xdead_beef]);

        call(&mut vm, inst, dev, "vkDestroyDevice", &[dev, 0xdead_beef]);
        call(&mut vm, inst, 0, "vkDestroyInstance", &[inst, 0xdead_beef]);
    }

    #[test]
    #[ignore]
    fn gpu_baseline_bench() {
        use std::time::Instant;

        // ---- 1. OpenGL adapter & capabilities ----
        eprintln!("\n=== [1] OpenGL Host Adapter ===");
        match crate::os::gl::open(false) {
            Ok(mut drv) => {
                let ctx = drv.create(0);
                if ctx != 0 && drv.current(ctx) {
                    let get_str = drv.address(c"glGetString");
                    let get_int = drv.address(c"glGetIntegerv");
                    let get_stri = drv.address(c"glGetStringi");
                    unsafe {
                        let gl_str: unsafe extern "system" fn(u32) -> *const c_char = std::mem::transmute(get_str);
                        let gl_int: unsafe extern "system" fn(u32, *mut i32) = std::mem::transmute(get_int);
                        let gl_stri: unsafe extern "system" fn(u32, u32) -> *const c_char = std::mem::transmute(get_stri);
                        let s = |e: u32| {
                            let p = gl_str(e);
                            if p.is_null() { String::new() } else { CStr::from_ptr(p).to_string_lossy().into_owned() }
                        };
                        let mut n_ext = 0i32;
                        let mut n_bin = 0i32;
                        gl_int(0x821d, &mut n_ext);
                        gl_int(0x87fe, &mut n_bin);
                        let exts: Vec<String> = (0..n_ext.clamp(0, 4096) as u32)
                            .map(|i| {
                                let p = gl_stri(0x1f03, i);
                                if p.is_null() { String::new() } else { CStr::from_ptr(p).to_string_lossy().into_owned() }
                            })
                            .collect();
                        let has = |name: &str| exts.iter().any(|e| e == name);
                        eprintln!("GL Vendor:   {}", s(0x1f00));
                        eprintln!("GL Renderer: {}", s(0x1f01));
                        eprintln!("GL Version:  {} (es={})", s(0x1f02), drv.es());
                        eprintln!("GL Program Binary Formats: {n_bin}");
                        eprintln!(
                            "GL Features: parallel_compile={}, compute_shader={}, astc_ldr={}",
                            has("GL_KHR_parallel_shader_compile") || has("GL_ARB_parallel_shader_compile"),
                            has("GL_ARB_compute_shader") || drv.es(),
                            has("GL_KHR_texture_compression_astc_ldr"),
                        );
                    }
                    drv.current(0);
                    drv.destroy(ctx);
                } else {
                    eprintln!("GL context creation failed");
                }
            }
            Err(e) => eprintln!("GL open failed: {e}"),
        }

        // ---- 2. ASTC 4x4 CPU decode throughput ----
        eprintln!("\n=== [2] ASTC 4x4 CPU Decode ===");
        for (w, h) in [(1024usize, 1024usize), (2048, 2048)] {
            let bytes = tinydroid_core::gl::astc::size(0x93b0, w, h);
            // Valid non-trivial ASTC 4x4 pattern (mix of blocks)
            let mut data = vec![0u8; bytes];
            for (i, chunk) in data.chunks_exact_mut(16).enumerate() {
                // Mode with 4x4 grid, 1 partition, 2 endpoints (valid CEM 8 LDR RGB)
                chunk[0] = 0x43; chunk[1] = 0x80; chunk[2] = (i & 0xff) as u8; chunk[3] = ((i >> 8) & 0xff) as u8;
                chunk[4] = 0x55; chunk[5] = 0xaa; chunk[6] = 0x33; chunk[7] = 0xcc;
                chunk[8] = 0x12; chunk[9] = 0x34; chunk[10] = 0x56; chunk[11] = 0x78;
                chunk[12] = 0x9a; chunk[13] = 0xbc; chunk[14] = 0xde; chunk[15] = 0xf0;
            }
            // Warmup
            let _ = tinydroid_core::gl::astc::picture(0x93b0, w, h, &data).unwrap();
            let iters = if w == 1024 { 5 } else { 3 };
            let t0 = Instant::now();
            for _ in 0..iters {
                let out = tinydroid_core::gl::astc::picture(0x93b0, w, h, &data).unwrap();
                std::hint::black_box(out);
            }
            let ms = t0.elapsed().as_secs_f64() * 1000.0 / iters as f64;
            eprintln!("ASTC 4x4 {w}x{h}: {ms:.2} ms / texture (avg of {iters})");
        }

        // ---- 3. Vulkan physical devices, dispatch overhead & present throughput ----
        if open().is_err() {
            eprintln!("skipping Vulkan bench: vulkan-1.dll not available");
            return;
        }
        let mut vm = Vm::new(Box::new(TestHost));
        let tid = vm.new_thread("vk-bench");
        vm.cur = &mut **vm.threads[tid as usize].as_mut().unwrap();

        #[repr(C)] struct AppInfo { s_type: u32, p_next: *const c_void, app: *const c_char, app_v: u32, eng: *const c_char, eng_v: u32, api_v: u32 }
        #[repr(C)] struct InstInfo { s_type: u32, p_next: *const c_void, flags: u32, app: *const AppInfo, lc: u32, l: *const *const c_char, ec: u32, e: *const *const c_char }
        let app = AppInfo { s_type: 0, p_next: ptr::null(), app: c"tinydroid-bench".as_ptr(), app_v: 1, eng: c"tinydroid".as_ptr(), eng_v: 1, api_v: 1 << 22 | 1 << 12 };
        let req_exts = [c"VK_KHR_surface".as_ptr(), c"VK_KHR_android_surface".as_ptr()];
        let ici = InstInfo { s_type: 1, p_next: ptr::null(), flags: 0, app: &app, lc: 0, l: ptr::null(), ec: 2, e: req_exts.as_ptr() };
        let mut inst = 0u64;
        assert_eq!(call(&mut vm, 0, 0, "vkCreateInstance", &[&ici as *const InstInfo as u64, 0, &mut inst as *mut u64 as u64]) as i32, 0);

        // Check host instance extensions for VK_KHR_win32_surface
        #[repr(C)] #[derive(Clone, Copy)] struct ExtProp { name: [u8; 256], spec: u32 }
        let mut ic = 0u32;
        call(&mut vm, 0, 0, "vkEnumerateInstanceExtensionProperties", &[0, &mut ic as *mut u32 as u64, 0]);
        let mut iexts = vec![ExtProp { name: [0; 256], spec: 0 }; ic as usize];
        call(&mut vm, 0, 0, "vkEnumerateInstanceExtensionProperties", &[0, &mut ic as *mut u32 as u64, iexts.as_mut_ptr() as u64]);
        let has_win32 = iexts.iter().any(|e| unsafe { CStr::from_ptr(e.name.as_ptr() as *const c_char) }.to_string_lossy() == "VK_KHR_win32_surface");

        eprintln!("\n=== [3] Vulkan Physical Devices (VK_KHR_win32_surface={has_win32}) ===");
        let mut pdev_count = 0u32;
        call(&mut vm, inst, 0, "vkEnumeratePhysicalDevices", &[inst, &mut pdev_count as *mut u32 as u64, 0]);
        let mut pdevs = vec![0u64; pdev_count as usize];
        call(&mut vm, inst, 0, "vkEnumeratePhysicalDevices", &[inst, &mut pdev_count as *mut u32 as u64, pdevs.as_mut_ptr() as u64]);
        for (idx, &pd) in pdevs.iter().enumerate() {
            let mut props = [0u8; 1024];
            call(&mut vm, inst, 0, "vkGetPhysicalDeviceProperties", &[pd, props.as_mut_ptr() as u64]);
            let api = u32::from_le_bytes(props[0..4].try_into().unwrap());
            let dtype = u32::from_le_bytes(props[16..20].try_into().unwrap());
            let name = unsafe { CStr::from_ptr(props[20..].as_ptr() as *const c_char) }.to_string_lossy();
            let mut feats = [0u32; 64];
            call(&mut vm, inst, 0, "vkGetPhysicalDeviceFeatures", &[pd, feats.as_mut_ptr() as u64]);
            // VkPhysicalDeviceFeatures: textureCompressionETC2 = idx 33, ASTC_LDR = idx 34, BC = idx 35
            eprintln!(
                "  [{idx}] {name} (type={dtype}, api={}.{}.{}, ETC2={}, ASTC_LDR={}, BC={})",
                api >> 22, (api >> 12) & 0x3ff, api & 0xfff, feats[33], feats[34], feats[35]
            );
        }

        let pdev = pdevs[0];
        #[repr(C)] #[derive(Clone, Copy, Default)] struct QFam { flags: u32, count: u32, ts: u32, gran: [u32; 3] }
        let mut qf_count = 0u32;
        call(&mut vm, inst, 0, "vkGetPhysicalDeviceQueueFamilyProperties", &[pdev, &mut qf_count as *mut u32 as u64, 0]);
        let mut qfs = vec![QFam::default(); qf_count as usize];
        call(&mut vm, inst, 0, "vkGetPhysicalDeviceQueueFamilyProperties", &[pdev, &mut qf_count as *mut u32 as u64, qfs.as_mut_ptr() as u64]);
        let qfam = qfs.iter().position(|q| q.flags & 1 != 0).unwrap() as u32;

        #[repr(C)] struct QInfo { s_type: u32, p_next: *const c_void, flags: u32, family: u32, count: u32, prio: *const f32 }
        #[repr(C)] struct DevInfo { s_type: u32, p_next: *const c_void, flags: u32, qc: u32, q: *const QInfo, lc: u32, l: *const *const c_char, ec: u32, e: *const *const c_char, feat: *const c_void }
        let prio = 1.0f32;
        let qi = QInfo { s_type: 2, p_next: ptr::null(), flags: 0, family: qfam, count: 1, prio: &prio };
        let dev_exts = [c"VK_KHR_swapchain".as_ptr()];
        let dci = DevInfo { s_type: 3, p_next: ptr::null(), flags: 0, qc: 1, q: &qi, lc: 0, l: ptr::null(), ec: 1, e: dev_exts.as_ptr(), feat: ptr::null() };
        let mut dev = 0u64;
        assert_eq!(call(&mut vm, inst, 0, "vkCreateDevice", &[pdev, &dci as *const DevInfo as u64, 0, &mut dev as *mut u64 as u64]) as i32, 0);
        let mut queue = 0u64;
        call(&mut vm, inst, dev, "vkGetDeviceQueue", &[dev, qfam as u64, 0, &mut queue as *mut u64 as u64]);

        #[repr(C)] struct PoolInfo { s_type: u32, p_next: *const c_void, flags: u32, fam: u32 }
        let pci = PoolInfo { s_type: 39, p_next: ptr::null(), flags: 2, fam: qfam };
        let mut pool = 0u64;
        call(&mut vm, inst, dev, "vkCreateCommandPool", &[dev, &pci as *const PoolInfo as u64, 0, &mut pool as *mut u64 as u64]);
        #[repr(C)] struct CmdAlloc { s_type: u32, p_next: *const c_void, pool: u64, level: u32, count: u32 }
        let cai = CmdAlloc { s_type: 40, p_next: ptr::null(), pool, level: 0, count: 1 };
        let mut cmd = 0u64;
        call(&mut vm, inst, dev, "vkAllocateCommandBuffers", &[dev, &cai as *const CmdAlloc as u64, &mut cmd as *mut u64 as u64]);

        // ---- 4. Vulkan dispatch overhead ----
        eprintln!("\n=== [4] Vulkan Hot-Path Dispatch Overhead ===");
        #[repr(C)] struct CmdBegin { s_type: u32, p_next: *const c_void, flags: u32, inh: *const c_void }
        let cbi = CmdBegin { s_type: 42, p_next: ptr::null(), flags: 1, inh: ptr::null() };
        call(&mut vm, inst, dev, "vkBeginCommandBuffer", &[cmd, &cbi as *const CmdBegin as u64]);
        let lw_slot = vk::proc_addr(&mut vm, inst, dev, "vkCmdSetLineWidth").unwrap();
        let mut lw_args = Args::default();
        lw_args.i[0] = cmd;
        lw_args.f[0] = 1.0;
        // Warmup
        for _ in 0..1_000 { vk::call(&mut vm, lw_slot, &lw_args); }
        let n_calls = 200_000u64;
        let t0 = Instant::now();
        for _ in 0..n_calls {
            vk::call(&mut vm, lw_slot, &lw_args);
        }
        let dt = t0.elapsed();
        call(&mut vm, inst, dev, "vkEndCommandBuffer", &[cmd]);
        let ns_per_call = dt.as_nanos() as f64 / n_calls as f64;
        let mcalls = n_calls as f64 / dt.as_secs_f64() / 1e6;
        eprintln!("vkCmdSetLineWidth x{n_calls}: {ns_per_call:.1} ns/call ({mcalls:.2} M calls/s)");

        // ---- 5. Vulkan Present / Readback Throughput (720p & 1080p) ----
        eprintln!("\n=== [5] Vulkan Present (Current Readback Path) ===");
        for (w, h, fmt, label) in [
            (1280u32, 720u32, 37u32, "720p RGBA8"),
            (1280u32, 720u32, 44u32, "720p BGRA8"),
            (1920u32, 1080u32, 37u32, "1080p RGBA8"),
            (1920u32, 1080u32, 44u32, "1080p BGRA8"),
        ] {
            let surf_rc = Rc::new(RefCell::new(Surf::aside(&mut vm, "vk-bench", w as i32, h as i32)));
            let nat_win = ndk::window_on(surf_rc.clone());
            #[repr(C)] struct AndSurfInfo { s_type: u32, p_next: *const c_void, flags: u32, window: u64 }
            let asci = AndSurfInfo { s_type: 1_000_008_000, p_next: ptr::null(), flags: 0, window: nat_win };
            let mut vk_surf = 0u64;
            call(&mut vm, inst, 0, "vkCreateAndroidSurfaceKHR", &[inst, &asci as *const AndSurfInfo as u64, 0, &mut vk_surf as *mut u64 as u64]);

            #[repr(C)] struct ScInfo {
                s_type: u32, p_next: *const c_void, flags: u32, surface: u64, min_imgs: u32, fmt: u32, cs: u32,
                extent: [u32; 2], layers: u32, usage: u32, sharing: u32, qfc: u32, qfs: *const u32,
                transform: u32, alpha: u32, mode: u32, clipped: u32, old: u64,
            }
            let scci = ScInfo {
                s_type: 1_000_001_000, p_next: ptr::null(), flags: 0, surface: vk_surf, min_imgs: 3, fmt, cs: 0,
                extent: [w, h], layers: 1, usage: 0x12, sharing: 0, qfc: 0, qfs: ptr::null(),
                transform: 1, alpha: 1, mode: 2, clipped: 1, old: 0,
            };
            let mut swapchain = 0u64;
            call(&mut vm, inst, dev, "vkCreateSwapchainKHR", &[dev, &scci as *const ScInfo as u64, 0, &mut swapchain as *mut u64 as u64]);
            let mut img_count = 0u32;
            call(&mut vm, inst, dev, "vkGetSwapchainImagesKHR", &[dev, swapchain, &mut img_count as *mut u32 as u64, 0]);
            let mut imgs = vec![0u64; img_count as usize];
            call(&mut vm, inst, dev, "vkGetSwapchainImagesKHR", &[dev, swapchain, &mut img_count as *mut u32 as u64, imgs.as_mut_ptr() as u64]);

            #[repr(C)] struct SemInfo { s_type: u32, p_next: *const c_void, flags: u32 }
            let sem_ci = SemInfo { s_type: 9, p_next: ptr::null(), flags: 0 };
            let (mut sem_acq, mut sem_done) = (0u64, 0u64);
            call(&mut vm, inst, dev, "vkCreateSemaphore", &[dev, &sem_ci as *const SemInfo as u64, 0, &mut sem_acq as *mut u64 as u64]);
            call(&mut vm, inst, dev, "vkCreateSemaphore", &[dev, &sem_ci as *const SemInfo as u64, 0, &mut sem_done as *mut u64 as u64]);

            let frames = 60usize;
            let mut times_ms = Vec::with_capacity(frames);
            for f in 0..(frames + 5) {
                let ft0 = Instant::now();
                let mut img_idx = 0u32;
                call(&mut vm, inst, dev, "vkAcquireNextImageKHR", &[dev, swapchain, u64::MAX, sem_acq, 0, &mut img_idx as *mut u32 as u64]);
                let target_img = imgs[img_idx as usize];

                call(&mut vm, inst, dev, "vkResetCommandBuffer", &[cmd, 0]);
                call(&mut vm, inst, dev, "vkBeginCommandBuffer", &[cmd, &cbi as *const CmdBegin as u64]);
                #[repr(C)] #[derive(Clone, Copy)] struct SubRange { aspect: u32, base_mip: u32, mips: u32, base_layer: u32, layers: u32 }
                #[repr(C)] struct ImgBarrier { s_type: u32, p_next: *const c_void, src_a: u32, dst_a: u32, old_l: u32, new_l: u32, sf: u32, df: u32, img: u64, sub: SubRange }
                let sub = SubRange { aspect: 1, base_mip: 0, mips: 1, base_layer: 0, layers: 1 };
                let b1 = ImgBarrier { s_type: 45, p_next: ptr::null(), src_a: 0, dst_a: 0x1000, old_l: 0, new_l: 7, sf: u32::MAX, df: u32::MAX, img: target_img, sub };
                call(&mut vm, inst, dev, "vkCmdPipelineBarrier", &[cmd, 0x1, 0x1000, 0, 0, 0, 0, 0, 1, &b1 as *const ImgBarrier as u64]);
                let clear = [(f as f32 * 0.01) % 1.0, 0.5f32, 0.25f32, 1.0f32];
                call(&mut vm, inst, dev, "vkCmdClearColorImage", &[cmd, target_img, 7, clear.as_ptr() as u64, 1, &sub as *const SubRange as u64]);
                let b2 = ImgBarrier { s_type: 45, p_next: ptr::null(), src_a: 0x1000, dst_a: 0, old_l: 7, new_l: 1_000_001_002, sf: u32::MAX, df: u32::MAX, img: target_img, sub };
                call(&mut vm, inst, dev, "vkCmdPipelineBarrier", &[cmd, 0x1000, 0x2000, 0, 0, 0, 0, 0, 1, &b2 as *const ImgBarrier as u64]);
                call(&mut vm, inst, dev, "vkEndCommandBuffer", &[cmd]);

                #[repr(C)] struct Submit { s_type: u32, p_next: *const c_void, wc: u32, ws: *const u64, st: *const u32, cc: u32, c: *const u64, sc: u32, ss: *const u64 }
                let wait_stage = 0x1000u32;
                let si = Submit { s_type: 4, p_next: ptr::null(), wc: 1, ws: &sem_acq, st: &wait_stage, cc: 1, c: &cmd, sc: 1, ss: &sem_done };
                call(&mut vm, inst, dev, "vkQueueSubmit", &[queue, 1, &si as *const Submit as u64, 0]);

                #[repr(C)] struct Present { s_type: u32, p_next: *const c_void, wc: u32, ws: *const u64, sc: u32, s: *const u64, idx: *const u32, res: *mut i32 }
                let mut pres_res = -1i32;
                let pi = Present { s_type: 1_000_001_001, p_next: ptr::null(), wc: 1, ws: &sem_done, sc: 1, s: &swapchain, idx: &img_idx, res: &mut pres_res };
                call(&mut vm, inst, dev, "vkQueuePresentKHR", &[queue, &pi as *const Present as u64]);
                if f >= 5 { times_ms.push(ft0.elapsed().as_secs_f64() * 1000.0); }
            }
            times_ms.sort_by(|a, b| a.partial_cmp(b).unwrap());
            let avg = times_ms.iter().sum::<f64>() / times_ms.len() as f64;
            let p95 = times_ms[(times_ms.len() * 95 / 100).min(times_ms.len() - 1)];
            let fps = 1000.0 / avg;
            eprintln!("  {label:12}: avg={avg:.2} ms/frame, p95={p95:.2} ms, max_fps={fps:.1}");

            call(&mut vm, inst, dev, "vkDeviceWaitIdle", &[dev]);
            call(&mut vm, inst, dev, "vkDestroySemaphore", &[dev, sem_acq, 0]);
            call(&mut vm, inst, dev, "vkDestroySemaphore", &[dev, sem_done, 0]);
            call(&mut vm, inst, dev, "vkDestroySwapchainKHR", &[dev, swapchain, 0]);
            call(&mut vm, inst, 0, "vkDestroySurfaceKHR", &[inst, vk_surf, 0]);
            ndk::window_release(nat_win);
        }

        call(&mut vm, inst, dev, "vkDestroyCommandPool", &[dev, pool, 0]);
        call(&mut vm, inst, dev, "vkDestroyDevice", &[dev, 0]);
        call(&mut vm, inst, 0, "vkDestroyInstance", &[inst, 0]);
    }

    #[test]
    #[ignore]
    fn vk_dispatch_bench() {
        use std::time::Instant;
        if open().is_err() { return; }
        let mut vm = Vm::new(Box::new(TestHost));
        let tid = vm.new_thread("vk-disp");
        vm.cur = &mut **vm.threads[tid as usize].as_mut().unwrap();

        #[repr(C)] struct AppInfo { s_type: u32, p_next: *const c_void, app: *const c_char, app_v: u32, eng: *const c_char, eng_v: u32, api_v: u32 }
        #[repr(C)] struct InstInfo { s_type: u32, p_next: *const c_void, flags: u32, app: *const AppInfo, lc: u32, l: *const *const c_char, ec: u32, e: *const *const c_char }
        let app = AppInfo { s_type: 0, p_next: ptr::null(), app: c"tinydroid-disp".as_ptr(), app_v: 1, eng: c"tinydroid".as_ptr(), eng_v: 1, api_v: 1 << 22 | 1 << 12 };
        let ici = InstInfo { s_type: 1, p_next: ptr::null(), flags: 0, app: &app, lc: 0, l: ptr::null(), ec: 0, e: ptr::null() };
        let mut inst = 0u64;
        assert_eq!(call(&mut vm, 0, 0, "vkCreateInstance", &[&ici as *const InstInfo as u64, 0, &mut inst as *mut u64 as u64]) as i32, 0);

        let mut pc = 0u32;
        call(&mut vm, inst, 0, "vkEnumeratePhysicalDevices", &[inst, &mut pc as *mut u32 as u64, 0]);
        let mut pdevs = vec![0u64; pc as usize];
        call(&mut vm, inst, 0, "vkEnumeratePhysicalDevices", &[inst, &mut pc as *mut u32 as u64, pdevs.as_mut_ptr() as u64]);
        let pdev = pdevs[0];

        #[repr(C)] #[derive(Clone, Copy, Default)] struct QFam { flags: u32, count: u32, ts: u32, gran: [u32; 3] }
        let mut qfc = 0u32;
        call(&mut vm, inst, 0, "vkGetPhysicalDeviceQueueFamilyProperties", &[pdev, &mut qfc as *mut u32 as u64, 0]);
        let mut qfs = vec![QFam::default(); qfc as usize];
        call(&mut vm, inst, 0, "vkGetPhysicalDeviceQueueFamilyProperties", &[pdev, &mut qfc as *mut u32 as u64, qfs.as_mut_ptr() as u64]);
        let qfam = qfs.iter().position(|q| q.flags & 1 != 0).unwrap() as u32;

        #[repr(C)] struct QInfo { s_type: u32, p_next: *const c_void, flags: u32, family: u32, count: u32, prio: *const f32 }
        #[repr(C)] struct DevInfo { s_type: u32, p_next: *const c_void, flags: u32, qc: u32, q: *const QInfo, lc: u32, l: *const *const c_char, ec: u32, e: *const *const c_char, feat: *const c_void }
        let prio = 1.0f32;
        let qi = QInfo { s_type: 2, p_next: ptr::null(), flags: 0, family: qfam, count: 1, prio: &prio };
        let dci = DevInfo { s_type: 3, p_next: ptr::null(), flags: 0, qc: 1, q: &qi, lc: 0, l: ptr::null(), ec: 0, e: ptr::null(), feat: ptr::null() };
        let mut dev = 0u64;
        assert_eq!(call(&mut vm, inst, 0, "vkCreateDevice", &[pdev, &dci as *const DevInfo as u64, 0, &mut dev as *mut u64 as u64]) as i32, 0);

        #[repr(C)] struct PoolInfo { s_type: u32, p_next: *const c_void, flags: u32, fam: u32 }
        #[repr(C)] struct CmdAlloc { s_type: u32, p_next: *const c_void, pool: u64, level: u32, count: u32 }
        #[repr(C)] struct CmdBegin { s_type: u32, p_next: *const c_void, flags: u32, inh: *const c_void }
        let lw_slot = vk::proc_addr(&mut vm, inst, dev, "vkCmdSetLineWidth").unwrap();

        // Single-threaded vk::call() benchmark (apples-to-apples vs Fase 0 307.5 ns/call)
        let pci = PoolInfo { s_type: 39, p_next: ptr::null(), flags: 2, fam: qfam };
        let mut pool = 0u64;
        call(&mut vm, inst, dev, "vkCreateCommandPool", &[dev, &pci as *const PoolInfo as u64, 0, &mut pool as *mut u64 as u64]);
        let cai = CmdAlloc { s_type: 40, p_next: ptr::null(), pool, level: 0, count: 1 };
        let mut cmd = 0u64;
        call(&mut vm, inst, dev, "vkAllocateCommandBuffers", &[dev, &cai as *const CmdAlloc as u64, &mut cmd as *mut u64 as u64]);
        let cbi = CmdBegin { s_type: 42, p_next: ptr::null(), flags: 1, inh: ptr::null() };
        call(&mut vm, inst, dev, "vkBeginCommandBuffer", &[cmd, &cbi as *const CmdBegin as u64]);
        let mut lw_args = Args::default();
        lw_args.i[0] = cmd;
        lw_args.f[0] = 1.0;
        for _ in 0..1_000 { vk::call(&mut vm, lw_slot, &lw_args); }
        let n_calls = 200_000u64;
        let t0 = Instant::now();
        for _ in 0..n_calls { vk::call(&mut vm, lw_slot, &lw_args); }
        let dt = t0.elapsed();
        call(&mut vm, inst, dev, "vkEndCommandBuffer", &[cmd]);
        call(&mut vm, inst, dev, "vkDestroyCommandPool", &[dev, pool, 0]);
        eprintln!(
            "Fase 1 Single-Thread vk::call x{n_calls}: {:.1} ns/call ({:.2} M calls/s)",
            dt.as_nanos() as f64 / n_calls as f64,
            n_calls as f64 / dt.as_secs_f64() / 1e6
        );

        // 4-thread parallel command-buffer recording via lock-free fast_entry + call_raw (same path as worker hands)
        let threads = 4usize;
        let mut pools = vec![0u64; threads];
        let mut cmds = vec![0u64; threads];
        for i in 0..threads {
            call(&mut vm, inst, dev, "vkCreateCommandPool", &[dev, &pci as *const PoolInfo as u64, 0, &mut pools[i] as *mut u64 as u64]);
            let cai = CmdAlloc { s_type: 40, p_next: ptr::null(), pool: pools[i], level: 0, count: 1 };
            call(&mut vm, inst, dev, "vkAllocateCommandBuffers", &[dev, &cai as *const CmdAlloc as u64, &mut cmds[i] as *mut u64 as u64]);
            call(&mut vm, inst, dev, "vkBeginCommandBuffer", &[cmds[i], &cbi as *const CmdBegin as u64]);
        }
        let t0 = Instant::now();
        std::thread::scope(|s| {
            for &c_h in &cmds {
                s.spawn(move || {
                    let mut a = Args::default();
                    a.i[0] = c_h;
                    a.f[0] = 1.0;
                    for _ in 0..n_calls {
                        let (host, fl, _, _) = vk::fast_entry(lw_slot).unwrap();
                        unsafe { vk::call_raw(host, fl, &a); }
                    }
                });
            }
        });
        let dt_par = t0.elapsed();
        for i in 0..threads {
            call(&mut vm, inst, dev, "vkEndCommandBuffer", &[cmds[i]]);
            call(&mut vm, inst, dev, "vkDestroyCommandPool", &[dev, pools[i], 0]);
        }
        let total = n_calls * threads as u64;
        eprintln!(
            "Fase 1 4-Thread Parallel fast_entry x{total}: {:.1} ns/call aggregate ({:.2} M calls/s)",
            dt_par.as_nanos() as f64 / total as f64,
            total as f64 / dt_par.as_secs_f64() / 1e6
        );

        call(&mut vm, inst, dev, "vkDestroyDevice", &[dev, 0]);
        call(&mut vm, inst, 0, "vkDestroyInstance", &[inst, 0]);
    }

    #[test]
    #[ignore]
    fn full_perf_benchmark() {
        use std::time::Instant;
        use tinydroid_core::a64::cpu::{Cpu, Stop};

        eprintln!("\n============================================================");
        eprintln!("  TINYDROID COMPREHENSIVE BENCHMARK (Post-Fase 5)");
        eprintln!("============================================================");

        // ---- 1. ARM64 -> x86-64 JIT CPU Benchmark (Baseline for Fase 5) ----
        eprintln!("\n[1] ARM64 -> x86-64 JIT CPU Benchmark");
        let _ = crate::os::code::provide(16 << 20, false, 0);
        let sentinel = [0xd440_0000u32, 0]; // hlt #0

        // 1a. Tight ALU loop: 20M iters x 4 insns = 80M ARM64 insns
        let alu_code: [u32; 5] = [
            0x8b02_0021, // add x1, x1, x2
            0x9100_0442, // add x2, x2, #1
            0xf100_0400, // subs x0, x0, #1
            0x54ff_ffa1, // b.ne -12
            0xd65f_03c0, // ret
        ];
        {
            let mut stack = vec![0u64; 4096];
            let mut c = Cpu::default();
            c.x[0] = 20_000_000;
            c.x[1] = 0;
            c.x[2] = 1;
            c.x[30] = sentinel.as_ptr() as u64;
            c.sp = (stack.as_mut_ptr() as u64 + 4096 * 8 - 64) & !15;
            c.pc = alu_code.as_ptr() as u64;
            let t0 = Instant::now();
            let mut total_ins = 0u64;
            let stop = loop {
                let (s, k) = c.run(500_000);
                total_ins += k as u64;
                if s != Stop::Budget { break s; }
            };
            let dt = t0.elapsed();
            assert_eq!(stop, Stop::Hle(0));
            let expected: u64 = 20_000_000u64 * 20_000_001u64 / 2;
            assert_eq!(c.x[1], expected, "ALU loop result mismatch");
            let mips = total_ins as f64 / dt.as_secs_f64() / 1e6;
            eprintln!("  Tight ALU Loop (80M insns)     : {:6.2} ms | {:7.1} MIPS", dt.as_secs_f64() * 1000.0, mips);
        }

        // 1b. Heavy BL/RET call loop: 5M calls x 5 insns = 25M ARM64 insns (C++/UE4 virtual-call proxy)
        let call_code: [u32; 8] = [
            0xaa1e_03f3, // mov x19, x30
            0x9400_0005, // bl +20 (idx 6)
            0xf100_0400, // subs x0, x0, #1
            0x54ff_ffc1, // b.ne -8 (idx 1)
            0xaa13_03fe, // mov x30, x19
            0xd65f_03c0, // ret
            0x9100_0c21, // add x1, x1, #3
            0xd65f_03c0, // ret
        ];
        {
            let mut stack = vec![0u64; 4096];
            let mut c = Cpu::default();
            c.x[0] = 5_000_000;
            c.x[1] = 0;
            c.x[30] = sentinel.as_ptr() as u64;
            c.sp = (stack.as_mut_ptr() as u64 + 4096 * 8 - 64) & !15;
            c.pc = call_code.as_ptr() as u64;
            let t0 = Instant::now();
            let mut total_ins = 0u64;
            let stop = loop {
                let (s, k) = c.run(500_000);
                total_ins += k as u64;
                if s != Stop::Budget { break s; }
            };
            let dt = t0.elapsed();
            assert_eq!(stop, Stop::Hle(0));
            assert_eq!(c.x[1], 15_000_000, "BL/RET loop result mismatch");
            let mips = total_ins as f64 / dt.as_secs_f64() / 1e6;
            let ns_per_call = dt.as_nanos() as f64 / 5_000_000.0;
            eprintln!("  BL/RET Call Loop (5M calls)    : {:6.2} ms | {:7.1} MIPS | {:.1} ns/call", dt.as_secs_f64() * 1000.0, mips, ns_per_call);
        }

        // 1c. Multi-site BL/RET: 4 distinct BL sites calling one shared leaf callee (1.25M iters x 4 = 5M calls)
        let multi_code: [u32; 12] = [
            0xaa1e_03f3, // 0: mov x19, x30
            0x9400_0009, // 1: bl +36 (idx 10)
            0x9400_0008, // 2: bl +32 (idx 10)
            0x9400_0007, // 3: bl +28 (idx 10)
            0x9400_0006, // 4: bl +24 (idx 10)
            0xf100_0400, // 5: subs x0, x0, #1
            0x54ff_ff61, // 6: b.ne -20 (idx 1)
            0xaa13_03fe, // 7: mov x30, x19
            0xd65f_03c0, // 8: ret
            0xd503_201f, // 9: nop
            0x9100_0c21, // 10: add x1, x1, #3
            0xd65f_03c0, // 11: ret
        ];
        {
            let mut stack = vec![0u64; 4096];
            let mut c = Cpu::default();
            c.x[0] = 1_250_000;
            c.x[1] = 0;
            c.x[30] = sentinel.as_ptr() as u64;
            c.sp = (stack.as_mut_ptr() as u64 + 4096 * 8 - 64) & !15;
            c.pc = multi_code.as_ptr() as u64;
            let t0 = Instant::now();
            let mut total_ins = 0u64;
            let stop = loop {
                let (s, k) = c.run(500_000);
                total_ins += k as u64;
                if s != Stop::Budget { break s; }
            };
            let dt = t0.elapsed();
            assert_eq!(stop, Stop::Hle(0));
            assert_eq!(c.x[1], 15_000_000, "Multi-site BL/RET loop result mismatch");
            let mips = total_ins as f64 / dt.as_secs_f64() / 1e6;
            let ns_per_call = dt.as_nanos() as f64 / 5_000_000.0;
            eprintln!("  Multi-Site BL/RET (4 sites, 5M): {:6.2} ms | {:7.1} MIPS | {:.1} ns/call", dt.as_secs_f64() * 1000.0, mips, ns_per_call);
        }

        // 1d. 16-site shared-callee BL/RET (models UE4/Unity C++ helper called from many sites; 312.5k x 16 = 5M calls)
        let mut wide_code = Vec::<u32>::new();
        wide_code.push(0xaa1e_03f3); // 0: mov x19, x30
        let callee_idx: i32 = 22;
        for s in 0..16i32 {
            let cur = 1 + s;
            let imm26 = ((callee_idx - cur) as u32) & 0x03ff_ffff;
            wide_code.push(0x9400_0000 | imm26); // bl callee_idx
        }
        wide_code.push(0xf100_0400); // 17: subs x0, x0, #1
        let bne_imm19 = ((-17i32) as u32) & 0x7_ffff;
        wide_code.push(0x5400_0001 | (bne_imm19 << 5)); // 18: b.ne idx 1
        wide_code.push(0xaa13_03fe); // 19: mov x30, x19
        wide_code.push(0xd65f_03c0); // 20: ret
        wide_code.push(0xd503_201f); // 21: nop
        wide_code.push(0x9100_0c21); // 22: add x1, x1, #3
        wide_code.push(0xd65f_03c0); // 23: ret
        {
            let mut stack = vec![0u64; 4096];
            let mut c = Cpu::default();
            c.x[0] = 312_500;
            c.x[1] = 0;
            c.x[30] = sentinel.as_ptr() as u64;
            c.sp = (stack.as_mut_ptr() as u64 + 4096 * 8 - 64) & !15;
            c.pc = wide_code.as_ptr() as u64;
            let t0 = Instant::now();
            let mut total_ins = 0u64;
            let stop = loop {
                let (s, k) = c.run(500_000);
                total_ins += k as u64;
                if s != Stop::Budget { break s; }
            };
            let dt = t0.elapsed();
            assert_eq!(stop, Stop::Hle(0));
            assert_eq!(c.x[1], 15_000_000, "16-site BL/RET loop result mismatch");
            let mips = total_ins as f64 / dt.as_secs_f64() / 1e6;
            let ns_per_call = dt.as_nanos() as f64 / 5_000_000.0;
            eprintln!("  Wide-Site BL/RET (16 sites, 5M): {:6.2} ms | {:7.1} MIPS | {:.1} ns/call", dt.as_secs_f64() * 1000.0, mips, ns_per_call);
        }

        // ---- 2. OpenGL ES 3.2 Real GPU Benchmark (Baseline for Fase 3) ----
        eprintln!("\n[2] OpenGL ES 3.2 GPU Benchmark (AMD Radeon RX 6600)");
        if let Ok(mut drv) = crate::os::gl::open(false) {
            let ctx = drv.create(0);
            if ctx != 0 && drv.current(ctx) {
                macro_rules! glfn { ($n:literal, $t:ty) => { unsafe { std::mem::transmute::<usize, $t>(drv.address($n)) } } }
                let gl_create_shader = glfn!(c"glCreateShader", unsafe extern "system" fn(u32) -> u32);
                let gl_shader_source = glfn!(c"glShaderSource", unsafe extern "system" fn(u32, i32, *const *const c_char, *const i32));
                let gl_compile_shader = glfn!(c"glCompileShader", unsafe extern "system" fn(u32));
                let gl_delete_shader = glfn!(c"glDeleteShader", unsafe extern "system" fn(u32));
                let gl_create_prog = glfn!(c"glCreateProgram", unsafe extern "system" fn() -> u32);
                let gl_attach = glfn!(c"glAttachShader", unsafe extern "system" fn(u32, u32));
                let gl_link = glfn!(c"glLinkProgram", unsafe extern "system" fn(u32));
                let gl_delete_prog = glfn!(c"glDeleteProgram", unsafe extern "system" fn(u32));
                let gl_get_prog_iv = glfn!(c"glGetProgramiv", unsafe extern "system" fn(u32, u32, *mut i32));
                let gl_get_prog_bin = glfn!(c"glGetProgramBinary", unsafe extern "system" fn(u32, i32, *mut i32, *mut u32, *mut u8));
                let gl_prog_bin = glfn!(c"glProgramBinary", unsafe extern "system" fn(u32, u32, *const u8, i32));
                let gl_gen_fb = glfn!(c"glGenFramebuffers", unsafe extern "system" fn(i32, *mut u32));
                let gl_bind_fb = glfn!(c"glBindFramebuffer", unsafe extern "system" fn(u32, u32));
                let gl_del_fb = glfn!(c"glDeleteFramebuffers", unsafe extern "system" fn(i32, *const u32));
                let gl_gen_rb = glfn!(c"glGenRenderbuffers", unsafe extern "system" fn(i32, *mut u32));
                let gl_bind_rb = glfn!(c"glBindRenderbuffer", unsafe extern "system" fn(u32, u32));
                let gl_rb_storage = glfn!(c"glRenderbufferStorage", unsafe extern "system" fn(u32, u32, i32, i32));
                let gl_fb_rb = glfn!(c"glFramebufferRenderbuffer", unsafe extern "system" fn(u32, u32, u32, u32));
                let gl_del_rb = glfn!(c"glDeleteRenderbuffers", unsafe extern "system" fn(i32, *const u32));
                let gl_use_prog = glfn!(c"glUseProgram", unsafe extern "system" fn(u32));
                let gl_viewport = glfn!(c"glViewport", unsafe extern "system" fn(i32, i32, i32, i32));
                let gl_clear = glfn!(c"glClear", unsafe extern "system" fn(u32));
                let gl_draw_arrays = glfn!(c"glDrawArrays", unsafe extern "system" fn(u32, i32, i32));
                let gl_finish = glfn!(c"glFinish", unsafe extern "system" fn());
                let gl_read_pixels = glfn!(c"glReadPixels", unsafe extern "system" fn(i32, i32, i32, i32, u32, u32, *mut u8));

                // 2a. Shader compile+link (50 unique PBR-like shaders) vs Program Binary reload!
                let n_sh = 50usize;
                let mut binaries: Vec<(u32, Vec<u8>)> = Vec::with_capacity(n_sh);
                let vs_src = c"#version 300 es\nvoid main(){vec2 p=vec2(gl_VertexID&1,gl_VertexID>>1)*2.0-1.0;gl_Position=vec4(p,0.0,1.0);}";
                let t0 = Instant::now();
                let mut draw_prog = 0u32;
                for i in 0..n_sh {
                    let fs = CString::new(format!(
                        "#version 300 es\nprecision highp float;out vec4 o;void main(){{vec3 c=vec3(0.{:02},0.5,0.8);for(int k=0;k<8;k++){{c=sin(c*3.14159+float(k+{}))*0.5+0.5;}}o=vec4(c,1.0);}}",
                        i + 10, i
                    )).unwrap();
                    unsafe {
                        let vs = gl_create_shader(0x8b31);
                        let p = vs_src.as_ptr();
                        gl_shader_source(vs, 1, &p, ptr::null());
                        gl_compile_shader(vs);
                        let fsh = gl_create_shader(0x8b30);
                        let fp = fs.as_ptr();
                        gl_shader_source(fsh, 1, &fp, ptr::null());
                        gl_compile_shader(fsh);
                        let pr = gl_create_prog();
                        gl_attach(pr, vs);
                        gl_attach(pr, fsh);
                        gl_link(pr);
                        gl_delete_shader(vs);
                        gl_delete_shader(fsh);
                        let mut len = 0i32;
                        gl_get_prog_iv(pr, 0x8741, &mut len);
                        if len > 0 {
                            let mut buf = vec![0u8; len as usize];
                            let (mut out_len, mut fmt) = (0i32, 0u32);
                            gl_get_prog_bin(pr, len, &mut out_len, &mut fmt, buf.as_mut_ptr());
                            buf.truncate(out_len.max(0) as usize);
                            binaries.push((fmt, buf));
                        }
                        if i == 0 { draw_prog = pr; } else { gl_delete_prog(pr); }
                    }
                }
                let compile_ms = t0.elapsed().as_secs_f64() * 1000.0;
                eprintln!("  Shader Compile+Link (x{n_sh})     : {:6.2} ms total ({:.2} ms/shader)", compile_ms, compile_ms / n_sh as f64);

                if !binaries.is_empty() {
                    let t1 = Instant::now();
                    for (fmt, bin) in &binaries {
                        unsafe {
                            let pr = gl_create_prog();
                            gl_prog_bin(pr, *fmt, bin.as_ptr(), bin.len() as i32);
                            gl_delete_prog(pr);
                        }
                    }
                    let bin_ms = t1.elapsed().as_secs_f64() * 1000.0;
                    eprintln!(
                        "  Program Binary Reload (x{})    : {:6.2} ms total ({:.2} ms/shader) -> {:.1}x faster!",
                        binaries.len(), bin_ms, bin_ms / binaries.len() as f64, compile_ms / bin_ms.max(0.001)
                    );
                }

                // 2b. GLES3 FBO 1080p render (200 draw calls/frame) GPU-only vs ReadPixels
                unsafe {
                    let (mut fb, mut rb) = (0u32, 0u32);
                    gl_gen_fb(1, &mut fb);
                    gl_bind_fb(0x8d40, fb);
                    gl_gen_rb(1, &mut rb);
                    gl_bind_rb(0x8d41, rb);
                    gl_rb_storage(0x8d41, 0x8058, 1920, 1080);
                    gl_fb_rb(0x8d40, 0x8ce0, 0x8d41, rb);
                    gl_viewport(0, 0, 1920, 1080);
                    gl_use_prog(draw_prog);
                    gl_clear(0x4000);
                    gl_draw_arrays(5, 0, 4);
                    gl_finish();

                    let frames = 60;
                    let t0 = Instant::now();
                    for _ in 0..frames {
                        gl_clear(0x4000);
                        for _ in 0..200 { gl_draw_arrays(5, 0, 4); }
                    }
                    gl_finish();
                    let gpu_ms = t0.elapsed().as_secs_f64() * 1000.0 / frames as f64;
                    eprintln!("  GLES3 1080p 200 draws (GPU-only): {:6.2} ms/frame (max {:.1} FPS)", gpu_ms, 1000.0 / gpu_ms);

                    let mut read_buf = vec![0u8; 1920 * 1080 * 4];
                    let t1 = Instant::now();
                    for _ in 0..30 {
                        gl_clear(0x4000);
                        gl_draw_arrays(5, 0, 4);
                        gl_read_pixels(0, 0, 1920, 1080, 0x1908, 0x1401, read_buf.as_mut_ptr());
                    }
                    let rp_ms = t1.elapsed().as_secs_f64() * 1000.0 / 30.0;
                    eprintln!("  GLES3 1080p + glReadPixels     : {:6.2} ms/frame (max {:.1} FPS)", rp_ms, 1000.0 / rp_ms);

                    gl_del_rb(1, &rb);
                    gl_del_fb(1, &fb);
                    gl_delete_prog(draw_prog);
                }
                drv.current(0);
                drv.destroy(ctx);
            }
        }

        // ---- 3. Vulkan Game-Like Frame Workload (Post-Fase 1) ----
        eprintln!("\n[3] Vulkan Game-Like Workload (Post-Fase 1 Lock-Free Dispatch)");
        if open().is_ok() {
            let mut vm = Vm::new(Box::new(TestHost));
            let tid = vm.new_thread("vk-full");
            vm.cur = &mut **vm.threads[tid as usize].as_mut().unwrap();

            #[repr(C)] struct AppInfo { s_type: u32, p_next: *const c_void, app: *const c_char, app_v: u32, eng: *const c_char, eng_v: u32, api_v: u32 }
            #[repr(C)] struct InstInfo { s_type: u32, p_next: *const c_void, flags: u32, app: *const AppInfo, lc: u32, l: *const *const c_char, ec: u32, e: *const *const c_char }
            let app = AppInfo { s_type: 0, p_next: ptr::null(), app: c"tinydroid-full".as_ptr(), app_v: 1, eng: c"tinydroid".as_ptr(), eng_v: 1, api_v: 1 << 22 | 1 << 12 };
            let req_exts = [c"VK_KHR_surface".as_ptr(), c"VK_KHR_android_surface".as_ptr()];
            let ici = InstInfo { s_type: 1, p_next: ptr::null(), flags: 0, app: &app, lc: 0, l: ptr::null(), ec: 2, e: req_exts.as_ptr() };
            let mut inst = 0u64;
            assert_eq!(call(&mut vm, 0, 0, "vkCreateInstance", &[&ici as *const InstInfo as u64, 0, &mut inst as *mut u64 as u64]) as i32, 0);

            let mut pc = 0u32;
            call(&mut vm, inst, 0, "vkEnumeratePhysicalDevices", &[inst, &mut pc as *mut u32 as u64, 0]);
            let mut pdevs = vec![0u64; pc as usize];
            call(&mut vm, inst, 0, "vkEnumeratePhysicalDevices", &[inst, &mut pc as *mut u32 as u64, pdevs.as_mut_ptr() as u64]);
            let pdev = pdevs[0];

            #[repr(C)] #[derive(Clone, Copy, Default)] struct QFam { flags: u32, count: u32, ts: u32, gran: [u32; 3] }
            let mut qfc = 0u32;
            call(&mut vm, inst, 0, "vkGetPhysicalDeviceQueueFamilyProperties", &[pdev, &mut qfc as *mut u32 as u64, 0]);
            let mut qfs = vec![QFam::default(); qfc as usize];
            call(&mut vm, inst, 0, "vkGetPhysicalDeviceQueueFamilyProperties", &[pdev, &mut qfc as *mut u32 as u64, qfs.as_mut_ptr() as u64]);
            let qfam = qfs.iter().position(|q| q.flags & 1 != 0).unwrap() as u32;

            #[repr(C)] struct QInfo { s_type: u32, p_next: *const c_void, flags: u32, family: u32, count: u32, prio: *const f32 }
            #[repr(C)] struct DevInfo { s_type: u32, p_next: *const c_void, flags: u32, qc: u32, q: *const QInfo, lc: u32, l: *const *const c_char, ec: u32, e: *const *const c_char, feat: *const c_void }
            let prio = 1.0f32;
            let qi = QInfo { s_type: 2, p_next: ptr::null(), flags: 0, family: qfam, count: 1, prio: &prio };
            let dev_exts = [c"VK_KHR_swapchain".as_ptr()];
            let dci = DevInfo { s_type: 3, p_next: ptr::null(), flags: 0, qc: 1, q: &qi, lc: 0, l: ptr::null(), ec: 1, e: dev_exts.as_ptr(), feat: ptr::null() };
            let mut dev = 0u64;
            assert_eq!(call(&mut vm, inst, 0, "vkCreateDevice", &[pdev, &dci as *const DevInfo as u64, 0, &mut dev as *mut u64 as u64]) as i32, 0);
            let mut queue = 0u64;
            call(&mut vm, inst, dev, "vkGetDeviceQueue", &[dev, qfam as u64, 0, &mut queue as *mut u64 as u64]);

            // 3a. 4-thread parallel recording of 20,000 vkCmd calls/frame (typical heavy UE4/Unity frame)
            #[repr(C)] struct PoolInfo { s_type: u32, p_next: *const c_void, flags: u32, fam: u32 }
            #[repr(C)] struct CmdAlloc { s_type: u32, p_next: *const c_void, pool: u64, level: u32, count: u32 }
            #[repr(C)] struct CmdBegin { s_type: u32, p_next: *const c_void, flags: u32, inh: *const c_void }
            let pci = PoolInfo { s_type: 39, p_next: ptr::null(), flags: 2, fam: qfam };
            let cbi = CmdBegin { s_type: 42, p_next: ptr::null(), flags: 1, inh: ptr::null() };
            let lw_slot = vk::proc_addr(&mut vm, inst, dev, "vkCmdSetLineWidth").unwrap();

            let mut pools = [0u64; 4];
            let mut cmds = [0u64; 4];
            for i in 0..4 {
                call(&mut vm, inst, dev, "vkCreateCommandPool", &[dev, &pci as *const PoolInfo as u64, 0, &mut pools[i] as *mut u64 as u64]);
                let cai = CmdAlloc { s_type: 40, p_next: ptr::null(), pool: pools[i], level: 0, count: 1 };
                call(&mut vm, inst, dev, "vkAllocateCommandBuffers", &[dev, &cai as *const CmdAlloc as u64, &mut cmds[i] as *mut u64 as u64]);
            }
            let frames = 60usize;
            let calls_per_thread = 5_000u64; // 20,000 calls/frame across 4 threads
            let t0 = Instant::now();
            for _ in 0..frames {
                for &c_h in &cmds {
                    call(&mut vm, inst, dev, "vkResetCommandBuffer", &[c_h, 0]);
                    call(&mut vm, inst, dev, "vkBeginCommandBuffer", &[c_h, &cbi as *const CmdBegin as u64]);
                }
                std::thread::scope(|s| {
                    for &c_h in &cmds {
                        s.spawn(move || {
                            let mut a = Args::default();
                            a.i[0] = c_h;
                            a.f[0] = 1.0;
                            for _ in 0..calls_per_thread {
                                let (host, fl, _, _) = vk::fast_entry(lw_slot).unwrap();
                                unsafe { vk::call_raw(host, fl, &a); }
                            }
                        });
                    }
                });
                for &c_h in &cmds {
                    call(&mut vm, inst, dev, "vkEndCommandBuffer", &[c_h]);
                }
            }
            let rec_ms = t0.elapsed().as_secs_f64() * 1000.0 / frames as f64;
            eprintln!("  20k vkCmd* / frame (4 threads) : {:6.2} ms/frame (dispatch overhead only)", rec_ms);

            // 3b. GPU-only Submit+Wait (without CPU readback!) at 1080p vs Current Readback Present
            #[repr(C)] struct ImgCi { s_type: u32, p_next: *const c_void, flags: u32, itype: u32, fmt: u32, ext: [u32; 3], mips: u32, layers: u32, samples: u32, tiling: u32, usage: u32, share: u32, qfc: u32, qfs: *const u32, layout: u32 }
            #[repr(C)] #[derive(Default)] struct MemReq { size: u64, align: u64, bits: u32 }
            #[repr(C)] struct MemAlloc { s_type: u32, p_next: *const c_void, size: u64, idx: u32 }
            #[repr(C)] struct FenceCi { s_type: u32, p_next: *const c_void, flags: u32 }
            let ici_img = ImgCi { s_type: 14, p_next: ptr::null(), flags: 0, itype: 1, fmt: 37, ext: [1920, 1080, 1], mips: 1, layers: 1, samples: 1, tiling: 0, usage: 0x13, share: 0, qfc: 0, qfs: ptr::null(), layout: 0 };
            let mut img = 0u64;
            call(&mut vm, inst, dev, "vkCreateImage", &[dev, &ici_img as *const ImgCi as u64, 0, &mut img as *mut u64 as u64]);
            let mut mr = MemReq::default();
            call(&mut vm, inst, dev, "vkGetImageMemoryRequirements", &[dev, img, &mut mr as *mut MemReq as u64]);
            let mtype = mr.bits.trailing_zeros();
            let mai = MemAlloc { s_type: 5, p_next: ptr::null(), size: mr.size, idx: mtype };
            let mut imem = 0u64;
            call(&mut vm, inst, dev, "vkAllocateMemory", &[dev, &mai as *const MemAlloc as u64, 0, &mut imem as *mut u64 as u64]);
            call(&mut vm, inst, dev, "vkBindImageMemory", &[dev, img, imem, 0]);
            let fci = FenceCi { s_type: 8, p_next: ptr::null(), flags: 0 };
            let mut fence = 0u64;
            call(&mut vm, inst, dev, "vkCreateFence", &[dev, &fci as *const FenceCi as u64, 0, &mut fence as *mut u64 as u64]);

            let t0 = Instant::now();
            for f in 0..120usize {
                call(&mut vm, inst, dev, "vkResetFences", &[dev, 1, &fence as *const u64 as u64]);
                call(&mut vm, inst, dev, "vkResetCommandBuffer", &[cmds[0], 0]);
                call(&mut vm, inst, dev, "vkBeginCommandBuffer", &[cmds[0], &cbi as *const CmdBegin as u64]);
                #[repr(C)] #[derive(Clone, Copy)] struct SubRange { aspect: u32, base_mip: u32, mips: u32, base_layer: u32, layers: u32 }
                #[repr(C)] struct ImgBarrier { s_type: u32, p_next: *const c_void, src_a: u32, dst_a: u32, old_l: u32, new_l: u32, sf: u32, df: u32, img: u64, sub: SubRange }
                let sub = SubRange { aspect: 1, base_mip: 0, mips: 1, base_layer: 0, layers: 1 };
                let b1 = ImgBarrier { s_type: 45, p_next: ptr::null(), src_a: 0, dst_a: 0x1000, old_l: 0, new_l: 7, sf: u32::MAX, df: u32::MAX, img, sub };
                call(&mut vm, inst, dev, "vkCmdPipelineBarrier", &[cmds[0], 0x1, 0x1000, 0, 0, 0, 0, 0, 1, &b1 as *const ImgBarrier as u64]);
                let clear = [(f as f32 * 0.01) % 1.0, 0.4, 0.7, 1.0f32];
                call(&mut vm, inst, dev, "vkCmdClearColorImage", &[cmds[0], img, 7, clear.as_ptr() as u64, 1, &sub as *const SubRange as u64]);
                call(&mut vm, inst, dev, "vkEndCommandBuffer", &[cmds[0]]);
                #[repr(C)] struct Submit { s_type: u32, p_next: *const c_void, wc: u32, ws: *const u64, st: *const u32, cc: u32, c: *const u64, sc: u32, ss: *const u64 }
                let si = Submit { s_type: 4, p_next: ptr::null(), wc: 0, ws: ptr::null(), st: ptr::null(), cc: 1, c: &cmds[0], sc: 0, ss: ptr::null() };
                call(&mut vm, inst, dev, "vkQueueSubmit", &[queue, 1, &si as *const Submit as u64, fence]);
                call(&mut vm, inst, dev, "vkWaitForFences", &[dev, 1, &fence as *const u64 as u64, 1, u64::MAX]);
            }
            let gpu_vk_ms = t0.elapsed().as_secs_f64() * 1000.0 / 120.0;
            eprintln!("  Vulkan 1080p Clear (NO readback): {:6.2} ms/frame (max {:.1} FPS)  <-- Target Fase 2!", gpu_vk_ms, 1000.0 / gpu_vk_ms);

            call(&mut vm, inst, dev, "vkDeviceWaitIdle", &[dev]);
            call(&mut vm, inst, dev, "vkDestroyFence", &[dev, fence, 0]);
            call(&mut vm, inst, dev, "vkDestroyImage", &[dev, img, 0]);
            call(&mut vm, inst, dev, "vkFreeMemory", &[dev, imem, 0]);
            for i in 0..4 { call(&mut vm, inst, dev, "vkDestroyCommandPool", &[dev, pools[i], 0]); }
            call(&mut vm, inst, dev, "vkDestroyDevice", &[dev, 0]);
            call(&mut vm, inst, 0, "vkDestroyInstance", &[inst, 0]);
        }
        eprintln!("============================================================\n");
    }

    #[test]
    #[ignore]
    fn vulkan_direct_win32_bench() {
        use std::time::Instant;

        // Create a real Win32 top-level window (offscreen/unactivated) to test real VK_KHR_win32_surface + VkSwapchainKHR
        let (w, h) = (1920i32, 1080i32);
        let hwnd = unsafe {
            let inst_h = GetModuleHandleW(ptr::null());
            let cls = wide("Tinydroid VkDirectTest");
            RegisterClassExW(&WndClass {
                size: std::mem::size_of::<WndClass>() as u32,
                style: 0x20,
                f: still, cx: 0, wx: 0,
                inst: inst_h, icon: 0, cursor: 0, back: 0, menu: 0,
                name: cls.as_ptr(), small: 0,
            });
            CreateWindowExW(0, cls.as_ptr(), cls.as_ptr(), 0x8000_0000, -3000, -3000, w, h, 0, 0, inst_h, 0)
        };
        assert_ne!(hwnd, 0, "failed to create test Win32 HWND");

        struct DirectTestHost(H, u32, u32);
        impl Host for DirectTestHost {
            fn now(&self) -> u64 { 1_000_000_000 }
            fn wall_ms(&self) -> i64 { 0 }
            fn log(&mut self, _p: i32, tag: &str, msg: &str) { eprintln!("[{tag}] {msg}"); }
            fn random(&mut self, b: &mut [u8]) { b.fill(0); }
            fn vk(&mut self) -> Result<Box<dyn Driver>, String> {
                let m = unsafe { LoadLibraryExW(wide("vulkan-1.dll").as_ptr(), 0, 0x800) };
                if m == 0 { return Err("no vulkan-1.dll".into()); }
                Ok(Box::new(WinVk { m, test_hwnd: Some((self.0, self.1, self.2)) }))
            }
        }

        let mut vm = Vm::new(Box::new(DirectTestHost(hwnd, w as u32, h as u32)));
        let tid = vm.new_thread("vk-direct");
        vm.cur = &mut **vm.threads[tid as usize].as_mut().unwrap();

        #[repr(C)] struct AppInfo { s_type: u32, p_next: *const c_void, app: *const c_char, app_v: u32, eng: *const c_char, eng_v: u32, api_v: u32 }
        #[repr(C)] struct InstInfo { s_type: u32, p_next: *const c_void, flags: u32, app: *const AppInfo, lc: u32, l: *const *const c_char, ec: u32, e: *const *const c_char }
        let app = AppInfo { s_type: 0, p_next: ptr::null(), app: c"tinydroid-direct".as_ptr(), app_v: 1, eng: c"tinydroid".as_ptr(), eng_v: 1, api_v: 1 << 22 | 1 << 12 };
        let req_exts = [c"VK_KHR_surface".as_ptr(), c"VK_KHR_android_surface".as_ptr()];
        let ici = InstInfo { s_type: 1, p_next: ptr::null(), flags: 0, app: &app, lc: 0, l: ptr::null(), ec: 2, e: req_exts.as_ptr() };
        let mut inst = 0u64;
        assert_eq!(call(&mut vm, 0, 0, "vkCreateInstance", &[&ici as *const InstInfo as u64, 0, &mut inst as *mut u64 as u64]) as i32, 0);

        let mut pc = 0u32;
        call(&mut vm, inst, 0, "vkEnumeratePhysicalDevices", &[inst, &mut pc as *mut u32 as u64, 0]);
        let mut pdevs = vec![0u64; pc as usize];
        call(&mut vm, inst, 0, "vkEnumeratePhysicalDevices", &[inst, &mut pc as *mut u32 as u64, pdevs.as_mut_ptr() as u64]);
        let pdev = pdevs[0];

        #[repr(C)] #[derive(Clone, Copy, Default)] struct QFam { flags: u32, count: u32, ts: u32, gran: [u32; 3] }
        let mut qfc = 0u32;
        call(&mut vm, inst, 0, "vkGetPhysicalDeviceQueueFamilyProperties", &[pdev, &mut qfc as *mut u32 as u64, 0]);
        let mut qfs = vec![QFam::default(); qfc as usize];
        call(&mut vm, inst, 0, "vkGetPhysicalDeviceQueueFamilyProperties", &[pdev, &mut qfc as *mut u32 as u64, qfs.as_mut_ptr() as u64]);
        let qfam = qfs.iter().position(|q| q.flags & 1 != 0).unwrap() as u32;

        #[repr(C)] struct QInfo { s_type: u32, p_next: *const c_void, flags: u32, family: u32, count: u32, prio: *const f32 }
        #[repr(C)] struct DevInfo { s_type: u32, p_next: *const c_void, flags: u32, qc: u32, q: *const QInfo, lc: u32, l: *const *const c_char, ec: u32, e: *const *const c_char, feat: *const c_void }
        let prio = 1.0f32;
        let qi = QInfo { s_type: 2, p_next: ptr::null(), flags: 0, family: qfam, count: 1, prio: &prio };
        let dev_exts = [c"VK_KHR_swapchain".as_ptr()];
        let dci = DevInfo { s_type: 3, p_next: ptr::null(), flags: 0, qc: 1, q: &qi, lc: 0, l: ptr::null(), ec: 1, e: dev_exts.as_ptr(), feat: ptr::null() };
        let mut dev = 0u64;
        assert_eq!(call(&mut vm, inst, 0, "vkCreateDevice", &[pdev, &dci as *const DevInfo as u64, 0, &mut dev as *mut u64 as u64]) as i32, 0);
        let mut queue = 0u64;
        call(&mut vm, inst, dev, "vkGetDeviceQueue", &[dev, qfam as u64, 0, &mut queue as *mut u64 as u64]);

        let surf_rc = Rc::new(RefCell::new(Surf::aside(&mut vm, "vk-direct", w, h)));
        let nat_win = ndk::window_on(surf_rc.clone());
        #[repr(C)] struct AndSurfInfo { s_type: u32, p_next: *const c_void, flags: u32, window: u64 }
        let asci = AndSurfInfo { s_type: 1_000_008_000, p_next: ptr::null(), flags: 0, window: nat_win };
        let mut vk_surf = 0u64;
        assert_eq!(call(&mut vm, inst, 0, "vkCreateAndroidSurfaceKHR", &[inst, &asci as *const AndSurfInfo as u64, 0, &mut vk_surf as *mut u64 as u64]) as i32, 0);

        let mut sup = 0u32;
        assert_eq!(call(&mut vm, inst, 0, "vkGetPhysicalDeviceSurfaceSupportKHR", &[pdev, qfam as u64, vk_surf, &mut sup as *mut u32 as u64]) as i32, 0);
        assert_eq!(sup, 1, "direct Win32 surface must be supported on graphics queue");

        // Query real host surface formats & present modes
        #[repr(C)] #[derive(Clone, Copy, Default)] struct SurfFmt { fmt: u32, cs: u32 }
        let mut fc = 0u32;
        call(&mut vm, inst, 0, "vkGetPhysicalDeviceSurfaceFormatsKHR", &[pdev, vk_surf, &mut fc as *mut u32 as u64, 0]);
        let mut fmts = vec![SurfFmt::default(); fc as usize];
        call(&mut vm, inst, 0, "vkGetPhysicalDeviceSurfaceFormatsKHR", &[pdev, vk_surf, &mut fc as *mut u32 as u64, fmts.as_mut_ptr() as u64]);
        let mut mc = 0u32;
        call(&mut vm, inst, 0, "vkGetPhysicalDeviceSurfacePresentModesKHR", &[pdev, vk_surf, &mut mc as *mut u32 as u64, 0]);
        let mut modes = vec![0u32; mc as usize];
        call(&mut vm, inst, 0, "vkGetPhysicalDeviceSurfacePresentModesKHR", &[pdev, vk_surf, &mut mc as *mut u32 as u64, modes.as_mut_ptr() as u64]);
        eprintln!("\n=== Direct Win32 Vulkan Swapchain (1080p on AMD Radeon RX 6600) ===");
        eprintln!("  Host formats: {fc} (first fmt={}, cs={}), present modes: {modes:?}", fmts[0].fmt, fmts[0].cs);

        // Pick IMMEDIATE (0) or MAILBOX (1) to measure uncapped direct swapchain overhead, else FIFO (2)
        let mode = if modes.contains(&0) { 0 } else if modes.contains(&1) { 1 } else { 2 };
        #[repr(C)] struct ScInfo {
            s_type: u32, p_next: *const c_void, flags: u32, surface: u64, min_imgs: u32, fmt: u32, cs: u32,
            extent: [u32; 2], layers: u32, usage: u32, sharing: u32, qfc: u32, qfs: *const u32,
            transform: u32, alpha: u32, mode: u32, clipped: u32, old: u64,
        }
        // Pass Android-typical INHERIT composite_alpha (8) to verify clamping to Win32 OPAQUE (1)!
        let scci = ScInfo {
            s_type: 1_000_001_000, p_next: ptr::null(), flags: 0, surface: vk_surf, min_imgs: 3, fmt: fmts[0].fmt, cs: fmts[0].cs,
            extent: [w as u32, h as u32], layers: 1, usage: 0x12, sharing: 0, qfc: 0, qfs: ptr::null(),
            transform: 1, alpha: 8, mode, clipped: 1, old: 0,
        };
        let mut swapchain = 0u64;
        assert_eq!(call(&mut vm, inst, dev, "vkCreateSwapchainKHR", &[dev, &scci as *const ScInfo as u64, 0, &mut swapchain as *mut u64 as u64]) as i32, 0);

        let mut img_count = 0u32;
        call(&mut vm, inst, dev, "vkGetSwapchainImagesKHR", &[dev, swapchain, &mut img_count as *mut u32 as u64, 0]);
        let mut imgs = vec![0u64; img_count as usize];
        call(&mut vm, inst, dev, "vkGetSwapchainImagesKHR", &[dev, swapchain, &mut img_count as *mut u32 as u64, imgs.as_mut_ptr() as u64]);

        #[repr(C)] struct PoolInfo { s_type: u32, p_next: *const c_void, flags: u32, fam: u32 }
        let pci = PoolInfo { s_type: 39, p_next: ptr::null(), flags: 2, fam: qfam };
        let mut pool = 0u64;
        call(&mut vm, inst, dev, "vkCreateCommandPool", &[dev, &pci as *const PoolInfo as u64, 0, &mut pool as *mut u64 as u64]);
        #[repr(C)] struct CmdAlloc { s_type: u32, p_next: *const c_void, pool: u64, level: u32, count: u32 }
        let cai = CmdAlloc { s_type: 40, p_next: ptr::null(), pool, level: 0, count: 3 };
        let mut cmds = [0u64; 3];
        call(&mut vm, inst, dev, "vkAllocateCommandBuffers", &[dev, &cai as *const CmdAlloc as u64, cmds.as_mut_ptr() as u64]);

        #[repr(C)] struct SemInfo { s_type: u32, p_next: *const c_void, flags: u32 }
        #[repr(C)] struct FenceCi { s_type: u32, p_next: *const c_void, flags: u32 }
        let sem_ci = SemInfo { s_type: 9, p_next: ptr::null(), flags: 0 };
        let fci = FenceCi { s_type: 8, p_next: ptr::null(), flags: 1 }; // SIGNALED
        let (mut sem_acq, mut sem_done, mut fences) = ([0u64; 3], [0u64; 3], [0u64; 3]);
        for i in 0..3 {
            call(&mut vm, inst, dev, "vkCreateSemaphore", &[dev, &sem_ci as *const SemInfo as u64, 0, &mut sem_acq[i] as *mut u64 as u64]);
            call(&mut vm, inst, dev, "vkCreateSemaphore", &[dev, &sem_ci as *const SemInfo as u64, 0, &mut sem_done[i] as *mut u64 as u64]);
            call(&mut vm, inst, dev, "vkCreateFence", &[dev, &fci as *const FenceCi as u64, 0, &mut fences[i] as *mut u64 as u64]);
        }

        #[repr(C)] struct CmdBegin { s_type: u32, p_next: *const c_void, flags: u32, inh: *const c_void }
        let cbi = CmdBegin { s_type: 42, p_next: ptr::null(), flags: 1, inh: ptr::null() };
        let frames = 120usize;
        let mut times_ms = Vec::with_capacity(frames);
        for f in 0..(frames + 10) {
            let slot = f % 3;
            let ft0 = Instant::now();
            call(&mut vm, inst, dev, "vkWaitForFences", &[dev, 1, &fences[slot] as *const u64 as u64, 1, u64::MAX]);
            call(&mut vm, inst, dev, "vkResetFences", &[dev, 1, &fences[slot] as *const u64 as u64]);

            let mut img_idx = 0u32;
            let acq_r = call(&mut vm, inst, dev, "vkAcquireNextImageKHR", &[dev, swapchain, u64::MAX, sem_acq[slot], 0, &mut img_idx as *mut u32 as u64]) as i32;
            assert!(acq_r >= 0, "direct vkAcquireNextImageKHR failed: {acq_r}");
            let target_img = imgs[img_idx as usize];

            call(&mut vm, inst, dev, "vkResetCommandBuffer", &[cmds[slot], 0]);
            call(&mut vm, inst, dev, "vkBeginCommandBuffer", &[cmds[slot], &cbi as *const CmdBegin as u64]);
            #[repr(C)] #[derive(Clone, Copy)] struct SubRange { aspect: u32, base_mip: u32, mips: u32, base_layer: u32, layers: u32 }
            #[repr(C)] struct ImgBarrier { s_type: u32, p_next: *const c_void, src_a: u32, dst_a: u32, old_l: u32, new_l: u32, sf: u32, df: u32, img: u64, sub: SubRange }
            let sub = SubRange { aspect: 1, base_mip: 0, mips: 1, base_layer: 0, layers: 1 };
            let b1 = ImgBarrier { s_type: 45, p_next: ptr::null(), src_a: 0, dst_a: 0x1000, old_l: 0, new_l: 7, sf: u32::MAX, df: u32::MAX, img: target_img, sub };
            call(&mut vm, inst, dev, "vkCmdPipelineBarrier", &[cmds[slot], 0x1, 0x1000, 0, 0, 0, 0, 0, 1, &b1 as *const ImgBarrier as u64]);
            let clear = [(f as f32 * 0.01) % 1.0, 0.7f32, 0.3f32, 1.0f32];
            call(&mut vm, inst, dev, "vkCmdClearColorImage", &[cmds[slot], target_img, 7, clear.as_ptr() as u64, 1, &sub as *const SubRange as u64]);
            let b2 = ImgBarrier { s_type: 45, p_next: ptr::null(), src_a: 0x1000, dst_a: 0, old_l: 7, new_l: 1_000_001_002, sf: u32::MAX, df: u32::MAX, img: target_img, sub };
            call(&mut vm, inst, dev, "vkCmdPipelineBarrier", &[cmds[slot], 0x1000, 0x2000, 0, 0, 0, 0, 0, 1, &b2 as *const ImgBarrier as u64]);
            call(&mut vm, inst, dev, "vkEndCommandBuffer", &[cmds[slot]]);

            #[repr(C)] struct Submit { s_type: u32, p_next: *const c_void, wc: u32, ws: *const u64, st: *const u32, cc: u32, c: *const u64, sc: u32, ss: *const u64 }
            let wait_stage = 0x1000u32;
            let si = Submit { s_type: 4, p_next: ptr::null(), wc: 1, ws: &sem_acq[slot], st: &wait_stage, cc: 1, c: &cmds[slot], sc: 1, ss: &sem_done[slot] };
            assert_eq!(call(&mut vm, inst, dev, "vkQueueSubmit", &[queue, 1, &si as *const Submit as u64, fences[slot]]) as i32, 0);

            #[repr(C)] struct Present { s_type: u32, p_next: *const c_void, wc: u32, ws: *const u64, sc: u32, s: *const u64, idx: *const u32, res: *mut i32 }
            let mut pres_res = -1i32;
            let pi = Present { s_type: 1_000_001_001, p_next: ptr::null(), wc: 1, ws: &sem_done[slot], sc: 1, s: &swapchain, idx: &img_idx, res: &mut pres_res };
            let pr = call(&mut vm, inst, dev, "vkQueuePresentKHR", &[queue, &pi as *const Present as u64]) as i32;
            assert!(pr >= 0, "direct vkQueuePresentKHR failed: {pr}");
            if f >= 10 { times_ms.push(ft0.elapsed().as_secs_f64() * 1000.0); }
        }
        times_ms.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let avg = times_ms.iter().sum::<f64>() / times_ms.len() as f64;
        let p95 = times_ms[(times_ms.len() * 95 / 100).min(times_ms.len() - 1)];
        let fps = 1000.0 / avg;
        eprintln!("  Direct 1080p (mode={mode}): avg={avg:.2} ms/frame, p95={p95:.2} ms, max_fps={fps:.1}");

        call(&mut vm, inst, dev, "vkDeviceWaitIdle", &[dev]);
        for i in 0..3 {
            call(&mut vm, inst, dev, "vkDestroyFence", &[dev, fences[i], 0]);
            call(&mut vm, inst, dev, "vkDestroySemaphore", &[dev, sem_acq[i], 0]);
            call(&mut vm, inst, dev, "vkDestroySemaphore", &[dev, sem_done[i], 0]);
        }
        call(&mut vm, inst, dev, "vkDestroyCommandPool", &[dev, pool, 0]);
        call(&mut vm, inst, dev, "vkDestroySwapchainKHR", &[dev, swapchain, 0]);
        call(&mut vm, inst, 0, "vkDestroySurfaceKHR", &[inst, vk_surf, 0]);
        ndk::window_release(nat_win);
        call(&mut vm, inst, dev, "vkDestroyDevice", &[dev, 0]);
        call(&mut vm, inst, 0, "vkDestroyInstance", &[inst, 0]);
        unsafe { DestroyWindow(hwnd); }
    }

    #[test]
    fn a64_jit_rsb_edge_cases() {
        use tinydroid_core::a64::cpu::{Cpu, Stop};
        let _ = if !tinydroid_core::a64::jit::on() { crate::os::code::provide(256 << 20, false, 0) } else { Ok(()) };
        tinydroid_core::a64::jit::game(true);
        let sentinel = [0xd440_0000u32, 0]; // hlt #0

        let run = |code: &[u32], init: &dyn Fn(&mut Cpu)| -> Cpu {
            let mut stack = vec![0u64; 16384];
            let mut c = Cpu::default();
            c.x[30] = sentinel.as_ptr() as u64;
            c.sp = (stack.as_mut_ptr() as u64 + 16384 * 8 - 64) & !15;
            c.pc = code.as_ptr() as u64;
            init(&mut c);
            loop {
                let (s, _) = c.run(200_000);
                if s == Stop::Hle(0) { break; }
                assert_eq!(s, Stop::Budget, "unexpected stop: {s:?} at pc={:#x}", c.pc);
            }
            c
        };

        // 1. Multi-site BL -> shared leaf callee (exercises hardware RSB across 4 distinct return addresses)
        let multi: [u32; 12] = [
            0xaa1e_03f3, // 0: mov x19, x30
            0x9400_0009, // 1: bl +36 (idx 10)
            0x9400_0008, // 2: bl +32 (idx 10)
            0x9400_0007, // 3: bl +28 (idx 10)
            0x9400_0006, // 4: bl +24 (idx 10)
            0xf100_0400, // 5: subs x0, x0, #1
            0x54ff_ff61, // 6: b.ne -20 (idx 1)
            0xaa13_03fe, // 7: mov x30, x19
            0xd65f_03c0, // 8: ret
            0xd503_201f, // 9: nop
            0x9100_0c21, // 10: add x1, x1, #3
            0xd65f_03c0, // 11: ret
        ];
        let c = run(&multi, &|c| { c.x[0] = 2000; c.x[1] = 0; });
        assert_eq!(c.x[1], 2000 * 4 * 3, "multi-site BL/RET mismatch");

        // 2. Deep recursion (depth = 320 > 256 RSB guard cap -> tests `too_deep` fallback cleanly!)
        // Run recursion 100 times in outer loop so JIT compiles it hot
        let rec_driver: [u32; 18] = [
            0xaa1e_03f3, // 0: mov x19, x30
            0xd280_0c82, // 1: mov x2, #100
            0xd280_2800, // 2: mov x0, #320
            0x9400_0006, // 3: bl +24 (idx 9)
            0x8b00_0063, // 4: add x3, x3, x0
            0xf100_0442, // 5: subs x2, x2, #1
            0x54ff_ff81, // 6: b.ne -16 (idx 2)
            0xaa13_03fe, // 7: mov x30, x19
            0xd65f_03c0, // 8: ret
            // rec at idx 9 (offset +24 from idx 3): f(n) = n*(n+1)/2
            0xb400_00e0, // 9: cbz x0, +28 (idx 16)
            0xa9bf_03fe, // 10: stp x30, x0, [sp, #-16]!
            0xd100_0400, // 11: sub x0, x0, #1
            0x97ff_fffd, // 12: bl -12 (idx 9)
            0xa8c1_07fe, // 13: ldp x30, x1, [sp], #16
            0x8b01_0000, // 14: add x0, x0, x1
            0xd65f_03c0, // 15: ret
            0xd280_0000, // 16: mov x0, #0
            0xd65f_03c0, // 17: ret
        ];
        let c = run(&rec_driver, &|c| { c.x[3] = 0; });
        assert_eq!(c.x[3], 100 * (320 * 321 / 2), "deep recursion (>256 RSB depth) mismatch");

        // 3. BLR (indirect call) + RET, plus `bl +4` get-PC idiom
        let misc: [u32; 16] = [
            0xaa1e_03f3, // 0: mov x19, x30
            0xd280_1770, // 1: mov x16, #187 (unused)
            0x9400_0001, // 2: bl +4 (get-PC idiom; x30 = idx 3, never RETs)
            0x1000_00c4, // 3: adr x4, +24 (idx 9: leaf_blr)
            0xd63f_0080, // 4: blr x4
            0xf100_0400, // 5: subs x0, x0, #1
            0x54ff_ffa1, // 6: b.ne -12 (idx 3)
            0xaa13_03fe, // 7: mov x30, x19
            0xd65f_03c0, // 8: ret
            // idx 9: leaf_blr
            0x9100_1421, // 9: add x1, x1, #5
            0xd65f_03c0, // 10: ret
            0xd503_201f, 0xd503_201f, 0xd503_201f, 0xd503_201f, 0xd503_201f,
        ];
        let c = run(&misc, &|c| { c.x[0] = 2000; c.x[1] = 0; });
        assert_eq!(c.x[1], 2000 * 5, "BLR + bl+4 mismatch");

        // 4. Modified x30 inside callee -> exercises RSB mismatch `cmp rax, next; jne self.s.disp`
        let mismatch: [u32; 12] = [
            0xaa1e_03f3, // 0: mov x19, x30
            0x9400_0007, // 1: bl +28 (idx 8: redirector) -> normal next is idx 2
            0x9100_0421, // 2: add x1, x1, #1 (SKIPPED because redirector adds +4 to x30!)
            0x9100_1c21, // 3: add x1, x1, #7 (ACTUAL return landing!)
            0xf100_0400, // 4: subs x0, x0, #1
            0x54ff_ff81, // 5: b.ne -16 (idx 1)
            0xaa13_03fe, // 6: mov x30, x19
            0xd65f_03c0, // 7: ret
            // idx 8: redirector modifies x30 += 4 before RET
            0x9100_13de, // 8: add x30, x30, #4
            0xd65f_03c0, // 9: ret
            0xd503_201f, 0xd503_201f,
        ];
        let c = run(&mismatch, &|c| { c.x[0] = 2000; c.x[1] = 0; });
        assert_eq!(c.x[1], 2000 * 7, "modified x30 RSB mismatch fallback failed");
    }

    #[test]
    fn fase3_jit_lse_atomics_native() {
        use tinydroid_core::a64::cpu::{Cpu, Stop};
        let _ = if !tinydroid_core::a64::jit::on() { crate::os::code::provide(256 << 20, false, 0) } else { Ok(()) };
        tinydroid_core::a64::jit::game(true);
        let sentinel = [0xd440_0000u32, 0]; // hlt #0

        let run = |code: &[u32], init: &dyn Fn(&mut Cpu)| -> Cpu {
            let mut stack = vec![0u64; 4096];
            let mut c = Cpu::default();
            c.x[30] = sentinel.as_ptr() as u64;
            c.sp = (stack.as_mut_ptr() as u64 + 4096 * 8 - 64) & !15;
            c.pc = code.as_ptr() as u64;
            init(&mut c);
            loop {
                let (s, _) = c.run(500_000);
                if s == Stop::Hle(0) { break; }
                assert_eq!(s, Stop::Budget, "unexpected stop: {s:?} at pc={:#x}", c.pc);
            }
            c
        };

        let slow_before: u32 = tinydroid_core::a64::jit::jit().unwrap().slow.values().sum();

        // Loop executing native LSE atomics (LDADDAL, LDSETAL, LDCLRAL, LDEORAL, SWPAL, CASAL, LDAPR)
        // x0 = ptr to u64 slot, x9 = loop count
        let lse_loop: [u32; 16] = [
            0xf8e1_0002, // 0: ldaddal x1, x2, [x0]     (slot += 3, x2 = old)
            0xf8e3_3004, // 1: ldsetal x3, x4, [x0]     (slot |= 0x100, x4 = old)
            0xf8e3_1005, // 2: ldclral x3, x5, [x0]     (slot &= !0x100, x5 = old)
            0xf8e6_2007, // 3: ldeoral x6, x7, [x0]     (slot ^= 0x20, x7 = old)
            0xf8e6_2007, // 4: ldeoral x6, x7, [x0]     (slot ^= 0x20 -> restores)
            0xf8e8_800a, // 5: swpal   x8, x10, [x0]    (slot = x8, x10 = old)
            0xf8ea_800b, // 6: swpal   x10, x11, [x0]   (slot = old, x11 = x8)
            0xf8bf_c00c, // 7: ldapr   x12, [x0]        (x12 = slot)
            0xaa0c_03ed, // 8: mov     x13, x12         (expected = slot)
            0x9100_058e, // 9: add     x14, x12, #1     (desired = slot + 1)
            0xc8ed_fc0e, // 10: casal  x13, x14, [x0]   (if slot==x13 { slot=x14 }; x13 = old)
            0xf100_0529, // 11: subs   x9, x9, #1
            0x54ff_fe81, // 12: b.ne   -48 (idx 0)
            0xd65f_03c0, // 13: ret
            0xd503_201f,
            0xd503_201f,
        ];
        let mut slot = 10u64;
        let ptr = &mut slot as *mut u64 as u64;
        let c = run(&lse_loop, &|c| {
            c.x[0] = ptr;
            c.x[1] = 3;
            c.x[3] = 1u64 << 40;
            c.x[6] = 1u64 << 41;
            c.x[8] = 0xdead_beef;
            c.x[9] = 5000;
        });
        // Each iteration: +3 (LDADDAL), +1 (CASAL) => +4 * 5000 = +20000
        assert_eq!(slot, 10 + 5000 * 4, "LSE 64-bit atomic loop mismatch");
        assert_eq!(c.x[11], 0xdead_beef, "SWPAL roundtrip mismatch");
        assert_eq!(c.x[13], slot - 1, "CASAL 64-bit returned wrong old value");

        // Verify 32-bit CASAL zero-extends upper 32 bits of Rs on BOTH success and failure!
        let cas32_prog: [u32; 6] = [
            0x88e1_fc02, // 0: casal w1, w2, [x0]  (expected=w1, desired=w2, out -> w1)
            0x88e3_fc04, // 1: casal w3, w4, [x0]  (mismatch case: out -> w3)
            0xd65f_03c0, // 2: ret
            0xd503_201f, 0xd503_201f, 0xd503_201f,
        ];
        let mut slot32 = 0x1234_5678u32;
        let ptr32 = &mut slot32 as *mut u32 as u64;
        let c2 = run(&cas32_prog, &|c| {
            c.x[0] = ptr32;
            c.x[1] = 0xffff_ffff_1234_5678; // dirty upper 32 bits!
            c.x[2] = 0x8765_4321;
            c.x[3] = 0xffff_ffff_0000_0001; // dirty upper 32 bits, won't match!
            c.x[4] = 0x9999_9999;
        });
        assert_eq!(slot32, 0x8765_4321);
        assert_eq!(c2.x[1], 0x1234_5678, "32-bit CASAL success must zero-extend upper 32 bits of Rs");
        assert_eq!(c2.x[3], 0x8765_4321, "32-bit CASAL failure must return zero-extended old value");

        // Confirm zero instructions fell back to `slow()` for these LSE opcodes
        let slow_after: u32 = tinydroid_core::a64::jit::jit().unwrap().slow.values().sum();
        assert_eq!(slow_after, slow_before, "LSE atomics must lower natively without falling back to slow()");
    }

    #[test]
    fn fase4_lockless_getpid_and_futex_fastpaths() {
        use tinydroid_core::a64::cpu::{Cpu, Stop};
        use tinydroid_core::a64::proc::futex_fast_stats;
        let _ = if !tinydroid_core::a64::jit::on() { crate::os::code::provide(256 << 20, false, 0) } else { Ok(()) };
        tinydroid_core::a64::jit::game(true);
        let sentinel = [0xd440_0000u32, 0]; // hlt #0

        // 1. Lock-free getpid (nr=172), FUTEX_WAKE (op=0x81, 0 waiters), FUTEX_WAIT EAGAIN (op=0x80, *addr != val)
        let prog: [u32; 16] = [
            0xd280_1588, // 0: mov x8, #172 (getpid)
            0xd400_0001, // 1: svc #0
            0xaa00_03ea, // 2: mov x10, x0 (save pid)
            0xd280_0c48, // 3: mov x8, #98 (futex)
            0xaa13_03e0, // 4: mov x0, x19 (uaddr)
            0xd280_1021, // 5: mov x1, #0x81 (FUTEX_WAKE_PRIVATE)
            0xd280_0022, // 6: mov x2, #1
            0xd400_0001, // 7: svc #0 -> must be lock-free 0!
            0xaa00_03eb, // 8: mov x11, x0
            0xaa13_03e0, // 9: mov x0, x19 (uaddr)
            0xd280_1001, // 10: mov x1, #0x80 (FUTEX_WAIT_PRIVATE)
            0xd280_0042, // 11: mov x2, #2 (*uaddr is 1 != 2 -> EAGAIN!)
            0xd400_0001, // 12: svc #0 -> must be lock-free -11!
            0xaa00_03ec, // 13: mov x12, x0
            0xd65f_03c0, // 14: ret
            0xd503_201f,
        ];
        let (w0, e0) = futex_fast_stats();
        let mut word = 1u32;
        let mut stack = vec![0u64; 1024];
        let mut c = Cpu::default();
        c.x[30] = sentinel.as_ptr() as u64;
        c.sp = (stack.as_mut_ptr() as u64 + 1024 * 8 - 64) & !15;
        c.pc = prog.as_ptr() as u64;
        c.x[19] = &mut word as *mut u32 as u64;
        c.tid = 42;
        c.pid = 777;
        c.futex_ok = true;
        let (s, _) = c.run(50_000);
        assert_eq!(s, Stop::Hle(0), "all 3 syscalls must complete lock-free without Stop::Svc");
        assert_eq!(c.x[10], 777, "lock-free getpid mismatch");
        assert_eq!(c.x[11], 0, "lock-free FUTEX_WAKE with 0 waiters must return 0");
        assert_eq!(c.x[12] as i64, -11, "lock-free FUTEX_WAIT mismatch must return -EAGAIN");
        let (w1, e1) = futex_fast_stats();
        assert_eq!(w1, w0 + 1);
        assert_eq!(e1, e0 + 1);

        // 2. When *uaddr == expected on FUTEX_WAIT, it MUST trap to Stop::Svc so the thread blocks properly!
        let wait_block: [u32; 4] = [
            0xd280_0c48, // mov x8, #98
            0xd400_0001, // svc #0
            0xd65f_03c0, // ret
            0xd503_201f,
        ];
        let mut c2 = Cpu::default();
        c2.x[30] = sentinel.as_ptr() as u64;
        c2.sp = c.sp;
        c2.pc = wait_block.as_ptr() as u64;
        c2.x[0] = &mut word as *mut u32 as u64;
        c2.x[1] = 0x80; // FUTEX_WAIT_PRIVATE
        c2.x[2] = 1;    // matches *uaddr == 1!
        c2.tid = 42;
        c2.futex_ok = true;
        let (s2, _) = c2.run(10_000);
        assert_eq!(s2, Stop::Svc, "matching FUTEX_WAIT must exit to kernel Stop::Svc to sleep");
    }

    #[test]
    fn fase5_frame_pacer_high_refresh_and_vk_pipeline_cache() {
        use std::time::Instant;
        use tinydroid_core::fw::pulse;

        // 1. High refresh rate dynamic Game Mode fit() across 60/90/120/144/165/240/360 Hz monitors
        for (hz, exp) in [(60.0, 1), (90.0, 1), (120.0, 1), (144.0, 1), (165.0, 1), (240.0, 1), (360.0, 2)] {
            let fine = (1e9 / hz) as u64;
            assert_eq!(pulse::fit(fine, 0, true), Some(exp), "dynamic Game Mode fit failed at {hz} Hz");
        }

        // 2. QPC FramePacer with 0.5ms spin-tail at 120 Hz (8.333 ms/frame)
        let mut pacer = crate::os::window::FramePacer::new();
        let period_ns = 1_000_000_000u64 / 120; // 8_333_333 ns
        pacer.pace(period_ns); // prime phase
        let t0 = Instant::now();
        let mut dts_ms = Vec::with_capacity(10);
        let mut prev = t0;
        for _ in 0..10 {
            pacer.pace(period_ns);
            let now = Instant::now();
            dts_ms.push((now - prev).as_secs_f64() * 1000.0);
            prev = now;
        }
        let avg_ms = dts_ms.iter().sum::<f64>() / dts_ms.len() as f64;
        assert!(
            (avg_ms - 8.333).abs() < 2.0,
            "120 Hz QPC FramePacer avg={avg_ms:.2} ms out of tolerance (samples={dts_ms:?})"
        );
        eprintln!("Fase 5 QPC 120 Hz FramePacer: avg={avg_ms:.2} ms (target 8.33 ms)");

        // 3. Vulkan dynamic vkGetRefreshCycleDurationGOOGLE + transparent persistent disk VkPipelineCache
        if open().is_err() { return; }
        let mut vm = Vm::new(Box::new(TestHost));
        let tid = vm.new_thread("vk-fase5");
        vm.cur = &mut **vm.threads[tid as usize].as_mut().unwrap();

        let tmp_dir = std::env::temp_dir().join(format!("td_vk_pcache_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        vk::set_pipeline_cache_dir(Some(tmp_dir.clone()));

        #[repr(C)] struct AppInfo { s_type: u32, p_next: *const c_void, app: *const c_char, app_v: u32, eng: *const c_char, eng_v: u32, api_v: u32 }
        #[repr(C)] struct InstInfo { s_type: u32, p_next: *const c_void, flags: u32, app: *const AppInfo, lc: u32, l: *const *const c_char, ec: u32, e: *const *const c_char }
        let app = AppInfo { s_type: 0, p_next: ptr::null(), app: c"td-fase5".as_ptr(), app_v: 1, eng: c"td".as_ptr(), eng_v: 1, api_v: 1 << 22 | 1 << 12 };
        let ici = InstInfo { s_type: 1, p_next: ptr::null(), flags: 0, app: &app, lc: 0, l: ptr::null(), ec: 0, e: ptr::null() };
        let mut inst = 0u64;
        assert_eq!(call(&mut vm, 0, 0, "vkCreateInstance", &[&ici as *const InstInfo as u64, 0, &mut inst as *mut u64 as u64]) as i32, 0);

        let mut pc = 0u32;
        call(&mut vm, inst, 0, "vkEnumeratePhysicalDevices", &[inst, &mut pc as *mut u32 as u64, 0]);
        if pc > 0 {
            let mut pdevs = vec![0u64; pc as usize];
            call(&mut vm, inst, 0, "vkEnumeratePhysicalDevices", &[inst, &mut pc as *mut u32 as u64, pdevs.as_mut_ptr() as u64]);
            let pdev = pdevs[0];

            #[repr(C)] struct QInfo { s_type: u32, p_next: *const c_void, flags: u32, family: u32, count: u32, prio: *const f32 }
            #[repr(C)] struct DevInfo { s_type: u32, p_next: *const c_void, flags: u32, qc: u32, q: *const QInfo, lc: u32, l: *const *const c_char, ec: u32, e: *const *const c_char, feat: *const c_void }
            let prio = 1.0f32;
            let qi = QInfo { s_type: 2, p_next: ptr::null(), flags: 0, family: 0, count: 1, prio: &prio };
            let dci = DevInfo { s_type: 3, p_next: ptr::null(), flags: 0, qc: 1, q: &qi, lc: 0, l: ptr::null(), ec: 0, e: ptr::null(), feat: ptr::null() };
            let mut dev = 0u64;
            assert_eq!(call(&mut vm, inst, 0, "vkCreateDevice", &[pdev, &dci as *const DevInfo as u64, 0, &mut dev as *mut u64 as u64]) as i32, 0);

            // Dynamic refresh duration reflects pulse rate (144 Hz -> ~6.944 ms)
            vm.ext.fw.pulse.set(144, true);
            let mut dur144 = 0u64;
            assert_eq!(call(&mut vm, inst, dev, "vkGetRefreshCycleDurationGOOGLE", &[dev, 1, &mut dur144 as *mut u64 as u64]) as i32, 0);
            assert!(dur144.abs_diff(6_944_444) < 10_000, "expected ~6.944ms at 144Hz, got {dur144} ns");

            // Cold create + destroy persists pipeline cache blob to disk
            let (hits0, saves0) = vk::pipeline_cache_stats();
            #[repr(C)] struct PCacheCi { s_type: u32, p_next: *const c_void, flags: u32, size: usize, data: *const c_void }
            let pci = PCacheCi { s_type: 17, p_next: ptr::null(), flags: 0, size: 0, data: ptr::null() };
            let mut pc1 = 0u64;
            assert_eq!(call(&mut vm, inst, dev, "vkCreatePipelineCache", &[dev, &pci as *const PCacheCi as u64, 0, &mut pc1 as *mut u64 as u64]) as i32, 0);
            call(&mut vm, inst, dev, "vkDestroyPipelineCache", &[dev, pc1, 0]);
            let (_, saves1) = vk::pipeline_cache_stats();
            assert!(saves1 > saves0, "destroying pipeline cache must persist blob to disk");

            // Second empty create must transparently seed from persisted disk cache!
            let mut pc2 = 0u64;
            assert_eq!(call(&mut vm, inst, dev, "vkCreatePipelineCache", &[dev, &pci as *const PCacheCi as u64, 0, &mut pc2 as *mut u64 as u64]) as i32, 0);
            let (hits1, _) = vk::pipeline_cache_stats();
            assert!(hits1 > hits0, "second empty vkCreatePipelineCache must hit persistent disk cache");
            call(&mut vm, inst, dev, "vkDestroyPipelineCache", &[dev, pc2, 0]);

            call(&mut vm, inst, dev, "vkDestroyDevice", &[dev, 0]);
        }
        call(&mut vm, inst, 0, "vkDestroyInstance", &[inst, 0]);
        vk::set_pipeline_cache_dir(None);
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }
}
