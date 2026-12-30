/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! `CFURL`.
//!
//! This is toll-free bridged to `NSURL` in Apple's implementation. Here it is
//! the same type.

use super::cf_allocator::{kCFAllocatorDefault, CFAllocatorRef};
use super::CFIndex;
use crate::dyld::{export_c_func, ConstantExports, FunctionExports, HostConstant};
use crate::frameworks::core_foundation::cf_string::{
    kCFStringEncodingASCII, kCFStringEncodingUTF8, CFStringConvertEncodingToNSStringEncoding,
    CFStringEncoding, CFStringRef,
};
use crate::frameworks::foundation::ns_file_manager::NSFileSize;
use crate::frameworks::foundation::ns_string::{
    from_rust_string, get_static_str, to_rust_string, NSASCIIStringEncoding, NSUTF8StringEncoding,
};
use crate::frameworks::foundation::NSUInteger;
use crate::mem::{ConstPtr, MutPtr, Ptr};
use crate::objc::{id, msg, msg_class, nil, release, retain};
use crate::Environment;

pub type CFURLRef = super::CFTypeRef;

// Historical CFURL access-property key, available from iPhone OS 2.0. Its
// value is the key's public name (see CFURLAccess.c's CONST_STRING_DECL).
pub const CONSTANTS: ConstantExports = &[
    (
        "_kCFURLFileExists",
        HostConstant::NSString("kCFURLFileExists"),
    ),
    (
        "_kCFURLFileLength",
        HostConstant::NSString("kCFURLFileLength"),
    ),
];

type CFURLPathStyle = CFIndex;
const kCFURLPOSIXPathStyle: CFURLPathStyle = 0;
#[allow(dead_code)]
const kCFURLHFSPathStyle: CFURLPathStyle = 1;
#[allow(dead_code)]
const kCFURLWindowsPathStyle: CFURLPathStyle = 2;

#[test]
fn phase28_absent_url_does_not_touch_output() {
    let env = &mut Environment::new_fake_for_test_with_thread();
    let buffer = env.mem.alloc(8);
    env.mem.bytes_at_mut(buffer.cast(), 8).fill(0x5a);
    for resolve in [true, false] {
        assert!(!CFURLGetFileSystemRepresentation(env, nil, resolve, buffer.cast(), 8));
        assert_eq!(env.mem.bytes_at(buffer.cast(), 8), &[0x5a; 8]);
    }
    env.mem.free(buffer);
}

pub fn CFURLGetFileSystemRepresentation(
    env: &mut Environment,
    url: CFURLRef,
    resolve_against_base: bool,
    buffer: MutPtr<u8>,
    buffer_size: CFIndex,
) -> bool {
    if url == nil || buffer.is_null() || buffer_size <= 0 {
        return false;
    }
    if resolve_against_base {
        // this function usually called to resolve resources from the main
        // bundle
        // thus, the url should already be an absolute path name
        // TODO: use absoluteURL instead once implemented
        let path = msg![env; url path];
        // TODO: avoid copy
        if path == nil || !to_rust_string(env, path).starts_with('/') {
            return false;
        }
    }
    let buffer_size: NSUInteger = buffer_size.try_into().unwrap();

    msg![env; url getFileSystemRepresentation:buffer
                                    maxLength:buffer_size]
}

/// Historical CFURL resource-property access used by pre-iOS-5 games.  This
/// Supported legacy keys return their documented value types; unsupported
/// keys fail instead of returning a fabricated value.
fn CFURLCreatePropertyFromResource(
    env: &mut Environment,
    allocator: CFAllocatorRef,
    url: CFURLRef,
    property: CFStringRef,
    error_code: MutPtr<i32>,
) -> super::CFTypeRef {
    assert!(allocator == kCFAllocatorDefault || env.mem.read(allocator).is_system_default());
    if !error_code.is_null() {
        env.mem.write(error_code, 0);
    }
    if url.is_null() || property.is_null() {
        if !error_code.is_null() {
            env.mem.write(error_code, -10); // kCFURLUnknownError
        }
        return Ptr::null();
    }

    let file_exists_key = get_static_str(env, "kCFURLFileExists");
    let file_length_key = get_static_str(env, "kCFURLFileLength");
    let requests_file_exists: bool = msg![env; property isEqual:file_exists_key];
    let requests_file_length: bool = msg![env; property isEqual:file_length_key];
    if !requests_file_exists && !requests_file_length {
        log!(
            "Warning: CFURLCreatePropertyFromResource unsupported property {:?}",
            property
        );
        if !error_code.is_null() {
            env.mem.write(error_code, -12); // kCFURLPropertyKeyUnavailableError
        }
        return Ptr::null();
    }

    let path: id = msg![env; url path];
    let manager: id = msg_class![env; NSFileManager defaultManager];
    if requests_file_exists {
        let exists: bool = msg![env; manager fileExistsAtPath:path];
        let value: id = msg_class![env; NSNumber numberWithBool:exists];
        retain(env, value);
        return value;
    }

    let no_error: MutPtr<id> = Ptr::null();
    let attributes: id = msg![env; manager attributesOfItemAtPath:path error:no_error];
    if attributes == nil {
        if !error_code.is_null() {
            env.mem.write(error_code, -4); // kCFURLResourceNotFoundError
        }
        return Ptr::null();
    }
    let size_key = get_static_str(env, NSFileSize);
    let value: id = msg![env; attributes objectForKey:size_key];
    if value == nil {
        if !error_code.is_null() {
            env.mem.write(error_code, -12);
        }
        return Ptr::null();
    }
    retain(env, value);
    value
}

pub fn CFURLCreateFromFileSystemRepresentation(
    env: &mut Environment,
    allocator: CFAllocatorRef,
    buffer: ConstPtr<u8>,
    buffer_size: CFIndex,
    is_directory: bool,
) -> CFURLRef {
    assert!(allocator == kCFAllocatorDefault || env.mem.read(allocator).is_system_default()); // unimplemented

    let buffer_size: NSUInteger = buffer_size.try_into().unwrap();

    let string: id = msg_class![env; NSString alloc];
    let string: id = msg![env; string initWithBytes:buffer
                                             length:buffer_size
                                           encoding:NSUTF8StringEncoding];

    let url: id = msg_class![env; NSURL alloc];
    let res = msg![env; url initFileURLWithPath:string isDirectory:is_directory];
    release(env, string);
    res
}

// Constructs a URL only. No access to the referenced resource.
// Reference: Apple CFURL.c, CFURLCreateAbsoluteURLWithBytes.
fn CFURLCreateAbsoluteURLWithBytes(
    env: &mut Environment,
    allocator: CFAllocatorRef,
    bytes: ConstPtr<u8>,
    length: CFIndex,
    encoding: CFStringEncoding,
    base: CFURLRef,
    compatibility: bool,
) -> CFURLRef {
    use crate::frameworks::foundation::ns_url::resolve_byte_reference;
    assert!(allocator == kCFAllocatorDefault || env.mem.read(allocator).is_system_default());
    if length < 0 || bytes.is_null() || !matches!(encoding, kCFStringEncodingASCII | kCFStringEncodingUTF8) {
        return nil;
    }
    let base = if base == nil {
        None
    } else {
        let file: bool = msg![env; base isFileURL];
        let string: id = if file { CFURLGetString(env, base) } else { msg![env; base absoluteString] };
        if string == nil { return nil; }
        Some(to_rust_string(env, string).into_owned())
    };
    let data = env.mem.bytes_at(bytes, length as u32);
    if encoding == kCFStringEncodingASCII && !data.is_ascii() {
        return nil;
    }
    let Ok(reference) = std::str::from_utf8(data) else { return nil };
    let result = resolve_byte_reference(base.as_deref(), reference, compatibility);
    let string = from_rust_string(env, result);
    let url: id = msg_class![env; NSURL alloc];
    let url: id = msg![env; url initWithString:string];
    release(env, string);
    url
}

fn CFURLCreateWithBytes(
    env: &mut Environment,
    allocator: CFAllocatorRef,
    url_bytes: ConstPtr<u8>,
    length: CFIndex,
    encoding: CFStringEncoding,
    base_url: CFURLRef,
) -> CFURLRef {
    assert!(allocator == kCFAllocatorDefault || env.mem.read(allocator).is_system_default()); // unimplemented
    if !matches!(encoding, kCFStringEncodingASCII | kCFStringEncodingUTF8) {
        return Ptr::null();
    }
    assert!(base_url.is_null()); // TODO

    // TODO: interpret percent escape sequences using encoding as well
    let encoding = CFStringConvertEncodingToNSStringEncoding(env, encoding);
    let length: NSUInteger = length.try_into().unwrap();

    let string: id = msg_class![env; NSString alloc];
    let string: id = msg![env; string initWithBytes:url_bytes
                                             length:length
                                           encoding:encoding];

    if string == nil {
        return Ptr::null();
    }

    assert!(!to_rust_string(env, string).contains("://")); // TODO

    // Assume file URL case here
    let url: id = msg_class![env; NSURL alloc];
    let res = msg![env; url initFileURLWithPath:string];
    release(env, string);
    res
}

fn CFURLCreateWithFileSystemPath(
    env: &mut Environment,
    allocator: CFAllocatorRef,
    file_path: CFStringRef,
    style: CFURLPathStyle,
    is_directory: bool,
) -> CFURLRef {
    assert!(allocator == kCFAllocatorDefault || env.mem.read(allocator).is_system_default()); // unimplemented
    assert_eq!(style, kCFURLPOSIXPathStyle);
    let url: id = msg_class![env; NSURL alloc];
    msg![env; url initFileURLWithPath:file_path isDirectory:is_directory]
}

fn CFURLCreateWithString(
    env: &mut Environment,
    allocator: CFAllocatorRef,
    url_string: CFStringRef,
    base_url: CFURLRef,
) -> CFURLRef {
    assert!(allocator == kCFAllocatorDefault || env.mem.read(allocator).is_system_default()); // unimplemented
    assert!(base_url.is_null()); // TODO
    let url: id = msg_class![env; NSURL alloc];
    msg![env; url initWithString:url_string]
}

// CFURL.h distinguishes a null exclusion list (retain unchanged) from an
// empty one (decode all). Preserve original spelling for excluded scalars.
fn decode_escapes(text: &str, excluded: &str, encoding: CFStringEncoding) -> Option<String> {
    let mut result = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('%') {
        result.push_str(&rest[..start]);
        rest = &rest[start..];
        let run = rest;
        let mut bytes = Vec::new();
        while rest.starts_with('%') {
            let hex = rest.get(1..3)?;
            if !hex.bytes().all(|b| b.is_ascii_hexdigit()) { return None; }
            bytes.push(u8::from_str_radix(hex, 16).ok()?);
            rest = &rest[3..];
        }
        if encoding == super::cf_string::kCFStringEncodingISOLatin1 {
            for (i, &b) in bytes.iter().enumerate() {
                if excluded.contains(b as char) {
                    result.push_str(&run[i*3..i*3+3]);
                } else {
                    result.push(b as char);
                }
            }
            continue;
        }
        if encoding != kCFStringEncodingUTF8 && !(encoding == kCFStringEncodingASCII && bytes.is_ascii()) {
            return None;
        }
        for (i, ch) in std::str::from_utf8(&bytes).ok()?.char_indices() {
            if excluded.contains(ch) {
                result.push_str(&run[i*3..(i+ch.len_utf8())*3]);
            } else {
                result.push(ch);
            }
        }
    }
    result.push_str(rest);
    Some(result)
}

fn CFURLCreateStringByReplacingPercentEscapesUsingEncoding(
    env: &mut Environment,
    allocator: CFAllocatorRef,
    original: CFStringRef,
    excluded: CFStringRef,
    encoding: CFStringEncoding,
) -> CFStringRef {
    if original == nil || !(allocator == kCFAllocatorDefault || env.mem.read(allocator).is_system_default()) {
        return nil;
    }
    if excluded == nil { return retain(env, original); }
    let text = to_rust_string(env, original);
    let leave = to_rust_string(env, excluded);
    match decode_escapes(&text, &leave, encoding) {
        None => nil,
        Some(value) if value == text => retain(env, original),
        Some(value) => from_rust_string(env, value),
    }
}

fn CFURLCreateStringByReplacingPercentEscapes(
    env: &mut Environment,
    allocator: CFAllocatorRef,
    original: CFStringRef,
    excluded: CFStringRef,
) -> CFStringRef {
    CFURLCreateStringByReplacingPercentEscapesUsingEncoding(
        env, allocator, original, excluded, kCFStringEncodingUTF8,
    )
}

#[test]
fn percent_escape_decoding_is_single_pass_and_preserves_exclusions() {
    let decode = |s: &str, leave: &str| decode_escapes(s, leave, kCFStringEncodingUTF8);
    assert_eq!(decode("a+%20%2f%C3%A9%2520", "/").as_deref(), Some("a+ %2fé%20"));
    assert_eq!(decode("∞%c3%a9%23", "é").as_deref(), Some("∞%c3%a9#"));
    for invalid in ["%", "%a", "%+1", "%é", "%G0", "%ff", "%c3%20"] {
        assert_eq!(decode(invalid, ""), None);
    }
    assert_eq!(decode_escapes("%ff", "", kCFStringEncodingASCII), None);
    assert_eq!(decode_escapes("%ff", "", super::cf_string::kCFStringEncodingISOLatin1).as_deref(), Some("ÿ"));
}

fn CFURLCreateStringByAddingPercentEscapes(
    env: &mut Environment,
    allocator: CFAllocatorRef,
    original_string: CFStringRef,
    characters_to_leave_unescaped: CFStringRef,
    legal_url_characters_to_be_escaped: CFStringRef,
    encoding: CFStringEncoding,
) -> CFStringRef {
    assert!(allocator == kCFAllocatorDefault || env.mem.read(allocator).is_system_default());
    let ns_encoding = CFStringConvertEncodingToNSStringEncoding(env, encoding);
    assert!(ns_encoding == NSUTF8StringEncoding || ns_encoding == NSASCIIStringEncoding);

    let original = to_rust_string(env, original_string);
    let leave_unescaped = if characters_to_leave_unescaped.is_null() {
        String::new()
    } else {
        to_rust_string(env, characters_to_leave_unescaped).into_owned()
    };
    let force_escaped = if legal_url_characters_to_be_escaped.is_null() {
        String::new()
    } else {
        to_rust_string(env, legal_url_characters_to_be_escaped).into_owned()
    };

    // RFC 2396's unreserved and reserved URL characters. Existing percent
    // escapes are preserved. Callers can explicitly add or remove characters
    // from this set through the two optional arguments above.
    const URL_SAFE: &[u8] = b"-_.!~*'();/?:@&=+$,#%";
    let mut escaped = String::with_capacity(original.len());
    for &byte in original.as_bytes() {
        let ch = byte as char;
        let must_escape = byte.is_ascii() && force_escaped.contains(ch);
        let is_safe = byte.is_ascii_alphanumeric()
            || URL_SAFE.contains(&byte)
            || (byte.is_ascii() && leave_unescaped.contains(ch));
        if is_safe && !must_escape {
            escaped.push(ch);
        } else {
            use std::fmt::Write;
            write!(&mut escaped, "%{byte:02X}").unwrap();
        }
    }

    // The Create rule transfers ownership of this retained NSString to the
    // caller, which is exactly what from_rust_string returns.
    from_rust_string(env, escaped)
}

pub fn CFURLCopyPathExtension(env: &mut Environment, url: CFURLRef) -> CFStringRef {
    let path = msg![env; url path];
    let ext = msg![env; path pathExtension];
    msg![env; ext copy]
}

fn CFURLCopyPath(env: &mut Environment, url: CFURLRef) -> CFStringRef {
    if url.is_null() {
        return url;
    }
    // URL components retain escapes and directory separators. The POSIX
    // accessor below continues to return the decoded filesystem path.
    let file: bool = msg![env; url isFileURL];
    if file {
        let text = CFURLGetString(env, url);
        let spelling = to_rust_string(env, text);
        let raw = spelling.strip_prefix("file:").unwrap_or(&spelling);
        let raw = raw.split(['?', '#']).next().unwrap_or_default();
        let component = match raw.strip_prefix("//") {
            Some(authority) if spelling.starts_with("file:") => {
                &authority[authority.find('/').unwrap_or(authority.len())..]
            }
            _ => raw,
        };
        return from_rust_string(env, component.to_owned());
    }
    let path: id = msg![env; url path];
    if path.is_null() {
        path
    } else {
        msg![env; path copy]
    }
}

fn CFURLCopyFileSystemPath(
    env: &mut Environment,
    url: CFURLRef,
    style: CFURLPathStyle,
) -> CFStringRef {
    assert_eq!(style, kCFURLPOSIXPathStyle);
    let path: CFStringRef = msg![env; url path];
    msg![env; path copy]
}

fn CFURLCreateCopyAppendingPathComponent(
    env: &mut Environment,
    allocator: CFAllocatorRef,
    url: CFURLRef,
    path_component: CFStringRef,
    is_directory: bool,
) -> CFURLRef {
    assert!(allocator == kCFAllocatorDefault || env.mem.read(allocator).is_system_default()); // unimplemented
    let new_url =
        msg![env; url URLByAppendingPathComponent:path_component isDirectory:is_directory];
    msg![env; new_url copy]
}

fn CFURLCreateCopyDeletingLastPathComponent(
    env: &mut Environment,
    allocator: CFAllocatorRef,
    url: CFURLRef,
) -> CFURLRef {
    assert!(allocator == kCFAllocatorDefault || env.mem.read(allocator).is_system_default()); // unimplemented
    let new_url = msg![env; url URLByDeletingLastPathComponent];
    msg![env; new_url copy]
}

fn CFURLHasDirectoryPath(env: &mut Environment, url: CFURLRef) -> bool {
    assert!(!url.is_null());

    let path = msg![env; url path];
    if msg![env; path isEqual:(get_static_str(env, "//"))] {
        // Special case
        return false;
    }
    // Note: cannot use `lastPathComponent` here!
    let components: id = msg![env; path pathComponents];
    let count: NSUInteger = msg![env; components count];
    if count == 0 {
        return false;
    }
    let last: id = msg![env; components objectAtIndex:(count - 1)];
    msg![env; last isEqual:(get_static_str(env, "/"))]
        || msg![env; last isEqual:(get_static_str(env, "."))]
        || msg![env; last isEqual:(get_static_str(env, ".."))]
}

fn CFURLGetString(env: &mut Environment, url: CFURLRef) -> CFStringRef {
    crate::frameworks::foundation::ns_url::url_string(env, url)
}

pub const FUNCTIONS: FunctionExports = &[
    export_c_func!(CFURLGetString(_)),
    export_c_func!(CFURLGetFileSystemRepresentation(_, _, _, _)),
    export_c_func!(CFURLCreatePropertyFromResource(_, _, _, _)),
    export_c_func!(CFURLCreateFromFileSystemRepresentation(_, _, _, _)),
    export_c_func!(CFURLCreateAbsoluteURLWithBytes(_, _, _, _, _, _)),
    export_c_func!(CFURLCreateWithBytes(_, _, _, _, _)),
    export_c_func!(CFURLCreateWithFileSystemPath(_, _, _, _)),
    export_c_func!(CFURLCreateWithString(_, _, _)),
    export_c_func!(CFURLCreateStringByReplacingPercentEscapesUsingEncoding(_, _, _, _)),
    export_c_func!(CFURLCreateStringByReplacingPercentEscapes(_, _, _)),
    export_c_func!(CFURLCreateStringByAddingPercentEscapes(_, _, _, _, _)),
    export_c_func!(CFURLCopyPathExtension(_)),
    export_c_func!(CFURLCopyPath(_)),
    export_c_func!(CFURLCopyFileSystemPath(_, _)),
    export_c_func!(CFURLCreateCopyAppendingPathComponent(_, _, _, _)),
    export_c_func!(CFURLCreateCopyDeletingLastPathComponent(_, _)),
    export_c_func!(CFURLHasDirectoryPath(_)),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_file_property_constants_and_copy_path_contract() {
        let framework_constant_names: Vec<_> = crate::frameworks::core_foundation::DYLIB
            .constant_exports
            .iter()
            .flat_map(|exports| exports.iter().map(|(name, _)| *name))
            .collect();
        assert!(framework_constant_names.contains(&"_kCFBundleIdentifierKey"));

        let constant_names: Vec<_> = CONSTANTS.iter().map(|(name, _)| *name).collect();
        assert_eq!(
            constant_names,
            ["_kCFURLFileExists", "_kCFURLFileLength"]
        );
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let path = from_rust_string(env, "/tmp/example".to_owned());
        let url: id = msg_class![env; NSURL fileURLWithPath:path];
        let exists_key = get_static_str(env, "kCFURLFileExists");
        let error = env.mem.alloc_and_write(123i32);
        let exists = CFURLCreatePropertyFromResource(
            env,
            kCFAllocatorDefault,
            url,
            exists_key,
            error,
        );
        assert_ne!(exists, nil);
        assert!(!msg![env; exists boolValue]);
        assert_eq!(env.mem.read(error), 0);
        release(env, exists);
        env.mem.free(error.cast());

        let copied = CFURLCopyPath(env, url);
        assert_eq!(to_rust_string(env, copied), "/tmp/example");
        release(env, copied);
        release(env, path);
        assert_eq!(CFURLCopyPath(env, nil), nil);
    }

    #[test]
    fn dev_248_create_with_bytes_accepts_valid_utf8_and_rejects_malformed_utf8() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        env.is_app_picker = true;
        let stack = env.mem.alloc(0x1000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x1000;
        let valid: MutPtr<u8> = env.mem.alloc(10).cast();
        env.mem
            .bytes_at_mut(valid.cast(), 10)
            .copy_from_slice(b"/tmp/caf\xc3\xa9");
        let url = CFURLCreateWithBytes(
            env,
            kCFAllocatorDefault,
            valid.cast_const(),
            10,
            kCFStringEncodingUTF8,
            nil,
        );
        assert_ne!(url, nil);
        let path: id = msg![env; url path];
        assert_eq!(to_rust_string(env, path), "/tmp/café");
        release(env, url);

        let invalid: MutPtr<u8> = env.mem.alloc(2).cast();
        env.mem
            .bytes_at_mut(invalid.cast(), 2)
            .copy_from_slice(&[b'/', 0xff]);
        let bad = CFURLCreateWithBytes(
            env,
            kCFAllocatorDefault,
            invalid.cast_const(),
            2,
            kCFStringEncodingUTF8,
            nil,
        );
        assert_eq!(bad, nil);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = 0;
        env.mem.free(stack);
    }
}

#[test]
fn phase38_file_url_path_distinguishes_bundle_from_posix_path() {
    let env = &mut Environment::new_fake_for_test_with_thread();
    env.is_app_picker = true;
    let stack = env.mem.alloc(0x10000);
    env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
    let pool: id = msg_class![env; NSAutoreleasePool new];
    for (path, directory, expected) in [
        ("/Bundle.app", true, "/Bundle.app/"),
        ("/A B.app/", true, "/A%20B.app/"),
        ("/A B.app/x%20", false, "/A%20B.app/x%2520"),
        ("/", true, "/"),
    ] {
        let name = from_rust_string(env, path.to_owned());
        let url: id = msg_class![env; NSURL fileURLWithPath:name isDirectory:directory];
        let actual = CFURLCopyPath(env, url);
        assert_eq!(to_rust_string(env, actual), expected);
        let posix = CFURLCopyFileSystemPath(env, url, kCFURLPOSIXPathStyle);
        assert_eq!(to_rust_string(env, posix), path);
        for obj in [posix, actual, name] { release(env, obj); }
    }
    release(env, pool);
    env.cpu.regs_mut()[crate::cpu::Cpu::SP] = 0;
    env.mem.free(stack);
}

#[test]
fn phase28_url_absolute_bytes_keep_escapes_and_resolve_against_owned_base() {
    let env = &mut Environment::new_fake_for_test_with_thread();
    env.is_app_picker = true;
    let stack = env.mem.alloc(0x10000);
    env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
    let pool: id = msg_class![env; NSAutoreleasePool new];
    fn make(env: &mut Environment, bytes: &[u8], base: id, legacy: bool) -> id {
        let len = bytes.len() as u32;
        let storage = env.mem.alloc(len);
        env.mem.bytes_at_mut(storage.cast(), len).copy_from_slice(bytes);
        let url = CFURLCreateAbsoluteURLWithBytes(env, kCFAllocatorDefault,
            storage.cast_const().cast(), len as CFIndex, kCFStringEncodingUTF8, base, legacy);
        env.mem.free(storage);
        url
    }
    let encoded = from_rust_string(env, "a%20b".into());
    let same = CFURLCreateStringByReplacingPercentEscapes(env, kCFAllocatorDefault, encoded, nil);
    assert_eq!(same, encoded);
    assert_eq!(env.objc.refcount_for_diagnostics(encoded), Some(2));
    release(env, same);
    let empty = get_static_str(env, "");
    let decoded = CFURLCreateStringByReplacingPercentEscapes(env, kCFAllocatorDefault, encoded, empty);
    assert_eq!(to_rust_string(env, decoded), "a b");
    assert_eq!(env.objc.refcount_for_diagnostics(decoded), Some(1));
    release(env, decoded);
    release(env, encoded);
    let base = make(env, b"https://example.invalid/a/b?q", nil, true);
    for (data, legacy, spelling) in [
        (&b"../c%20d#z"[..], false, "https://example.invalid/c%20d#z"),
        (b"https:local", true, "https://example.invalid/a/local"),
        (b"https:local", false, "https:local"),
        (b"?new", false, "https://example.invalid/a/b?new"),
        (b"?new", true, "https://example.invalid/a/b?q?new"),
    ] {
        let u = make(env, data, base, legacy);
        let text = CFURLGetString(env, u);
        assert_eq!(to_rust_string(env, text), spelling);
        assert_eq!(env.objc.refcount_for_diagnostics(u), Some(1));
        release(env, u);
    }
    release(env, base);
    let file = make(env, b"file:///a/f%20g", nil, true);
    let path: id = msg![env; file path];
    assert_eq!(to_rust_string(env, path), "/a/f g");
    release(env, file);
    assert_eq!(make(env, &[255], nil, true), nil);
    release(env,pool);
    env.cpu.regs_mut()[crate::cpu::Cpu::SP] = 0;
    env.mem.free(stack);
}
