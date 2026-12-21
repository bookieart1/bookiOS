/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! `ifaddrs.h` (interface addresses)

use crate::dyld::FunctionExports;
use crate::export_c_func;
use crate::libc::errno::{set_errno, EFAULT, ENOTSUP};
use crate::mem::MutPtr;
use crate::Environment;

// TODO: struct definition
#[allow(non_camel_case_types)]
struct ifaddrs {}

fn getifaddrs(env: &mut Environment, ifap: MutPtr<MutPtr<ifaddrs>>) -> i32 {
    // No guest network interfaces are exposed. Do not enumerate host
    // interfaces. Leave a safely traversable empty list on error, even
    // for clients which log errno and then inspect the output anyway.
    if ifap.is_null() {
        set_errno(env, EFAULT);
    } else {
        env.mem.write(ifap, MutPtr::<ifaddrs>::null());
        set_errno(env, ENOTSUP);
    }
    -1
}

fn freeifaddrs(_env: &mut Environment, _ifp: MutPtr<ifaddrs>) {
    // TODO
}

pub const FUNCTIONS: FunctionExports = &[
    export_c_func!(getifaddrs(_)),
    export_c_func!(freeifaddrs(_)),
];

#[test]
fn phase28_no_interfaces_replaces_stale_output_and_sets_errno() {
    use crate::libc::errno::get_errno;
    let env = &mut Environment::new_fake_for_test_with_thread();
    let p = env.mem.alloc_and_write(u32::MAX).cast::<MutPtr<ifaddrs>>();
    for _ in 0..2 {
        assert_eq!(getifaddrs(env, p), -1);
        assert_eq!(get_errno(env), ENOTSUP);
        let head = env.mem.read(p);
        assert!(head.is_null());
        freeifaddrs(env, head);
    }
    assert_eq!(getifaddrs(env, MutPtr::null()), -1);
    assert_eq!(get_errno(env), EFAULT);
    env.mem.free(p.cast_void());
}
