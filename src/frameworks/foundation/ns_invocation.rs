/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! `NSInvocation`.

use crate::abi::{extend_stack_for_args, write_next_arg, GuestArg};
use crate::cpu::Cpu;
use crate::frameworks::core_graphics::{CGPoint, CGRect, CGSize};
use crate::frameworks::foundation::{NSInteger, NSUInteger};
use crate::libc::string::strdup;
use crate::mem::{ConstPtr, MutPtr, MutVoidPtr};
use crate::msg;
use crate::objc::{
    autorelease, id, nil, objc_classes, objc_msgSend, release, retain, ClassExports, HostObject,
    SEL,
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::objc::msg_class;
    use crate::Environment;

    #[test]
    fn selector_typed_argument_round_trips_through_invocation() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let stack = env.mem.alloc(0x1000);
        env.cpu.regs_mut()[Cpu::SP] = stack.to_bits() + 0x1000;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let target: id = msg_class![env; NSObject new];
        let perform = env
            .objc
            .register_host_selector("performSelector:".to_owned(), &mut env.mem);
        let description = env
            .objc
            .register_host_selector("description".to_owned(), &mut env.mem);
        let signature: id = msg![env; target methodSignatureForSelector:perform];
        assert_ne!(signature, nil);
        let invocation: id = msg_class![env; NSInvocation invocationWithMethodSignature:signature];
        () = msg![env; invocation setTarget:target];
        () = msg![env; invocation setSelector:perform];
        let recorded_selector: SEL = msg![env; invocation selector];
        assert_eq!(recorded_selector, perform);
        let selector_argument = env.mem.alloc_and_write(description);
        let selector_argument_raw: MutVoidPtr = selector_argument.cast();
        () = msg![env; invocation setArgument:selector_argument_raw atIndex:2i32];
        () = msg![env; invocation invoke];
        let return_value = env.mem.alloc_and_write(nil);
        let return_value_raw: MutVoidPtr = return_value.cast();
        () = msg![env; invocation getReturnValue:return_value_raw];
        assert_ne!(env.mem.read(return_value), nil);
        env.mem.free(return_value.cast());
        env.mem.free(selector_argument.cast());
        release(env, target);
        release(env, pool);
        env.cpu.regs_mut()[Cpu::SP] = 0;
        env.mem.free(stack);
    }

    #[test]
    fn development_255_riddim_invocation_method_signature_round_trips() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let target: id = msg_class![env; NSObject new];
        let description = env
            .objc
            .register_host_selector("description".to_owned(), &mut env.mem);
        let signature: id = msg![env; target methodSignatureForSelector:description];
        let invocation: id = msg_class![env; NSInvocation invocationWithMethodSignature:signature];

        let returned: id = msg![env; invocation methodSignature];
        assert_eq!(returned, signature);

        release(env, target);
        release(env, pool);
    }
}

struct NSInvocationHostObject {
    /// `NSMethodSignature *`
    sig: id,
    /// Argument type strings resolved from `sig` at creation time
    argument_types: Vec<String>,
    /// Objective-C return type resolved from `sig` at creation time.
    return_type: String,
    /// Most recent return value, in the representation exposed by
    /// `getReturnValue:`.
    return_value: Vec<u8>,
    return_written: bool,
    target: id,
    selector: Option<SEL>,
    /// Per-slot owned buffer for each argument.
    /// Option denotes if argument was set with `setArgument:atIndex:`
    arguments: Vec<Option<MutVoidPtr>>,
    arguments_retained: bool,
    /// Objects retained by `retainArguments`
    retained_objects: Vec<id>,
    /// C string copies made by `retainArguments`
    copied_strings: Vec<MutPtr<u8>>,
}
impl HostObject for NSInvocationHostObject {}

fn record_invocation_state(
    env: &mut crate::Environment,
    action: &'static str,
    invocation: id,
    argument_index: i32,
) {
    let (target, selector, argument_count, set_mask) = {
        let host = env.objc.borrow::<NSInvocationHostObject>(invocation);
        let set_mask =
            host.arguments
                .iter()
                .take(32)
                .enumerate()
                .fold(0u32, |mask, (index, argument)| {
                    if argument.is_some() {
                        mask | (1u32 << index)
                    } else {
                        mask
                    }
                });
        (
            host.target.to_bits(),
            host.selector.map_or(0, |selector| {
                let mut regs = [0];
                selector.to_regs(&mut regs);
                regs[0]
            }),
            host.arguments.len().try_into().unwrap_or(u32::MAX),
            set_mask,
        )
    };
    #[cfg(windows)]
    if env.options.display_trace && crate::phase1::automated() {
        let host=env.objc.borrow::<NSInvocationHostObject>(invocation);
        if let Some(sel)=host.selector {
            let name=sel.as_str(&env.mem);
            if name.contains("error:") || name.contains("autologin") {
                let slots:Vec<_>=host.arguments.iter().zip(&host.argument_types)
                    .filter_map(|(loc,ty)| if ty=="@" { loc.map(|p|{let obj:id=env.mem.read(p.cast().cast_const());obj}) } else { None }).collect();
                log!("invoke28 {action} {invocation:?} {name} {slots:?} held={}",host.arguments_retained);
            }
        }
    }
    env.diagnostic_invocation_event(
        action,
        invocation.to_bits(),
        target,
        selector,
        argument_index,
        argument_count,
        set_mask,
    );
}

/// Forward at most three one-word arguments for a void send, or two
/// for an integer result. An existing single CGPoint uses r2 and r3.
/// Capture r2 and r3 before any nested message. A missing or unsupported
/// signature falls through to the original strict dispatch failure.
pub(crate) fn try_forward_word(env: &mut crate::Environment, receiver: id, sel: SEL) -> Option<u32> {
    use crate::objc::msg_class;
    let sp = env.cpu.regs()[Cpu::SP];
    let mut args = [env.cpu.regs()[2], env.cpu.regs()[3], 0];
    let sig: id = msg![env; receiver methodSignatureForSelector:sel];
    if sig == nil {
        return None;
    }
    let ret: ConstPtr<u8> = msg![env; sig methodReturnType];
    let integer = match env.mem.cstr_at(ret) {
        b"v" => false,
        b"i" | b"I" => true,
        _ => return None,
    };
    let n: NSUInteger = msg![env; sig numberOfArguments];
    if !(2..=5).contains(&n) || (n == 5 && integer)
        || sel.as_str(&env.mem).matches(':').count() != (n - 2) as usize
    {
        return None;
    }
    let mut point = false;
    for i in 0..n {
        let ty: ConstPtr<u8> = msg![env; sig getArgumentTypeAtIndex:i];
        let kind = env.mem.cstr_at(ty);
        let supported = match i {
            0 => kind == b"@",
            1 => kind == b":",
            2 if n == 3 && kind == b"{CGPoint=ff}" => {
                point = true;
                true
            }
            _ => matches!(kind, b"i" | b"I" | b"@" | b":" | b"f" | b"c"),
        };
        if !supported {
            return None;
        }
    }
    // Signature discovery can change the live registers. Read through
    // the original stack pointer only for a validated fifth parameter.
    // The caller's slot must not be consulted after forwarding returns.
    if n == 5 {
        args[2] = env.mem.read(ConstPtr::from_bits(sp));
    }
    let inv: id = msg_class![env; NSInvocation invocationWithMethodSignature:sig];
    () = msg![env; inv setTarget:receiver];
    () = msg![env; inv setSelector:sel];
    for i in 2..n {
        let slot: MutVoidPtr = if point {
            env.mem.alloc_and_write(CGPoint::from_regs(&args[..2])).cast()
        } else {
            env.mem.alloc_and_write(args[(i - 2) as usize]).cast()
        };
        () = msg![env; inv setArgument:slot atIndex:(i as i32)];
        env.mem.free(slot);
    }
    () = msg![env; receiver forwardInvocation:inv];
    if !integer {
        return Some(0);
    }
    let output = env.objc.borrow::<NSInvocationHostObject>(inv);
    if !output.return_written {
        return None;
    }
    Some(u32::from_le_bytes(output.return_value.as_slice().try_into().ok()?))
}

pub const CLASSES: ClassExports = objc_classes! {

(env, this, _cmd);

@implementation NSInvocation: NSObject

+ (id)invocationWithMethodSignature:(id)sig { // NSMethodSignature *
    retain(env, sig);
    let num_of_args: NSUInteger = msg![env; sig numberOfArguments];
    let mut argument_types: Vec<String> = Vec::with_capacity(num_of_args as usize);
    for i in 0..num_of_args {
        let type_ptr: ConstPtr<u8> = msg![env; sig getArgumentTypeAtIndex:i];
        argument_types.push(env.mem.cstr_at_utf8(type_ptr).unwrap().to_string());
    }
    let return_type_ptr: ConstPtr<u8> = msg![env; sig methodReturnType];
    let return_type = env.mem.cstr_at_utf8(return_type_ptr).unwrap().to_string();
    let return_length: NSUInteger = msg![env; sig methodReturnLength];
    let host_object = Box::new(NSInvocationHostObject {
        sig,
        argument_types,
        return_type,
        return_value: vec![0; return_length as usize],
        return_written: false,
        target: nil,
        selector: None,
        arguments: vec![None; num_of_args as usize],
        arguments_retained: false,
        retained_objects: Vec::new(),
        copied_strings: Vec::new(),
    });
    let res = env.objc.alloc_object(this, host_object, &mut env.mem);
    record_invocation_state(env, "create", res, -1);
    autorelease(env, res)
}

- (id)target {
    env.objc.borrow::<NSInvocationHostObject>(this).target
}

- (id)methodSignature {
    env.objc.borrow::<NSInvocationHostObject>(this).sig
}

- (())setTarget:(id)target {
    let old_target = env.objc.borrow::<NSInvocationHostObject>(this).target;
    let arguments_retained = env.objc.borrow::<NSInvocationHostObject>(this).arguments_retained;
    env.objc.borrow_mut::<NSInvocationHostObject>(this).target = target;
    if arguments_retained {
        retain(env, target);
        release(env, old_target);
    }
    record_invocation_state(env, "set-target", this, -1);
}

- (())setSelector:(SEL)selector {
    assert!(env.objc.borrow_mut::<NSInvocationHostObject>(this).selector.is_none()); // TODO
    env.objc.borrow_mut::<NSInvocationHostObject>(this).selector = Some(selector);
    record_invocation_state(env, "set-selector", this, -1);
}

- (SEL)selector {
    env.objc
        .borrow::<NSInvocationHostObject>(this)
        .selector
        .expect("NSInvocation selector requested before it was set")
}

- (bool)argumentsRetained {
    env.objc.borrow::<NSInvocationHostObject>(this).arguments_retained
}

- (())retainArguments {
    // TODO: handle return val
    // TODO: copy blocks
    assert!(!env.objc.borrow::<NSInvocationHostObject>(this).arguments_retained); // TODO

    let target = env.objc.borrow::<NSInvocationHostObject>(this).target;
    retain(env, target);

    let mut retained_objects: Vec<id> = Vec::new();
    let mut copied_strings: Vec<MutPtr<u8>> = Vec::new();

    // Skip index 0 (self) and 1 (SEL): handled via target/selector fields.
    let num_of_args = env.objc.borrow::<NSInvocationHostObject>(this).argument_types.len();
    for i in 2..num_of_args {
        let host = env.objc.borrow::<NSInvocationHostObject>(this);
        let Some(arg_loc) = host.arguments[i] else { continue };
        match host.argument_types[i].as_str() {
            "@" => {
                let obj: id = env.mem.read(arg_loc.cast().cast_const());
                retain(env, obj);
                retained_objects.push(obj);
            }
            "*" => {
                let str: MutPtr<u8> = env.mem.read(arg_loc.cast().cast_const());
                let str_copy = strdup(env, str.cast_const());
                env.mem.write(arg_loc.cast(), str_copy);
                copied_strings.push(str_copy);
            }
            _ => {}
        }
    }

    let host = env.objc.borrow_mut::<NSInvocationHostObject>(this);
    host.retained_objects = retained_objects;
    host.copied_strings = copied_strings;
    host.arguments_retained = true;
    record_invocation_state(env, "retain-arguments", this, -1);
}

- (())setArgument:(MutVoidPtr)arg_loc
          atIndex:(NSInteger)idx {
    let &NSInvocationHostObject {
        ref arguments,
        arguments_retained,
        ..
    } = env.objc.borrow::<NSInvocationHostObject>(this);

    // 0 and 1 are reserved for `self` and `_cmd`
    // TODO: can they be set too?
    assert!(1 < idx && idx < arguments.len() as NSInteger);

    if let Some(prev_arg) = arguments[idx as usize] {
        env.mem.free(prev_arg.cast());
    }

    let argument_types: &Vec<String> = env
        .objc
        .borrow::<NSInvocationHostObject>(this)
        .argument_types
        .as_ref();
    let arg_type = argument_types.get(idx as usize).unwrap();
    let selector = env
        .objc
        .borrow::<NSInvocationHostObject>(this)
        .selector;
    let is_init_with_frame_rect = arg_type == "?"
        && idx == 2
        && selector
            .map(|selector| selector.as_str(&env.mem) == "initWithFrame:")
            .unwrap_or(false);
    let new: MutVoidPtr = match arg_type.as_str() {
        "c" => {
            let byte: u8 = env.mem.read(arg_loc.cast());
            env.mem.alloc_and_write(byte).cast()
        }
        "i" | "I" => {
            let bits: u32 = env.mem.read(arg_loc.cast());
            env.mem.alloc_and_write(bits).cast()
        }
        "f" => {
            let arg_loc: MutPtr<f32> = arg_loc.cast();
            let arg = env.mem.read(arg_loc);
            env.mem.alloc_and_write(arg).cast()
        }
        "@" => {
            assert!(!arguments_retained); // TODO
            let arg_loc: MutPtr<id> = arg_loc.cast();
            let arg = env.mem.read(arg_loc);
            env.mem.alloc_and_write(arg).cast()
        }
        ":" => {
            let arg_loc: MutPtr<SEL> = arg_loc.cast();
            let arg = env.mem.read(arg_loc);
            env.mem.alloc_and_write(arg).cast()
        }
        "*" => {
            assert!(!arguments_retained); // TODO
            let arg_loc: MutPtr<MutPtr<u8>> = arg_loc.cast();
            let arg = env.mem.read(arg_loc);
            env.mem.alloc_and_write(arg).cast()
        }
        // pointer cases
        _ if arg_type.starts_with('^') => {
            let arg_loc: MutPtr<MutVoidPtr> = arg_loc.cast();
            let arg = env.mem.read(arg_loc);
            env.mem.alloc_and_write(arg).cast()
        }
        "{CGPoint=ff}" => {
            let p: CGPoint = env.mem.read(arg_loc.cast());
            env.mem.alloc_and_write(p).cast()
        }
        "{CGSize=ff}" => {
            let p: CGSize = env.mem.read(arg_loc.cast());
            env.mem.alloc_and_write(p).cast()
        }
        "?" if is_init_with_frame_rect => {
            let arg_loc: MutPtr<CGRect> = arg_loc.cast();
            let arg = env.mem.read(arg_loc);
            env.mem.alloc_and_write(arg).cast()
        }
        _ => {
            let selector = env
                .objc
                .borrow::<NSInvocationHostObject>(this)
                .selector
                .map(|selector| selector.as_str(&env.mem).to_owned())
                .unwrap_or_else(|| "<not set>".to_owned());
            unimplemented!(
                "unhandled argument type {arg_type} for selector {selector}; signature arguments: {:?}",
                argument_types
            )
        }
    };

    env.objc.borrow_mut::<NSInvocationHostObject>(this).arguments[idx as usize] = Some(new);
    record_invocation_state(env, "set-argument", this, idx);
}

- (())invokeWithTarget:(id)target {
    () = msg![env; this setTarget:target];
    () = msg![env; this invoke];
}

- (())getReturnValue:(MutVoidPtr)buffer {
    let return_value = &env.objc.borrow::<NSInvocationHostObject>(this).return_value;
    if !return_value.is_empty() {
        env.mem
            .bytes_at_mut(buffer.cast(), return_value.len().try_into().unwrap())
            .copy_from_slice(return_value);
    }
}

- (())setReturnValue:(MutVoidPtr)buffer {
    let return_length = env
        .objc
        .borrow::<NSInvocationHostObject>(this)
        .return_value
        .len();
    if return_length != 0 {
        let new_value = env
            .mem
            .bytes_at(buffer.cast(), return_length.try_into().unwrap())
            .to_vec();
        let host = env.objc.borrow_mut::<NSInvocationHostObject>(this);
        host.return_value = new_value;
        host.return_written = true;
    }
}

- (())invoke {
    record_invocation_state(env, "invoke", this, -1);
    // Native NSInvocation storage is zero-filled. Preserve strict handling for
    // unsupported scalar layouts, but materialize omitted object arguments as
    // nil instead of treating the untouched zero slot as an emulator fault.
    let missing_object_arguments: Vec<usize> = {
        let host = env.objc.borrow::<NSInvocationHostObject>(this);
        host.arguments
            .iter()
            .enumerate()
            .skip(2)
            .filter_map(|(index, argument)| {
                argument.is_none().then(|| {
                    assert_eq!(host.argument_types[index], "@");
                    index
                })
            })
            .collect()
    };
    for index in missing_object_arguments {
        let zero = env.mem.alloc_and_write(nil).cast();
        env.objc.borrow_mut::<NSInvocationHostObject>(this).arguments[index] = Some(zero);
        record_invocation_state(env, "default-nil-argument", this, index as i32);
    }

    // `call_from_host` re-use
    // TODO: retval_ptr
    // TODO: cross check against frame length from NSMethodSignature
    let mut reg_count = 0;
    let argument_types: &Vec<String> = env.objc.borrow::<NSInvocationHostObject>(this).argument_types.as_ref();
    let selector = env.objc.borrow::<NSInvocationHostObject>(this).selector.unwrap();
    for (index, arg_type) in argument_types.iter().enumerate() {
        // TODO: refactor and simplify
        reg_count += match arg_type.as_str() {
            "@" => <id as GuestArg>::REG_COUNT,
            ":" => <SEL as GuestArg>::REG_COUNT,
            "i" | "I" => <u32 as GuestArg>::REG_COUNT,
            "f" => <f32 as GuestArg>::REG_COUNT,
            "{CGPoint=ff}" => <CGPoint as GuestArg>::REG_COUNT,
            "{CGSize=ff}" => <CGSize as GuestArg>::REG_COUNT,
            "c" => <u8 as GuestArg>::REG_COUNT,
            "*" => <MutPtr<u8> as GuestArg>::REG_COUNT,
            // pointer cases
            _ if arg_type.starts_with('^') => <MutVoidPtr as GuestArg>::REG_COUNT,
            "?" if index == 2 && selector.as_str(&env.mem) == "initWithFrame:" => {
                <CGRect as GuestArg>::REG_COUNT
            }
            _ => unimplemented!("reg_count for {arg_type}")
        }
    }
    let regs = env.cpu.regs_mut();
    let old_sp = extend_stack_for_args(
        reg_count,
        regs,
    );

    let arguments: &Vec<Option<MutVoidPtr>> = env.objc.borrow::<NSInvocationHostObject>(this).arguments.as_ref();
    let mut reg_offset = 0;
    for i in 0..arguments.len() {
        // TODO: do not handle target and sel as special cases
        if i == 0 {
            assert!(argument_types[i] == "@");
            // target
            let target = env.objc.borrow::<NSInvocationHostObject>(this).target;
            let regs = env.cpu.regs_mut();
            write_next_arg::<id>(&mut reg_offset, regs, &mut env.mem, target);
            continue;
        }
        if i == 1 {
            assert!(argument_types[i] == ":");
            // selector
            let selector = env.objc.borrow::<NSInvocationHostObject>(this).selector.unwrap();
            let regs = env.cpu.regs_mut();
            write_next_arg::<SEL>(&mut reg_offset, regs, &mut env.mem, selector);
            continue;
        }
        let arg_slot = arguments[i].unwrap();
        let arg_type = argument_types[i].as_str();
        // TODO: refactor and simplify
        match arg_type {
            "{CGPoint=ff}" => {
    #[cfg(windows)]
    if env.options.display_trace && crate::phase1::automated() {
        static COUNT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        if COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 16 {
            log!("coverage26 invoke CGPoint");
        }
    }
                let p: CGPoint = env.mem.read(arg_slot.cast());
                write_next_arg(&mut reg_offset, env.cpu.regs_mut(), &mut env.mem, p);
            }
            "{CGSize=ff}" => {
    #[cfg(windows)]
    if env.options.display_trace && crate::phase1::automated() {
        static COUNT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        if COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 16 {
            log!("coverage26 invoke CGSize");
        }
    }
                let p: CGSize = env.mem.read(arg_slot.cast());
                write_next_arg(&mut reg_offset, env.cpu.regs_mut(), &mut env.mem, p);
            }
            "@" => {
                let arg: ConstPtr<id> = arg_slot.cast().cast_const();
                let arg_val = env.mem.read(arg);
                let regs = env.cpu.regs_mut();
                write_next_arg::<id>(&mut reg_offset, regs, &mut env.mem, arg_val);
            },
            ":" => {
                let arg: ConstPtr<SEL> = arg_slot.cast().cast_const();
                let arg_val = env.mem.read(arg);
                let regs = env.cpu.regs_mut();
                write_next_arg::<SEL>(&mut reg_offset, regs, &mut env.mem, arg_val);
            },
            "i" | "I" => {
                let bits: u32 = env.mem.read(arg_slot.cast().cast_const());
                write_next_arg::<u32>(&mut reg_offset, env.cpu.regs_mut(), &mut env.mem, bits);
            }
            "f" => {
                let arg: ConstPtr<f32> = arg_slot.cast().cast_const();
                let arg_val = env.mem.read(arg);
                let regs = env.cpu.regs_mut();
                write_next_arg::<f32>(&mut reg_offset, regs, &mut env.mem, arg_val);
            },
            "c" => {
                let arg: ConstPtr<u8> = arg_slot.cast().cast_const();
                let arg_val = env.mem.read(arg);
                let regs = env.cpu.regs_mut();
                write_next_arg::<u8>(&mut reg_offset, regs, &mut env.mem, arg_val);
            }
            "*" => {
                let arg: ConstPtr<MutPtr<u8>> = arg_slot.cast().cast_const();
                let arg_val = env.mem.read(arg);
                let regs = env.cpu.regs_mut();
                write_next_arg::<MutPtr<u8>>(&mut reg_offset, regs, &mut env.mem, arg_val);
            }
            // pointer cases
            _ if arg_type.starts_with('^') => {
                let arg: ConstPtr<MutVoidPtr> = arg_slot.cast().cast_const();
                let arg_val = env.mem.read(arg);
                let regs = env.cpu.regs_mut();
                write_next_arg::<MutVoidPtr>(&mut reg_offset, regs, &mut env.mem, arg_val);
            }
            "?" if i == 2 && selector.as_str(&env.mem) == "initWithFrame:" => {
                let arg: ConstPtr<CGRect> = arg_slot.cast().cast_const();
                let arg_val = env.mem.read(arg);
                let regs = env.cpu.regs_mut();
                write_next_arg::<CGRect>(&mut reg_offset, regs, &mut env.mem, arg_val);
            }
            _ => unimplemented!("write_next_arg for {arg_type}")
        }
    }

    // actual invocation
    let &NSInvocationHostObject { target, selector, .. } = env.objc.borrow::<NSInvocationHostObject>(this);
    objc_msgSend(env, target, selector.unwrap());

    // Scalar and object return values on 32-bit ARM use r0, or r0-r1 for
    // eight-byte values. NSMethodSignature currently accepts these same
    // encodings, so preserve the raw ABI representation for getReturnValue:.
    // Larger aggregate returns need an implicit result pointer and remain a
    // separate implementation task.
    let return_length = env
        .objc
        .borrow::<NSInvocationHostObject>(this)
        .return_value
        .len();
    if return_length != 0 {
        let return_type = env
            .objc
            .borrow::<NSInvocationHostObject>(this)
            .return_type
            .clone();
        assert!(
            return_length <= 8,
            "NSInvocation aggregate return type {return_type:?} ({return_length} bytes) is not supported"
        );
        let regs = env.cpu.regs();
        let mut raw_return = [0u8; 8];
        raw_return[..4].copy_from_slice(&regs[0].to_le_bytes());
        if return_length > 4 {
            raw_return[4..].copy_from_slice(&regs[1].to_le_bytes());
        }
        env.objc
            .borrow_mut::<NSInvocationHostObject>(this)
            .return_value
            .copy_from_slice(&raw_return[..return_length]);
        env.objc.borrow_mut::<NSInvocationHostObject>(this).return_written = true;
    }

    let regs = env.cpu.regs_mut(); // re-borrow
    regs[Cpu::SP] = old_sp;
}

- (())dealloc {
    let &NSInvocationHostObject { sig, target, arguments_retained, .. } = env.objc.borrow::<NSInvocationHostObject>(this);
    release(env, sig);
    if arguments_retained {
        release(env, target);
        let retained_objects = std::mem::take(
            &mut env.objc.borrow_mut::<NSInvocationHostObject>(this).retained_objects
        );
        for obj in retained_objects {
            release(env, obj);
        }
        let copied_strings = std::mem::take(
            &mut env.objc.borrow_mut::<NSInvocationHostObject>(this).copied_strings
        );
        for s in copied_strings {
            env.mem.free(s.cast());
        }
    } else {
        assert!(env.objc.borrow::<NSInvocationHostObject>(this).retained_objects.is_empty());
        assert!(env.objc.borrow::<NSInvocationHostObject>(this).copied_strings.is_empty());
    }
    for ptr in env.objc.borrow::<NSInvocationHostObject>(this).arguments.iter().flatten() {
        env.mem.free(ptr.cast());
    }
    env.objc.dealloc_object(this, &mut env.mem)
}

@end

};

#[cfg(test)]
thread_local! {
    static DELAYED: std::cell::Cell<Option<id>> = const { std::cell::Cell::new(None) };
    static RECEIVED: std::cell::Cell<Option<i32>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
pub const FORWARD_TEST_CLASSES: ClassExports = objc_classes! {
(env, this, _cmd);
@implementation PhaseFiveSink: NSObject
- (())recordObject:(id)obj flag:(u8)flag time:(i32)time {
    assert_ne!(obj,nil);
    assert!(env.objc.get_host_object(obj).is_some());
    assert_eq!(flag,1);
    RECEIVED.with(|result| result.set(Some(time)));
}
- (())recordSizeWith:(id)a other:(id)b size:(CGSize)size first:(i32)first second:(i32)second flag:(u8)flag {
    assert_eq!((a, b), (this, nil));
    assert_eq!((size.width, size.height), (84.0, -7.25));
    assert_eq!((first, second, flag), (-18, 503, 1));
    RECEIVED.with(|r| r.set(Some(70)));
}
- (())recordPoint:(CGPoint)p {
    assert_eq!((p.x, p.y), (-17.5, 231.25));
    RECEIVED.with(|r| r.set(Some(9)));
}
- (i32)proxyState { 2 }
- (i32)hitPoint:(CGPoint)p {
    assert_eq!((p.x, p.y), (-17.5, 231.25));
    -901
}
- (i32)hitIndex:(i32)idx point:(CGPoint)p {
    assert_eq!(idx, 348);
    assert_eq!((p.x, p.y), (-17.5, 231.25));
    -902
}
- (())setOpacity:(u8)value {
    RECEIVED.with(|result| result.set(Some(value as i32)));
}
- (u8)opacity {
    RECEIVED.with(|result| result.get().unwrap() as u8)
}
- (())recordNumber:(i32)value {
    RECEIVED.with(|result| result.set(Some(value)));
}
@end
@implementation PhaseFiveProxy: NSObject
- (id)methodSignatureForSelector:(SEL)sel {
    let encoding: &[u8] = match sel.as_str(&env.mem) {
        "proxyState" | "noResult" => b"i8@0:4",
        "recordNumber:" => b"v12@0:4i8",
        "recordObject:flag:time:" => b"v20@0:4@8c12i16",
        "unsupported:flag:time:" => b"v24@0:4@8c12d16",
        "recordPoint:" => b"v16@0:4{CGPoint=ff}8",
        "hitPoint:" => b"i16@0:4{CGPoint=ff}8",
        _ => return nil,
    };
    let types = env.mem.alloc_and_write_cstr(encoding).cast_const();
    let sig: id = crate::objc::msg_class![env; NSMethodSignature signatureWithObjCTypes:types];
    env.mem.free(types.cast_mut().cast());
    sig
}
- (())forwardInvocation:(id)invocation {
    let selector: SEL = msg![env; invocation selector];
    if selector.as_str(&env.mem) == "noResult" {
        return;
    }
    let original: id = msg![env; invocation target];
    assert_eq!(original, this);
    let retained: bool = msg![env; invocation argumentsRetained];
    assert!(!retained);
    () = msg![env; invocation retainArguments];
    let retained: bool = msg![env; invocation argumentsRetained];
    assert!(retained);
    let target: id = crate::objc::msg_class![env; PhaseFiveSink new];
    if selector.as_str(&env.mem) == "recordObject:flag:time:" {
        () = msg![env; invocation setTarget:target];
        release(env,target);
        retain(env,invocation);
        DELAYED.with(|p| assert!(p.replace(Some(invocation)).is_none()));
        return;
    }
    () = msg![env; invocation invokeWithTarget:target];
    release(env, target);
}
@end
};

#[cfg(test)]
fn exercise_forwarding(name: &str) {
    use crate::objc::msg_class;
    let env = &mut crate::Environment::new_fake_for_test_with_thread();
    let stack = env.mem.alloc(0x10000);
    env.cpu.regs_mut()[Cpu::SP] = stack.to_bits() + 0x10000;
    let pool: id = msg_class![env; NSAutoreleasePool new];
    let proxy: id = msg_class![env; PhaseFiveProxy new];
    let sel = env.objc.register_host_selector(name.to_owned(), &mut env.mem);
    assert!(!env.objc.object_has_method(&env.mem, proxy, sel));
    RECEIVED.with(|result| result.set(None));
    env.cpu.regs_mut()[2] = (-1234i32) as u32;
    objc_msgSend(env, proxy, sel);
    assert_eq!(RECEIVED.with(|result| result.get()), Some(-1234));
    release(env, proxy);
    release(env, pool);
}

#[test]
fn phase5_forward_integer_to_another_target() {
    exercise_forwarding("recordNumber:");
}

#[test]
#[should_panic(expected = "does not respond to selector")]
fn phase5_forwarding_rejects_absent_signature() {
    exercise_forwarding("noSuchOperation:");
}

#[test]
fn phase5_kvc_byte_setter_round_trip() {
    use crate::objc::msg_class;
    let env = &mut crate::Environment::new_fake_for_test_with_thread();
    let pool: id = msg_class![env; NSAutoreleasePool new];
    let sink: id = msg_class![env; PhaseFiveSink new];
    let key = crate::frameworks::foundation::ns_string::get_static_str(env, "opacity");
    for value in [0u8, 1, 127, 128, 254, 255] {
        let number: id = msg_class![env; NSNumber numberWithFloat:(value as f32)];
        () = msg![env; sink setValue:number forKey:key];
        assert_eq!(RECEIVED.with(|r| r.get()), Some(value as i32));
        let boxed: id = msg![env; sink valueForKey:key];
        let read: u8 = msg![env; boxed unsignedCharValue];
        assert_eq!(read, value);
    }
    release(env, sink);
    release(env, pool);
}

#[test]
fn phase9_forward_point_before_nested_dispatch() {
    use crate::objc::msg_class;
    let env = &mut crate::Environment::new_fake_for_test_with_thread();
    let stack = env.mem.alloc(0x10000);
    env.cpu.regs_mut()[Cpu::SP] = stack.to_bits() + 0x10000;
    let pool: id = msg_class![env; NSAutoreleasePool new];
    let proxy: id = msg_class![env; PhaseFiveProxy new];
    let sel = env.objc.register_host_selector("recordPoint:".into(), &mut env.mem);
    RECEIVED.with(|r| r.set(None));
    env.cpu.regs_mut()[2] = (-17.5f32).to_bits();
    env.cpu.regs_mut()[3] = 231.25f32.to_bits();
    objc_msgSend(env, proxy, sel);
    assert_eq!(RECEIVED.with(|r| r.get()), Some(9));
    let other = env.objc.register_host_selector("hitPoint:".into(), &mut env.mem);
    env.cpu.regs_mut()[2] = (-17.5f32).to_bits();
    env.cpu.regs_mut()[3] = 231.25f32.to_bits();
    objc_msgSend(env, proxy, other);
    assert_eq!(env.cpu.regs()[0] as i32, -901);
    release(env, proxy);
    release(env, pool);
    env.mem.free(stack);
}

#[test]
fn phase9_deferred_point_result_and_split_stack() {
    use crate::objc::msg_class;
    let env = &mut crate::Environment::new_fake_for_test_with_thread();
    let stack = env.mem.alloc(0x10000);
    let sp = stack.to_bits() + 0x10000;
    env.cpu.regs_mut()[Cpu::SP] = sp;
    for (name, enc, expected) in [
        ("hitPoint:", "i16@0:4{CGPoint=ff}8", -901i32),
        ("hitIndex:point:", "i20@0:4i8{CGPoint=ff}12", -902),
    ] {
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let types = env.mem.alloc_and_write_cstr(enc.as_bytes()).cast_const();
        let sig: id = msg_class![env; NSMethodSignature signatureWithObjCTypes:types];
        env.mem.free(types.cast_mut().cast());
        let inv: id = msg_class![env; NSInvocation invocationWithMethodSignature:sig];
        retain(env, inv);
        let sink: id = msg_class![env; PhaseFiveSink new];
        let sel = env.objc.register_host_selector(name.to_owned(), &mut env.mem);
        () = msg![env; inv setTarget:sink];
        () = msg![env; inv setSelector:sel];
        let count: u32 = msg![env; sig numberOfArguments];
        if count == 4 {
            let idx: MutVoidPtr = env.mem.alloc_and_write(348i32).cast();
            () = msg![env; inv setArgument:idx atIndex:2i32];
            env.mem.free(idx);
        }
        let point = env.mem.alloc_and_write(CGPoint { x: -17.5, y: 231.25 });
        let slot: MutVoidPtr = point.cast();
        () = msg![env; inv setArgument:slot atIndex:((count - 1) as i32)];
        env.mem.write(point, CGPoint { x: 0.0, y: 0.0 });
        env.mem.free(slot);
        () = msg![env; inv retainArguments];
        release(env, sink);
        release(env, pool);
        let result = env.mem.alloc_and_write(0i32);
        let raw: MutVoidPtr = result.cast();
        () = msg![env; inv invoke];
        assert_eq!(env.cpu.regs()[Cpu::SP], sp);
        () = msg![env; inv getReturnValue:raw];
        assert_eq!(env.mem.read(result), expected);
        env.mem.free(raw);
        release(env, inv);
    }
    env.mem.free(stack);
}

#[test]
fn phase26_size_stack_with_two_objects_integers_and_byte() {
    use crate::objc::msg_class;
    let env = &mut crate::Environment::new_fake_for_test_with_thread();
    let stack = env.mem.alloc(0x10000);
    let sp = stack.to_bits() + 0x10000;
    env.cpu.regs_mut()[Cpu::SP] = sp;
    let pool: id = msg_class![env; NSAutoreleasePool new];
    let types = env.mem.alloc_and_write_cstr(b"v36@0:4@8@12{CGSize=ff}16i24i28c32").cast_const();
    let sig: id = msg_class![env; NSMethodSignature signatureWithObjCTypes:types];
    let inv: id = msg_class![env; NSInvocation invocationWithMethodSignature:sig];
    env.mem.free(types.cast_mut().cast());
    retain(env, inv);
    let sink: id = msg_class![env; PhaseFiveSink new];
    let sel = env.objc.register_host_selector(
        "recordSizeWith:other:size:first:second:flag:".to_owned(), &mut env.mem);
    () = msg![env; inv setTarget:sink];
    () = msg![env; inv setSelector:sel];
    let values: [MutVoidPtr; 6] = [
        env.mem.alloc_and_write(sink).cast(),
        env.mem.alloc_and_write(nil).cast(),
        env.mem.alloc_and_write(CGSize { width: 84.0, height: -7.25 }).cast(),
        env.mem.alloc_and_write(-18i32).cast(),
        env.mem.alloc_and_write(503i32).cast(),
        env.mem.alloc_and_write(1u8).cast(),
    ];
    for (i, slot) in values.into_iter().enumerate() {
        let index = i as i32 + 2;
        () = msg![env; inv setArgument:slot atIndex:index];
        env.mem.free(slot);
    }
    () = msg![env; inv retainArguments];
    release(env, sink);
    release(env, pool);
    RECEIVED.with(|r| r.set(None));
    () = msg![env; inv invoke];
    assert_eq!(env.cpu.regs()[Cpu::SP], sp);
    assert_eq!(RECEIVED.with(|r| r.take()), Some(70));
    release(env, inv);
    env.cpu.regs_mut()[Cpu::SP] = 0;
    env.mem.free(stack);
}

#[test]
fn phase28_forward_proxy_integer_and_reject_unwritten_return() {
    use crate::objc::msg_class;
    let env = &mut crate::Environment::new_fake_for_test_with_thread();
    let stack = env.mem.alloc(0x10000);
    env.cpu.regs_mut()[Cpu::SP] = stack.to_bits() + 0x10000;
    let pool: id = msg_class![env; NSAutoreleasePool new];
    let proxy: id = msg_class![env; PhaseFiveProxy new];
    let sel = env.objc.register_host_selector("proxyState".into(), &mut env.mem);
    objc_msgSend(env, proxy, sel);
    assert_eq!(env.cpu.regs()[0], 2);
    let missing = env.objc.register_host_selector("noResult".into(), &mut env.mem);
    assert_eq!(try_forward_word(env, proxy, missing), None);
    release(env, proxy);
    release(env, pool);
    env.mem.free(stack);
}

#[test]
fn phase28_delayed_forwarding_owns_object_byte_and_first_stack_word() {
    use crate::objc::msg_class;
    let env = &mut crate::Environment::new_fake_for_test_with_thread();
    let stack = env.mem.alloc(0x10008);
    let sp = stack.to_bits()+0x10000;
    env.cpu.regs_mut()[Cpu::SP] = sp;
    let pool:id = msg_class![env; NSAutoreleasePool new];
    let proxy:id = msg_class![env; PhaseFiveProxy new];
    let obj:id = msg_class![env; NSObject new];
    let selector = env.objc.register_host_selector("recordObject:flag:time:".into(), &mut env.mem);
    let unsupported = env.objc.register_host_selector("unsupported:flag:time:".into(), &mut env.mem);
    assert_eq!(try_forward_word(env,proxy,unsupported),None);
    RECEIVED.with(|v|v.set(None));
    env.cpu.regs_mut()[2]=obj.to_bits();
    env.cpu.regs_mut()[3]=0xaabbcc01;
    env.mem.write(MutPtr::from_bits(sp),-12345i32);
    objc_msgSend(env,proxy,selector);
    assert_eq!(env.cpu.regs()[Cpu::SP],sp);
    env.mem.write(MutPtr::from_bits(sp),666i32);
    release(env,obj);
    release(env,proxy);
    release(env,pool);
    assert!(env.objc.get_host_object(proxy).is_none());
    assert!(env.objc.get_host_object(obj).is_some());
    assert_eq!(RECEIVED.with(|v|v.get()),None);
    let pool:id = msg_class![env; NSAutoreleasePool new];
    let inv = DELAYED.with(|v|v.take().unwrap());
    ()=msg![env; inv invoke];
    assert_eq!(RECEIVED.with(|v|v.get()),Some(-12345));
    assert_eq!(env.cpu.regs()[Cpu::SP],sp);
    release(env,inv);
    release(env,pool);
    assert!(env.objc.get_host_object(obj).is_none());
    env.cpu.regs_mut()[Cpu::SP]=0;
    env.mem.free(stack);
}
