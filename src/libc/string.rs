/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! `string.h`

use crate::dyld::{export_c_func, FunctionExports};
use crate::mem::{ConstPtr, ConstVoidPtr, GuestUSize, MutPtr, MutVoidPtr, Ptr};
use crate::Environment;
use std::cmp::Ordering;

use super::generic_char::GenericChar;

#[derive(Default)]
pub struct State {
    strtok: Option<MutPtr<u8>>,
    path_buffers: [Option<MutPtr<u8>>; 2],
}

fn strtok(env: &mut Environment, s: MutPtr<u8>, sep: ConstPtr<u8>) -> MutPtr<u8> {
    let s = if s.is_null() {
        let state = env.libc_state.string.strtok.unwrap();
        if state.is_null() {
            env.libc_state.string.strtok = None;
            return Ptr::null();
        }
        state
    } else {
        s
    };

    let sep = env.mem.cstr_at(sep);

    let mut token_start = s;
    loop {
        let c = env.mem.read(token_start);
        if c == b'\0' {
            env.libc_state.string.strtok = None;
            return Ptr::null();
        } else if sep.contains(&c) {
            token_start += 1;
        } else {
            break;
        }
    }

    let mut token_end = token_start;
    let next_token = loop {
        let c = env.mem.read(token_end);
        if sep.contains(&c) {
            env.mem.write(token_end, b'\0');
            break token_end + 1;
        } else if c == b'\0' {
            break Ptr::null();
        } else {
            token_end += 1;
        }
    };

    env.libc_state.string.strtok = Some(next_token);

    token_start
}

// Functions shared with wchar.rs

fn bzero(env: &mut Environment, dest: MutVoidPtr, count: GuestUSize) {
    memset(env, dest, 0, count);
}
fn bcopy(env: &mut Environment, src: ConstVoidPtr, dest: MutVoidPtr, count: GuestUSize) {
    // Darwin's legacy bcopy has the opposite argument order from memcpy and,
    // like memmove, explicitly permits overlapping ranges.
    GenericChar::<u8>::memmove(env, dest.cast(), src.cast(), count, GuestUSize::MAX);
}
fn memset(env: &mut Environment, dest: MutVoidPtr, ch: i32, count: GuestUSize) -> MutVoidPtr {
    // As with the old byte loop, a zero-length request never dereferences dest.
    // Check the entire guest span once. Wide character fills remain separate.
    if count != 0 {
        env.mem.bytes_at_mut(dest.cast(), count).fill(ch as u8);
    }
    dest
}
fn __memset_chk(
    env: &mut Environment,
    dest: MutVoidPtr,
    ch: i32,
    count: GuestUSize,
    dest_count: GuestUSize,
) -> MutVoidPtr {
    assert!(count <= dest_count, "buffer overflow!");
    memset(env, dest, ch, count)
}
#[test]
fn phase13_byte_fill_matches_reference_and_rejects_overrun() {
    let env = &mut Environment::new_fake_for_test_with_thread();
    let len = 65539;
    let buf = env.mem.alloc(len).cast::<u8>();
    let dest = (buf + 1).cast();
    assert_eq!(memset(env, MutVoidPtr::null(), 7, 0), MutVoidPtr::null());
    for (n, value) in [(0, 1), (1, -1), (19, 0x153), (len - 2, -128)] {
        env.mem.bytes_at_mut(buf, len).fill(42);
        assert_eq!(__memset_chk(env, dest, value, n, n), dest);
        let bytes = env.mem.bytes_at(buf.cast_const(), len);
        assert_eq!(bytes[0], 42);
        assert!(bytes[1..1+n as usize].iter().all(|b| *b == value as u8));
        assert!(bytes[1+n as usize..].iter().all(|b| *b == 42));
    }
    bzero(env, dest, 1);
    assert_eq!(env.mem.read(buf + 1), 0);
    let failed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        __memset_chk(env, dest, 4, 2, 1);
    }));
    assert!(failed.is_err());
    assert_eq!(env.mem.read(buf + 1), 0);
    env.mem.free(buf.cast());
}
fn memset_pattern4(env: &mut Environment, b: MutVoidPtr, pattern4: ConstVoidPtr, len: GuestUSize) {
    memset_pattern_inner(env, b, pattern4, len, 4)
}
fn memset_pattern8(env: &mut Environment, b: MutVoidPtr, pattern8: ConstVoidPtr, len: GuestUSize) {
    memset_pattern_inner(env, b, pattern8, len, 8)
}
fn memset_pattern16(
    env: &mut Environment,
    b: MutVoidPtr,
    pattern16: ConstVoidPtr,
    len: GuestUSize,
) {
    memset_pattern_inner(env, b, pattern16, len, 16)
}
fn memset_pattern_inner(
    env: &mut Environment,
    b: MutVoidPtr,
    pattern: ConstVoidPtr,
    len: GuestUSize,
    pattern_len: GuestUSize,
) {
    assert!(matches!(pattern_len, 4 | 8 | 16));
    let mut tmp = [0; 16];
    tmp[..pattern_len as usize].copy_from_slice(env.mem.bytes_at(pattern.cast(), pattern_len));
    let mut target: MutPtr<u8> = b.cast();
    for _ in 0..(len / pattern_len) {
        env.mem
            .bytes_at_mut(target, pattern_len)
            .copy_from_slice(&tmp[..pattern_len as usize]);
        target += pattern_len;
    }
    for i in 0..(len % pattern_len) {
        let value = env.mem.read(pattern.cast() + i);
        env.mem.write(target, value);
        target += 1;
    }
}
fn memcpy(
    env: &mut Environment,
    dest: MutVoidPtr,
    src: ConstVoidPtr,
    size: GuestUSize,
) -> MutVoidPtr {
    GenericChar::<u8>::memcpy(env, dest.cast(), src.cast(), size, GuestUSize::MAX).cast()
}
fn __memcpy_chk(
    env: &mut Environment,
    dest: MutVoidPtr,
    src: ConstVoidPtr,
    size: GuestUSize,
    dest_size: GuestUSize,
) -> MutVoidPtr {
    GenericChar::<u8>::memcpy(env, dest.cast(), src.cast(), size, dest_size).cast()
}
fn memmove(
    env: &mut Environment,
    dest: MutVoidPtr,
    src: ConstVoidPtr,
    size: GuestUSize,
) -> MutVoidPtr {
    GenericChar::<u8>::memmove(env, dest.cast(), src.cast(), size, GuestUSize::MAX).cast()
}
fn __memmove_chk(
    env: &mut Environment,
    dest: MutVoidPtr,
    src: ConstVoidPtr,
    size: GuestUSize,
    dest_size: GuestUSize,
) -> MutVoidPtr {
    GenericChar::<u8>::memmove(env, dest.cast(), src.cast(), size, dest_size).cast()
}
fn memchr(env: &mut Environment, string: ConstVoidPtr, c: i32, size: GuestUSize) -> ConstVoidPtr {
    GenericChar::<u8>::memchr(env, string.cast(), c as u8, size).cast()
}
fn memcmp(env: &mut Environment, a: ConstVoidPtr, b: ConstVoidPtr, size: GuestUSize) -> i32 {
    GenericChar::<u8>::memcmp(env, a.cast(), b.cast(), size)
}
pub(crate) fn strlen(env: &mut Environment, s: ConstPtr<u8>) -> GuestUSize {
    #[cfg(windows)]
    if s.is_null() && env.quit_deadline.is_some() && env.options.display_trace && crate::phase1::automated() {
        crate::objc::dump_quit_calls();
    }
    GenericChar::<u8>::strlen(env, s)
}
pub(super) fn strcpy(env: &mut Environment, dest: MutPtr<u8>, src: ConstPtr<u8>) -> MutPtr<u8> {
    GenericChar::<u8>::strcpy(env, dest, src, GuestUSize::MAX)
}
fn __strcpy_chk(
    env: &mut Environment,
    dest: MutPtr<u8>,
    src: ConstPtr<u8>,
    size: GuestUSize,
) -> MutPtr<u8> {
    GenericChar::<u8>::strcpy(env, dest, src, size)
}
fn strcat(env: &mut Environment, dest: MutPtr<u8>, src: ConstPtr<u8>) -> MutPtr<u8> {
    GenericChar::<u8>::strcat(env, dest, src, GuestUSize::MAX)
}
fn __strcat_chk(
    env: &mut Environment,
    dest: MutPtr<u8>,
    src: ConstPtr<u8>,
    size: GuestUSize,
) -> MutPtr<u8> {
    GenericChar::<u8>::strcat(env, dest, src, size)
}
fn strspn(env: &mut Environment, s: ConstPtr<u8>, charset: ConstPtr<u8>) -> GuestUSize {
    GenericChar::<u8>::strspn(env, s, charset)
}
fn strcspn(env: &mut Environment, s: ConstPtr<u8>, charset: ConstPtr<u8>) -> GuestUSize {
    GenericChar::<u8>::strcspn(env, s, charset)
}
pub(crate) fn strncpy(
    env: &mut Environment,
    dest: MutPtr<u8>,
    src: ConstPtr<u8>,
    size: GuestUSize,
) -> MutPtr<u8> {
    GenericChar::<u8>::strncpy(env, dest, src, size, GuestUSize::MAX)
}
fn __strncpy_chk(
    env: &mut Environment,
    dest: MutPtr<u8>,
    src: ConstPtr<u8>,
    size: GuestUSize,
    dest_size: GuestUSize,
) -> MutPtr<u8> {
    GenericChar::<u8>::strncpy(env, dest, src, size, dest_size)
}
fn strsep(env: &mut Environment, stringp: MutPtr<MutPtr<u8>>, delim: ConstPtr<u8>) -> MutPtr<u8> {
    let orig = env.mem.read(stringp);
    if orig.is_null() {
        return Ptr::null();
    }
    let tmp = orig;
    let mut i = 0;
    loop {
        let c = env.mem.read(tmp + i);
        if c == b'\0' {
            env.mem.write(stringp, Ptr::null());
            break;
        }
        let mut j = 0;
        loop {
            let cc = env.mem.read(delim + j);
            if c == cc {
                env.mem.write(tmp + i, b'\0');
                env.mem.write(stringp, tmp + i + 1);
                return orig;
            }
            if cc == b'\0' {
                break;
            }
            j += 1;
        }
        i += 1;
    }
    orig
}
pub(crate) fn strdup(env: &mut Environment, src: ConstPtr<u8>) -> MutPtr<u8> {
    GenericChar::<u8>::strdup(env, src)
}
pub fn strcmp(env: &mut Environment, a: ConstPtr<u8>, b: ConstPtr<u8>) -> i32 {
    GenericChar::<u8>::strcmp(env, a, b)
}
fn strcoll(env: &mut Environment, a: ConstPtr<u8>, b: ConstPtr<u8>) -> i32 {
    // touchHLE currently implements only the C/POSIX locale. In that locale,
    // collation is the same bytewise ordering provided by strcmp().
    strcmp(env, a, b)
}
fn strncmp(env: &mut Environment, a: ConstPtr<u8>, b: ConstPtr<u8>, n: GuestUSize) -> i32 {
    GenericChar::<u8>::strncmp(env, a, b, n)
}
fn strcasecmp(env: &mut Environment, a: ConstPtr<u8>, b: ConstPtr<u8>) -> i32 {
    // TODO: generalize to wide chars
    let mut offset = 0;
    loop {
        let char_a = env.mem.read(a + offset).to_ascii_lowercase();
        let char_b = env.mem.read(b + offset).to_ascii_lowercase();
        offset += 1;

        match char_a.cmp(&char_b) {
            Ordering::Less => return -1,
            Ordering::Greater => return 1,
            Ordering::Equal => {
                if char_a == u8::default() {
                    return 0;
                } else {
                    continue;
                }
            }
        }
    }
}
fn strncasecmp(env: &mut Environment, a: ConstPtr<u8>, b: ConstPtr<u8>, n: GuestUSize) -> i32 {
    // TODO: generalize to wide chars
    if n == 0 {
        return 0;
    }

    let mut offset = 0;
    loop {
        let char_a = env.mem.read(a + offset).to_ascii_lowercase();
        let char_b = env.mem.read(b + offset).to_ascii_lowercase();
        offset += 1;

        match char_a.cmp(&char_b) {
            Ordering::Less => return -1,
            Ordering::Greater => return 1,
            Ordering::Equal => {
                if offset == n || char_a == u8::default() {
                    return 0;
                } else {
                    continue;
                }
            }
        }
    }
}
fn strncat(env: &mut Environment, s1: MutPtr<u8>, s2: ConstPtr<u8>, n: GuestUSize) -> MutPtr<u8> {
    GenericChar::<u8>::strncat(env, s1, s2, n)
}
fn __strncat_chk(
    env: &mut Environment,
    dest: MutPtr<u8>,
    src: ConstPtr<u8>,
    count: GuestUSize,
    dest_size: GuestUSize,
) -> MutPtr<u8> {
    let dest_len = GenericChar::<u8>::strlen(env, dest.cast_const());
    let src_len = GenericChar::<u8>::strlen(env, src);
    let copied = src_len.min(count);
    let required = dest_len
        .checked_add(copied)
        .and_then(|len| len.checked_add(1))
        .expect("strncat size overflow");
    assert!(required <= dest_size, "Buffer overflow");
    GenericChar::<u8>::strncat(env, dest, src, count)
}
fn strstr(env: &mut Environment, string: ConstPtr<u8>, substring: ConstPtr<u8>) -> ConstPtr<u8> {
    let result = GenericChar::<u8>::strstr(env, string, substring);
    env.diagnostic_string_search(string.to_bits(), substring.to_bits(), result.to_bits());
    result
}
fn strcasestr(
    env: &mut Environment,
    string: ConstPtr<u8>,
    substring: ConstPtr<u8>,
) -> ConstPtr<u8> {
    let string_len = strlen(env, string);
    let substring_len = strlen(env, substring);
    if substring_len == 0 {
        return string;
    }
    if substring_len > string_len {
        return Ptr::null();
    }

    for offset in 0..=(string_len - substring_len) {
        if strncasecmp(env, string + offset, substring, substring_len) == 0 {
            return string + offset;
        }
    }
    Ptr::null()
}
fn strchr(env: &mut Environment, path: ConstPtr<u8>, c: u8) -> ConstPtr<u8> {
    GenericChar::<u8>::strchr(env, path, c)
}
fn strrchr(env: &mut Environment, path: ConstPtr<u8>, c: u8) -> ConstPtr<u8> {
    GenericChar::<u8>::strrchr(env, path, c)
}
fn strpbrk(env: &mut Environment, s: ConstPtr<u8>, charset: ConstPtr<u8>) -> ConstPtr<u8> {
    GenericChar::<u8>::strpbrk(env, s, charset)
}
fn strlcpy(
    env: &mut Environment,
    dst: MutPtr<u8>,
    src: ConstPtr<u8>,
    size: GuestUSize,
) -> GuestUSize {
    GenericChar::<u8>::strlcpy(env, dst, src, size)
}

// Darwin libgen uses separate static storage. Preserve bytes and internal
// separators, including non-UTF-8 names. Never convert via a host Path.
fn path_component(env: &mut Environment, path: ConstPtr<u8>, parent: bool) -> MutPtr<u8> {
    const CAPACITY: u32 = 1024;
    let bytes = if path.is_null() { &[][..] } else { env.mem.cstr_at(path) };
    let part: &[u8] = match bytes.iter().rposition(|&b| b != b'/') {
        None if bytes.is_empty() => b".",
        None => b"/",
        Some(last) => {
            let trimmed = &bytes[..=last];
            match trimmed.iter().rposition(|&b| b == b'/') {
                None if parent => b".",
                None => trimmed,
                Some(i) if parent => match trimmed[..i].iter().rposition(|&b| b != b'/') {
                    Some(end) => &trimmed[..=end],
                    None => b"/",
                },
                Some(i) => &trimmed[i + 1..],
            }
        }
    };
    if part.len() >= CAPACITY as usize {
        super::errno::set_errno(env, super::errno::ENAMETOOLONG);
        return Ptr::null();
    }
    // The input can itself be a previous result.
    let part = part.to_vec();
    let slot = &mut env.libc_state.string.path_buffers[parent as usize];
    let result = *slot.get_or_insert_with(|| env.mem.alloc(CAPACITY).cast());
    let out = env.mem.bytes_at_mut(result, part.len() as u32 + 1);
    out[..part.len()].copy_from_slice(&part);
    out[part.len()] = 0;
    result
}

fn basename(env: &mut Environment, path: ConstPtr<u8>) -> MutPtr<u8> {
    path_component(env, path, false)
}
fn dirname(env: &mut Environment, path: ConstPtr<u8>) -> MutPtr<u8> {
    path_component(env, path, true)
}

pub const FUNCTIONS: FunctionExports = &[
    export_c_func!(basename(_)),
    export_c_func!(dirname(_)),
    export_c_func!(strtok(_, _)),
    export_c_func!(bzero(_, _)),
    export_c_func!(bcopy(_, _, _)),
    // Functions shared with wchar.rs
    export_c_func!(memset(_, _, _)),
    export_c_func!(__memset_chk(_, _, _, _)),
    export_c_func!(memset_pattern4(_, _, _)),
    export_c_func!(memset_pattern8(_, _, _)),
    export_c_func!(memset_pattern16(_, _, _)),
    export_c_func!(memcpy(_, _, _)),
    export_c_func!(__memcpy_chk(_, _, _, _)),
    export_c_func!(memmove(_, _, _)),
    export_c_func!(__memmove_chk(_, _, _, _)),
    export_c_func!(memchr(_, _, _)),
    export_c_func!(memcmp(_, _, _)),
    export_c_func!(strlen(_)),
    export_c_func!(strcpy(_, _)),
    export_c_func!(__strcpy_chk(_, _, _)),
    export_c_func!(strcat(_, _)),
    export_c_func!(strspn(_, _)),
    export_c_func!(strcspn(_, _)),
    export_c_func!(__strcat_chk(_, _, _)),
    export_c_func!(strncpy(_, _, _)),
    export_c_func!(__strncpy_chk(_, _, _, _)),
    export_c_func!(strsep(_, _)),
    export_c_func!(strdup(_)),
    export_c_func!(strcmp(_, _)),
    export_c_func!(strcoll(_, _)),
    export_c_func!(strncmp(_, _, _)),
    export_c_func!(strcasecmp(_, _)),
    export_c_func!(strncasecmp(_, _, _)),
    export_c_func!(strncat(_, _, _)),
    export_c_func!(__strncat_chk(_, _, _, _)),
    export_c_func!(strstr(_, _)),
    export_c_func!(strcasestr(_, _)),
    export_c_func!(strchr(_, _)),
    export_c_func!(strrchr(_, _)),
    export_c_func!(strpbrk(_, _)),
    export_c_func!(strlcpy(_, _, _)),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strchr_first_match_terminator_and_absent_byte() {
        let mut env = Environment::new_fake_for_test();
        let s = env.mem.alloc_and_write_cstr(b"ababa").cast_const();
        assert_eq!(strchr(&mut env, s, b'a'), s);
        assert_eq!(strchr(&mut env, s, b'b'), s + 1);
        assert_eq!(strchr(&mut env, s, 0), s + 5);
        assert!(strchr(&mut env, s, b'z').is_null());
        assert_eq!(strchr(&mut env, s + 5, 0), s + 5);
        let data = env.mem.alloc(4).cast::<u8>();
        env.mem.bytes_at_mut(data, 4).copy_from_slice(&[255, 0, 42, 0]);
        assert_eq!(strchr(&mut env, data.cast_const(), 255), data.cast_const());
        assert!(strchr(&mut env, data.cast_const(), 42).is_null());
    }

    #[test]
    fn development_256_fortified_strncat_obeys_count_and_destination_capacity() {
        let mut env = Environment::new_fake_for_test();
        let dest = env.mem.alloc(8).cast::<u8>();
        env.mem.bytes_at_mut(dest, 8).fill(0);
        env.mem.bytes_at_mut(dest, 3).copy_from_slice(b"ab\0");
        let src = env.mem.alloc_and_write_cstr(b"cdef");

        assert_eq!(__strncat_chk(&mut env, dest, src.cast_const(), 2, 8), dest);
        assert_eq!(env.mem.cstr_at(dest.cast_const()), b"abcd");

        let exact = env.mem.alloc(5).cast::<u8>();
        env.mem.bytes_at_mut(exact, 5).copy_from_slice(b"ab\0\0\0");
        assert_eq!(__strncat_chk(&mut env, exact, src.cast_const(), 2, 5), exact);
        assert_eq!(env.mem.cstr_at(exact.cast_const()), b"abcd");
    }

    #[test]
    #[should_panic(expected = "Buffer overflow")]
    fn development_256_fortified_strncat_rejects_overflow() {
        let mut env = Environment::new_fake_for_test();
        let dest = env.mem.alloc_and_write_cstr(b"ab");
        let src = env.mem.alloc_and_write_cstr(b"cdef");
        let _ = __strncat_chk(&mut env, dest, src.cast_const(), 3, 5);
    }

    #[test]
    fn bcopy_uses_source_first_and_permits_overlap() {
        let mut env = Environment::new_fake_for_test();
        let bytes = env.mem.alloc(6).cast::<u8>();
        env.mem
            .bytes_at_mut(bytes, 6)
            .copy_from_slice(b"abcdef");
        bcopy(
            &mut env,
            bytes.cast_const().cast(),
            (bytes + 1).cast(),
            5,
        );
        assert_eq!(env.mem.bytes_at(bytes, 6), b"aabcde");
    }

    #[test]
    fn strstr_diagnostic_preserves_found_empty_missing_and_fault_behavior() {
        for enabled in [false, true] {
            let mut env = Environment::new_fake_for_test_with_null_segment(0x1000);
            env.diagnostics = enabled.then(crate::diagnostics::Recorder::new);
            let text = env.mem.alloc_and_write_cstr(b"name.xml").cast_const();
            let found = env.mem.alloc_and_write_cstr(b".xml").cast_const();
            let absent = env.mem.alloc_and_write_cstr(b".png").cast_const();
            let empty = env.mem.alloc_and_write_cstr(b"").cast_const();
            assert_eq!(strstr(&mut env, text, found), text + 4);
            assert_eq!(strstr(&mut env, text, empty), text);
            assert!(strstr(&mut env, text, absent).is_null());
            let fault = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                strstr(&mut env, ConstPtr::null(), found)
            }));
            assert!(fault.is_err(), "diagnostics must not tolerate null input");
        }
    }

    #[test]
    fn strcasestr_finds_case_insensitive_offsets_and_edges() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let haystack = env.mem.alloc_and_write_cstr(b"One Two THREE").cast_const();
        let two = env.mem.alloc_and_write_cstr(b"two").cast_const();
        let three = env.mem.alloc_and_write_cstr(b"ThReE").cast_const();
        let empty = env.mem.alloc_and_write_cstr(b"").cast_const();
        let missing = env.mem.alloc_and_write_cstr(b"four").cast_const();
        assert_eq!(strcasestr(&mut env, haystack, two), haystack + 4);
        assert_eq!(strcasestr(&mut env, haystack, three), haystack + 8);
        assert_eq!(strcasestr(&mut env, haystack, empty), haystack);
        assert!(strcasestr(&mut env, haystack, missing).is_null());
    }
}
