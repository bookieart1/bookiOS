/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! Minimal synchronous `NSOperation` and `NSOperationQueue` support.
//!
//! The real classes can execute work concurrently. Running operations
//! synchronously is deterministic and provides the same observable ordering
//! for older apps that use a queue only to defer small pieces of work.

use super::{ns_array, NSInteger, NSUInteger};
use crate::libc::dispatch::{
    copy_block_for_later, dispose_copied_block, invoke_block_synchronously, BlockLiteral,
    CopiedBlock,
};
use crate::mem::MutPtr;
use crate::objc::{
    autorelease, id, msg, msg_send_no_type_checking, nil, objc_classes, release, retain,
    ClassExports, HostObject, NSZonePtr, SEL,
};
use crate::Environment;

#[derive(Default)]
pub struct State {
    main_queue: Option<id>,
    executing: Vec<(usize, id)>,
}
impl State {
    fn get(env: &mut Environment) -> &mut State {
        &mut env.framework_state.foundation.ns_operation
    }
}

// The cooperative scheduler may switch guest threads inside a callback.
pub(crate) fn with_current_queue(env: &mut Environment, queue: id, f: impl FnOnce(&mut Environment)) {
    let tid = env.current_thread;
    State::get(env).executing.push((tid, queue));
    f(env);
    let stack = &mut State::get(env).executing;
    let i = stack.iter().rposition(|&(owner, _)| owner == tid).unwrap();
    stack.remove(i);
}

fn single_integer_argument(types: &str) -> bool {
    matches!(super::ns_object::method_type_tokens(types).as_slice(),
             ['v', '@', ':', 'i' | 'I' | 'l' | 'L'])
}

struct NSOperationHostObject {
    target: id,
    selector: Option<SEL>,
    object: id,
    argument_is_word: bool,
    invocation: id,
    /// NSBlockOperation owns a copy because the source can be a stack block.
    block: Option<CopiedBlock>,
    completion: id,
    cancelled: bool,
    executing: bool,
    finished: bool,
    queue_priority: NSInteger,
}
impl HostObject for NSOperationHostObject {}

struct NSOperationQueueHostObject {
    suspended: bool,
    max_concurrent_operation_count: NSInteger,
    name: id,
    pending: Vec<id>,
}
impl HostObject for NSOperationQueueHostObject {}

fn run_operation(env: &mut Environment, operation: id) {
    retain(env, operation);
    let _: () = msg![env; operation start];
    release(env, operation);
}

pub const CLASSES: ClassExports = objc_classes! {

(env, this, _cmd);

@implementation NSOperation: NSObject

+ (id)allocWithZone:(NSZonePtr)_zone {
    let host_object = Box::new(NSOperationHostObject {
        target: nil,
        selector: None,
        object: nil,
        argument_is_word: false,
        invocation: nil,
        block: None,
        completion: nil,
        cancelled: false,
        executing: false,
        finished: false,
        queue_priority: 0,
    });
    env.objc.alloc_object(this, host_object, &mut env.mem)
}

- (())start {
    if env.objc.borrow::<NSOperationHostObject>(this).finished {
        return;
    }
    if !env.objc.borrow::<NSOperationHostObject>(this).cancelled {
        env.objc.borrow_mut::<NSOperationHostObject>(this).executing = true;
        let _: () = msg![env; this main];
    }
    let host_object = env.objc.borrow_mut::<NSOperationHostObject>(this);
    host_object.executing = false;
    host_object.finished = true;
    // Detach before invoking guest code, which can clear its own completion.
    let completion = std::mem::replace(&mut host_object.completion, nil);
    if completion != nil {
        invoke_block_synchronously(env, completion.cast());
        release(env, completion);
    }
}

- (id)completionBlock {
    env.objc.borrow::<NSOperationHostObject>(this).completion
}

- (())setCompletionBlock:(id)block {
    let owned: id = msg![env; block copy];
    let host = env.objc.borrow_mut::<NSOperationHostObject>(this);
    let old = std::mem::replace(&mut host.completion, owned);
    release(env, old);
}

- (())main {}

- (())cancel {
    env.objc.borrow_mut::<NSOperationHostObject>(this).cancelled = true;
}
- (bool)isCancelled {
    env.objc.borrow::<NSOperationHostObject>(this).cancelled
}
- (bool)isExecuting {
    env.objc.borrow::<NSOperationHostObject>(this).executing
}
- (bool)isFinished {
    env.objc.borrow::<NSOperationHostObject>(this).finished
}
- (bool)isConcurrent { false }
- (bool)isReady { true }
- (())waitUntilFinished {}

- (NSInteger)queuePriority {
    env.objc.borrow::<NSOperationHostObject>(this).queue_priority
}
- (())setQueuePriority:(NSInteger)priority {
    env.objc.borrow_mut::<NSOperationHostObject>(this).queue_priority = priority;
}

- (id)dependencies {
    let dependencies = ns_array::from_vec(env, Vec::new());
    autorelease(env, dependencies)
}
- (())addDependency:(id)_operation {}
- (())removeDependency:(id)_operation {}

- (())dealloc {
    let completion = env.objc.borrow::<NSOperationHostObject>(this).completion;
    release(env, completion);
    let (target, object, invocation, word) = {
        let host_object = env.objc.borrow::<NSOperationHostObject>(this);
        (host_object.target, host_object.object, host_object.invocation, host_object.argument_is_word)
    };
    let block = env
        .objc
        .borrow_mut::<NSOperationHostObject>(this)
        .block
        .take();
    release(env, target);
    if !word { release(env, object); }
    release(env, invocation);
    if let Some(block) = block {
        dispose_copied_block(env, block);
    }
    env.objc.dealloc_object(this, &mut env.mem)
}

@end

@implementation NSInvocationOperation: NSOperation

- (id)initWithInvocation:(id)invocation {
    assert_ne!(invocation, nil, "NSInvocationOperation requires an invocation");
    retain(env, invocation);
    env.objc.borrow_mut::<NSOperationHostObject>(this).invocation = invocation;
    this
}

- (id)initWithTarget:(id)target selector:(SEL)selector object:(id)object {
    // Some ARM callers pass a one-word integer in the object slot. Only
    // classify it from the actual method, never from its address or value.
    let word = target != nil && env.objc.class_get_method_types(
        crate::objc::ObjC::read_isa(target, &env.mem), selector,
    ).is_some_and(single_integer_argument);
    retain(env, target);
    if !word { retain(env, object); }
    let host_object = env.objc.borrow_mut::<NSOperationHostObject>(this);
    host_object.target = target;
    host_object.selector = Some(selector);
    host_object.object = object;
    host_object.argument_is_word = word;
    this
}

- (())main {
    let host_object = env.objc.borrow::<NSOperationHostObject>(this);
    let invocation = host_object.invocation;
    let target = host_object.target;
    let selector = host_object.selector;
    let object = host_object.object;
    if invocation != nil {
        let _: () = msg![env; invocation invoke];
    } else if target != nil {
        if let Some(selector) = selector {
            if host_object.argument_is_word {
                let _: () = msg_send_no_type_checking(env, (target, selector, object.to_bits()));
            } else {
                let _: () = msg_send_no_type_checking(env, (target, selector, object));
            }
        }
    }
}

- (id)invocation {
    env.objc.borrow::<NSOperationHostObject>(this).invocation
}

- (id)result { nil }

@end

@implementation NSBlockOperation: NSOperation

+ (id)blockOperationWithBlock:(MutPtr<BlockLiteral>)block {
    assert!(!block.is_null(), "NSBlockOperation requires a non-null block");
    let operation: id = msg![env; this alloc];
    let operation: id = msg![env; operation init];
    let block = copy_block_for_later(env, block);
    env.objc.borrow_mut::<NSOperationHostObject>(operation).block = Some(block);
    autorelease(env, operation)
}

- (())main {
    let block = env
        .objc
        .borrow::<NSOperationHostObject>(this)
        .block
        .as_ref()
        .expect("NSBlockOperation has no execution block")
        .block();
    invoke_block_synchronously(env, block);
}

@end

@implementation NSOperationQueue: NSObject

+ (id)allocWithZone:(NSZonePtr)_zone {
    let host_object = Box::new(NSOperationQueueHostObject {
        suspended: false,
        max_concurrent_operation_count: -1,
        name: nil,
        pending: Vec::new(),
    });
    env.objc.alloc_object(this, host_object, &mut env.mem)
}

+ (id)mainQueue {
    if let Some(queue) = State::get(env).main_queue {
        return queue;
    }
    let queue: id = msg![env; this new];
    State::get(env).main_queue = Some(queue);
    queue
}

+ (id)currentQueue {
    let tid = env.current_thread;
    if let Some(&(_, queue)) = State::get(env).executing.iter().rev().find(|&&(owner, _)| owner == tid) {
        return queue;
    }
    msg![env; this mainQueue]
}

- (())addOperation:(id)operation {
    if env.objc.borrow::<NSOperationQueueHostObject>(this).suspended {
        retain(env, operation);
        env.objc
            .borrow_mut::<NSOperationQueueHostObject>(this)
            .pending
            .push(operation);
    } else {
        run_operation(env, operation);
    }
}

- (())addOperationWithBlock:(MutPtr<BlockLiteral>)block {
    // Blocks passed to this convenience method may live on the guest stack.
    // Until iDared has a general Block_copy implementation, executing before
    // returning is the lifetime-safe subset of the queue contract and matches
    // this class's existing deterministic synchronous operation model.
    log_once!("NSOperationQueue addOperationWithBlock: executes synchronously");
    invoke_block_synchronously(env, block);
}

- (())addOperations:(id)operations waitUntilFinished:(bool)_wait {
    let count: NSUInteger = msg![env; operations count];
    for index in 0..count {
        let operation: id = msg![env; operations objectAtIndex:index];
        let _: () = msg![env; this addOperation:operation];
    }
}

- (())cancelAllOperations {
    let pending = env.objc.borrow::<NSOperationQueueHostObject>(this).pending.clone();
    for operation in pending {
        let _: () = msg![env; operation cancel];
    }
}

- (id)operations {
    let pending = env.objc.borrow::<NSOperationQueueHostObject>(this).pending.clone();
    for &operation in &pending {
        retain(env, operation);
    }
    let operations = ns_array::from_vec(env, pending);
    autorelease(env, operations)
}

- (NSUInteger)operationCount {
    env.objc.borrow::<NSOperationQueueHostObject>(this).pending.len() as NSUInteger
}

- (NSInteger)maxConcurrentOperationCount {
    env.objc.borrow::<NSOperationQueueHostObject>(this).max_concurrent_operation_count
}
- (())setMaxConcurrentOperationCount:(NSInteger)count {
    env.objc.borrow_mut::<NSOperationQueueHostObject>(this).max_concurrent_operation_count = count;
}

- (bool)isSuspended {
    env.objc.borrow::<NSOperationQueueHostObject>(this).suspended
}
- (())setSuspended:(bool)suspended {
    let was_suspended = env.objc.borrow::<NSOperationQueueHostObject>(this).suspended;
    env.objc.borrow_mut::<NSOperationQueueHostObject>(this).suspended = suspended;
    if was_suspended && !suspended {
        let pending = std::mem::take(
            &mut env.objc.borrow_mut::<NSOperationQueueHostObject>(this).pending,
        );
        for operation in pending {
            run_operation(env, operation);
            release(env, operation);
        }
    }
}

- (())waitUntilAllOperationsAreFinished {
    let _: () = msg![env; this setSuspended:false];
}

- (id)name {
    env.objc.borrow::<NSOperationQueueHostObject>(this).name
}
- (())setName:(id)name {
    let copied_name: id = msg![env; name copy];
    let old_name = env.objc.borrow::<NSOperationQueueHostObject>(this).name;
    env.objc.borrow_mut::<NSOperationQueueHostObject>(this).name = copied_name;
    release(env, old_name);
}

- (())dealloc {
    let host_object = env.objc.borrow::<NSOperationQueueHostObject>(this);
    let name = host_object.name;
    let pending = host_object.pending.clone();
    release(env, name);
    for operation in pending {
        release(env, operation);
    }
    env.objc.dealloc_object(this, &mut env.mem)
}

@end

};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::objc::msg_class;

    #[test]
    fn phase26c_operation_retains_objects_but_passes_integer_bits() {
        assert!(single_integer_argument("v12@0:4i8"));
        for t in ["v@:@", "v@:@?", "v@:q", "v@:^i", "v@:ii", "v@:{P=ii}", ""] {
            assert!(!single_integer_argument(t));
        }
        let env = &mut Environment::new_fake_for_test_with_thread();
        let stack = env.mem.alloc(0x1000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x1000;
        let target: id = msg_class![env; NSOperation new];
        let selector = env.objc.register_host_selector("setQueuePriority:".to_owned(), &mut env.mem);
        let op: id = msg_class![env; NSInvocationOperation alloc];
        let word = id::from_bits(4);
        let op: id = msg![env; op initWithTarget:target selector:selector object:word];
        () = msg![env; op start];
        let result: NSInteger = msg![env; target queuePriority];
        assert_eq!(result, 4);
        release(env, op);
        let selector = env.objc.register_host_selector("isEqual:".to_owned(), &mut env.mem);
        let arg: id = msg_class![env; NSObject new];
        let op: id = msg_class![env; NSInvocationOperation alloc];
        let op: id = msg![env; op initWithTarget:target selector:selector object:arg];
        assert_eq!(env.objc.refcount_for_diagnostics(arg), Some(2));
        release(env, op);
        assert_eq!(env.objc.refcount_for_diagnostics(arg), Some(1));
        release(env, arg);
        release(env, target);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = 0;
        env.mem.free(stack);
    }

    #[test]
    fn invocation_operation_retains_and_invokes_its_invocation() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let target: id = msg_class![env; NSObject new];
        let selector = env
            .objc
            .register_host_selector("description".to_owned(), &mut env.mem);
        let signature: id = msg![env; target methodSignatureForSelector:selector];
        let invocation: id = msg_class![env; NSInvocation invocationWithMethodSignature:signature];
        () = msg![env; invocation setTarget:target];
        () = msg![env; invocation setSelector:selector];
        let operation: id = msg_class![env; NSInvocationOperation alloc];
        let operation: id = msg![env; operation initWithInvocation:invocation];
        let stored: id = msg![env; operation invocation];
        assert_eq!(stored, invocation);
        () = msg![env; operation start];
        assert!(msg![env; operation isFinished]);
        release(env, operation);
        release(env, target);
    }
}
