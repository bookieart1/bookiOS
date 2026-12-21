//! `NSLog()`, `NSLogv()`

use super::ns_string;
use crate::abi::{DotDotDot, VaList};
use crate::dyld::{export_c_func, FunctionExports};
use crate::libc::stdio::printf::printf_inner;
use crate::objc::id;
use crate::Environment;

fn NSLog(
    env: &mut Environment,
    format: id, // NSString
    args: DotDotDot,
) {
    NSLogv(env, format, args.start());
}

fn NSLogv(
    env: &mut Environment,
    format: id, // NSString
    arg: VaList,
) {
    // Applications sometimes log [[parser parserError] description]
    // unconditionally. A successful parse has no error or format string.
    // Never consume arguments without a format or change parser semantics.
    if format.is_null() {
        echo!("NSLog: (null)");
        return;
    }
    // TODO: avoid copy
    let format_string = ns_string::to_rust_string(env, format);

    log_dbg!("NSLog({:?} ({:?}), ...)", format, format_string);

    let res = printf_inner::<true, _>(
        env,
        |_, idx| {
            if idx as usize == format_string.len() {
                b'\0'
            } else {
                format_string.as_bytes()[idx as usize]
            }
        },
        arg,
    );
    // TODO: Should we include a timestamp, like the real NSLog?
    echo!(
        "{}[{}] {}",
        env.bundle.executable_path().file_name().unwrap(),
        env.current_thread,
        String::from_utf8_lossy(&res)
    );
}

pub const FUNCTIONS: FunctionExports = &[export_c_func!(NSLog(_, _)), export_c_func!(NSLogv(_, _))];


#[test]
fn phase28_log_absent_error_description_after_xml_success() {
    use crate::mem::ConstVoidPtr;
    use crate::objc::{msg, msg_class, nil, release};
    let env = &mut Environment::new_fake_for_test_with_thread();
    let stack = env.mem.alloc(4096);
    env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 4096;
    let pool: id = msg_class![env; NSAutoreleasePool new];
    let bytes = env.mem.alloc_and_write_cstr(b"<map/>");
    let data: id = msg_class![env; NSData dataWithBytes:(bytes.cast_const().cast::<std::ffi::c_void>()) length:6u32];
    let parser: id = msg_class![env; NSXMLParser alloc];
    let parser: id = msg![env; parser initWithData:data];
    let parsed: bool = msg![env; parser parse];
    assert!(parsed);
    let error: id = msg![env; parser parserError];
    let description: id = msg![env; error description];
    assert_eq!(description, nil);
    NSLogv(env, description, VaList::for_test(4, ConstVoidPtr::null()));
    release(env, parser);
    release(env, pool);
    env.mem.free(bytes.cast());
    env.mem.free(stack);
}
