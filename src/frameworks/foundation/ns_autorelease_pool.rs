/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! `NSAutoreleasePool`.

use crate::cpu::Cpu;
use crate::objc::{id, msg, objc_classes, release, ClassExports, HostObject, NSZonePtr};
use crate::{Environment, ThreadId};
use std::num::NonZeroU32;

#[derive(Default)]
pub struct ThreadLocalState {
    pool_stack: Option<Vec<id>>,
}
impl ThreadLocalState {
    fn get(env: &mut Environment) -> &mut Self {
        &mut env.get_tl_framework_state().foundation.ns_autorelease_pool
    }
}

struct NSAutoreleasePoolHostObject {
    original_thread: ThreadId,
    /// This is allowed to contain duplicates, which get released several times!
    objects: Vec<id>,
}
impl HostObject for NSAutoreleasePoolHostObject {}

pub const CLASSES: ClassExports = objc_classes! {

(env, this, _cmd);

@implementation NSAutoreleasePool: NSObject

+ (id)allocWithZone:(NSZonePtr)_zone {
    let host_object = Box::new(NSAutoreleasePoolHostObject {
        original_thread: env.current_thread,
        objects: Vec::new(),
    });
    env.objc.alloc_object(this, host_object, &mut env.mem)
}

+ (())addObject:(id)obj {
    let current_thread = env.current_thread;
    if let Some(current_pool) = ThreadLocalState::get(env)
        .pool_stack
        .as_ref()
        .and_then(|pool_stack| pool_stack.last().copied())
    {
        msg![env; current_pool addObject:obj]
    } else {
        log_dbg!(
            "Warning: no active NSAutoreleasePool, leaking {:?}, current thread {}",
            obj,
            current_thread
        );
    }
}

- (id)init {
    let current_thread = env.current_thread;
    let pool_stack = ThreadLocalState::get(env).pool_stack.get_or_insert_default();
    pool_stack.push(this);
    log_dbg!("New pool: {:?}, current thread {}", this, current_thread);
    this
}

- (())addObject:(id)obj {
    env.diagnostic_autorelease_pool_enqueue(this, obj);
    env.objc.borrow_mut::<NSAutoreleasePoolHostObject>(this).objects.push(obj);
}

- (id)retain {
    // TODO: throw proper exception?
    panic!("NSAutoreleasePool can't be retained!");
}
- (id)autorelease {
    // TODO: throw proper exception?
    panic!("NSAutoreleasePool can't be autoreleased!");
}

- (())drain {
    msg![env; this release]
}

- (())dealloc {
    let current_thread = env.current_thread;
    log_dbg!(
        "Draining pool: {:?}, current thread {}",
        this,
        current_thread
    );
    let host_obj: &mut NSAutoreleasePoolHostObject = env.objc.borrow_mut(this);
    // It's unclear what should happen when draining a pool on the wrong thread,
    // but we prefer to be conservative here
    assert_eq!(host_obj.original_thread, current_thread);
    let pool_stack = ThreadLocalState::get(env).pool_stack.as_mut().unwrap();
    // NSAutoReleasePool seems to keep popping until reaches the appropriate
    // pool object. If there are pools that are "above" it in the stack, it
    // deallocates them as well.
    let Some((index, _)) = pool_stack
        .iter()
        .enumerate()
        .rev()
        .find(|(_, pool)| **pool == this)
    else {
        panic!(
            "Bad [{:?} (NSAutoReleasePool) release] on thread {}!",
            this, env.current_thread
        )
    };
    let to_drop: Vec<id> = pool_stack.drain(index..).collect();
    log_dbg!("Dropping pools {:?}", to_drop);
    for pool in to_drop.into_iter().rev() {
        if pool != this {
            // It's a bit ugly, but we cannot call a release on those other
            // pools as we already drained the shared pool stacks.
            // So we manually decrement and dealloc instead.
            // TODO: refactor this
            assert_eq!(env.objc.get_refcount(pool), NonZeroU32::new(1).unwrap());
            let regs = env.cpu.regs();
            let (pc, lr) = (regs[Cpu::PC], regs[Cpu::LR]);
            _ = env
                .objc
                .decrement_refcount(pool, env.current_thread, pc, lr);
        }
        let host_obj: &mut NSAutoreleasePoolHostObject = env.objc.borrow_mut(pool);
        let objects = std::mem::take(&mut host_obj.objects);
        crate::objc::objc_removeAssociatedObjects(env, pool);
        env.objc.dealloc_object(pool, &mut env.mem);
        for object in objects {
            env.diagnostic_autorelease_pool_release(pool, object);
            release(env, object);
        }
    }
}

@end

};

#[cfg(windows)]
pub(crate) fn trace_snapshot(env: &mut Environment, array: id) {
    let stack = ThreadLocalState::get(env).pool_stack.clone();
    echo!("snapshot32 {array:?} thread={} stack={stack:?}", env.current_thread);
}

#[cfg(test)]
pub(crate) fn phase1_depth(env: &mut Environment)->usize {
    ThreadLocalState::get(env).pool_stack.as_ref().map_or(0,Vec::len)
}

/// UIKit creates a temporary launch scope that guest code cannot see.
/// A director may leave its own pool active until its first animation tick.
/// Move only the synthetic scope to the top before draining it.
pub(crate) fn drain_launch_scope(env: &mut Environment, pool: id) {
    #[cfg(windows)]
    if env.options.display_trace && crate::phase1::automated() {
        echo!("snapshot32 draining launch {pool:?}");
    }
    let pools = ThreadLocalState::get(env).pool_stack.as_mut().unwrap();
    let index = pools.iter().rposition(|p| *p == pool).unwrap();
    pools[index..].rotate_left(1);
    release(env, pool);
}

#[cfg(test)]
#[test]
fn phase28_launch_preserves_guest_pools_but_explicit_drain_pops_children() {
    use crate::objc::msg_class;
    let env = &mut Environment::new_fake_for_test_with_thread();
    let root: id = msg_class![env; NSAutoreleasePool new];
    let launch: id = msg_class![env; NSAutoreleasePool new];
    let guest: id = msg_class![env; NSAutoreleasePool new];
    let child: id = msg_class![env; NSAutoreleasePool new];
    drain_launch_scope(env, launch);
    assert_eq!(ThreadLocalState::get(env).pool_stack.as_deref(), Some(&[root, guest, child][..]));
    release(env, guest);
    assert_eq!(phase1_depth(env), 1);
    release(env, root);
    assert_eq!(phase1_depth(env), 0);
}
