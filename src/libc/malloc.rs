/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! `malloc.h` memory management zones

use std::collections::HashMap;

use crate::dyld::FunctionExports;
use crate::environment::Environment;
use crate::export_c_func;
use crate::libc::string::strdup;
use crate::mem::{
    ConstPtr, ConstVoidPtr, GuestUSize, HeapAllocator, Mem, MutPtr, MutVoidPtr, Ptr, SafeRead,
};

#[derive(Default)]
pub struct State {
    default_zone: Option<MutPtr<malloc_zone_t>>,
    zone_to_heap: HashMap<MutPtr<malloc_zone_t>, HeapAllocator>,
}

#[repr(C, packed)]
#[allow(non_camel_case_types)]
pub struct malloc_zone_t {
    reserved1: MutVoidPtr,
    reserved2: MutVoidPtr,
    size: MutVoidPtr,
    malloc: MutVoidPtr,
    calloc: MutVoidPtr,
    valloc: MutVoidPtr,
    free: MutVoidPtr,
    realloc: MutVoidPtr,
    destroy: MutVoidPtr,
    zone_name: ConstPtr<u8>,
    batch_malloc: MutVoidPtr,
    batch_free: MutVoidPtr,
    introspect: MutVoidPtr,
    version: u32,
    memalign: MutVoidPtr,
}
unsafe impl SafeRead for malloc_zone_t {}

#[repr(C, packed)]
#[allow(non_camel_case_types)]
struct malloc_statistics_t {
    blocks_in_use: u32,
    size_in_use: GuestUSize,
    max_size_in_use: GuestUSize,
    size_allocated: GuestUSize,
}
unsafe impl SafeRead for malloc_statistics_t {}

impl malloc_zone_t {
    pub fn new(env: &mut Environment) -> malloc_zone_t {
        malloc_zone_t {
            reserved1: Ptr::null(),
            reserved2: Ptr::null(),
            size: env
                .dyld
                .create_function_address(&mut env.mem, &mut env.cpu, "malloc_zone_size")
                .unwrap(),
            malloc: env
                .dyld
                .create_function_address(&mut env.mem, &mut env.cpu, "malloc_zone_malloc")
                .unwrap(),
            calloc: Ptr::null(),
            valloc: Ptr::null(),
            free: env
                .dyld
                .create_function_address(&mut env.mem, &mut env.cpu, "malloc_zone_free")
                .unwrap(),
            realloc: env
                .dyld
                .create_function_address(&mut env.mem, &mut env.cpu, "malloc_zone_realloc")
                .unwrap(),
            destroy: env
                .dyld
                .create_function_address(&mut env.mem, &mut env.cpu, "malloc_destroy_zone")
                .unwrap(),
            zone_name: Ptr::null(),
            batch_malloc: Ptr::null(),
            batch_free: Ptr::null(),
            introspect: Ptr::null(),
            version: 0,
            memalign: Ptr::null(),
        }
    }
}

fn malloc_default_zone(env: &mut Environment) -> MutPtr<malloc_zone_t> {
    if env.libc_state.malloc.default_zone.is_none() {
        let zone_data = malloc_zone_t::new(env);
        let zone = env.mem.alloc_and_write(zone_data);
        env.libc_state.malloc.default_zone = Some(zone);
    }

    env.libc_state.malloc.default_zone.unwrap()
}

fn malloc_create_zone(
    env: &mut Environment,
    start_size: GuestUSize,
    flags: u32,
) -> MutPtr<malloc_zone_t> {
    assert_eq!(flags, 0);
    let zone_data = malloc_zone_t::new(env);
    let zone = env.mem.alloc_and_write(zone_data);
    let heap = env.mem.create_heap(start_size);
    assert!(env
        .libc_state
        .malloc
        .zone_to_heap
        .insert(zone, heap)
        .is_none());
    zone
}

fn malloc_destroy_zone(env: &mut Environment, zone: MutPtr<malloc_zone_t>) {
    if zone == malloc_default_zone(env) {
        panic!("Attempted to destroy default zone");
    } else {
        let heap = env
            .libc_state
            .malloc
            .zone_to_heap
            .remove(&zone)
            .unwrap_or_else(|| panic!("Zone {zone:?} does not map to an allocator"));
        env.mem.destroy_heap(heap);
        let zone_name = env.mem.read(zone).zone_name;
        if !zone_name.is_null() {
            env.mem.free(zone_name.cast_mut().cast());
        }
        env.mem.free(zone.cast());
    }
}

fn malloc_zone_free(env: &mut Environment, zone: MutPtr<malloc_zone_t>, ptr: MutVoidPtr) {
    if ptr.is_null() {
        return;
    }
    // Match free(): Objective-C objects allocated by this runtime must leave
    // the host-object table before their guest allocation becomes reusable.
    // Otherwise a valid allocator reuse becomes an emulator-side object-table
    // collision. Objective-C allocations always use the default object heap;
    // dealloc_object performs that corresponding free itself.
    if env.objc.get_host_object(ptr.cast()).is_some() {
        log!(
            "App attempted to call malloc_zone_free({:?}) on an object, calling dealloc_object() instead!",
            ptr
        );
        env.objc.dealloc_object(ptr.cast(), &mut env.mem);
        return;
    }
    with_zone(env, zone, |mem, heap| mem.free_in_heap(heap, ptr))
}

fn malloc_zone_malloc(
    env: &mut Environment,
    zone: MutPtr<malloc_zone_t>,
    size: GuestUSize,
) -> MutVoidPtr {
    with_zone(env, zone, |mem, heap| mem.alloc_in_heap(heap, size))
}

// Foundation's historical zone entry points are ABI-compatible aliases of
// the Darwin malloc-zone surface. They must expose the same stable default
// zone identity and allocate from the zone supplied by the caller.
#[allow(non_snake_case)]
pub(crate) fn NSDefaultMallocZone(env: &mut Environment) -> MutPtr<malloc_zone_t> {
    malloc_default_zone(env)
}

#[allow(non_snake_case)]
fn NSZoneCalloc(env: &mut Environment, zone: MutPtr<malloc_zone_t>,
                count: GuestUSize, size: GuestUSize) -> MutVoidPtr {
    let Some(bytes) = count.checked_mul(size) else { return Ptr::null() };
    let zone = if zone.is_null() { malloc_default_zone(env) } else { zone };
    let ptr = malloc_zone_malloc(env, zone, bytes.max(1));
    if !ptr.is_null() { env.mem.bytes_at_mut(ptr.cast(), bytes).fill(0); }
    ptr
}

#[allow(non_snake_case)]
fn NSZoneFree(env: &mut Environment, zone: MutPtr<malloc_zone_t>, ptr: MutVoidPtr) {
    if ptr.is_null() { return; }
    let zone = if zone.is_null() { malloc_default_zone(env) } else { zone };
    malloc_zone_free(env, zone, ptr);
}

#[allow(non_snake_case)]
fn NSZoneMalloc(
    env: &mut Environment,
    zone: MutPtr<malloc_zone_t>,
    size: GuestUSize,
) -> MutVoidPtr {
    malloc_zone_malloc(env, zone, size)
}

fn malloc_zone_realloc(
    env: &mut Environment,
    zone: MutPtr<malloc_zone_t>,
    ptr: MutVoidPtr,
    size: GuestUSize,
) -> MutVoidPtr {
    with_zone(env, zone, |mem, heap| mem.realloc_in_heap(heap, ptr, size))
}

// Global size queries search registered zones. Queries are non-mutating
// and return zero on a miss. Keep realloc and free strict about ownership.
pub(super) fn registered_size(env: &Environment, ptr: ConstVoidPtr) -> GuestUSize {
    let address = ptr.to_bits();
    env.mem.live_heap_size(address)
        .or_else(|| env.libc_state.malloc.zone_to_heap.values()
            .find_map(|heap| heap.live_size(address)))
        .unwrap_or(0)
}

fn malloc_zone_size(
    env: &mut Environment,
    zone: MutPtr<malloc_zone_t>,
    ptr: ConstVoidPtr,
) -> GuestUSize {
    with_zone(env, zone, |mem, heap| match heap {
        Some(heap) => heap.live_size(ptr.to_bits()),
        None => mem.live_heap_size(ptr.to_bits()),
    }.unwrap_or(0))
}

fn malloc_zone_statistics(
    env: &mut Environment,
    _zone: MutPtr<malloc_zone_t>,
    statistics: MutPtr<malloc_statistics_t>,
) {
    if statistics.is_null() {
        return;
    }
    // The allocator does not expose aggregate accounting yet. Returning a
    // fully initialized, conservative snapshot is sufficient for callers that
    // use this API for diagnostics and avoids leaking uninitialized data.
    env.mem.write(
        statistics,
        malloc_statistics_t {
            blocks_in_use: 0,
            size_in_use: 0,
            max_size_in_use: 0,
            size_allocated: 0,
        },
    );
}

/// Not a part of the API. However as such a function needs to be accessible in
/// the zone struct, it has to be exported.
fn malloc_set_zone_name(env: &mut Environment, zone: MutPtr<malloc_zone_t>, name: ConstPtr<u8>) {
    let name = strdup(env, name).cast_const();
    let mut zone_data = env.mem.read(zone);
    zone_data.zone_name = name;
    env.mem.write(zone, zone_data);
}

/// Call a function using the heap corresponding to `zone`. Zone helper
/// not a part of the API.
fn with_zone<R>(
    env: &mut Environment,
    zone: MutPtr<malloc_zone_t>,
    f: impl FnOnce(&mut Mem, Option<&mut HeapAllocator>) -> R,
) -> R {
    let default = malloc_default_zone(env);
    let heap = if zone == default {
        None
    } else {
        Some(
            env.libc_state
                .malloc
                .zone_to_heap
                .get_mut(&zone)
                .unwrap_or_else(|| panic!("Zone {zone:?} does not map to an allocator")),
        )
    };
    f(&mut env.mem, heap)
}

pub const FUNCTIONS: FunctionExports = &[
    export_c_func!(malloc_create_zone(_, _)),
    export_c_func!(malloc_default_zone()),
    export_c_func!(malloc_destroy_zone(_)),
    export_c_func!(malloc_zone_free(_, _)),
    export_c_func!(malloc_zone_malloc(_, _)),
    export_c_func!(malloc_zone_realloc(_, _, _)),
    export_c_func!(malloc_zone_size(_, _)),
    export_c_func!(malloc_zone_statistics(_, _)),
    export_c_func!(malloc_set_zone_name(_, _)),
    export_c_func!(NSDefaultMallocZone()),
    export_c_func!(NSZoneMalloc(_, _)),
    export_c_func!(NSZoneCalloc(_, _, _)),
    export_c_func!(NSZoneFree(_, _)),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phase28_zone_calloc_owns_zeroed_slots_and_handles_empty_sets() {
        let env = &mut Environment::new_fake_for_test();
        let custom = malloc_create_zone(env, 4096, 0);
        for zone in [Ptr::null(), NSDefaultMallocZone(env), custom] {
            let p = NSZoneCalloc(env, zone, 3, 4);
            assert_eq!(env.mem.bytes_at(p.cast_const().cast(),12), &[0;12]);
            NSZoneFree(env,zone,p);
            let empty = NSZoneCalloc(env, zone, 0, 4);
            assert!(!empty.is_null());
            NSZoneFree(env,zone,empty);
            assert!(NSZoneCalloc(env, zone, u32::MAX, 4).is_null());
            NSZoneFree(env,zone,Ptr::null());
        }
        malloc_destroy_zone(env,custom);
    }

    #[test]
    fn development_256_foundation_zone_aliases_share_identity_and_allocation() {
        let mut env = Environment::new_fake_for_test();
        let zone = NSDefaultMallocZone(&mut env);
        assert_eq!(zone, NSDefaultMallocZone(&mut env));
        assert_eq!(zone, malloc_default_zone(&mut env));

        let allocation = NSZoneMalloc(&mut env, zone, 13);
        assert!(!allocation.is_null());
        assert!(malloc_zone_size(&mut env, zone, allocation.cast_const()) >= 13);
        assert_eq!(allocation.to_bits() % 4, 0);
        malloc_zone_free(&mut env, zone, allocation);
    }
}
