//! Host Vulkan loader on Linux: loads `libvulkan.so.1` lazily on first Vulkan use.
use std::ffi::{c_char, c_void, CStr};
use tinydroid_core::vk::Driver;

extern "C" {
    fn dlopen(n: *const c_char, f: i32) -> *mut c_void;
    fn dlsym(h: *mut c_void, n: *const c_char) -> *mut c_void;
}

pub struct UnixVk { lib: *mut c_void }
unsafe impl Send for UnixVk {}

pub fn open() -> Result<Box<dyn Driver>, String> {
    unsafe {
        let mut lib = dlopen(c"libvulkan.so.1".as_ptr(), 2 | 256);
        if lib.is_null() { lib = dlopen(c"libvulkan.so".as_ptr(), 2 | 256); }
        if lib.is_null() { return Err("no libvulkan.so.1 here".into()); }
        Ok(Box::new(UnixVk { lib }))
    }
}

impl Driver for UnixVk {
    fn addr(&mut self, name: &CStr) -> usize {
        unsafe { dlsym(self.lib, name.as_ptr()) as usize }
    }
}
