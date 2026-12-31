/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! The `NSScanner` class.

use crate::frameworks::foundation::ns_string::{from_u16_vec, scanner_units};
use crate::frameworks::foundation::{unichar, NSUInteger};
use crate::mem::MutPtr;
use crate::objc::{
    autorelease, id, msg, msg_class, nil, objc_classes, release, retain, ClassExports, HostObject,
    NSZonePtr,
};
use crate::Environment;

// TODO: Speed up by optimizing for internal subclasses
#[derive(Default, Clone)]
struct NSScannerHostObject {
    /// NSCharacterSet *, characters to be skipped
    to_be_skipped: id,
    /// NSString *, should always be immutable since it's copied
    string: id,
    /// Length is cached since it is immutable.
    len: NSUInteger,
    pos: NSUInteger,
}
impl HostObject for NSScannerHostObject {}

pub const CLASSES: ClassExports = objc_classes! {

(env, this, _cmd);

@implementation NSScanner: NSObject

+ (id)scannerWithString:(id)string {
    let new: id = msg![env; this alloc];
    let new = msg![env; new initWithString:string];
    autorelease(env, new)
}

+ (id)allocWithZone:(NSZonePtr)zone {
    // NSScanner might be subclassed by something which needs
    // allocWithZone: to have the normal behaviour. Unimplemented: call
    // superclass alloc then.
    assert!(this == env.objc.get_known_class("NSScanner", &mut env.mem));
    msg_class![env; _touchHLE_NSScanner allocWithZone:zone]
}

@end

// Our private subclass that is the single implementation of NSScanner for
// the time being.
@implementation _touchHLE_NSScanner: NSScanner

+ (id)allocWithZone:(NSZonePtr)_zone {
    let host_object = Box::new(NSScannerHostObject::default());
    env.objc.alloc_object(this, host_object, &mut env.mem)
}

- (id)initWithString:(id)string { // NSString *

    #[cfg(windows)]
    if env.options.display_trace && crate::phase1::automated() {
        static COUNT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        if COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 10 {
            log!("coverage26 scanner missing={}",string == nil);
        }
    }
    // Missing input cannot produce a token. Fail initialization without
    // touching the caller's destination or inventing a numeric value.
    if string == nil {
        release(env, this);
        return nil;
    }
    let string: id = msg![env; string copy]; // Same behaviour as simulator
    let len: NSUInteger = msg![env; string length];
    let default_set = msg_class![env; NSCharacterSet whitespaceAndNewlineCharacterSet];
    retain(env, default_set);
    *env.objc.borrow_mut(this) = NSScannerHostObject {
        to_be_skipped: default_set,
        string,
        len,
        pos: 0
    };
    this
}

- (())dealloc {
    let &NSScannerHostObject {
        to_be_skipped,
        string,
        ..
    } = env.objc.borrow(this);
    release(env, string);
    release(env, to_be_skipped);
    env.objc.dealloc_object(this, &mut env.mem);
}

- (())setCharactersToBeSkipped:(id)to_be_skipped { // NSCharacterSet *
    let old_to_be_skipped = env.objc.borrow::<NSScannerHostObject>(this).to_be_skipped;
    env.objc.borrow_mut::<NSScannerHostObject>(this).to_be_skipped = to_be_skipped;
    retain(env, to_be_skipped);
    release(env, old_to_be_skipped);
}
- (id)charactersToBeSkipped {
    env.objc.borrow::<NSScannerHostObject>(this).to_be_skipped
}

- (NSUInteger)scanLocation {
    env.objc.borrow::<NSScannerHostObject>(this).pos
}

- (())setScanLocation:(NSUInteger)loc {
    let host = env.objc.borrow_mut::<NSScannerHostObject>(this);
    assert!(loc <= host.len); // TODO: raise NSRangeException
    host.pos = loc;
}

- (bool)isAtEnd {
    skip_characters(env, this);
    let NSScannerHostObject { len, pos, .. } = env.objc.borrow::<NSScannerHostObject>(this);
    len == pos
}

- (bool)scanUpToCharactersFromSet:(id)cset intoString:(MutPtr<id>)str {
    skip_characters(env, this);

    let NSScannerHostObject { to_be_skipped, string, len, mut pos } = env.objc.borrow::<NSScannerHostObject>(this).clone();
    if pos >= len {
        // Does nothing (same as simulator)
        return false;
    }
    let first_scan: unichar = msg![env; string characterAtIndex:pos];
    if msg![env; cset characterIsMember:first_scan] {
        // Does nothing (same as simulator)
        return false;
    }
    let mut chars = vec![first_scan];
    pos += 1;
    while pos < len {
        let curr = msg![env; string characterAtIndex:pos];
        if msg![env; cset characterIsMember:curr] {
            break
        }
        pos += 1;
        chars.push(curr);
    }
    if !str.is_null() {
        let out = from_u16_vec(env, chars);
        autorelease(env, out);
        env.mem.write(str, out);
    }

    *env.objc.borrow_mut::<NSScannerHostObject>(this) = NSScannerHostObject { to_be_skipped, string, len, pos };
    true
}

- (bool)scanCharactersFromSet:(id)cset intoString:(MutPtr<id>)str {
    let inv_cset: id = msg![env; cset invertedSet];
    msg![env; this scanUpToCharactersFromSet:inv_cset intoString:str]
}

- (bool)scanHexInt:(MutPtr<u32>)result {
    skip_characters(env, this);

    let NSScannerHostObject { string, len, pos, .. } =
        env.objc.borrow::<NSScannerHostObject>(this).clone();
    if pos >= len {
        return false;
    }

    let mut cursor = pos;
    if cursor + 2 <= len {
        let zero: unichar = msg![env; string characterAtIndex:cursor];
        let next = cursor + 1;
        let x: unichar = msg![env; string characterAtIndex:next];
        if zero == b'0' as unichar && (x == b'x' as unichar || x == b'X' as unichar) {
            cursor += 2;
        }
    }

    let digits_start = cursor;
    let mut value = 0u32;
    let mut overflowed = false;
    while cursor < len {
        let c: unichar = msg![env; string characterAtIndex:cursor];
        let digit = match c {
            c if (b'0' as unichar..=b'9' as unichar).contains(&c) => u32::from(c - b'0' as unichar),
            c if (b'a' as unichar..=b'f' as unichar).contains(&c) => u32::from(c - b'a' as unichar) + 10,
            c if (b'A' as unichar..=b'F' as unichar).contains(&c) => u32::from(c - b'A' as unichar) + 10,
            _ => break,
        };
        value = match value.checked_mul(16).and_then(|v| v.checked_add(digit)) {
            Some(value) if !overflowed => value,
            _ => {
                overflowed = true;
                u32::MAX
            }
        };
        cursor += 1;
    }
    if cursor == digits_start {
        return false;
    }
    env.objc.borrow_mut::<NSScannerHostObject>(this).pos = cursor;
    if !result.is_null() {
        env.mem.write(result, value);
    }
    true
}

- (bool)scanUpToString:(id)stop_string // NSString *
            intoString:(MutPtr<id>)result { // NSString **
    skip_characters(env, this);

    let NSScannerHostObject { string, pos, len, .. } =
        env.objc.borrow::<NSScannerHostObject>(this).clone();
    if pos >= len { return false; }
    let stop = scanner_units(env, stop_string).to_vec();
    let remaining = &scanner_units(env, string)[pos as usize..];
    let count = if stop.is_empty() {
        remaining.len()
    } else {
        remaining.windows(stop.len()).position(|w| w == stop.as_slice()).unwrap_or(remaining.len())
    };
    if count == 0 { return false; }
    if !result.is_null() {
        let token = remaining[..count].to_vec();
        let value = from_u16_vec(env, token);
        autorelease(env, value);
        env.mem.write(result, value);
    }
    env.objc.borrow_mut::<NSScannerHostObject>(this).pos = pos + count as NSUInteger;
    true
}

- (bool)scanString:(id)scan_string intoString:(MutPtr<id>)result {
    skip_characters(env, this);
    let NSScannerHostObject { string, pos, len, .. } =
        env.objc.borrow::<NSScannerHostObject>(this).clone();
    if pos >= len { return false; }
    let token = scanner_units(env, scan_string).to_vec();
    if token.is_empty() || !scanner_units(env, string)[pos as usize..].starts_with(&token) {
        return false;
    }
    env.objc.borrow_mut::<NSScannerHostObject>(this).pos = pos + token.len() as NSUInteger;
    if !result.is_null() {
        let copy: id = msg![env; scan_string copy];
        autorelease(env, copy);
        env.mem.write(result, copy);
    }
    true
}

// NSInteger is 32 bits on the guest ABI.
- (bool)scanInteger:(MutPtr<i32>)result {
    msg![env; this scanInt:result]
}

- (bool)scanInt:(MutPtr<i32>)result {
    skip_characters(env, this);
    let NSScannerHostObject { string, len, pos, .. } =
        env.objc.borrow::<NSScannerHostObject>(this).clone();
    let st = numeric_token(env, string, pos, len, false);
    let Some((cutoff, value)) = signed_integer_prefix(&st) else {
        log_dbg!("scanInt: no valid int found for '{}'", st);
        return false;
    };

    if !result.is_null() {
        let res = value.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
        log_dbg!("scanInt: from '{}' -> {}", st, res);
        env.mem.write(result, res);
    }

    env.objc.borrow_mut::<NSScannerHostObject>(this).pos = pos + cutoff as NSUInteger;
    true
}

- (bool)scanLongLong:(MutPtr<i64>)result {
    skip_characters(env, this);
    let NSScannerHostObject { string, len, pos, .. } =
        env.objc.borrow::<NSScannerHostObject>(this).clone();
    if pos >= len {
        return false;
    }
    let text = numeric_token(env, string, pos, len, false);
    let Some((cutoff, value)) = signed_integer_prefix(&text) else {
        return false;
    };
    if !result.is_null() {
        env.mem.write(result, value);
    }
    env.objc.borrow_mut::<NSScannerHostObject>(this).pos = pos + cutoff as NSUInteger;
    true
}

- (bool)scanFloat:(MutPtr<f32>)result {
    skip_characters(env, this);

    let NSScannerHostObject { string, len, pos, .. } =
        env.objc.borrow::<NSScannerHostObject>(this).clone();
    if pos >= len {
        return false;
    }
    let text = numeric_token(env, string, pos, len, true);
    let Some(cutoff) = floating_point_prefix_len(&text) else {
        return false;
    };
    let Ok(value) = text[..cutoff].parse::<f32>() else {
        return false;
    };

    if !result.is_null() {
        env.mem.write(result, value);
    }
    env.objc.borrow_mut::<NSScannerHostObject>(this).pos = pos + cutoff as NSUInteger;
    true
}

- (bool)scanDouble:(MutPtr<f64>)result {
    skip_characters(env, this);

    let NSScannerHostObject { string, len, pos, .. } =
        env.objc.borrow::<NSScannerHostObject>(this).clone();
    if pos >= len {
        return false;
    }
    let text = numeric_token(env, string, pos, len, true);
    let Some(cutoff) = floating_point_prefix_len(&text) else {
        return false;
    };
    let Ok(value) = text[..cutoff].parse::<f64>() else {
        return false;
    };

    if !result.is_null() {
        env.mem.write(result, value);
    }
    env.objc.borrow_mut::<NSScannerHostObject>(this).pos = pos + cutoff as NSUInteger;
    true
}

@end

};

// Do not autorelease the entire remaining string for each number.
// ASCII token lengths also count UTF-16 units.
fn numeric_token(env: &mut Environment, string: id, pos: NSUInteger, len: NSUInteger, float: bool) -> String {
    let mut token = String::new();
    let mut decimal = false;
    let mut exponent = false;
    let mut sign_allowed = true;
    for &unit in &scanner_units(env, string)[pos as usize..len as usize] {
        let Ok(byte) = u8::try_from(unit) else { break };
        match byte {
            b'0'..=b'9' => {}
            b'+' | b'-' if sign_allowed => {}
            b'.' if float && !decimal && !exponent => decimal = true,
            b'e' | b'E' if float && !exponent => exponent = true,
            _ => break,
        }
        sign_allowed = matches!(byte, b'e' | b'E');
        token.push(char::from(byte));
    }
    token
}

fn signed_integer_prefix(text: &str) -> Option<(usize, i64)> {
    let bytes = text.as_bytes();
    let mut end = usize::from(matches!(bytes.first(), Some(b'+' | b'-')));
    let digits_start = end;
    while end < bytes.len() && bytes[end].is_ascii_digit() {
        end += 1;
    }
    if end == digits_start {
        return None;
    }
    let parsed = text[..end].parse::<i128>().unwrap_or_else(|_| {
        if bytes.first() == Some(&b'-') {
            i128::MIN
        } else {
            i128::MAX
        }
    });
    Some((end, parsed.clamp(i64::MIN as i128, i64::MAX as i128) as i64))
}

// Helper functions, skips characters from `charactersToBeSkipped` set
fn skip_characters(env: &mut Environment, scanner: id) {
    let &NSScannerHostObject {
        to_be_skipped,
        string,
        len,
        mut pos,
    } = env.objc.borrow::<NSScannerHostObject>(scanner);
    loop {
        if pos >= len {
            break;
        }
        let c: unichar = msg![env; string characterAtIndex:pos];
        if msg![env; to_be_skipped characterIsMember:c] {
            pos += 1;
        } else {
            break;
        }
    }
    env.objc.borrow_mut::<NSScannerHostObject>(scanner).pos = pos;
}

/// Return the byte length of the decimal floating-point prefix accepted by
/// the historical, non-localized scanner path. The recognized grammar is an
/// optional sign, digits with an optional decimal point, and an optional
/// exponent containing at least one digit. Every recognized byte is ASCII,
/// so its byte length is also its UTF-16 length for `scanLocation`.
fn floating_point_prefix_len(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut index = 0;
    if bytes
        .first()
        .is_some_and(|byte| matches!(*byte, b'+' | b'-'))
    {
        index += 1;
    }

    let mut digits = 0;
    while index < bytes.len() && bytes[index].is_ascii_digit() {
        index += 1;
        digits += 1;
    }
    if index < bytes.len() && bytes[index] == b'.' {
        index += 1;
        while index < bytes.len() && bytes[index].is_ascii_digit() {
            index += 1;
            digits += 1;
        }
    }
    if digits == 0 {
        return None;
    }

    if index < bytes.len() && matches!(bytes[index], b'e' | b'E') {
        let exponent_start = index;
        index += 1;
        if index < bytes.len() && matches!(bytes[index], b'+' | b'-') {
            index += 1;
        }
        let exponent_digits = index;
        while index < bytes.len() && bytes[index].is_ascii_digit() {
            index += 1;
        }
        if index == exponent_digits {
            index = exponent_start;
        }
    }

    Some(index)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frameworks::foundation::ns_string::from_rust_string;
    use crate::objc::{msg, msg_class, release};

    #[test]
    fn phase263_repeated_delimiter_and_float_without_suffix_objects() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let input = from_rust_string(env, "v=1.5;".repeat(8192));
        let scanner: id = msg_class![env; NSScanner alloc];
        let scanner: id = msg![env; scanner initWithString:input];
        let equals = from_rust_string(env, "=".into());
        let end = from_rust_string(env, ";".into());
        let ignore: MutPtr<id> = MutPtr::null();
        let number: MutPtr<f32> = MutPtr::null();
        for _ in 0..8192 {
            let found: bool = msg![env; scanner scanUpToString:equals intoString:ignore];
            assert!(found);
            let found: bool = msg![env; scanner scanString:equals intoString:ignore];
            assert!(found);
            let found: bool = msg![env; scanner scanFloat:number];
            assert!(found);
            let found: bool = msg![env; scanner scanString:end intoString:ignore];
            assert!(found);
        }
        let found: bool = msg![env; scanner scanUpToString:end intoString:ignore];
        assert!(!found);
        for obj in [scanner, input, equals, end] { release(env, obj); }
    }

    #[test]
    fn phase263_numeric_scans_repeated_and_utf16() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let input = from_rust_string(env, format!("{}-42\u{1f34e}", "1.5 ".repeat(4096)));
        let scanner: id = msg_class![env; NSScanner alloc];
        let scanner: id = msg![env; scanner initWithString:input];
        let out: MutPtr<i32> = env.mem.alloc(4).cast();
        let number: MutPtr<f32> = out.cast();
        for _ in 0..4096 {
            let ok: bool = msg![env; scanner scanFloat:number];
            assert!(ok);
            assert_eq!(env.mem.read(number), 1.5);
        }
        let ok: bool = msg![env; scanner scanInteger:out];
        assert!(ok);
        assert_eq!(env.mem.read(out), -42);
        let pos: NSUInteger = msg![env; scanner scanLocation];
        assert_eq!(pos, 4096 * 4 + 3);
        let ok: bool = msg![env; scanner scanInt:out];
        assert!(!ok);
        assert_eq!(env.mem.read(out), -42);
        env.mem.free(out.cast());
        release(env, scanner);
        release(env, input);
    }

    #[test]
    fn floating_point_scans_update_location_and_preserve_output_on_failure() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let input = from_rust_string(env, "  -1.25e+2tail".to_owned());
        let scanner: id = msg_class![env; NSScanner alloc];
        let scanner: id = msg![env; scanner initWithString:input];
        let output = env.mem.alloc(std::mem::size_of::<f32>() as u32).cast();
        env.mem.write(output, 99.0f32);

        let did_scan: bool = msg![env; scanner scanFloat:output];
        assert!(did_scan);
        assert_eq!(env.mem.read(output), -125.0f32);
        let location: NSUInteger = msg![env; scanner scanLocation];
        assert_eq!(location, 10);

        env.mem.write(output, 77.0f32);
        let did_scan: bool = msg![env; scanner scanFloat:output];
        assert!(!did_scan);
        assert_eq!(env.mem.read(output), 77.0f32);
        let unchanged_location: NSUInteger = msg![env; scanner scanLocation];
        assert_eq!(unchanged_location, location);

        env.mem.free(output.cast());
        release(env, scanner);
        release(env, input);
    }

    #[test]
    fn floating_point_prefix_requires_digits_and_complete_exponent() {
        assert_eq!(floating_point_prefix_len(".5rest"), Some(2));
        assert_eq!(floating_point_prefix_len("1.e2!"), Some(4));
        assert_eq!(floating_point_prefix_len("1e+tail"), Some(1));
        assert_eq!(floating_point_prefix_len("+tail"), None);
    }

    #[test]
    fn signed_integer_prefix_accepts_one_sign_and_saturates() {
        assert_eq!(signed_integer_prefix("-42tail"), Some((3, -42)));
        assert_eq!(signed_integer_prefix("+17"), Some((3, 17)));
        assert_eq!(signed_integer_prefix("--1"), None);
        assert_eq!(
            signed_integer_prefix("999999999999999999999999"),
            Some((24, i64::MAX))
        );
    }

    #[test]
    fn hexadecimal_scanner_accepts_prefix_null_output_and_saturates() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let input = from_rust_string(env, "  0x1f 100000000tail".to_owned());
        let scanner: id = msg_class![env; NSScanner scannerWithString:input];
        let output = env.mem.alloc_and_write(0u32);
        let first: bool = msg![env; scanner scanHexInt:output];
        assert!(first);
        assert_eq!(env.mem.read(output), 31);
        let null_output = MutPtr::<u32>::null();
        let second: bool = msg![env; scanner scanHexInt:null_output];
        assert!(second);
        let location: NSUInteger = msg![env; scanner scanLocation];
        assert_eq!(location, 16);
        env.mem.free(output.cast());
        release(env, input);
    }
}

#[test]
fn phase28_missing_scanner_preserves_output_and_valid_hex_still_scans() {
    let env = &mut Environment::new_fake_for_test_with_thread();
    let stack = env.mem.alloc(0x10000);
    env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
    let pool: id = msg_class![env; NSAutoreleasePool new];
    let scanner: id = msg_class![env; NSScanner scannerWithString:nil];
    assert_eq!(scanner, nil);
    let value = env.mem.alloc_and_write(0x1020304u32);
    let ok: bool = msg![env; scanner scanHexInt:value];
    assert!(!ok);
    assert_eq!(env.mem.read(value), 0x1020304u32);
    let text = crate::frameworks::foundation::ns_string::from_rust_string(env, "ff".to_owned());
    let valid: id = msg_class![env; NSScanner scannerWithString:text];
    let ok: bool = msg![env; valid scanHexInt:value];
    assert!(ok);
    assert_eq!(env.mem.read(value), 255);
    release(env, text);
    release(env, pool);
    env.mem.free(value.cast());
    env.cpu.regs_mut()[crate::cpu::Cpu::SP] = 0;
    env.mem.free(stack);
}
