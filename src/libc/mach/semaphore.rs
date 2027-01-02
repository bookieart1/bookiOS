/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! `mach/semaphore.h`
//!
//! Implemented as a wrapper around libc semaphore

#![allow(non_camel_case_types)]

use crate::dyld::FunctionExports;
use crate::environment::Environment;
use crate::export_c_func;
use crate::libc::mach::arm::task::task_t;
use crate::libc::mach::init::MACH_TASK_SELF;
use crate::libc::mach::thread_info::{kern_return_t, KERN_SUCCESS};
use crate::libc::semaphore::{sem_destroy, sem_init, sem_post, sem_t, sem_wait};
use crate::mem::MutPtr;

// Opaque type. Reusing sem_t for convenience
// TODO: `semaphore_t` should be `mach_port_t`
type semaphore = sem_t;
type semaphore_t = MutPtr<semaphore>;

fn semaphore_create(
    env: &mut Environment,
    task: task_t,
    semaphore: MutPtr<semaphore_t>,
    policy: i32,
    value: i32,
) -> kern_return_t {
    assert_eq!(task, MACH_TASK_SELF);
    assert_eq!(policy, 0);

    let open_semaphore: semaphore_t = env.mem.alloc_and_write(0);
    let res = sem_init(env, open_semaphore, 0, value.try_into().unwrap());
    assert_eq!(res, 0);

    env.mem.write(semaphore, open_semaphore);
    let result = KERN_SUCCESS;
    log_dbg!(
        "semaphore_create({:?}, {:?}, {:?}, {:?}) -> {:?}",
        task,
        semaphore,
        policy,
        value,
        result
    );
    result
}

fn semaphore_signal(env: &mut Environment, semaphore: semaphore_t) -> kern_return_t {
    assert_eq!(sem_post(env, semaphore), 0);
    let result = KERN_SUCCESS;
    log_dbg!("semaphore_signal({:?}) -> {:?}", semaphore, result);
    result
}

fn semaphore_wait(env: &mut Environment, semaphore: semaphore_t) -> kern_return_t {
    assert_eq!(sem_wait(env, semaphore), 0);
    let result = KERN_SUCCESS;
    log_dbg!("semaphore_wait({:?}) -> {:?}", semaphore, result);
    result
}

// mach_timespec_t is two adjacent 32-bit words on the guest ARM ABI.
// The interval is relative and zero requests a nonblocking acquisition.
fn semaphore_timedwait(env: &mut Environment, sem: semaphore_t, seconds: u32, nanos: i32) -> kern_return_t {
    use std::time::{Duration, Instant};
    const INVALID_ARGUMENT: i32 = 4;
    const INVALID_VALUE: i32 = 18;
    const TIMED_OUT: i32 = 49;
    let Some(handle) = env.libc_state.semaphore.open_semaphores.get(&sem).cloned() else {
        return INVALID_ARGUMENT;
    };
    if !(0..1_000_000_000).contains(&nanos) { return INVALID_VALUE; }
    if env.sem_decrement(sem, false) { return KERN_SUCCESS; }
    let interval = Duration::new(seconds.into(), nanos as u32);
    if interval.is_zero() { return TIMED_OUT; }
    let thread = env.current_thread;
    handle.borrow_mut().waiting.insert(thread);
    env.yield_thread(crate::environment::ThreadBlock::Semaphore(sem, Some(Instant::now() + interval)));
    let expired = handle.borrow_mut().waiting.remove(&thread);
    if expired { TIMED_OUT } else { KERN_SUCCESS }
}

fn semaphore_destroy(env: &mut Environment, task: task_t, semaphore: semaphore_t) -> kern_return_t {
    assert_eq!(task, MACH_TASK_SELF);

    sem_destroy(env, semaphore);
    env.mem.free(semaphore.cast());
    let result = KERN_SUCCESS;
    log_dbg!("semaphore_destroy({:?}) -> {:?}", semaphore, result);
    result
}

pub const FUNCTIONS: FunctionExports = &[
    export_c_func!(semaphore_create(_, _, _, _)),
    export_c_func!(semaphore_signal(_)),
    export_c_func!(semaphore_wait(_)),
    export_c_func!(semaphore_timedwait(_, _, _)),
    export_c_func!(semaphore_destroy(_, _)),
];
