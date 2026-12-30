//! Vulkan for native ARM64 code: dispatches `vk*` calls to `crate::vk` and hands out ARM64 stubs
//! for `vkGetInstanceProcAddr` and `vkGetDeviceProcAddr`.
use super::hle::*;
use super::proc::*;
use crate::vk::{self, Args};
use crate::vm::*;

/// Numbers of Vulkan functions among all native functions (`gl::FIRST`..`FIRST` is OpenGL ES, `FIRST`..`NAMED` is Vulkan).
pub const FIRST: u16 = 15000;

pub fn id(n: &str) -> Option<u16> {
    vk::register(n).map(|k| FIRST + k)
}

/// Extract AAPCS64 integer, stack, and scalar float arguments into `vk::Args`.
/// If `alloc >= 0`, zeros that integer slot to sanitize `pAllocator`.
#[inline(always)]
pub fn extract_args(c: &Ctx, alloc: i8) -> Args {
    let mut a = Args::default();
    a.i[..8].copy_from_slice(&c.cpu.x[..8]);
    let sp = c.cpu.sp;
    if sp >= 4096 {
        for i in 0..8 { a.i[8 + i] = r64(sp + i as u64 * 8); }
    }
    for i in 0..8 { a.f[i] = f32::from_bits(c.cpu.v[i][0] as u32); }
    if alloc >= 0 && (alloc as usize) < a.i.len() {
        a.i[alloc as usize] = 0;
    }
    a
}

/// Dispatch a dynamically registered `vk*` function call from ARM64 registers/stack.
pub fn call(vm: &mut Vm, c: &mut Ctx) -> NRes {
    let k = (unsafe { *((c.cpu.pc - 4) as usize as *const u32) } >> 5 & 0xffff) as u16 - FIRST;
    let a = extract_args(c, -1);
    Ok(vk::call(vm, k, &a))
}

/// Allocate or return an executable ARM64 trampoline (`hlt #k; ret`) for a Vulkan function slot.
fn stub(vm: &mut Vm, slot: u16) -> u64 {
    super::gl::stub_for(vm, FIRST + slot)
}

pub fn functions(r: &mut dyn Table) {
    macro_rules! x { ($c:ident, $i:expr) => { $c.cpu.x[$i] } }
    r.f("vkGetInstanceProcAddr", |vm, c| {
        let name = unsafe { cstr(x!(c, 1)) };
        if name == "vkGetInstanceProcAddr" || name == "vkGetDeviceProcAddr" {
            return Ok(super::hle::id(&name).map_or(0, |k| super::gl::stub_for(vm, k)));
        }
        let Some(slot) = vk::proc_addr(vm, x!(c, 0), 0, &name) else { return Ok(0) };
        Ok(stub(vm, slot))
    });
    r.f("vkGetDeviceProcAddr", |vm, c| {
        let name = unsafe { cstr(x!(c, 1)) };
        if name == "vkGetDeviceProcAddr" {
            return Ok(super::hle::id(&name).map_or(0, |k| super::gl::stub_for(vm, k)));
        }
        let Some(slot) = vk::proc_addr(vm, 0, x!(c, 0), &name) else { return Ok(0) };
        Ok(stub(vm, slot))
    });
}
