/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! `cxxabi.h`
//!
//! Resources:
//! - [Itanium C++ ABI specification](https://itanium-cxx-abi.github.io/cxx-abi/abi.html#dso-dtor-runtime-api)

use crate::abi::GuestFunction;
use crate::dyld::{export_c_func, FunctionExports};
use crate::mem::MutVoidPtr;
use crate::Environment;

fn __cxa_atexit(
    _env: &mut Environment,
    func: GuestFunction, // void (*func)(void *)
    p: MutVoidPtr,
    d: MutVoidPtr,
) -> i32 {
    // TODO: when this is implemented, make sure it's properly compatible with
    // C atexit.
    log!(
        "TODO: __cxa_atexit({:?}, {:?}, {:?}) (unimplemented)",
        func,
        p,
        d
    );
    0 // success
}

fn __cxa_finalize(_env: &mut Environment, d: MutVoidPtr) {
    log!("TODO: __cxa_finalize({:?}) (unimplemented)", d);
}

// The first guest word links the previous function context. This handles
// normal entry and return only. Actual exception dispatch still needs unwinding.
fn _Unwind_SjLj_Register(env: &mut Environment, context: MutVoidPtr) {
    let previous = env.get_tl_framework_state().sjlj_head.unwrap_or(MutVoidPtr::null());
    env.mem.write(context.cast::<MutVoidPtr>(), previous);
    env.get_tl_framework_state().sjlj_head = Some(context);
}

fn _Unwind_SjLj_Unregister(env: &mut Environment, context: MutVoidPtr) {
    let previous = env.mem.read(context.cast::<MutVoidPtr>());
    env.get_tl_framework_state().sjlj_head = (!previous.is_null()).then_some(previous);
}

#[test]
fn guest_function_context_chain_restores_outer_frame() {
    let env = &mut Environment::new_fake_for_test_with_thread();
    let outer = env.mem.alloc(4);
    let inner = env.mem.alloc(4);
    _Unwind_SjLj_Register(env, outer);
    _Unwind_SjLj_Register(env, inner);
    _Unwind_SjLj_Unregister(env, inner);
    assert_eq!(env.get_tl_framework_state().sjlj_head, Some(outer));
    _Unwind_SjLj_Unregister(env, outer);
    assert!(env.get_tl_framework_state().sjlj_head.is_none());
}

// ARM SjLj, one typed Objective-C catch in the throwing frame. Reject
// cleanup chains, multi-byte table entries, and other pointer encodings.
fn local_catch(table: &[u8], addr: u32, site: u32) -> Option<u32> {
    let &[0xff, 0x9b, end, 0x03, size, ..] = table else { return None };
    if site == 0 || site > u32::from(size / 2) || size % 2 != 0 || end >= 128 { return None; }
    let pair = 5 + 2 * (site as usize - 1);
    let action = 5 + usize::from(size);
    let index = usize::from(end).checked_sub(1)?;
    if table.get(pair..pair+2)? != [1,1] || action+2 > index ||
        table.get(action..action+2)? != [1,0] { return None; }
    let delta = u32::from_le_bytes(table.get(index..index+4)?.try_into().ok()?);
    if delta == 0 { return None; }
    Some(addr.checked_add(index as u32)?.wrapping_add(delta))
}

fn objc_exception_throw(env: &mut Environment, object: crate::objc::id) {
    use crate::cpu::Cpu;
    use crate::mem::ConstVoidPtr;
    let context = env.get_tl_framework_state().sjlj_head.expect("No guest exception frame");
    let addr = context.to_bits();
    let stack = env.threads[env.current_thread].stack.as_ref().unwrap();
    let sp = env.cpu.regs()[Cpu::SP];
    let fp = env.cpu.regs()[crate::abi::FRAME_POINTER];
    assert!(stack.contains(&sp) && stack.contains(&fp) && addr >= sp &&
        addr.checked_add(44).is_some_and(|top| top <= fp) && addr % 4 == 0,
        "Exception requires unwinding outside the current frame");
    let words = context.cast::<u32>();
    let site = env.mem.read(words + 1);
    let table: u32 = env.mem.read(words + 7);
    let landing: u32 = env.mem.read(words + 9);
    assert_eq!(env.mem.read(words + 8), fp);
    assert_eq!(env.mem.read(words + 10), sp);
    let bin = env.bins.iter().find(|b| b.sections.iter().any(|s| s.name == "__text" &&
        (landing & !1).wrapping_sub(s.addr) < s.size &&
        (env.cpu.regs()[Cpu::LR] & !1).wrapping_sub(s.addr) < s.size))
        .expect("Exception target outside throwing image");
    let section = bin.sections.iter().find(|s| s.name == "__gcc_except_tab" &&
        table.wrapping_sub(s.addr) < s.size).expect("Missing guest exception table");
    let bytes = env.mem.get_bytes_fallible(ConstVoidPtr::from_bits(table),
        (section.size - (table - section.addr)).min(132)).unwrap();
    let slot = local_catch(bytes,table,site).expect("Unsupported guest exception handler");
    assert!(bin.external_relocations.iter().any(|(p,n)| *p == slot && n == "_OBJC_EHTYPE_$_NSException"),
        "Unknown catch type");
    let class = env.objc.lookup_class("NSException", &mut env.mem).unwrap();
    let actual = crate::objc::ObjC::read_isa(object,&env.mem);
    assert!(env.objc.class_is_subclass_of(actual,class), "Exception type mismatch");
    crate::objc::retain(env,object);
    env.get_tl_framework_state().objc_catches.push((object,false));
    env.mem.write(words+1,1);
    env.mem.write(words+2,object.to_bits());
    env.mem.write(words+3,1);
    env.cpu.regs_mut()[Cpu::LR] = landing;
    env.cpu.branch(GuestFunction::from_addr_with_thumb_bit(landing));
    log!("Delivered same-frame NSException to guest handler at {landing:#x}");
}

fn objc_begin_catch(env: &mut Environment, token: crate::objc::id) -> crate::objc::id {
    let (object,active) = env.get_tl_framework_state().objc_catches.last_mut().unwrap();
    assert!(!*active && *object == token);
    *active = true;
    token
}
fn objc_end_catch(env: &mut Environment) {
    let (object,active) = env.get_tl_framework_state().objc_catches.pop().unwrap();
    assert!(active);
    crate::objc::release(env,object);
}

#[test]
fn sjlj_single_typed_catch_rejects_other_sites_and_truncated_tables() {
    let t = [255,155,13,3,4,0,0,1,1,1,0,0,32,0,0,0];
    assert_eq!(local_catch(&t,0x1000,2),Some(0x102c));
    for site in [0,1,3,u32::MAX] { assert_eq!(local_catch(&t,0x1000,site),None); }
    for n in 0..t.len() { assert_eq!(local_catch(&t[..n],0x1000,2),None); }
}

pub const FUNCTIONS: FunctionExports = &[
    export_c_func!(objc_exception_throw(_)),
    export_c_func!(objc_begin_catch(_)),
    export_c_func!(objc_end_catch()),
    export_c_func!(_Unwind_SjLj_Register(_)),
    export_c_func!(_Unwind_SjLj_Unregister(_)),
    export_c_func!(__cxa_atexit(_, _, _)),
    export_c_func!(__cxa_finalize(_)),
];
