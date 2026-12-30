/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! `CFHTTPMessage`

use crate::abi::GuestFunction;
use crate::dyld::{export_c_func, ConstantExports, FunctionExports, HostConstant};
use crate::frameworks::core_foundation::cf_allocator::{kCFAllocatorDefault, CFAllocatorRef};
use crate::frameworks::core_foundation::cf_data::CFDataRef;
use crate::frameworks::core_foundation::cf_string::CFStringRef;
use crate::frameworks::core_foundation::cf_url::CFURLRef;
use crate::frameworks::core_foundation::{CFOptionFlags, CFTypeRef};
use crate::frameworks::foundation::ns_string;
use crate::mem::{MutVoidPtr, Ptr};
use crate::objc::{id, msg, msg_class};
use crate::Environment;

// Note: on iOS SDK side this type is defined as a pointer to an opaque struct
type CFHTTPMessageRef = CFTypeRef;
type CFReadStreamRef = CFTypeRef;

fn CFHTTPMessageCreateRequest(
    env: &mut Environment,
    allocator: CFAllocatorRef,
    request_method: CFStringRef,
    url: CFURLRef,
    http_version: CFStringRef,
) -> CFHTTPMessageRef {
    assert!(allocator == kCFAllocatorDefault || env.mem.read(allocator).is_system_default()); // unimplemented
    if url.is_null() || request_method.is_null() {
        return Ptr::null();
    }
    // No wire format is generated while transport is offline.
    let _ = http_version;
    let request: id = msg_class![env; NSMutableURLRequest alloc];
    let request: id = msg![env; request initWithURL:url];
    () = msg![env; request setHTTPMethod:request_method];
    request
}

fn CFHTTPMessageSetHeaderFieldValue(
    env: &mut Environment,
    message: CFHTTPMessageRef,
    header_field: CFStringRef,
    value: CFStringRef,
) {
    if !message.is_null() {
        () = msg![env; message setValue:value forHTTPHeaderField:header_field];
    }
}

fn CFHTTPMessageSetBody(env: &mut Environment, message: CFHTTPMessageRef, body_data: CFDataRef) {
    if !message.is_null() {
        () = msg![env; message setHTTPBody:body_data];
    }
}

fn CFReadStreamCreateForHTTPRequest(
    env: &mut Environment,
    allocator: CFAllocatorRef,
    message: CFHTTPMessageRef,
) -> CFReadStreamRef {
    assert!(allocator == kCFAllocatorDefault || env.mem.read(allocator).is_system_default()); // unimplemented
    if message.is_null() {
        return Ptr::null();
    }
    // Construction is local. Opening reports the same finite network error
    // as a socket stream, even if the caller releases the request immediately.
    crate::frameworks::core_foundation::cf_socket_stream::new_offline_stream(env)
}

fn CFReadStreamCreateForStreamedHTTPRequest(
    env: &mut Environment,
    allocator: CFAllocatorRef,
    message: CFHTTPMessageRef,
    body: CFReadStreamRef,
) -> CFReadStreamRef {
    if body.is_null() {
        return Ptr::null();
    }
    // The offline transport fails before it can consume a request body.
    CFReadStreamCreateForHTTPRequest(env, allocator, message)
}

fn CFReadStreamSetProperty(
    env: &mut Environment,
    stream: CFReadStreamRef,
    property_name: CFStringRef,
    property_value: CFTypeRef,
) -> bool {
    if crate::frameworks::core_foundation::cf_socket_stream::is_socket(env, stream) {
        return false; // Offline transport has no native socket or HTTP properties.
    }
    if !stream.is_null() {
        todo!(
            "CFReadStreamSetProperty({:?}, {}, {:?})",
            stream,
            ns_string::to_rust_string(env, property_name),
            property_value
        );
    }
    false
}
fn CFReadStreamSetClient(
    env: &mut Environment, stream: CFReadStreamRef, events: CFOptionFlags,
    callback: GuestFunction, context: MutVoidPtr,
) -> bool {
    crate::frameworks::core_foundation::cf_socket_stream::set_client(env, stream, events, callback, context)
}

fn CFReadStreamCopyProperty(
    env: &mut Environment,
    stream: CFReadStreamRef,
    property_name: CFStringRef,
) -> CFTypeRef {
    if crate::frameworks::core_foundation::cf_socket_stream::is_socket(env, stream) {
        return Ptr::null(); // Offline transport has no native socket or HTTP properties.
    }
    if !stream.is_null() {
        todo!(
            "CFReadStreamCopyProperty({:?}, {})",
            stream,
            ns_string::to_rust_string(env, property_name),
        );
    }
    Ptr::null()
}

const kCFHTTPVersion1_0: &str = "kCFHTTPVersion1_0";
const kCFHTTPVersion1_1: &str = "kCFHTTPVersion1_1";

// TODO: move to correct location
const kCFStreamPropertySSLSettings: &str = "kCFStreamPropertySSLSettings";
const kCFStreamPropertyHTTPResponseHeader: &str = "kCFStreamPropertyHTTPResponseHeader";

pub const CONSTANTS: ConstantExports = &[
    ("_kCFHTTPAuthenticationSchemeNTLM", HostConstant::NSString("NTLM")),
    ("_kCFHTTPAuthenticationSchemeBasic", HostConstant::NSString("Basic")),
    (
        "_kCFStreamPropertyHTTPAttemptPersistentConnection",
        HostConstant::NSString("kCFStreamPropertyHTTPAttemptPersistentConnection"),
    ),
    (
        "_kCFStreamPropertyHTTPShouldAutoredirect",
        HostConstant::NSString("kCFStreamPropertyHTTPShouldAutoredirect"),
    ),
    (
        "_kCFNetworkProxiesHTTPEnable",
        HostConstant::NSString("HTTPEnable"),
    ),
    (
        "_kCFNetworkProxiesHTTPProxy",
        HostConstant::NSString("HTTPProxy"),
    ),
    (
        "_kCFNetworkProxiesHTTPPort",
        HostConstant::NSString("HTTPPort"),
    ),
    (
        "_kCFHTTPVersion1_0",
        HostConstant::NSString(kCFHTTPVersion1_0),
    ),
    (
        "_kCFHTTPVersion1_1",
        HostConstant::NSString(kCFHTTPVersion1_1),
    ),
    (
        "_kCFStreamPropertySSLSettings",
        HostConstant::NSString(kCFStreamPropertySSLSettings),
    ),
    (
        "_kCFStreamPropertyHTTPResponseHeader",
        HostConstant::NSString(kCFStreamPropertyHTTPResponseHeader),
    ),
    // TODO: move to correct location
    (
        "_kCFStreamSocketSecurityLevelNegotiatedSSL",
        HostConstant::NSString("kCFStreamSocketSecurityLevelNegotiatedSSL"),
    ),
    (
        "_kCFStreamSSLValidatesCertificateChain",
        HostConstant::NSString("kCFStreamSSLValidatesCertificateChain"),
    ),
    (
        "_kCFStreamSSLPeerName",
        HostConstant::NSString("kCFStreamSSLPeerName"),
    ),
    (
        "_kCFStreamSSLLevel",
        HostConstant::NSString("kCFStreamSSLLevel"),
    ),
    (
        "_kCFStreamSSLAllowsExpiredRoots",
        HostConstant::NSString("kCFStreamSSLAllowsExpiredRoots"),
    ),
    (
        "_kCFStreamSSLAllowsExpiredCertificates",
        HostConstant::NSString("_kCFStreamSSLAllowsExpiredCertificates"),
    ),
    (
        "_kCFStreamSSLAllowsAnyRoot",
        HostConstant::NSString("kCFStreamSSLAllowsAnyRoot"),
    ),
];

#[cfg(test)]
mod proxy_constant_tests {
    use super::*;

    #[test]
    fn offline_http_stream_survives_request_release_and_reports_error() {
        use crate::frameworks::core_foundation::cf_socket_stream;
        use crate::objc::release;
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let stack = env.mem.alloc(0x1000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x1000;
        let text = ns_string::get_static_str(env, "https://offline.invalid/");
        let url: id = msg_class![env; NSURL alloc];
        let url: id = msg![env; url initWithString:text];
        let method = ns_string::get_static_str(env, "GET");
        let request = CFHTTPMessageCreateRequest(env, kCFAllocatorDefault, method, url, Ptr::null());
        let key = ns_string::get_static_str(env, "X-Test");
        CFHTTPMessageSetHeaderFieldValue(env, request, key, method);
        let stream = CFReadStreamCreateForHTTPRequest(env, kCFAllocatorDefault, request);
        let streamed = CFReadStreamCreateForStreamedHTTPRequest(
            env, kCFAllocatorDefault, request, stream,
        );
        release(env, request);
        release(env, url);
        assert_ne!(streamed, stream);
        () = msg![env; streamed open];
        let streamed_code = cf_socket_stream::error(env, streamed).error;
        assert_eq!(streamed_code, crate::libc::errno::ENETUNREACH);
        () = msg![env; streamed close];
        release(env, streamed);
        assert!(cf_socket_stream::is_socket(env, stream));
        () = msg![env; stream open];
        let code = cf_socket_stream::error(env, stream).error;
        assert_eq!(code, crate::libc::errno::ENETUNREACH);
        () = msg![env; stream close];
        release(env, stream);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = 0;
        env.mem.free(stack);
    }

    #[test]
    fn http_stream_and_proxy_keys_are_exported() {
        let names: Vec<_> = CONSTANTS.iter().map(|(name, _)| *name).collect();
        for required in [
            "_kCFHTTPAuthenticationSchemeNTLM",
            "_kCFHTTPAuthenticationSchemeBasic",
            "_kCFStreamPropertyHTTPAttemptPersistentConnection",
            "_kCFStreamPropertyHTTPShouldAutoredirect",
            "_kCFNetworkProxiesHTTPEnable",
            "_kCFNetworkProxiesHTTPProxy",
            "_kCFNetworkProxiesHTTPPort",
        ] {
            assert!(names.contains(&required));
        }
    }
}

pub const FUNCTIONS: FunctionExports = &[
    export_c_func!(CFHTTPMessageCreateRequest(_, _, _, _)),
    export_c_func!(CFHTTPMessageSetHeaderFieldValue(_, _, _)),
    export_c_func!(CFHTTPMessageSetBody(_, _)),
    export_c_func!(CFReadStreamCreateForHTTPRequest(_, _)),
    export_c_func!(CFReadStreamCreateForStreamedHTTPRequest(_, _, _)),
    // TODO: move to correct location
    export_c_func!(CFReadStreamSetProperty(_, _, _)),
    export_c_func!(CFReadStreamSetClient(_, _, _, _)),
    export_c_func!(CFReadStreamCopyProperty(_, _)),
];
