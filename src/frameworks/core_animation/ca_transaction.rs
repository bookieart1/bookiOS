/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! `CAAnimation` and its subclasses
use std::collections::HashMap;
use std::rc::Rc;
use crate::libc::dispatch::{CopiedBlock, copy_block_for_later, dispose_copied_block, invoke_block_synchronously};

// Hold one copy across all installed animations. The last member to finish
// or be removed queues the callback for the next main-loop snapshot.
pub(super) type Completion = Rc<CopiedBlock>;

pub(super) fn retire(env: &mut Environment, completion: Completion) {
    if let Ok(block) = Rc::try_unwrap(completion) {
        env.framework_state.core_animation.completed.push(block);
    }
}

pub(crate) fn drain_completions(env: &mut Environment) {
    for block in std::mem::take(&mut env.framework_state.core_animation.completed) {
        invoke_block_synchronously(env, block.block());
        dispose_copied_block(env, block);
    }
}

pub(super) fn installed_completion(env: &mut Environment) -> Option<Completion> {
    let state = ThreadLocalState::get(env);
    if let Some(active) = state.installing.last() {
        return active.clone();
    }
    ThreadLocalState::get_current_transaction(env).and_then(|t| t.completion.clone())
}


use crate::dyld::{ConstantExports, HostConstant};
use crate::frameworks::core_animation::ca_media_timing_function::kCAMediaTimingFunctionDefault;
use crate::frameworks::core_foundation::time::CFTimeInterval;
use crate::frameworks::foundation::ns_string::{get_static_str, to_rust_string};
use crate::objc::{id, nil, objc_classes, release, retain, ClassExports};
use crate::Environment;
use crate::{msg, msg_class};

#[derive(Default)]
pub struct ThreadLocalState {
    installing: Vec<Option<Completion>>,
    implicit_transaction: Option<Transaction>,
    explicit_transactions: Vec<Transaction>,
}
impl ThreadLocalState {
    pub fn get(env: &mut Environment) -> &ThreadLocalState {
        &env.get_tl_framework_state().core_animation.ca_transaction
    }

    pub fn get_mut(env: &mut Environment) -> &mut ThreadLocalState {
        &mut env.get_tl_framework_state().core_animation.ca_transaction
    }

    pub fn get_current_transaction(env: &mut Environment) -> Option<&Transaction> {
        let thread_state = ThreadLocalState::get(env);
        thread_state
            .explicit_transactions
            .last()
            .or(thread_state.implicit_transaction.as_ref())
    }

    pub fn get_current_transaction_mut(env: &mut Environment) -> Option<&mut Transaction> {
        let thread_state = ThreadLocalState::get_mut(env);
        thread_state
            .explicit_transactions
            .last_mut()
            .or(thread_state.implicit_transaction.as_mut())
    }

    /// The current transaction, starting an implicit one if there's none, as
    /// using CATransaction outside an explicit transaction does.
    pub fn current_transaction_mut(env: &mut Environment) -> &mut Transaction {
        if ThreadLocalState::get_current_transaction(env).is_none() {
            let transaction = Transaction::new(env);
            ThreadLocalState::get_mut(env).implicit_transaction = Some(transaction);
        }
        ThreadLocalState::get_current_transaction_mut(env).unwrap()
    }

    pub fn add_animation(env: &mut Environment, layer: id, animation: id) {
        let layer_class = msg![env; layer class];
        let ca_layer = env.objc.get_known_class("CALayer", &mut env.mem);
        assert!(env.objc.class_is_subclass_of(layer_class, ca_layer));
        let anim_class = msg![env; animation class];
        let ca_animation = env.objc.get_known_class("CAAnimation", &mut env.mem);
        retain(env, layer);
        retain(env, animation);
        assert!(env.objc.class_is_subclass_of(anim_class, ca_animation));
        if let Some(transaction) = ThreadLocalState::get_current_transaction_mut(env) {
            transaction.add_animation(layer, animation);
        } else {
            let mut transaction = Transaction::new(env);
            transaction.add_animation(layer, animation);
            let thread_state = ThreadLocalState::get_mut(env);
            assert!(thread_state.implicit_transaction.is_none());
            thread_state.implicit_transaction = Some(transaction);
        };
    }

    pub fn commit_implicit_transaction(env: &mut Environment) {
        let state = ThreadLocalState::get_mut(env);
        assert!(state.explicit_transactions.is_empty()); // TODO: Verify what should happen
        if let Some(transaction) = std::mem::take(&mut state.implicit_transaction) {
            transaction.commit(env);
        }
    }

    fn push_explicit_transaction(env: &mut Environment) {
        let transaction = Transaction::new(env);
        ThreadLocalState::get_mut(env)
            .explicit_transactions
            .push(transaction);
    }

    fn pop_explicit_transaction(env: &mut Environment) -> Transaction {
        ThreadLocalState::get_mut(env)
            .explicit_transactions
            .pop()
            .unwrap()
    }
}

pub struct Transaction {
    completion: Option<Completion>,
    disable_actions: bool,
    begins_from_current_state: bool,
    animation_duration: CFTimeInterval,
    animation_timing_function: id, // CAMediaTimingFunction*
    data: HashMap<String, id>,
    animations: Vec<(id, id)>, // CALayer*, CAAnimation*
}
impl Transaction {
    fn new(env: &mut Environment) -> Self {
        let animation_timing_function_name = get_static_str(env, kCAMediaTimingFunctionDefault);
        let animation_timing_function =
            msg_class![env; CAMediaTimingFunction functionWithName:animation_timing_function_name];
        retain(env, animation_timing_function);
        Self {
            completion: None,
            disable_actions: false,
            begins_from_current_state: false,
            animation_duration: 0.25,
            animation_timing_function,
            data: HashMap::default(),
            animations: Vec::default(),
        }
    }

    pub fn disables_actions(&self) -> bool {
        self.disable_actions
    }

    pub fn begins_from_current_state(&self) -> bool {
        self.begins_from_current_state
    }

    pub fn set_begins_from_current_state(&mut self, begins: bool) {
        self.begins_from_current_state = begins;
    }

    pub fn get_animations(&self) -> Vec<(id, id)> {
        self.animations.clone()
    }

    fn add_animation(&mut self, layer: id, animation: id) {
        self.animations.push((layer, animation));
    }

    fn commit(self, env: &mut Environment) {
        for (layer, animation) in self.animations {
            if !self.disable_actions {
                () = msg![env; animation setDuration: (self.animation_duration)];
                () = msg![env; animation setTimingFunction: (self.animation_timing_function)];
                ThreadLocalState::get_mut(env).installing.push(self.completion.clone());
                // Replace overlapping implicit geometry by property instead
                // of applying competing updates in hash iteration order.
                let path: id = msg![env; animation keyPath];
                let key = match crate::frameworks::foundation::ns_string::to_rust_string(env, path).as_ref() {
                    "transform" | "bounds" | "position" => path,
                    _ => nil,
                };
                () = msg![env; layer addAnimation: animation forKey: key];
                ThreadLocalState::get_mut(env).installing.pop();
            }
            release(env, layer);
            release(env, animation);
        }

        if let Some(group) = self.completion { retire(env, group); }
        for (_key, value) in self.data {
            release(env, value);
        }
        release(env, self.animation_timing_function);
    }
}

pub const kCATransactionAnimationDuration: &str = "animationDuration";
pub const kCATransactionDisableActions: &str = "disableActions";
pub const kCATransactionAnimationTimingFunction: &str = "animationTimingFunction";
pub const kCATransactionCompletionBlock: &str = "completionBlock";

pub const CONSTANTS: ConstantExports = &[
    (
        "_kCATransactionAnimationDuration",
        HostConstant::NSString(kCATransactionAnimationDuration),
    ),
    (
        "_kCATransactionDisableActions",
        HostConstant::NSString(kCATransactionDisableActions),
    ),
    (
        "_kCATransactionAnimationTimingFunction",
        HostConstant::NSString(kCATransactionAnimationTimingFunction),
    ),
    (
        "_kCATransactionCompletionBlock",
        HostConstant::NSString(kCATransactionCompletionBlock),
    ),
];

pub const CLASSES: ClassExports = objc_classes! {

(env, this, _cmd);

@implementation CATransaction: NSObject

+ (())setCompletionBlock:(id)block {
    let copy = (block != nil).then(|| Rc::new(copy_block_for_later(env, block.cast())));
    let t = ThreadLocalState::current_transaction_mut(env);
    if let Some(previous) = std::mem::replace(&mut t.completion, copy) {
        if let Ok(unused) = Rc::try_unwrap(previous) {
            dispose_copied_block(env, unused);
        }
    }
}

+ (id)completionBlock {
    ThreadLocalState::get_current_transaction(env)
        .and_then(|t| t.completion.as_ref())
        .map_or(nil, |b| b.block().cast())
}

+ (())setValue:(id)value forKey:(id)key {
    let key_string = to_rust_string(env, key);
    log_dbg!("[CATransaction setValue:{:?} forKey:{:?} ({})]", value, key, key_string);
    match &*key_string  {
        kCATransactionAnimationDuration => {
            let value: CFTimeInterval = msg![env; value doubleValue];
            ThreadLocalState::current_transaction_mut(env).animation_duration = value;
        },
        kCATransactionDisableActions => {
            let value: bool = msg![env; value boolValue];
            ThreadLocalState::current_transaction_mut(env).disable_actions = value;
        },
        kCATransactionAnimationTimingFunction => {
            let transaction = ThreadLocalState::current_transaction_mut(env);
            let old_value = std::mem::replace(&mut transaction.animation_timing_function, value);
            retain(env, value);
            release(env, old_value);
        },
        kCATransactionCompletionBlock => {
            () = msg![env; this setCompletionBlock:value];
        },
        _ => {
            let transaction = ThreadLocalState::current_transaction_mut(env);
            let old_value = transaction.data.insert(key_string.to_string(), value).unwrap_or(nil);
            retain(env, value);
            release(env, old_value);
        }
    };
}
+ (id)valueForKey:(id)key { // NSString*
    let key_string = to_rust_string(env, key);
    let value = match &*key_string {
        kCATransactionAnimationDuration => {
            let animation_duration = ThreadLocalState::current_transaction_mut(env).animation_duration;
            msg_class![env; NSNumber numberWithDouble:animation_duration]
        },
        kCATransactionDisableActions => {
            let disable_actions = ThreadLocalState::current_transaction_mut(env).disable_actions;
            msg_class![env; NSNumber numberWithBool:disable_actions]
        },
        kCATransactionAnimationTimingFunction => {
            ThreadLocalState::current_transaction_mut(env).animation_timing_function
        },
        kCATransactionCompletionBlock => {
            msg![env; this completionBlock]
        },
        _ => {
            ThreadLocalState::current_transaction_mut(env).data.get(&*key_string).cloned().unwrap_or(nil)
        }
    };
    log_dbg!("[CATransaction valueForKey:{:?} ({})] => {:?}", key, key_string, value);
    value
}

+ (())begin {
    log_dbg!("[CATransaction begin]");
    ThreadLocalState::push_explicit_transaction(env);
}

+ (())commit {
    log_dbg!("[CATransaction commit]");
    ThreadLocalState::pop_explicit_transaction(env).commit(env);
}

+ (bool)disableActions {
    let key = get_static_str(env, kCATransactionDisableActions);
    let value = msg![env; this valueForKey: key];
    msg![env; value boolValue]
}
+ (())setDisableActions:(bool)flag {
    let value: id = msg_class![env; NSNumber numberWithBool: flag];
    let key = get_static_str(env, kCATransactionDisableActions);
    msg![env; this setValue: value forKey: key]
}

+ (CFTimeInterval)animationDuration {
    let key = get_static_str(env, kCATransactionAnimationDuration);
    let value = msg![env; this valueForKey: key];
    msg![env; value doubleValue]
}
+ (())setAnimationDuration:(CFTimeInterval)duration {
    let value: id = msg_class![env; NSNumber numberWithDouble: duration];
    let key = get_static_str(env, kCATransactionAnimationDuration);
    msg![env; this setValue: value forKey: key]
}

+ (id)animationTimingFunction {
    let key = get_static_str(env, kCATransactionAnimationTimingFunction);
    msg![env; this valueForKey: key]
}
+ (())setAnimationTimingFunction:(id)animation_timing_function { // CAMediaTimingFunction *
    let key = get_static_str(env, kCATransactionAnimationTimingFunction);
    msg![env; this setValue: animation_timing_function forKey: key]
}
@end

};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frameworks::foundation::NSUInteger;

    #[test]
    fn begins_from_current_state_is_scoped_to_the_current_transaction() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let stack_size = 0x1000;
        let stack = env.mem.alloc(stack_size);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + stack_size;
        ThreadLocalState::push_explicit_transaction(&mut env);
        assert!(!ThreadLocalState::get_current_transaction(&mut env)
            .unwrap()
            .begins_from_current_state());
        ThreadLocalState::current_transaction_mut(&mut env).set_begins_from_current_state(true);
        assert!(ThreadLocalState::get_current_transaction(&mut env)
            .unwrap()
            .begins_from_current_state());

        ThreadLocalState::push_explicit_transaction(&mut env);
        assert!(!ThreadLocalState::get_current_transaction(&mut env)
            .unwrap()
            .begins_from_current_state());
        ThreadLocalState::pop_explicit_transaction(&mut env).commit(&mut env);
        assert!(ThreadLocalState::get_current_transaction(&mut env)
            .unwrap()
            .begins_from_current_state());
        ThreadLocalState::pop_explicit_transaction(&mut env).commit(&mut env);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = 0;
        env.mem.free(stack);
    }

    #[test]
    fn development_255_transaction_owns_default_timing_function() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let stack_size = 0x1000;
        let stack = env.mem.alloc(stack_size);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + stack_size;

        let name = get_static_str(env, kCAMediaTimingFunctionDefault);
        let timing_function: id =
            msg_class![env; CAMediaTimingFunction functionWithName:name];
        let before: NSUInteger = msg![env; timing_function retainCount];

        let transaction = Transaction::new(env);
        let during: NSUInteger = msg![env; timing_function retainCount];
        assert_eq!(during, before + 1);

        transaction.commit(env);
        let after: NSUInteger = msg![env; timing_function retainCount];
        assert_eq!(after, before);

        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = 0;
        env.mem.free(stack);
    }
}
