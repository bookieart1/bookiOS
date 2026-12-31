/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! `semaphore.h`

use crate::dyld::{export_c_func, FunctionExports};
use crate::libc::errno::set_errno;
use crate::libc::posix_io::stat::mode_t;
use crate::libc::posix_io::{O_CREAT, O_EXCL};
use crate::mem::{ConstPtr, MutPtr};
use crate::{Environment, ThreadId};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use super::errno::{EAGAIN, EEXIST, EINVAL, ENOENT};

// SEM_FAILED is defined as -1 while having a type of sem_t *
pub const SEM_FAILED: MutPtr<sem_t> = MutPtr::from_bits(u32::MAX);

#[derive(Default)]
pub struct State {
    named_semaphores: HashMap<String, Rc<RefCell<SemaphoreHostObject>>>,
    pub open_semaphores: HashMap<MutPtr<sem_t>, Rc<RefCell<SemaphoreHostObject>>>,
}
impl State {
    fn get(env: &Environment) -> &Self {
        &env.libc_state.semaphore
    }
    fn get_mut(env: &mut Environment) -> &mut Self {
        &mut env.libc_state.semaphore
    }
}

#[allow(non_camel_case_types)]
pub type sem_t = i32;

pub struct SemaphoreHostObject {
    pub value: i32,
    pub waiting: HashSet<ThreadId>,
    guest_sem: Option<MutPtr<sem_t>>,
    named: bool,
    opens: usize,
}

pub fn sem_init(env: &mut Environment, sem: MutPtr<sem_t>, pshared: i32, value: u32) -> i32 {
    // TODO: handle errno properly
    set_errno(env, 0);

    assert!(pshared == 0);

    let state = State::get_mut(env);
    if state.open_semaphores.contains_key(&sem) {
        return 0;
    }
    let host_sem_rc = Rc::new(RefCell::new(SemaphoreHostObject {
        value: value as i32,
        waiting: HashSet::new(),
        guest_sem: Some(sem),
        named: false,
        opens: 1,
    }));

    state.open_semaphores.insert(sem, host_sem_rc);
    0
}

pub fn sem_destroy(env: &mut Environment, sem: MutPtr<sem_t>) -> i32 {
    let state = State::get_mut(env);
    let sem = state.open_semaphores.remove(&sem);
    if let Some(sem) = sem {
        assert!(!sem.borrow().named);
        // Don't free, it's not our resposibility to.
        0
    } else {
        // No semaphores at that pointer.
        EINVAL
    }
}

pub fn sem_open(
    env: &mut Environment,
    name: ConstPtr<u8>,
    oflag: i32,
    _mode: mode_t,
    value: u32,
) -> MutPtr<sem_t> {
    // TODO: handle errno properly
    set_errno(env, 0);

    let sem_name = env.mem.cstr_at_utf8(name).unwrap();
    let sem_name_str = sem_name.to_string();
    let host_sem_rc =
        if let Some(existing_host_sem_rc) = State::get(env).named_semaphores.get(sem_name).cloned() {
            if (oflag & (O_CREAT | O_EXCL)) == (O_CREAT | O_EXCL) {
                set_errno(env, EEXIST);
                return SEM_FAILED;
            }
            let mut existing_host_sem = existing_host_sem_rc.borrow_mut();
            if let Some(existing_sem) = existing_host_sem.guest_sem {
                existing_host_sem.opens += 1;
                if env.options.display_trace && existing_host_sem.opens == 2 {
                    log!("Named semaphore reopened with an active handle");
                }
                return existing_sem;
            }
            existing_host_sem_rc.clone()
        } else {
            if (oflag & O_CREAT) == 0 {
                set_errno(env, ENOENT);
                return SEM_FAILED;
            }
            let host_sem_rc = Rc::new(RefCell::new(SemaphoreHostObject {
                value: value as i32,
                waiting: HashSet::new(),
                guest_sem: None,
                named: true,
                opens: 0,
            }));
            State::get_mut(env)
                .named_semaphores
                .insert(sem_name_str, Rc::clone(&host_sem_rc));
            host_sem_rc
        };

    let sem = env.mem.alloc_and_write(0);
    (*host_sem_rc).borrow_mut().guest_sem = Some(sem);
    host_sem_rc.borrow_mut().opens = 1;
    State::get_mut(env).open_semaphores.insert(sem, host_sem_rc);

    sem
}

pub fn sem_post(env: &mut Environment, sem: MutPtr<sem_t>) -> i32 {
    // TODO: handle errno properly
    set_errno(env, 0);

    env.sem_increment(sem);
    0 // success
}

pub fn sem_wait(env: &mut Environment, sem: MutPtr<sem_t>) -> i32 {
    // TODO: handle errno properly
    set_errno(env, 0);

    env.sem_decrement(sem, true);
    0 // success
}

fn sem_getvalue(env: &mut Environment, sem: MutPtr<sem_t>, value: MutPtr<i32>) -> i32 {
    if value.is_null() {
        set_errno(env, EINVAL);
        return -1;
    }
    let Some(host_sem) = State::get(env).open_semaphores.get(&sem) else {
        set_errno(env, EINVAL);
        return -1;
    };
    let current = host_sem.borrow().value.max(0);
    env.mem.write(value, current);
    set_errno(env, 0);
    0
}

fn sem_trywait(env: &mut Environment, sem: MutPtr<sem_t>) -> i32 {
    // TODO: handle errno properly
    set_errno(env, 0);

    if env.sem_decrement(sem, false) {
        0 // success
    } else {
        set_errno(env, EAGAIN);
        -1
    }
}

pub fn sem_close(env: &mut Environment, sem: MutPtr<sem_t>) -> i32 {
    // TODO: handle errno properly
    set_errno(env, 0);

    let Some(host_sem_rc) = State::get(env).open_semaphores.get(&sem).cloned() else {
        set_errno(env, EINVAL);
        return -1;
    };
    let mut host_sem = (*host_sem_rc).borrow_mut();
    if !host_sem.named {
        set_errno(env, EINVAL);
        return -1;
    }
    host_sem.opens -= 1;
    if host_sem.opens != 0 { return 0; }
    State::get_mut(env).open_semaphores.remove(&sem);
    env.mem.free(host_sem.guest_sem.unwrap().cast());
    host_sem.guest_sem = None;
    0 // success
}

pub fn sem_unlink(env: &mut Environment, name: ConstPtr<u8>) -> i32 {
    // TODO: handle errno properly
    set_errno(env, 0);

    let sem_name = env.mem.cstr_at_utf8(name).unwrap();
    if env.libc_state.semaphore.named_semaphores.remove(sem_name).is_none() {
        set_errno(env, ENOENT);
        return -1;
    }
    0 // success
}

/// Shortcut for host code to make an unnamed semaphore. Destroy with
/// host_destroy_semaphore, not sem_destroy
pub fn host_create_semaphore(env: &mut Environment, value: u32) -> MutPtr<sem_t> {
    let sem: MutPtr<sem_t> = env.mem.alloc_and_write(0);
    sem_init(env, sem, 0, value);
    sem
}
pub fn host_destroy_semaphore(env: &mut Environment, sem: MutPtr<sem_t>) {
    sem_destroy(env, sem);
    env.mem.free(sem.cast());
}

pub const FUNCTIONS: FunctionExports = &[
    export_c_func!(sem_init(_, _, _)),
    export_c_func!(sem_destroy(_)),
    export_c_func!(sem_open(_, _, _, _)),
    export_c_func!(sem_post(_)),
    export_c_func!(sem_wait(_)),
    export_c_func!(sem_getvalue(_, _)),
    export_c_func!(sem_trywait(_)),
    export_c_func!(sem_close(_)),
    export_c_func!(sem_unlink(_)),
];

#[cfg(test)]
mod development_255_tests {
    use super::*;

    #[test]
    fn named_reopen_preserves_count_and_unlink_preserves_live_handles() {
        let env = &mut Environment::new_fake_for_test();
        let name = env.mem.alloc_and_write_cstr(b"/sync").cast_const();
        assert_eq!(sem_open(env, name, 0, 0, 0), SEM_FAILED);
        assert_eq!(crate::libc::errno::get_errno(env), ENOENT);
        let a = sem_open(env, name, O_CREAT, 0, 1);
        assert_ne!(a, SEM_FAILED);
        assert_eq!(sem_open(env, name, O_CREAT | O_EXCL, 0, 2), SEM_FAILED);
        assert_eq!(crate::libc::errno::get_errno(env), EEXIST);
        let b = sem_open(env, name, O_CREAT, 0, 3);
        assert_eq!(a, b);
        assert_eq!(sem_trywait(env, a), 0);
        assert_eq!(sem_close(env, a), 0);
        assert_eq!(sem_trywait(env, b), -1);
        assert_eq!(crate::libc::errno::get_errno(env), EAGAIN);
        assert_eq!(sem_unlink(env, name), 0);
        let c = sem_open(env, name, O_CREAT | O_EXCL, 0, 1);
        assert_ne!(b, c);
        assert_eq!(sem_trywait(env, c), 0);
        assert_eq!(sem_post(env, b), 0);
        assert_eq!(sem_trywait(env, c), -1);
        assert_eq!(sem_close(env, b), 0);
        assert_eq!(sem_close(env, c), 0);
        let d = sem_open(env, name, 0, 0, 0);
        assert_ne!(d, SEM_FAILED);
        assert_eq!(sem_trywait(env, d), -1);
        assert_eq!(sem_close(env, d), 0);
        assert_eq!(sem_unlink(env, name), 0);
    }

    #[test]
    fn development_255_semaphore_value_query_is_exported() {
        assert!(FUNCTIONS.iter().any(|(name, _)| *name == "_sem_getvalue"));
    }

    #[test]
    fn development_255_semaphore_value_query_tracks_wait_and_post() {
        let mut env = Environment::new_fake_for_test();
        let sem: MutPtr<sem_t> = env.mem.alloc_and_write(0);
        let value: MutPtr<i32> = env.mem.alloc_and_write(-1);
        assert_eq!(sem_init(&mut env, sem, 0, 2), 0);
        assert_eq!(sem_getvalue(&mut env, sem, value), 0);
        assert_eq!(env.mem.read(value), 2);

        assert_eq!(sem_trywait(&mut env, sem), 0);
        assert_eq!(sem_getvalue(&mut env, sem, value), 0);
        assert_eq!(env.mem.read(value), 1);
        assert_eq!(sem_post(&mut env, sem), 0);
        assert_eq!(sem_getvalue(&mut env, sem, value), 0);
        assert_eq!(env.mem.read(value), 2);

        assert_eq!(sem_getvalue(&mut env, MutPtr::null(), value), -1);
        assert_eq!(crate::libc::errno::get_errno(&mut env), EINVAL);
        assert_eq!(sem_getvalue(&mut env, sem, MutPtr::null()), -1);
        assert_eq!(crate::libc::errno::get_errno(&mut env), EINVAL);
    }
}
