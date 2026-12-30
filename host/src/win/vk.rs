//! Host Vulkan loader on Windows: loads `vulkan-1.dll` lazily on first Vulkan use.
use super::api::*;
use std::ffi::CStr;
use tinydroid_core::vk::Driver;

pub struct WinVk { m: H }
unsafe impl Send for WinVk {}

pub fn open() -> Result<Box<dyn Driver>, String> {
    unsafe {
        let m = LoadLibraryExW(wide("vulkan-1.dll").as_ptr(), 0, 0x800);
        if m == 0 { return Err("no vulkan-1.dll here".into()); }
        Ok(Box::new(WinVk { m }))
    }
}

impl Driver for WinVk {
    fn addr(&mut self, name: &CStr) -> usize {
        unsafe { GetProcAddress(self.m, name.as_ptr() as *const u8) }
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use std::cell::RefCell;
    use std::ffi::{c_char, c_void, CStr};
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
}
