/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! `mach_time.h`

use crate::dyld::{export_c_func, FunctionExports};
use crate::mem::{MutPtr, SafeRead};
use crate::Environment;
use std::time::Instant;

#[repr(C, packed)]
struct struct_mach_timebase_info {
    numerator: u32,
    denominator: u32,
}
unsafe impl SafeRead for struct_mach_timebase_info {}

#[allow(non_camel_case_types)]
type kern_return_t = i32;
const KERN_SUCCESS: kern_return_t = 0;

fn mach_timebase_info(
    env: &mut Environment,
    info: MutPtr<struct_mach_timebase_info>,
) -> kern_return_t {
    env.mem.write(
        info,
        struct_mach_timebase_info {
            numerator: 1,
            denominator: 1,
        },
    );
    KERN_SUCCESS
}

/// The result of this function, multiplied by the constant from
/// [mach_timebase_info], should be the absolute time in nanoseconds.
/// The absolute time is a monotonic clock with an arbitrary starting point.
pub fn mach_absolute_time(env: &mut Environment) -> u64 {
    let now = Instant::now();
    now.duration_since(env.startup_time)
        .as_nanos()
        .try_into()
        .unwrap()
}

fn mach_wait_until(env: &mut Environment, deadline: u64) -> kern_return_t {
    // Same 1:1 nanoseconds and origin as mach_absolute_time. Yield only
    // this guest thread. A deadline in the past requires no context switch.
    let remaining = deadline.saturating_sub(mach_absolute_time(env));
    if remaining != 0 {
        env.sleep(std::time::Duration::from_nanos(remaining));
    }
    KERN_SUCCESS
}

#[test]
fn expired_deadline_returns_without_scheduling() {
    let env = &mut Environment::new_fake_for_test();
    assert_eq!(mach_wait_until(env, 0), KERN_SUCCESS);
}

pub const FUNCTIONS: FunctionExports = &[
    export_c_func!(mach_wait_until(_)),
    export_c_func!(mach_timebase_info(_)),
    export_c_func!(mach_absolute_time()),
];
