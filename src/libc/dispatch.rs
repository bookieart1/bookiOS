/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! Minimal Grand Central Dispatch queue objects.

use crate::abi::{CallFromHost, GuestFunction};
use crate::dyld::{export_c_func, ConstantExports, FunctionExports, HostConstant};
use crate::environment::ThreadBlock;
use crate::mem::{ConstPtr, ConstVoidPtr, MutPtr, MutVoidPtr, SafeRead};
use crate::Environment;
use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

const QUEUE_MAGIC: u32 = 0x7175_6575;
const QUEUE_RETAIN_COUNT_OFFSET: u32 = 1;
const QUEUE_GLOBAL_OFFSET: u32 = 2;

#[derive(Default)]
pub struct State {
    groups: HashMap<MutVoidPtr, Group>,
    semaphores: HashMap<MutVoidPtr, Semaphore>,
    main_queue: MutVoidPtr,
    global_queues: HashMap<i32, MutVoidPtr>,
    copied_blocks: HashMap<u32, OwnedBlock>,
    synchronous_queue_stack: Vec<(usize, MutVoidPtr)>,
    draining: bool,
    workers: Vec<usize>,
    waking: usize,
    pending_work: VecDeque<Work>,
    busy_serial: std::collections::HashSet<MutVoidPtr>,
    delayed: Vec<(u64, Work)>,
    background_deadlines: Vec<(u64, Work)>,
    deadline_signal: MutVoidPtr,
}

struct OwnedBlock {
    copied: CopiedBlock,
    retain_count: u32,
}

/// The fixed header of a 32-bit Apple block literal. Captured variables, if
/// any, follow this header and are accessed by the block's invoke function.
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct BlockLiteral {
    _isa: MutVoidPtr,
    _flags: i32,
    _reserved: i32,
    pub(crate) invoke: GuestFunction,
    _descriptor: MutVoidPtr,
}
unsafe impl SafeRead for BlockLiteral {}

/// A guest block copied out of its caller's stack frame. Blocks used only
/// synchronously do not need this, but APIs such as NSBlockOperation own the
/// block after their factory method returns.
pub(crate) struct CopiedBlock {
    block: MutPtr<BlockLiteral>,
    dispose_helper: Option<GuestFunction>,
}

impl CopiedBlock {
    pub(crate) fn invoke_with_error(&self, env: &mut Environment, error: crate::objc::id) {
        let invoke = env.mem.read(self.block).invoke;
        assert_ne!(invoke.addr_without_thumb_bit(), 0);
        () = invoke.call_from_host(env, (self.block.cast_void(), error));
    }

    pub(crate) fn block(&self) -> MutPtr<BlockLiteral> {
        self.block
    }
}

/// Copy a 32-bit Apple block literal, including its captured payload, and run
/// the compiler-emitted copy helper when the block has one. This is the subset
/// of Block_copy required by framework objects that genuinely own a block; it
/// deliberately does not expose a guest _Block_copy symbol yet.
pub(crate) fn copy_block_for_later(
    env: &mut Environment,
    block: MutPtr<BlockLiteral>,
) -> CopiedBlock {
    const BLOCK_HAS_COPY_DISPOSE: i32 = 1 << 25;

    assert!(!block.is_null());
    let literal = env.mem.read(block);
    assert!(!literal._descriptor.is_null());
    let descriptor = literal._descriptor.cast::<u32>();
    // The first two descriptor words are reserved and the total literal size.
    let size = env.mem.read(descriptor + 1);
    assert!(
        size >= std::mem::size_of::<BlockLiteral>() as u32,
        "Invalid guest block size {size}"
    );
    let bytes = env.mem.bytes_at(block.cast_const().cast(), size).to_vec();
    let copied = env.mem.alloc(size).cast::<BlockLiteral>();
    env.mem
        .bytes_at_mut(copied.cast::<u8>(), size)
        .copy_from_slice(&bytes);

    let dispose_helper = if literal._flags & BLOCK_HAS_COPY_DISPOSE != 0 {
        let copy_helper =
            GuestFunction::from_addr_with_thumb_bit(env.mem.read(descriptor + 2));
        let dispose_helper =
            GuestFunction::from_addr_with_thumb_bit(env.mem.read(descriptor + 3));
        assert_ne!(copy_helper.addr_without_thumb_bit(), 0);
        assert_ne!(dispose_helper.addr_without_thumb_bit(), 0);
        () = copy_helper.call_from_host(env, (copied.cast_void(), block.cast_void()));
        Some(dispose_helper)
    } else {
        None
    };

    CopiedBlock {
        block: copied,
        dispose_helper,
    }
}

pub(crate) fn dispose_copied_block(env: &mut Environment, copied: CopiedBlock) {
    if let Some(dispose_helper) = copied.dispose_helper {
        () = dispose_helper.call_from_host(env, (copied.block.cast_void(),));
    }
    env.mem.free(copied.block.cast_void());
}

fn block_kind(env: &Environment, block: MutPtr<BlockLiteral>) -> Option<usize> {
    let isa = env.mem.read(block)._isa;
    (0..3).find(|&index| env.objc.block_marker(index).to_bits() == isa.to_bits())
}

fn copy_objc_block(env: &mut Environment, block: MutPtr<BlockLiteral>) -> MutPtr<BlockLiteral> {
    match block_kind(env, block) {
        Some(0) => {
            let copied = copy_block_for_later(env, block);
            let result = copied.block();
            let mut literal = env.mem.read(result);
            literal._isa = env.objc.block_marker(2).cast();
            env.mem.write(result, literal);
            env.libc_state.dispatch.copied_blocks.insert(
                result.to_bits(),
                OwnedBlock {
                    copied,
                    retain_count: 1,
                },
            );
            result
        }
        Some(1) => block,
        Some(2) => {
            let owned = env
                .libc_state
                .dispatch
                .copied_blocks
                .get_mut(&block.to_bits())
                .expect("malloc Block is not owned by the Block runtime");
            owned.retain_count = owned.retain_count.checked_add(1).unwrap();
            block
        }
        _ => panic!("Object is not a recognized legacy Block"),
    }
}

fn release_objc_block(env: &mut Environment, block: MutPtr<BlockLiteral>) {
    if block_kind(env, block) != Some(2) {
        return;
    }
    let bits = block.to_bits();
    let should_dispose = {
        let owned = env
            .libc_state
            .dispatch
            .copied_blocks
            .get_mut(&bits)
            .expect("malloc Block is not owned by the Block runtime");
        assert_ne!(owned.retain_count, 0);
        owned.retain_count -= 1;
        owned.retain_count == 0
    };
    if should_dispose {
        let owned = env.libc_state.dispatch.copied_blocks.remove(&bits).unwrap();
        dispose_copied_block(env, owned.copied);
    }
}

/// Handle the NSObject-compatible surface implemented by legacy Blocks.
/// Returns whether the selector was handled and whether it returned an object.
pub(crate) fn try_objc_block_message(
    env: &mut Environment,
    receiver: MutPtr<BlockLiteral>,
    selector: &str,
) -> Option<bool> {
    block_kind(env, receiver)?;
    match selector {
        "copy" | "copyWithZone:" => {
            let copied = copy_objc_block(env, receiver);
            env.cpu.regs_mut()[0] = copied.to_bits();
            env.cpu.regs_mut()[1] = 0;
            Some(true)
        }
        "retain" => {
            if block_kind(env, receiver) == Some(2) {
                let _ = copy_objc_block(env, receiver);
            }
            env.cpu.regs_mut()[0] = receiver.to_bits();
            env.cpu.regs_mut()[1] = 0;
            Some(true)
        }
        "release" => {
            release_objc_block(env, receiver);
            env.cpu.regs_mut()[0..2].fill(0);
            Some(false)
        }
        "autorelease" => {
            // Blocks copied by framework owners are released by those owners.
            // Legacy stack/global Blocks do not gain lifetime from autorelease.
            env.cpu.regs_mut()[0] = receiver.to_bits();
            env.cpu.regs_mut()[1] = 0;
            Some(true)
        }
        _ => None,
    }
}

fn new_queue_object(env: &mut Environment, global: bool) -> MutVoidPtr {
    // Queue objects are opaque to callers. Scheduling is intentionally added
    // separately when a game demonstrates which dispatch operations it needs.
    let queue = env.mem.alloc(12).cast::<u32>();
    env.mem.write(queue, QUEUE_MAGIC);
    env.mem.write(queue + QUEUE_RETAIN_COUNT_OFFSET, 1);
    env.mem.write(queue + QUEUE_GLOBAL_OFFSET, u32::from(global));
    queue.cast()
}

pub(crate) fn get_main_queue(env: &mut Environment) -> MutVoidPtr {
    let existing = env.libc_state.dispatch.main_queue;
    if !existing.is_null() {
        return existing;
    }
    let queue = new_queue_object(env, true);
    env.libc_state.dispatch.main_queue = queue;
    queue
}

fn dispatch_queue_create(
    env: &mut Environment,
    label: ConstPtr<u8>,
    _attr: ConstVoidPtr,
) -> MutVoidPtr {
    if !label.is_null() {
        log_dbg!(
            "dispatch_queue_create('{}')",
            env.mem.cstr_at_utf8(label).unwrap_or("<invalid UTF-8>")
        );
    }
    new_queue_object(env, false)
}

#[derive(Default)]
struct Group {
    count: usize,
    waiters: Vec<MutVoidPtr>,
    notifications: Vec<Work>,
}

fn dispatch_group_create(env: &mut Environment) -> MutVoidPtr {
    let group = new_queue_object(env, false);
    env.libc_state.dispatch.groups.insert(group, Group::default());
    group
}

fn dispatch_group_enter(env: &mut Environment, group: MutVoidPtr) {
    dispatch_retain(env, group);
    let state = env.libc_state.dispatch.groups.get_mut(&group).unwrap();
    state.count = state.count.checked_add(1).unwrap();
}

fn dispatch_group_leave(env: &mut Environment, group: MutVoidPtr) {
    let state = env.libc_state.dispatch.groups.get_mut(&group).unwrap();
    state.count = state.count.checked_sub(1).expect("unbalanced dispatch_group_leave");
    if state.count == 0 {
        // Detach this generation before a notification can reuse the group.
        let batch = std::mem::take(state);
        for waiter in batch.waiters {
            dispatch_semaphore_signal(env, waiter);
        }
        for work in batch.notifications {
            submit(env, work);
        }
    }
    dispatch_release(env, group);
}

fn dispatch_group_wait(env: &mut Environment, group: MutVoidPtr, timeout: u64) -> i32 {
    if env.libc_state.dispatch.groups[&group].count == 0 {
        return 0;
    }
    if timeout == 0 {
        return 1;
    }
    dispatch_retain(env, group);
    let signal = dispatch_semaphore_create(env, 0);
    env.libc_state.dispatch.groups.get_mut(&group).unwrap().waiters.push(signal);
    let result = dispatch_semaphore_wait(env, signal, timeout);
    let state = env.libc_state.dispatch.groups.get_mut(&group).unwrap();
    state.waiters.retain(|&entry| entry != signal);
    dispatch_release(env, signal);
    dispatch_release(env, group);
    result
}

fn dispatch_group_notify(env: &mut Environment, group: MutVoidPtr, queue: MutVoidPtr, block: MutPtr<BlockLiteral>) {
    let work = copy_work(env, queue, block);
    let state = env.libc_state.dispatch.groups.get_mut(&group).unwrap();
    if state.count == 0 {
        submit(env, work);
    } else {
        state.notifications.push(work);
    }
}

fn dispatch_get_global_queue(
    env: &mut Environment,
    identifier: i32,
    flags: u32,
) -> MutVoidPtr {
    // iOS 4 exposed the four documented global priorities. The flags argument
    // was reserved and required to be zero.
    const DISPATCH_QUEUE_PRIORITY_HIGH: i32 = 2;
    const DISPATCH_QUEUE_PRIORITY_DEFAULT: i32 = 0;
    const DISPATCH_QUEUE_PRIORITY_LOW: i32 = -2;
    const DISPATCH_QUEUE_PRIORITY_BACKGROUND: i32 = i16::MIN as i32;

    if flags != 0
        || !matches!(
            identifier,
            DISPATCH_QUEUE_PRIORITY_HIGH
                | DISPATCH_QUEUE_PRIORITY_DEFAULT
                | DISPATCH_QUEUE_PRIORITY_LOW
                | DISPATCH_QUEUE_PRIORITY_BACKGROUND
        )
    {
        return MutVoidPtr::null();
    }
    if let Some(&queue) = env.libc_state.dispatch.global_queues.get(&identifier) {
        return queue;
    }
    let queue = new_queue_object(env, true);
    env.libc_state
        .dispatch
        .global_queues
        .insert(identifier, queue);
    queue
}

pub(crate) fn dispatch_retain(env: &mut Environment, object: MutVoidPtr) {
    if object.is_null() {
        return;
    }
    let queue = object.cast::<u32>();
    assert_eq!(env.mem.read(queue), QUEUE_MAGIC);
    if env.mem.read(queue + QUEUE_GLOBAL_OFFSET) != 0 {
        return;
    }
    let count = env.mem.read(queue + QUEUE_RETAIN_COUNT_OFFSET);
    env.mem
        .write(queue + QUEUE_RETAIN_COUNT_OFFSET, count.checked_add(1).unwrap());
}

pub(crate) fn dispatch_release(env: &mut Environment, object: MutVoidPtr) {
    if object.is_null() {
        return;
    }
    let queue = object.cast::<u32>();
    assert_eq!(env.mem.read(queue), QUEUE_MAGIC);
    if env.mem.read(queue + QUEUE_GLOBAL_OFFSET) != 0 {
        return;
    }
    let count = env.mem.read(queue + QUEUE_RETAIN_COUNT_OFFSET);
    assert_ne!(count, 0);
    if count == 1 {
        env.libc_state.dispatch.groups.remove(&object);
        if let Some(sem) = env.libc_state.dispatch.semaphores.remove(&object) {
            assert!(sem.waiters.is_empty() && sem.granted.is_empty() && sem.permits >= sem.initial,
                "dispatch semaphore released while in use");
        }
        env.mem.free(object);
    } else {
        env.mem.write(queue + QUEUE_RETAIN_COUNT_OFFSET, count - 1);
    }
}

pub(crate) fn invoke_block_synchronously(env: &mut Environment, block: MutPtr<BlockLiteral>) {
    assert!(!block.is_null());
    let invoke = env.mem.read(block).invoke;
    assert_ne!(invoke.addr_without_thumb_bit(), 0);

    () = invoke.call_from_host(env, (block.cast_void(),));
}

// Queue identity belongs to the guest thread currently executing work.
// Guest threads may yield inside a block, even on a single host CPU.
fn dispatch_get_current_queue(env: &mut Environment) -> MutVoidPtr {
    let tid = env.current_thread;
    if let Some((_, queue)) = env.libc_state.dispatch.synchronous_queue_stack
        .iter().rev().find(|(owner, _)| *owner == tid) {
        return *queue;
    }
    if tid == 0 {
        get_main_queue(env)
    } else {
        dispatch_get_global_queue(env, 0, 0)
    }
}

pub(crate) fn is_main_queue(env: &Environment, queue: MutVoidPtr) -> bool {
    queue.is_null() || queue == env.libc_state.dispatch.main_queue
}

pub(crate) fn with_queue(env: &mut Environment, queue: MutVoidPtr, work: impl FnOnce(&mut Environment)) {
    let tid = env.current_thread;
    // Synchronous dispatch borrows the queue for the duration of this call.
    // The deferred Bluetooth caller holds its own reference.
    env.libc_state.dispatch.synchronous_queue_stack.push((tid, queue));
    work(env);
    assert_eq!(tid, env.current_thread);
    let stack = &mut env.libc_state.dispatch.synchronous_queue_stack;
    let i = stack.iter().rposition(|(owner, _)| *owner == tid).unwrap();
    assert_eq!(stack.remove(i), (tid, queue));
}

struct Work {
    group: MutVoidPtr,
    queue: MutVoidPtr,
    block: MutPtr<BlockLiteral>,
    // A synchronous caller waits with its original stack frame alive.
    finished: MutVoidPtr,
}

fn wake_worker(env: &mut Environment) {
    // Coalesce bursts before the guest scheduler has run the first job.
    if env.libc_state.dispatch.waking != 0 {
        return;
    }
    env.libc_state.dispatch.waking = 1;
    if let Some(tid) = env.libc_state.dispatch.workers.pop() {
        env.resume_thread(tid);
    } else {
        let target = env.objc.get_known_class("NSThread", &mut env.mem);
        let selector = env.objc.register_host_selector("_touchHLE_dispatchWorker:".into(), &mut env.mem);
        crate::frameworks::foundation::ns_thread::detach_new_thread_inner(
            env, selector, target, crate::objc::nil, false,
        );
    }
}

fn submit_worker(env: &mut Environment, work: Work) {
    let state = &mut env.libc_state.dispatch;
    let runnable = !state.busy_serial.contains(&work.queue)
        && (state.global_queues.values().any(|q| *q == work.queue)
            || !state.pending_work.iter().any(|w| w.queue == work.queue));
    state.pending_work.push_back(work);
    if runnable {
        wake_worker(env);
    }
}

pub(crate) fn worker(env: &mut Environment) {
    use crate::objc::{id, msg_class, release};
    env.libc_state.dispatch.waking = 0;
    loop {
        let state = &mut env.libc_state.dispatch;
        let Some(index) = state.pending_work.iter().position(|w| !state.busy_serial.contains(&w.queue)) else {
            // Reuse idle guest threads rather than allocating a stack for
            // every block. A suspended worker consumes no scheduler ticks.
            state.workers.push(env.current_thread);
            env.yield_thread(ThreadBlock::Suspended(1, Box::new(ThreadBlock::NotBlocked)));
            env.libc_state.dispatch.waking = 0;
            continue;
        };
        let Work { queue, block, finished, group } = state.pending_work.remove(index).unwrap();
        let serial = !state.global_queues.values().any(|q| *q == queue);
        if serial {
            state.busy_serial.insert(queue);
        }
        if state.pending_work.iter().any(|w| !state.busy_serial.contains(&w.queue)) {
            wake_worker(env);
        }
        #[cfg(windows)]
        if env.options.display_trace {
            log_once!("reach33 dispatch worker executing");
        }
        let pool: id = msg_class![env; NSAutoreleasePool new];
        with_queue(env, queue, |env| invoke_block_synchronously(env, block));
        if finished.is_null() {
            release_objc_block(env, block);
        }
        if !group.is_null() {
            dispatch_group_leave(env, group);
        }
        release(env, pool);
        if serial {
            env.libc_state.dispatch.busy_serial.remove(&queue);
        }
        dispatch_release(env, queue);
        if !finished.is_null() {
            dispatch_semaphore_signal(env, finished);
        }
    }
}

fn copy_work(env: &mut Environment, queue: MutVoidPtr, block: MutPtr<BlockLiteral>) -> Work {
    dispatch_retain(env, queue);
    let block = copy_objc_block(env, block);
    Work { queue, block, finished: MutVoidPtr::null(), group: MutVoidPtr::null() }
}

fn submit(env: &mut Environment, work: Work) {
    if work.queue == env.libc_state.dispatch.main_queue {
        schedule(env, 0, work);
    } else {
        submit_worker(env, work);
    }
}

fn dispatch_async(env: &mut Environment, queue: MutVoidPtr, block: MutPtr<BlockLiteral>) {
    #[cfg(windows)]
    if env.options.display_trace && queue == env.libc_state.dispatch.main_queue {
        log_once!("reach33 deferred main dispatch_async");
    }
    let work = copy_work(env, queue, block);
    submit(env, work);
}

fn dispatch_sync(env: &mut Environment, queue: MutVoidPtr, block: MutPtr<BlockLiteral>) {
    assert!(!queue.is_null());
    assert_eq!(env.mem.read(queue.cast::<u32>()), QUEUE_MAGIC);
    assert!(
        env.libc_state.dispatch.global_queues.values().any(|q| *q == queue) || !env
            .libc_state
            .dispatch
            .synchronous_queue_stack
            .contains(&(env.current_thread, queue)),
        "dispatch_sync to the currently executing serial queue would deadlock"
    );

    let state = &env.libc_state.dispatch;
    let main = queue == state.main_queue;
    let serial = !main && !state.global_queues.values().any(|q| *q == queue);
    if (main && env.current_thread != 0)
        || (serial && (state.busy_serial.contains(&queue)
            || state.pending_work.iter().any(|w| w.queue == queue)))
    {
        let finished = dispatch_semaphore_create(env, 0);
        dispatch_retain(env, queue);
        submit(env, Work { queue, block, finished, group: MutVoidPtr::null() });
        dispatch_semaphore_wait(env, finished, FOREVER);
        dispatch_release(env, finished);
        return;
    }
    // An idle serial queue can borrow the caller, but it stays exclusive
    // across guest yields and submissions made by the block itself.
    if serial {
        env.libc_state.dispatch.busy_serial.insert(queue);
    }
    with_queue(env, queue, |env| invoke_block_synchronously(env, block));
    if serial {
        let state = &mut env.libc_state.dispatch;
        state.busy_serial.remove(&queue);
        if state.pending_work.iter().any(|w| w.queue == queue) {
            wake_worker(env);
        }
    }
}

fn dispatch_group_async(
    env: &mut Environment,
    group: MutVoidPtr,
    queue: MutVoidPtr,
    block: MutPtr<BlockLiteral>,
) {
    dispatch_group_enter(env, group);
    let mut work = copy_work(env, queue, block);
    work.group = group;
    submit(env, work);
}

fn dispatch_once(env: &mut Environment, predicate: MutPtr<i32>, block: MutPtr<BlockLiteral>) {
    // dispatch_once_t is a signed long on 32-bit iOS. Its representation after
    // first use is private, but zero is the public initializer. Keep an
    // explicit in-progress state so a second guest thread cannot observe the
    // predicate as complete before initialization finishes.
    const IN_PROGRESS: i32 = 1;
    const COMPLETE: i32 = -1;

    assert!(!predicate.is_null());
    loop {
        match env.mem.read(predicate) {
            0 => {
                env.mem.write(predicate, IN_PROGRESS);
                invoke_block_synchronously(env, block);
                env.mem.write(predicate, COMPLETE);
                return;
            }
            IN_PROGRESS => {
                // Guest threads are cooperative. Yield until the thread that
                // owns initialization marks the predicate complete. Recursive
                // use of the same predicate deadlocks, matching dispatch_once.
                env.yield_thread(ThreadBlock::NotBlocked);
            }
            COMPLETE => return,
            state => panic!("Invalid dispatch_once predicate state {state:#x}"),
        }
    }
}

// Dispatch uses the guest Mach clock (nanoseconds), not the host's
// absolute clock. Reserve zero for NOW and all ones for FOREVER.
const FOREVER: u64 = u64::MAX;

fn dispatch_after(env: &mut Environment, when: u64, queue: MutVoidPtr, block: MutPtr<BlockLiteral>) {
    if when == FOREVER { return; }
    assert!(when <= i64::MAX as u64, "unsupported dispatch wall clock");
    let work = copy_work(env, queue, block);
    if queue == env.libc_state.dispatch.main_queue {
        schedule(env, when, work);
    } else {
        schedule_background(env, when, work);
    }
}

// Background deadlines cannot rely on the main run loop: the main
// thread may itself be waiting for one of these jobs to signal it.
fn schedule_background(env: &mut Environment, when: u64, work: Work) {
    if when <= super::mach::time::mach_absolute_time(env) {
        submit_worker(env, work);
        return;
    }
    let state = &mut env.libc_state.dispatch;
    let at = state.background_deadlines.partition_point(|entry| entry.0 <= when);
    state.background_deadlines.insert(at, (when, work));
    if at != 0 {
        return;
    }
    let signal = state.deadline_signal;
    if signal.is_null() {
        let signal = dispatch_semaphore_create(env, 0);
        env.libc_state.dispatch.deadline_signal = signal;
        let target = env.objc.get_known_class("NSThread", &mut env.mem);
        let selector = env.objc.register_host_selector("_touchHLE_dispatchDeadlines:".into(), &mut env.mem);
        crate::frameworks::foundation::ns_thread::detach_new_thread_inner(
            env, selector, target, crate::objc::nil, false,
        );
    } else {
        dispatch_semaphore_signal(env, signal);
    }
}

pub(crate) fn dispatch_deadlines(env: &mut Environment) {
    let signal = env.libc_state.dispatch.deadline_signal;
    loop {
        let now = super::mach::time::mach_absolute_time(env);
        let pending = &mut env.libc_state.dispatch.background_deadlines;
        let next = pending.first().map_or(FOREVER, |entry| entry.0);
        if next <= now {
            let (_, work) = pending.remove(0);
            submit_worker(env, work);
        } else {
            dispatch_semaphore_wait(env, signal, next);
        }
    }
}

fn schedule(env: &mut Environment, when: u64, work: Work) {
    // A past deadline means enqueue now. It cannot overtake earlier work.
    let when = when.max(super::mach::time::mach_absolute_time(env));
    let pending = &mut env.libc_state.dispatch.delayed;
    // Insert after equal deadlines to preserve submission order.
    let at = pending.partition_point(|entry| entry.0 <= when);
    pending.insert(at, (when, work));
}

pub(crate) fn has_pending_blocks(env: &Environment) -> bool {
    let state = &env.libc_state.dispatch;
    env.current_thread == 0 && !state.draining && !state.delayed.is_empty()
}

/// Drain a snapshot of main work. Nested callbacks cannot extend this batch.
pub(crate) fn run_due_blocks(env: &mut Environment) -> bool {
    if !has_pending_blocks(env) { return false; }
    let now = super::mach::time::mach_absolute_time(env);
    let pending = &mut env.libc_state.dispatch.delayed;
    let count = pending.partition_point(|entry| entry.0 <= now);
    let ready: Vec<_> = pending.drain(..count).collect();
    env.libc_state.dispatch.draining = true;
    for (_, work) in ready {
        let Work { queue, block, finished, group } = work;
        with_queue(env, queue, |env| invoke_block_synchronously(env, block));
        if finished.is_null() {
            release_objc_block(env, block);
        } else {
            dispatch_semaphore_signal(env, finished);
        }
        if !group.is_null() {
            dispatch_group_leave(env, group);
        }
        dispatch_release(env, queue);
    }
    env.libc_state.dispatch.draining = false;
    count != 0
}

fn dispatch_time(env: &mut Environment, when: u64, delta: i64) -> u64 {
    if when == FOREVER {
        return FOREVER;
    }
    let when = if when == 0 {
        super::mach::time::mach_absolute_time(env)
    } else {
        when
    };
    assert!(when <= i64::MAX as u64, "unsupported dispatch wall clock");
    let sum = i128::from(when) + i128::from(delta);
    if sum > i128::from(i64::MAX) {
        FOREVER
    } else {
        sum.max(1) as u64
    }
}

struct Semaphore {
    permits: i32,
    initial: i32,
    waiters: VecDeque<(usize, Option<Instant>)>,
    granted: Vec<usize>,
}

impl Semaphore {
    fn signal(&mut self, now: Instant) -> i32 {
        while let Some((thread, deadline)) = self.waiters.pop_front() {
            if deadline.is_some_and(|time| time <= now) {
                continue;
            }
            // Reserve the permit for this waiter before another thread
            // (including the signaler) can attempt a nonblocking wait.
            self.granted.push(thread);
            return 1;
        }
        self.permits = self.permits.checked_add(1).expect("semaphore overflow");
        0
    }
}

impl State {
    pub(crate) fn dispatch_granted(&self, sem: MutVoidPtr, thread: usize) -> bool {
        self.semaphores[&sem].granted.contains(&thread)
    }
}

fn dispatch_semaphore_create(env: &mut Environment, value: i32) -> MutVoidPtr {
    if value < 0 {
        return MutVoidPtr::null();
    }
    let object = new_queue_object(env, false);
    let previous = env.libc_state.dispatch.semaphores.insert(object, Semaphore {
        permits: value,
        initial: value,
        waiters: VecDeque::new(),
        granted: Vec::new(),
    });
    assert!(previous.is_none());
    object
}

fn dispatch_semaphore_signal(env: &mut Environment, sem: MutVoidPtr) -> i32 {
    env.libc_state.dispatch.semaphores.get_mut(&sem).unwrap().signal(Instant::now())
}

fn dispatch_semaphore_wait(env: &mut Environment, sem: MutVoidPtr, timeout: u64) -> i32 {
    let state = env.libc_state.dispatch.semaphores.get_mut(&sem).unwrap();
    if state.permits > 0 {
        state.permits -= 1;
        return 0;
    }
    let deadline = if timeout == FOREVER {
        None
    } else {
        assert!(timeout <= i64::MAX as u64, "unsupported dispatch wall clock");
        let end = env.startup_time + Duration::from_nanos(timeout);
        if end <= Instant::now() {
            return 1;
        }
        Some(end)
    };
    let thread = env.current_thread;
    state.waiters.push_back((thread, deadline));
    dispatch_retain(env, sem);
    env.yield_thread(ThreadBlock::DispatchSemaphore(sem, deadline));
    let state = env.libc_state.dispatch.semaphores.get_mut(&sem).unwrap();
    let result = if let Some(index) = state.granted.iter().position(|id| *id == thread) {
        state.granted.swap_remove(index);
        0
    } else {
        assert!(deadline.is_some_and(|time| time <= Instant::now()));
        state.waiters.retain(|(id, _)| *id != thread);
        1
    };
    dispatch_release(env, sem);
    result
}

pub const CONSTANTS: ConstantExports = &[(
    "__dispatch_main_q",
    HostConstant::Custom(|env| get_main_queue(env).cast_const()),
)];

pub const FUNCTIONS: FunctionExports = &[
    export_c_func!(dispatch_time(_, _)),
    export_c_func!(dispatch_after(_, _, _)),
    export_c_func!(dispatch_semaphore_create(_)),
    export_c_func!(dispatch_semaphore_wait(_, _)),
    export_c_func!(dispatch_semaphore_signal(_)),
    export_c_func!(dispatch_queue_create(_, _)),
    export_c_func!(dispatch_group_create()),
    export_c_func!(dispatch_group_enter(_)),
    export_c_func!(dispatch_group_leave(_)),
    export_c_func!(dispatch_group_notify(_, _, _)),
    export_c_func!(dispatch_group_wait(_, _)),
    export_c_func!(dispatch_get_global_queue(_, _)),
    export_c_func!(dispatch_get_current_queue()),
    export_c_func!(dispatch_retain(_)),
    export_c_func!(dispatch_release(_)),
    export_c_func!(dispatch_async(_, _)),
    export_c_func!(dispatch_sync(_, _)),
    export_c_func!(dispatch_group_async(_, _, _)),
    export_c_func!(dispatch_once(_, _)),
];

#[cfg(test)]
mod tests {
    use super::*;

    fn with_guest_test(test: impl FnOnce(&mut Environment) + 'static) {
        use corosensei::{Coroutine, CoroutineResult};
        let mut env = Environment::new_fake_for_test_with_thread();
        let stack = env.mem.alloc(0x10000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
        env.threads[0].stack = Some(stack.to_bits()..=stack.to_bits() + 0xffff);
        let mut coroutine = Coroutine::new(move |yielder, mut env: Environment| {
            env.with_yielder(yielder, move |env| test(env));
            env
        });
        for _ in 0..10_000 {
            match coroutine.resume(env) {
                CoroutineResult::Return(_) => return,
                CoroutineResult::Yield(next) => {
                    assert!(matches!(
                        next.threads[0].blocked_by,
                        ThreadBlock::NotBlocked
                    ));
                    env = next;
                }
            }
        }
        panic!("dispatch guest fixture exceeded its yield budget");
    }

    #[test]
    fn phase28_queue_identity_survives_nested_and_interleaved_guest_work() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let main = get_main_queue(env);
        let global = dispatch_get_global_queue(env, 0, 0);
        let serial = new_queue_object(env, false);
        assert_eq!(dispatch_get_current_queue(env), main);
        with_queue(env, serial, |env| {
            assert_eq!(dispatch_get_current_queue(env), serial);
            with_queue(env, global, |env| assert_eq!(dispatch_get_current_queue(env), global));
            assert_eq!(dispatch_get_current_queue(env), serial);
            env.current_thread = 1;
            assert_eq!(dispatch_get_current_queue(env), global);
            with_queue(env, main, |env| {
                env.current_thread = 0;
                assert_eq!(dispatch_get_current_queue(env), serial);
                env.current_thread = 1;
                assert_eq!(dispatch_get_current_queue(env), main);
            });
            env.current_thread = 0;
        });
        assert_eq!(dispatch_get_current_queue(env), main);
        dispatch_release(env, serial);
    }

    #[test]
    fn phase28_semaphore_poll_retain_and_deadline() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        assert!(dispatch_semaphore_create(env, -1).is_null());
        let sem = dispatch_semaphore_create(env, 1);
        assert_eq!(dispatch_semaphore_wait(env, sem, FOREVER), 0);
        assert_ne!(dispatch_semaphore_wait(env, sem, 0), 0);
        assert_eq!(dispatch_time(env, FOREVER, -10), FOREVER);
        assert_eq!(dispatch_time(env, i64::MAX as u64, 10), FOREVER);
        assert_eq!(dispatch_time(env, 4, -9), 1);
        let expired = dispatch_time(env, 0, i64::MIN);
        assert_ne!(dispatch_semaphore_wait(env, sem, expired), 0);
        assert_eq!(dispatch_semaphore_signal(env, sem), 0);
        dispatch_retain(env, sem);
        dispatch_release(env, sem);
        assert!(env.libc_state.dispatch.semaphores.contains_key(&sem));
        dispatch_release(env, sem);
        assert!(env.libc_state.dispatch.semaphores.is_empty());
    }

    #[test]
    fn phase28_semaphore_signal_reserves_one_permit() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let sem = dispatch_semaphore_create(&mut env, 0);
        let mut coroutine = corosensei::Coroutine::new(move |yielder, mut env: Environment| {
            env.with_yielder(yielder, move |env| {
                assert_eq!(dispatch_semaphore_wait(env, sem, FOREVER), 0);
            });
            env
        });
        let corosensei::CoroutineResult::Yield(mut env) = coroutine.resume(env) else {panic!()};
        assert!(matches!(env.threads[0].blocked_by, ThreadBlock::DispatchSemaphore(s, None) if s == sem));
        assert_eq!(dispatch_semaphore_signal(&mut env, sem), 1);
        assert!(env.libc_state.dispatch.dispatch_granted(sem, 0));
        assert_ne!(dispatch_semaphore_wait(&mut env, sem, 0), 0);
        env.threads[0].blocked_by = ThreadBlock::NotBlocked;
        let corosensei::CoroutineResult::Return(mut env) = coroutine.resume(env) else {panic!()};
        assert!(!env.libc_state.dispatch.dispatch_granted(sem, 0));
        dispatch_release(&mut env, sem);
        assert!(env.libc_state.dispatch.semaphores.is_empty());
    }

    #[test]
    fn phase28_semaphore_expired_waiter_does_not_consume_signal() {
        let mut state = Semaphore { initial: 0, permits: 0, waiters: VecDeque::new(), granted: vec![] };
        let now = Instant::now();
        state.waiters.extend([(1, Some(now)), (2, None), (3, None)]);
        assert_eq!(state.signal(now), 1);
        assert_eq!(state.granted, [2]);
        assert_eq!(state.signal(now), 1);
        assert_eq!(state.granted, [2, 3]);
        assert_eq!(state.signal(now), 0);
        assert_eq!(state.permits, 1);
    }

    #[test]
    fn phase28_transaction_completion_waits_for_last_animation_and_runs_once() {
        use crate::objc::{id, msg, msg_class, release, nil};
        use crate::frameworks::core_animation::ca_transaction::drain_completions;
        with_guest_test(|env| {
            let pool: id = msg_class![env; NSAutoreleasePool new];
            let view: id = msg_class![env; UIView new];
            let layer: id = msg![env; view layer];
            let out = env.mem.alloc_and_write(0u32);
            let descriptor = env.mem.alloc(8).cast::<u32>();
            env.mem.write(descriptor, 0);
            env.mem.write(descriptor + 1, 24);
            let invoke = env.mem.alloc(20).cast::<u32>();
            for (i, ins) in [0xe5902014u32, 0xe5921000, 0xe2811001, 0xe5821000, 0xe12fff1e].into_iter().enumerate() {
                env.mem.write(invoke + i as u32, ins);
            }
            let completion = env.mem.alloc(24).cast::<BlockLiteral>();
            env.mem.write(completion, BlockLiteral {
                _isa: MutVoidPtr::null(), _flags: 0, _reserved: 0,
                invoke: GuestFunction::from_addr_with_thumb_bit(invoke.to_bits()),
                _descriptor: descriptor.cast_void(),
            });
            env.mem.write(completion.cast::<u32>() + 5, out.to_bits());
            let block: id = completion.cast();
            let animation: id = msg_class![env; CABasicAnimation new];
            () = msg_class![env; CATransaction begin];
            () = msg_class![env; CATransaction setCompletionBlock:block];
            let saved: id = msg_class![env; CATransaction completionBlock];
            assert_ne!(saved, nil);
            () = msg![env; layer addAnimation:animation forKey:nil];
            () = msg![env; layer addAnimation:animation forKey:nil];
            () = msg_class![env; CATransaction commit];
            drain_completions(env);
            assert_eq!(env.mem.read(out), 0);
            () = msg![env; layer removeAllAnimations];
            drain_completions(env);
            drain_completions(env);
            assert_eq!(env.mem.read(out), 1);
            () = msg_class![env; CATransaction begin];
            () = msg_class![env; CATransaction setCompletionBlock:block];
            () = msg_class![env; CATransaction setCompletionBlock:nil];
            () = msg_class![env; CATransaction commit];
            drain_completions(env);
            assert_eq!(env.mem.read(out), 1);
            release(env, animation);
            release(env, view);
            release(env, pool);
        });
    }

    #[test]
    fn phase28_animation_block_lifetime_and_cancellation() {
        use crate::objc::{id, msg, msg_class, release, SEL};
        use crate::frameworks::uikit::ui_view::complete_animations;
        with_guest_test(|env| {
            let pool: id = msg_class![env; NSAutoreleasePool new];
            let view: id = msg_class![env; UIView new];
            let layer: id = msg![env; view layer];
            let out = env.mem.alloc_and_write(9u32);
            let descriptor = env.mem.alloc(8).cast::<u32>();
            env.mem.write(descriptor, 0);
            env.mem.write(descriptor + 1, 24);
            let invoke = env.mem.alloc(12).cast::<u32>();
            for (i, ins) in [0xe5902014u32, 0xe5821000, 0xe12fff1e].into_iter().enumerate() {
                env.mem.write(invoke + i as u32, ins);
            }
            let completion = env.mem.alloc(24).cast::<BlockLiteral>();
            env.mem.write(completion, BlockLiteral {
                _isa: MutVoidPtr::null(), _flags: 0, _reserved: 0,
                invoke: GuestFunction::from_addr_with_thumb_bit(invoke.to_bits()),
                _descriptor: descriptor.cast_void(),
            });
            env.mem.write(completion.cast::<u32>() + 5, out.to_bits());
            // The body tail-calls objc_msgSend(view, @selector(setAlpha:), 0.5).
            let send = env.dyld.create_proc_address(&mut env.mem, &mut env.cpu, "_objc_msgSend").unwrap();
            let sel = env.objc.lookup_selector("setAlpha:").unwrap();
            let body = env.mem.alloc(36).cast::<BlockLiteral>();
            let code = env.mem.alloc(20).cast::<u32>();
            for (i, word) in [0xe5901018u32,0xe590201c,0xe590c020,0xe5900014,0xe12fff1c].into_iter().enumerate() {
                env.mem.write(code + i as u32, word);
            }
            env.mem.write(body, BlockLiteral {
                _isa: MutVoidPtr::null(), _flags: 0, _reserved: 0,
                invoke: GuestFunction::from_addr_with_thumb_bit(code.to_bits()),
                _descriptor: MutVoidPtr::null(),
            });
            let args = body.cast::<u32>();
            env.mem.write(args + 5, view.to_bits());
            env.mem.write((args + 6).cast::<SEL>(), sel);
            env.mem.write(args + 7, 0.5f32.to_bits());
            env.mem.write(args + 8, send.addr_with_thumb_bit());
            () = msg_class![env; UIView animateWithDuration:0.0f64 animations:body completion:completion];
            let alpha: f32 = msg![env; view alpha];
            assert_eq!(alpha, 0.5);
            assert_eq!(env.mem.read(out),9);
            // The original stack capture is no longer valid.
            env.mem.write(completion.cast::<u32>() + 5, 0);
            complete_animations(env);
            assert_eq!(env.mem.read(out),1);
            env.mem.write(completion.cast::<u32>() + 5,out.to_bits());
            env.mem.write(out,9);
            env.mem.write(args + 7, 0.75f32.to_bits());
            () = msg_class![env; UIView animateWithDuration:1.0f64 animations:body completion:completion];
            complete_animations(env);
            assert_eq!(env.mem.read(out),9);
            () = msg![env; layer removeAllAnimations];
            complete_animations(env);
            assert_eq!(env.mem.read(out),0);
            env.mem.write(out,9);
            complete_animations(env);
            assert_eq!(env.mem.read(out),9);
            env.mem.write(args + 7, 0.25f32.to_bits());
            () = msg_class![env; UIView animateWithDuration:1.0f64 animations:body completion:completion];
            crate::frameworks::core_animation::finish_test_animation(env, layer);
            assert_eq!(env.mem.read(out),9);
            complete_animations(env);
            assert_eq!(env.mem.read(out),1);
            env.mem.write(out,9);
            complete_animations(env);
            assert_eq!(env.mem.read(out),9);
            assert!(crate::frameworks::core_animation::ca_transaction::ThreadLocalState::get_current_transaction(env).is_none());
            release(env,view);
            release(env,pool);
            for ptr in [body.cast_void(),code.cast_void(),invoke.cast_void(),completion.cast_void(),descriptor.cast_void(),out.cast_void()] {
                env.mem.free(ptr);
            }
        });
    }

    #[test]
    fn development_255_dispatch_global_queue_lifetime_contract() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let default = dispatch_get_global_queue(&mut env, 0, 0);
        assert!(!default.is_null());
        assert_eq!(dispatch_get_global_queue(&mut env, 0, 0), default);
        dispatch_retain(&mut env, default);
        dispatch_release(&mut env, default);
        assert_eq!(dispatch_get_global_queue(&mut env, 123, 0), MutVoidPtr::null());
        assert_eq!(dispatch_get_global_queue(&mut env, 0, 1), MutVoidPtr::null());
    }

    #[test]
    fn development_255_dispatch_created_queue_retain_release_contract() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let queue = new_queue_object(&mut env, false);
        dispatch_retain(&mut env, queue);
        let words = queue.cast::<u32>();
        assert_eq!(env.mem.read(words + QUEUE_RETAIN_COUNT_OFFSET), 2);
        dispatch_release(&mut env, queue);
        assert_eq!(env.mem.read(words + QUEUE_RETAIN_COUNT_OFFSET), 1);
        dispatch_release(&mut env, queue);
    }

    #[test]
    fn development_255_legacy_objc_stack_block_copy_contract() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let stack_marker = env.mem.alloc_and_write(0u8).cast();
        let global_marker = env.mem.alloc_and_write(0u8).cast();
        let malloc_marker = env.mem.alloc_and_write(0u8).cast();
        env.objc.set_block_marker(0, stack_marker);
        env.objc.set_block_marker(1, global_marker);
        env.objc.set_block_marker(2, malloc_marker);

        let descriptor = env.mem.alloc(8).cast::<u32>();
        env.mem.write(descriptor, 0);
        env.mem.write(descriptor + 1, std::mem::size_of::<BlockLiteral>() as u32);
        let block = env.mem.alloc_and_write(BlockLiteral {
            _isa: stack_marker.cast(),
            _flags: 0,
            _reserved: 0,
            invoke: GuestFunction::from_addr_with_thumb_bit(0),
            _descriptor: descriptor.cast(),
        });

        // Capturing a block in another block must not alias the stack slot.
        let slot = env.mem.alloc_and_write(ConstVoidPtr::null());
        crate::objc::_Block_object_assign(&mut env, slot, block.cast_const().cast(), 7);
        let nested = env.mem.read(slot);
        assert_ne!(nested.to_bits(), block.to_bits());
        assert_eq!(env.libc_state.dispatch.copied_blocks.len(), 1);
        crate::objc::_Block_object_dispose(&mut env, nested, 7);
        assert!(env.libc_state.dispatch.copied_blocks.is_empty());
        assert_eq!(try_objc_block_message(&mut env, block, "copy"), Some(true));
        let copied = MutPtr::<BlockLiteral>::from_bits(env.cpu.regs()[0]);
        assert_ne!(copied, block);
        assert_eq!(env.mem.read(copied)._isa, malloc_marker.cast());
        assert_eq!(env.libc_state.dispatch.copied_blocks.len(), 1);
        assert_eq!(try_objc_block_message(&mut env, copied, "retain"), Some(true));
        assert_eq!(
            env.libc_state
                .dispatch
                .copied_blocks
                .get(&copied.to_bits())
                .unwrap()
                .retain_count,
            2
        );
        assert_eq!(try_objc_block_message(&mut env, copied, "release"), Some(false));
        assert_eq!(try_objc_block_message(&mut env, copied, "release"), Some(false));
        assert!(env.libc_state.dispatch.copied_blocks.is_empty());
    }

    #[test]
    fn phase26b_string_lines_guest_block_and_stop() {
        use crate::frameworks::foundation::ns_string::{from_u16_vec, to_rust_string};
        use crate::objc::{id, msg, msg_class, release};
        with_guest_test(|env| {
            let pool: id = msg_class![env; NSAutoreleasePool new];
            // Capture a write cursor and a limit. Store each borrowed line,
            // advance the cursor and set *stop when the limit is reached.
            let words = [
                0xe590_3014u32, // ldr r3, [r0, #20]
                0xe483_1004,    // str r1, [r3], #4
                0xe580_3014,    // str r3, [r0, #20]
                0xe590_1018,    // ldr r1, [r0, #24]
                0xe153_0001,    // cmp r3, r1
                0x03a0_1001,    // moveq r1, #1
                0x05c2_1000,    // strbeq r1, [r2]
                0xe12f_ff1e,    // bx lr
            ];
            let code = env.mem.alloc(32).cast::<u32>();
            for (index, word) in words.into_iter().enumerate() {
                env.mem.write(code + index as u32, word);
            }
            let block = env.mem.alloc(28).cast::<BlockLiteral>();
            env.mem.write(block, BlockLiteral {
                _isa: MutVoidPtr::null(),
                _flags: 0,
                _reserved: 0,
                invoke: GuestFunction::from_addr_with_thumb_bit(code.to_bits()),
                _descriptor: MutVoidPtr::null(),
            });
            let slots = env.mem.alloc(128).cast::<id>();
            let captures = block.cast::<u32>();
            for (text, limit, expected) in [
                ("", 20, vec![]),
                ("a\r\n\nb\u{85}c\u{2028}d\u{2029}\u{1f642}\r", 20, vec!["a", "", "b", "c", "d", "\u{1f642}"]),
                ("a\0b\nlast", 20, vec!["a\0b", "last"]),
                ("one\rtwo\nthree", 2, vec!["one", "two"]),
            ] {
                env.mem.write(captures + 5, slots.to_bits());
                env.mem.write(captures + 6, (slots + limit).to_bits());
                let string = from_u16_vec(env, text.encode_utf16().collect());
                () = msg![env; string enumerateLinesUsingBlock:block];
                release(env, string);
                let cursor = env.mem.read(captures + 5);
                assert_eq!(cursor, (slots + expected.len() as u32).to_bits());
                for (i, part) in expected.into_iter().enumerate() {
                    let line = env.mem.read(slots + i as u32);
                    assert_eq!(to_rust_string(env, line), part);
                }
            }
            release(env, pool);
            env.mem.free(slots.cast());
            env.mem.free(block.cast());
            env.mem.free(code.cast());
        });
    }

    #[test]
    fn development_256_dispatch_sync_executes_stack_block_without_copying() {
        with_guest_test(|env| {
        let stack_marker = env.mem.alloc_and_write(0u8).cast();
        env.objc.set_block_marker(0, stack_marker);
        let queue = new_queue_object(env, false);
        let output = env.mem.alloc_and_write(0u32);

        let code = env.mem.alloc(16).cast::<u32>();
        for (index, word) in [
            0xe590_1014u32, // ldr r1, [r0, #20] (captured output pointer)
            0xe590_2018u32, // ldr r2, [r0, #24] (captured value)
            0xe581_2000u32, // str r2, [r1]
            0xe12f_ff1eu32, // bx lr
        ]
        .into_iter()
        .enumerate()
        {
            env.mem.write(code + index as u32, word);
        }

        let block = env.mem.alloc(28).cast::<BlockLiteral>();
        env.mem.write(
            block,
            BlockLiteral {
                _isa: stack_marker.cast(),
                _flags: 0,
                _reserved: 0,
                invoke: GuestFunction::from_addr_with_thumb_bit(code.to_bits()),
                _descriptor: MutVoidPtr::null(),
            },
        );
        let captures = block.cast::<u32>();
        env.mem.write(captures + 5, output.to_bits());
        env.mem.write(captures + 6, 0x2560_0001);

        dispatch_sync(env, queue, block);
        assert_eq!(env.mem.read(output), 0x2560_0001);
        assert!(env.libc_state.dispatch.copied_blocks.is_empty());
        assert!(env
            .libc_state
            .dispatch
            .synchronous_queue_stack
            .is_empty());
        });
    }

    #[test]
    fn dispatch_operation_completion_survives_stack_and_cancellation() {
        use crate::objc::{id, msg, msg_class, release, nil};
        with_guest_test(|env| {
            for index in 0..3 {
                let marker = env.mem.alloc_and_write(0u8).cast();
                env.objc.set_block_marker(index, marker);
            }
            let code = env.mem.alloc(16).cast::<u32>();
            for (i, word) in [0xe5901014u32, 0xe5902018, 0xe5812000, 0xe12fff1e].into_iter().enumerate() {
                env.mem.write(code + i as u32, word);
            }
            let result = env.mem.alloc_and_write(0u32);
            let desc = env.mem.alloc(8).cast::<u32>();
            env.mem.write(desc, 0);
            env.mem.write(desc + 1, 28);
            let block = env.mem.alloc(28).cast::<BlockLiteral>();
            env.mem.write(block, BlockLiteral {
                _isa: env.objc.block_marker(0).cast(), _flags: 0, _reserved: 0,
                invoke: GuestFunction::from_addr_with_thumb_bit(code.to_bits()),
                _descriptor: desc.cast(),
            });
            let captures = block.cast::<u32>();
            env.mem.write(captures + 5, result.to_bits());
            for cancel in [false, true] {
                let op: id = msg_class![env; NSOperation new];
                env.mem.write(captures + 6, 7);
                let source: id = block.cast();
                () = msg![env; op setCompletionBlock:source];
                env.mem.write(captures + 6, 42);
                if cancel { () = msg![env; op cancel]; }
                () = msg![env; op start];
                assert_eq!(env.mem.read(result), 7);
                let done: id = msg![env; op completionBlock];
                assert_eq!(done, nil);
                env.mem.write(result, 0);
                () = msg![env; op start];
                assert_eq!(env.mem.read(result), 0);
                release(env, op);
                assert!(env.libc_state.dispatch.copied_blocks.is_empty());
            }
        });
    }

    #[test]
    fn dispatch_after_copies_captures_and_runs_once_after_deadline() {
        with_guest_test(|env| {
            for index in 0..3 {
                let marker = env.mem.alloc_and_write(0u8).cast();
                env.objc.set_block_marker(index, marker);
            }
            let queue = get_main_queue(env);
            let code = env.mem.alloc(16).cast::<u32>();
            for (i, word) in [0xe5901014u32, 0xe5902018, 0xe5812000, 0xe12fff1e].into_iter().enumerate() {
                env.mem.write(code + i as u32, word);
            }
            let result = env.mem.alloc_and_write(0u32);
            let desc = env.mem.alloc(8).cast::<u32>();
            env.mem.write(desc, 0);
            env.mem.write(desc + 1, 28);
            let block = env.mem.alloc(28).cast::<BlockLiteral>();
            env.mem.write(block, BlockLiteral {
                _isa: env.objc.block_marker(0).cast(), _flags: 0, _reserved: 0,
                invoke: GuestFunction::from_addr_with_thumb_bit(code.to_bits()),
                _descriptor: desc.cast(),
            });
            let captures = block.cast::<u32>();
            env.mem.write(captures + 5, result.to_bits());
            env.mem.write(captures + 6, 7);
            dispatch_after(env, i64::MAX as u64, queue, block);
            run_due_blocks(env);
            assert_eq!(env.mem.read(result), 0);
            env.mem.write(captures + 6, 19);
            dispatch_after(env, 0, queue, block);
            dispatch_release(env, queue);
            env.mem.write(captures + 6, 42);
            assert_eq!(env.mem.read(result), 0);
            run_due_blocks(env);
            assert_eq!(env.mem.read(result), 19);
            env.libc_state.dispatch.delayed[0].0 = 0;
            run_due_blocks(env);
            assert_eq!(env.mem.read(result), 7);
            assert!(env.libc_state.dispatch.copied_blocks.is_empty());
            assert!(env.libc_state.dispatch.delayed.is_empty());
        });
    }

    #[test]
    #[should_panic(expected = "would deadlock")]
    fn development_256_dispatch_sync_rejects_same_serial_queue_reentry() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let queue = new_queue_object(&mut env, false);
        env.libc_state
            .dispatch
            .synchronous_queue_stack
            .push((env.current_thread, queue));
        let block = MutPtr::<BlockLiteral>::null();
        dispatch_sync(&mut env, queue, block);
    }
}
