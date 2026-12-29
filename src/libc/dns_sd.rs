/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! DNS Service Discovery (`dns_sd.h`)

use crate::dyld::FunctionExports;
use crate::export_c_func;
use crate::mem::{ConstPtr, ConstVoidPtr, MutVoidPtr};
use crate::Environment;

type DNSServiceErrorType = i32;
#[allow(non_upper_case_globals)]
const kDNSServiceErr_Unsupported: DNSServiceErrorType = -65544;

#[allow(clippy::too_many_arguments)]
fn DNSServiceBrowse(
    _env: &mut Environment,
    _sdRef: MutVoidPtr,
    _flags: u32,
    _interfaceIndex: u32,
    _regtype: ConstPtr<u8>,
    _domain: ConstPtr<u8>,
    _callBack: ConstVoidPtr,
    _context: MutVoidPtr,
) -> DNSServiceErrorType {
    // TODO: implement
    kDNSServiceErr_Unsupported
}

fn DNSServiceRefSockFD(_env: &mut Environment, _sdRef: MutVoidPtr) -> DNSServiceErrorType {
    // TODO: implement
    kDNSServiceErr_Unsupported
}

// This offline backend never creates a service reference. Callers may
// still clean up after a failed browse. Never free a caller-owned pointer.
fn DNSServiceRefDeallocate(_env: &mut Environment, _reference: MutVoidPtr) {}

#[test]
fn phase30_offline_browse_cleanup_does_not_free_guest_storage() {
    use crate::mem::Ptr;
    let env = &mut Environment::new_fake_for_test_with_thread();
    let storage = env.mem.alloc(4);
    env.mem.write(storage.cast(), 123_u32);
    let result = DNSServiceBrowse(env, storage, 0, 0, Ptr::null(), Ptr::null(), Ptr::null(), Ptr::null());
    assert_eq!(result, kDNSServiceErr_Unsupported);
    DNSServiceRefDeallocate(env, Ptr::null());
    DNSServiceRefDeallocate(env, storage);
    assert_eq!(env.mem.read(storage.cast::<u32>()), 123);
    env.mem.free(storage);
}

pub const FUNCTIONS: FunctionExports = &[
    export_c_func!(DNSServiceRefDeallocate(_)),
    export_c_func!(DNSServiceBrowse(_, _, _, _, _, _, _)),
    export_c_func!(DNSServiceRefSockFD(_)),
];
