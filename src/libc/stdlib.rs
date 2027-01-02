/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! `stdlib.h`

use crate::abi::{CallFromHost, GuestFunction};
use crate::dyld::{
    export_c_func, export_c_func_aliased, ConstantExports, FunctionExports, HostConstant,
};
use crate::fs::{resolve_path, GuestPath};
use crate::libc::clocale::{setlocale, LC_CTYPE};
use crate::libc::errno::{set_errno, EINVAL};
use crate::libc::string::strlen;
use crate::libc::wchar::wchar_t;
use crate::mem::{ConstPtr, ConstVoidPtr, GuestUSize, MutPtr, MutVoidPtr, Ptr, SafeRead};
use crate::{impl_GuestRet_for_large_struct, Environment};
use std::str::FromStr;
use std::time::SystemTime;

pub mod qsort;

/// Process-wide stack-protector guard expected by ARMv7 binaries compiled
/// with Apple's stack-smashing protection. The guest only requires a stable,
/// non-zero value; actual violations still take the normal failure path.
pub const CONSTANTS: ConstantExports = &[(
    "___stack_chk_guard",
    HostConstant::Custom(|env| {
        env.mem
            .alloc_and_write(0x00ff_0a00u32)
            .cast_void()
            .cast_const()
    }),
)];

#[derive(Default)]
pub struct State {
    rand: u32,
    random: u32,
    random_state: Option<RandomState>,
    default_random_state: Option<MutPtr<u8>>,
    arc4random: u32,
    rand48: u64,
    fcvt_buf: Option<MutPtr<u8>>,
}

#[derive(Clone, Copy)]
struct RandomState {
    buffer: MutPtr<u8>,
    kind: u32,
    degree: u32,
    separation: u32,
    front: u32,
    rear: u32,
}

const RANDOM_STATE_KINDS: [(u32, u32, u32); 5] = [
    (8, 0, 0),
    (32, 7, 3),
    (64, 15, 1),
    (128, 31, 3),
    (256, 63, 1),
];

fn random_state_word(state: RandomState, index: u32) -> MutPtr<u32> {
    (state.buffer + 4).cast::<u32>() + index
}

fn good_random(value: u32) -> u32 {
    let value = if value == 0 { 123_459_876 } else { value } as i64;
    let hi = value / 127_773;
    let lo = value % 127_773;
    let next = 16_807 * lo - 2_836 * hi;
    if next < 0 {
        (next + 0x7fff_ffff) as u32
    } else {
        next as u32
    }
}

fn next_random_state(env: &mut Environment, state: &mut RandomState) -> u32 {
    if state.kind == 0 {
        let word = random_state_word(*state, 0);
        let value = good_random(env.mem.read(word)) & RAND_MAX as u32;
        env.mem.write(word, value);
        return value;
    }

    let front = random_state_word(*state, state.front);
    let rear = random_state_word(*state, state.rear);
    let sum = env.mem.read(front).wrapping_add(env.mem.read(rear));
    env.mem.write(front, sum);
    state.front = (state.front + 1) % state.degree;
    state.rear = (state.rear + 1) % state.degree;
    (sum >> 1) & RAND_MAX as u32
}

fn save_random_state_header(env: &mut Environment, state: RandomState) {
    let header = if state.kind == 0 {
        0
    } else {
        5 * state.rear + state.kind
    };
    env.mem.write(state.buffer.cast::<u32>(), header);
}
// Sizes of zero are implementation-defined. macOS will happily give you back
// an allocation for any of these, so presumably iPhone OS does too.
// (touchHLE's allocator will round up allocations to at least 16 bytes.)

fn malloc(env: &mut Environment, size: GuestUSize) -> MutVoidPtr {
    // TODO: handle errno properly
    set_errno(env, 0);

    env.mem.alloc(size)
}

fn malloc_size(env: &mut Environment, ptr: ConstVoidPtr) -> GuestUSize {
    super::malloc::registered_size(env, ptr)
}

fn calloc(env: &mut Environment, count: GuestUSize, size: GuestUSize) -> MutVoidPtr {
    // TODO: handle errno properly
    set_errno(env, 0);

    let total = size.checked_mul(count).unwrap();
    let p = env.mem.calloc(total);
    if env.options.direct_instances && count == 1 && env.mem.measured_classes.contains_key(&size) {
        env.mem.direct_blocks.insert(p.to_bits(), size);
    }
    p
}

fn valloc(env: &mut Environment, size: GuestUSize) -> MutVoidPtr {
    // TODO: handle errno properly
    set_errno(env, 0);

    env.mem.valloc(size)
}

fn realloc(env: &mut Environment, ptr: MutVoidPtr, size: GuestUSize) -> MutVoidPtr {
    // TODO: handle errno properly
    set_errno(env, 0);

    if ptr.is_null() {
        return malloc(env, size);
    }
    env.mem.realloc(ptr, size)
}

fn reallocf(env: &mut Environment, ptr: MutVoidPtr, size: GuestUSize) -> MutVoidPtr {
    // reallocf() differs from realloc() only when allocation fails: it frees
    // the original pointer before returning NULL. touchHLE's guest allocator
    // currently reports exhaustion by panicking rather than returning NULL,
    // so successful calls have exactly the same behaviour as realloc().
    realloc(env, ptr, size)
}

fn free(env: &mut Environment, ptr: MutVoidPtr) {
    // We need to catch situations of freeing NSObjects early!
    if env.objc.get_host_object(ptr.cast()).is_some() {
        log!(
            "App attempted to call free({:?}) on an object, calling dealloc_object() instead!",
            ptr
        );
        env.objc.dealloc_object(ptr.cast(), &mut env.mem);
        return;
    }

    // TODO: handle errno properly
    set_errno(env, 0);

    if ptr.is_null() {
        // "If ptr is a NULL pointer, no operation is performed."
        return;
    }
    env.mem.free_guest_raw(ptr);
}

fn atexit(
    _env: &mut Environment,
    func: GuestFunction, // void (*func)(void)
) -> i32 {
    // TODO: when this is implemented, make sure it's properly compatible with
    // __cxa_atexit.
    log!("TODO: atexit({:?}) (unimplemented)", func);
    0 // success
}

#[allow(rustdoc::broken_intra_doc_links)] // https://github.com/rust-lang/rust/issues/83049
/// Counts whitespaces in `subject` starting from `offset`.
///
/// `getc_fn` is a callback to get next character from `subject`.
/// 3rd parameter in this callback is a index which is safe to ignore
/// (for example, in case of a file stream).
/// Error signifies an abnormal stop of input,
/// such as [crate::libc::stdio::EOF] in the file stream.
/// Note: `'\0'` does not necessary expect to produce an error!
///
/// `ungetc_fn` is a callback to un-get character from `subject`.
/// Could be ignored entirely (for example, in case of a string).
///
/// `subject` is either C string or file stream (for now).
///
/// `offset` defines an offset in `subject` from which conversion starts.
/// Could be ignored entirely (for example, in case of a file stream).
///
/// Returns count of whitespaces. Error returned from `getc_fn` is propagated
/// but count is retuned too.
fn count_whitespace_generic<
    T,
    U,
    F1: Fn(&mut Environment, MutPtr<U>, GuestUSize) -> Result<T, ()>,
    F2: Fn(&mut Environment, MutPtr<U>, u8), // TODO: make last param generic too?
>(
    env: &mut Environment,
    getc_fn: F1,
    ungetc_fn: F2,
    subject: MutPtr<U>,
    offset: GuestUSize,
) -> Result<GuestUSize, GuestUSize>
where
    u8: From<T>,
{
    let mut count: GuestUSize = offset;
    loop {
        let Ok(c) = getc_fn(env, subject, count) else {
            return Err(count - offset);
        };
        let c: u8 = c.into();
        // Rust's definition of whitespace excludes vertical tab, unlike C's
        if c.is_ascii_whitespace() || c == b'\x0b' {
            count += 1;
        } else {
            ungetc_fn(env, subject, c);
            break;
        }
    }
    Ok(count - offset)
}

fn atoi(env: &mut Environment, s: ConstPtr<u8>) -> i32 {
    // TODO: handle errno properly
    set_errno(env, 0);

    // conveniently, overflow is undefined, so 0 is as valid a result as any
    let (res, _) = strtol_inner(env, s, 10).unwrap_or((0, 0));
    res
}

fn atol(env: &mut Environment, s: ConstPtr<u8>) -> i32 {
    atoi(env, s)
}

fn atoll(env: &mut Environment, s: ConstPtr<u8>) -> i64 {
    // Darwin's `long` is 32-bit for these guests, while `long long` is 64-bit.
    // Keep the same bounded decimal parsing rules as atoi/atol without
    // truncating persisted values to 32 bits.
    set_errno(env, 0);
    str_to_int_inner_generic(
        env,
        |env, string, idx| Ok(env.mem.read(string + idx)),
        |_, _, _| (),
        s.cast_mut(),
        0,
        10,
        u32::MAX,
        |digits, base| i64::from_str_radix(digits, base).unwrap_or(i64::MAX),
        |number| number.checked_neg().unwrap_or(i64::MIN),
    )
    .map(|(number, _)| number)
    .unwrap_or(0)
}

fn atof(env: &mut Environment, s: ConstPtr<u8>) -> f64 {
    strtod(env, s, Ptr::null())
}

fn strtod(env: &mut Environment, nptr: ConstPtr<u8>, endptr: MutPtr<MutPtr<u8>>) -> f64 {
    // TODO: handle errno properly
    set_errno(env, 0);

    log_dbg!("strtod nptr {}", env.mem.cstr_at_utf8(nptr).unwrap());
    let (res, len) = atof_inner(env, nptr).unwrap_or((0.0, 0));
    if !endptr.is_null() {
        env.mem.write(endptr, (nptr + len).cast_mut());
    }
    res
}

fn wcstof(env: &mut Environment, nptr: ConstPtr<wchar_t>, endptr: MutPtr<MutPtr<wchar_t>>) -> f32 {
    let value = wcstod(env, nptr, endptr);
    let result = value as f32;
    if value.is_finite() && value != 0.0 && (result.is_infinite() || result == 0.0) {
        set_errno(env, super::errno::ERANGE);
    }
    result
}

fn wcstod(env: &mut Environment, nptr: ConstPtr<wchar_t>, endptr: MutPtr<MutPtr<wchar_t>>) -> f64 {
    set_errno(env, 0);
    let wide = env.mem.wcstr_at(nptr);
    let ascii: Vec<u8> = wide
        .chars()
        .take_while(|character| character.is_ascii())
        .map(|character| character as u8)
        .collect();
    let narrow = env.mem.alloc_and_write_cstr(&ascii);
    let conversion = atof_inner(env, narrow.cast_const());
    env.mem.free(narrow.cast());
    match conversion {
        Ok((value, consumed)) => {
            if !endptr.is_null() {
                env.mem.write(endptr, (nptr + consumed).cast_mut());
            }
            value
        }
        Err(_) => {
            if !endptr.is_null() {
                env.mem.write(endptr, nptr.cast_mut());
            }
            0.0
        }
    }
}

fn strtod_l(
    env: &mut Environment,
    nptr: ConstPtr<u8>,
    endptr: MutPtr<MutPtr<u8>>,
    _locale: MutVoidPtr,
) -> f64 {
    // touchHLE currently provides only the C-style numeric locale, so an
    // explicit locale object has the same conversion behavior as strtod().
    strtod(env, nptr, endptr)
}

fn prng(state: u32) -> u32 {
    // The state must not be zero for this algorithm to work. This also makes
    // the default seed be 1, which matches the C standard.
    let mut state: u32 = state.max(1);
    // https://en.wikipedia.org/wiki/Xorshift#Example_implementation
    // xorshift32 is not a good random number generator, but it is cute one!
    // It's not like anyone expects the C stdlib `rand()` to be good.
    state ^= state << 13;
    state ^= state >> 17;
    state ^= state << 5;
    state
}

const RAND_MAX: i32 = i32::MAX;

fn srand(env: &mut Environment, seed: u32) {
    env.libc_state.stdlib.rand = seed;
}

// BSD's rand() seed function â€” we just use host system time,
// good enough for games that want fresh "fake" randomness each run.
fn sranddev(env: &mut Environment) {
    let time = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let seed = (time ^ (time >> 32)) as u32;
    env.libc_state.stdlib.rand = seed;
}

fn rand(env: &mut Environment) -> i32 {
    env.libc_state.stdlib.rand = prng(env.libc_state.stdlib.rand);
    (env.libc_state.stdlib.rand as i32) & RAND_MAX
}
fn rand_r(env: &mut Environment, seed_ptr: MutPtr<u32>) -> i32 {
    let mut seed = env.mem.read(seed_ptr);
    seed = prng(seed);
    env.mem.write(seed_ptr, seed);
    (seed as i32) & RAND_MAX
}

const RAND48_MASK: u64 = (1u64 << 48) - 1;

fn srand48(env: &mut Environment, seed: i32) {
    // POSIX specifies that the low 16 bits are initialized to 0x330e.
    env.libc_state.stdlib.rand48 = (((seed as u32 as u64) << 16) | 0x330e) & RAND48_MASK;
}

fn next_rand48(env: &mut Environment) -> u64 {
    // The constants are specified by POSIX for the drand48 family.
    let state = env.libc_state.stdlib.rand48;
    let state = state.wrapping_mul(0x5deece66d).wrapping_add(0xb) & RAND48_MASK;
    env.libc_state.stdlib.rand48 = state;
    state
}

fn drand48(env: &mut Environment) -> f64 {
    next_rand48(env) as f64 / (1u64 << 48) as f64
}

fn lrand48(env: &mut Environment) -> i32 {
    (next_rand48(env) >> 17) as i32
}

fn mrand48(env: &mut Environment) -> i32 {
    (next_rand48(env) >> 16) as u32 as i32
}

// BSD's "better" random number generator, with an implementation that is not
// actually better.
fn srandom(env: &mut Environment, seed: u32) {
    // TODO: handle errno properly
    set_errno(env, 0);

    env.libc_state.stdlib.random = seed;
    if let Some(mut state) = env.libc_state.stdlib.random_state.take() {
        env.mem.write(random_state_word(state, 0), seed);
        if state.kind == 0 {
            for _ in 0..50 {
                next_random_state(env, &mut state);
            }
        } else {
            for index in 1..state.degree {
                let previous = env.mem.read(random_state_word(state, index - 1));
                env.mem
                    .write(random_state_word(state, index), good_random(previous));
            }
            state.front = state.separation;
            state.rear = 0;
            for _ in 0..(10 * state.degree) {
                next_random_state(env, &mut state);
            }
        }
        save_random_state_header(env, state);
        env.libc_state.stdlib.random_state = Some(state);
    }
}
fn srandomdev(env: &mut Environment) {
    let time = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    srandom(env, (time ^ (time >> 32)) as u32);
}
fn random(env: &mut Environment) -> i32 {
    // TODO: handle errno properly
    set_errno(env, 0);

    if let Some(mut state) = env.libc_state.stdlib.random_state.take() {
        let value = next_random_state(env, &mut state);
        env.libc_state.stdlib.random = value;
        env.libc_state.stdlib.random_state = Some(state);
        return value as i32;
    }
    env.libc_state.stdlib.random = prng(env.libc_state.stdlib.random);
    (env.libc_state.stdlib.random as i32) & RAND_MAX
}

fn initstate(
    env: &mut Environment,
    seed: u32,
    state: MutPtr<u8>,
    state_size: GuestUSize,
) -> MutPtr<u8> {
    if state.is_null() || state_size < 8 {
        set_errno(env, EINVAL);
        return Ptr::null();
    }
    if env.libc_state.stdlib.default_random_state.is_none() {
        let default = env.mem.calloc(128).cast();
        env.mem.write(default.cast::<u32>(), 0u32);
        env.mem
            .write((default + 4).cast::<u32>(), env.libc_state.stdlib.random);
        env.libc_state.stdlib.default_random_state = Some(default);
    }
    if let Some(previous) = env.libc_state.stdlib.random_state {
        save_random_state_header(env, previous);
    }
    let previous = env
        .libc_state
        .stdlib
        .random_state
        .map(|state| state.buffer)
        .unwrap_or(env.libc_state.stdlib.default_random_state.unwrap());
    let kind = RANDOM_STATE_KINDS
        .iter()
        .rposition(|(minimum, _, _)| state_size >= *minimum)
        .unwrap() as u32;
    let (_, degree, separation) = RANDOM_STATE_KINDS[kind as usize];
    env.mem.bytes_at_mut(state, state_size).fill(0);
    env.libc_state.stdlib.random_state = Some(RandomState {
        buffer: state,
        kind,
        degree,
        separation,
        front: separation,
        rear: 0,
    });
    srandom(env, seed);
    set_errno(env, 0);
    previous
}

// Keep the legacy guest PRNG separate from rand and random.
fn arc4random_stir(env: &mut Environment) {
    use std::hash::{BuildHasher, Hasher};
    let mut hash = std::collections::hash_map::RandomState::new().build_hasher();
    hash.write_u32(env.libc_state.stdlib.arc4random);
    env.libc_state.stdlib.arc4random = hash.finish() as u32;
}

fn arc4random(env: &mut Environment) -> u32 {
    env.libc_state.stdlib.arc4random = prng(env.libc_state.stdlib.arc4random);
    env.libc_state.stdlib.arc4random
}

#[allow(non_camel_case_types)]
#[derive(Debug)]
#[repr(C, packed)]
struct div_t {
    quot: i32,
    rem: i32,
}
unsafe impl SafeRead for div_t {}
impl_GuestRet_for_large_struct!(div_t);

fn div(_env: &mut Environment, numer: i32, denom: i32) -> div_t {
    div_t {
        quot: numer.wrapping_div(denom),
        rem: numer.wrapping_rem(denom),
    }
}

fn getenv(env: &mut Environment, name: ConstPtr<u8>) -> MutPtr<u8> {
    let name_cstr = env.mem.cstr_at(name);
    let Some(&value) = env.env_vars.get(name_cstr) else {
        log!(
            "Warning: getenv() for {:?} ({:?}) unhandled",
            name,
            std::str::from_utf8(name_cstr)
        );
        return Ptr::null();
    };

    log_dbg!(
        "getenv({:?} ({:?})) => {:?} ({:?})",
        name,
        name_cstr,
        value,
        env.mem.cstr_at_utf8(value),
    );
    // Caller should not modify the result
    value
}
fn setenv(env: &mut Environment, name: ConstPtr<u8>, value: ConstPtr<u8>, overwrite: i32) -> i32 {
    // TODO: handle errno properly
    set_errno(env, 0);

    let name_cstr = env.mem.cstr_at(name);
    if let Some(&existing) = env.env_vars.get(name_cstr) {
        if overwrite == 0 {
            return 0; // success
        }
        env.mem.free(existing.cast());
    };
    let value = super::string::strdup(env, value);
    let name_cstr = env.mem.cstr_at(name); // reborrow
    env.env_vars.insert(name_cstr.to_vec(), value);
    log_dbg!(
        "Stored new value {:?} ({:?}) for environment variable {:?}",
        value,
        env.mem.cstr_at_utf8(value),
        std::str::from_utf8(name_cstr),
    );
    0 // success
}
fn unsetenv(env: &mut Environment, name: ConstPtr<u8>) -> i32 {
    // TODO: handle errno properly
    set_errno(env, 0);

    let name_cstr = env.mem.cstr_at(name);
    if !env.env_vars.contains_key(name_cstr) {
        set_errno(env, EINVAL);
        -1
    } else {
        todo!()
    }
}

fn exit(env: &mut Environment, exit_code: i32) {
    // TODO: handle errno properly
    set_errno(env, 0);

    // Headless, there's no app picker to return to, and the exit code is how
    // command-line apps report failure, as the integration tests do.
    if env.options.headless {
        echo!("App called exit({}), exiting.", exit_code);
        std::process::exit(exit_code);
    }

    echo!("App called exit({}), returning to app picker.", exit_code);
    crate::window::set_picker_return_reason(crate::window::PickerReturnReason::GuestExit);
    env.return_to_app_picker = true;
}

// Immediate guest termination. No atexit callbacks, UIKit termination
// messages or guest stdio flush. The graphical host must survive.
fn _exit(env: &mut Environment, status: i32) {
    exit(env, status)
}

fn _Exit(env: &mut Environment, status: i32) {
    exit(env, status)
}

#[test]
fn phase33_immediate_guest_exit_returns_control_to_picker() {
    for terminate in [_exit as fn(&mut Environment, i32), _Exit] {
        let mut env = Environment::new_fake_for_test_with_thread();
        assert!(!env.options.headless);
        terminate(&mut env, 7);
        assert!(env.return_to_app_picker);
        assert!(matches!(crate::window::take_picker_return_reason(),
            crate::window::PickerReturnReason::GuestExit));
    }
}

/// Darwin's assertion endpoint. Assertions remain terminal; this bounded
/// implementation exists to preserve the original function/file/expression
/// and caller state in the retrievable device log instead of failing first at
/// an unresolved import.
fn __assert_rtn(
    env: &mut Environment,
    function: ConstPtr<u8>,
    file: ConstPtr<u8>,
    line: i32,
    expression: ConstPtr<u8>,
) {
    let function = env
        .mem
        .cstr_at_utf8(function)
        .unwrap_or("<invalid function>")
        .to_owned();
    let file = env
        .mem
        .cstr_at_utf8(file)
        .unwrap_or("<invalid file>")
        .to_owned();
    let expression = env
        .mem
        .cstr_at_utf8(expression)
        .unwrap_or("<invalid expression>")
        .to_owned();
    echo_no_panic!(
        "Guest assertion: function={function:?} file={file:?} line={line} expression={expression:?}"
    );
    env.diagnostic_control_flow_snapshot("guest-assertion", env.cpu.regs()[crate::cpu::Cpu::PC]);
    panic!("Guest assertion failed: {expression} ({function}, {file}:{line})");
}

fn bsearch(
    env: &mut Environment,
    key: ConstVoidPtr,
    items: ConstVoidPtr,
    item_count: GuestUSize,
    item_size: GuestUSize,
    compare_callback: GuestFunction, // (*int)(const void*, const void*)
) -> ConstVoidPtr {
    log_dbg!(
        "binary search for {:?} in {} items of size {:#x} starting at {:?}",
        key,
        item_count,
        item_size,
        items
    );
    let mut low = 0;
    let mut len = item_count;
    while len > 0 {
        let half_len = len / 2;
        let item: ConstVoidPtr = (items.cast::<u8>() + item_size * (low + half_len)).cast();
        // key must be first argument
        let cmp_result: i32 = compare_callback.call_from_host(env, (key, item));
        (low, len) = match cmp_result.signum() {
            0 => {
                log_dbg!("=> {:?}", item);
                return item;
            }
            1 => (low + half_len + 1, len - half_len - 1),
            -1 => (low, half_len),
            _ => unreachable!(),
        }
    }
    log_dbg!("=> NULL (not found)");
    Ptr::null()
}

fn strtof(env: &mut Environment, nptr: ConstPtr<u8>, endptr: MutPtr<ConstPtr<u8>>) -> f32 {
    // TODO: handle errno properly
    set_errno(env, 0);

    let (number, length) = atof_inner(env, nptr).unwrap_or((0.0, 0));
    if !endptr.is_null() {
        env.mem.write(endptr, nptr + length);
    }
    number as f32
}

fn strtof_l(
    env: &mut Environment,
    nptr: ConstPtr<u8>,
    endptr: MutPtr<ConstPtr<u8>>,
    _locale: MutVoidPtr,
) -> f32 {
    strtof(env, nptr, endptr)
}

pub fn strtoul(
    env: &mut Environment,
    str: ConstPtr<u8>,
    endptr: MutPtr<MutPtr<u8>>,
    base: i32,
) -> u32 {
    // TODO: handle errno properly
    set_errno(env, 0);

    let parse_res = str_to_int_inner_generic(
        env,
        |env, s, idx| Ok(env.mem.read(s + idx)),
        |_, _, _| (), // could be ignored
        str.cast_mut(),
        0, // starting offset
        base.try_into().unwrap(),
        u32::MAX, // max_length
        |s, base| u32::from_str_radix(s, base).unwrap_or(u32::MAX),
        |num| num.wrapping_neg(),
    );
    match parse_res {
        Ok((res, len)) => {
            if !endptr.is_null() {
                env.mem.write(endptr, (str + len).cast_mut());
            }
            res
        }
        Err(_) => {
            if !endptr.is_null() {
                env.mem.write(endptr, str.cast_mut());
            }
            0
        }
    }
}
fn wcstoul(
    env: &mut Environment,
    nptr: ConstPtr<wchar_t>,
    endptr: MutPtr<MutPtr<wchar_t>>,
    base: i32,
) -> u32 {
    // TODO: support other locales
    let ctype_locale = setlocale(env, LC_CTYPE, Ptr::null());
    assert_eq!(env.mem.read(ctype_locale), b'C');

    let w_string = env.mem.wcstr_at(nptr);
    assert!(w_string.is_ascii()); // TODO

    assert!(endptr.is_null()); // TODO

    let c_string = env.mem.alloc_and_write_cstr(w_string.as_bytes());
    // TODO: use str_to_int_inner_generic() instead
    let res = strtoul(env, c_string.cast_const(), Ptr::null(), base);
    env.mem.free(c_string.cast());
    log_dbg!(
        "wcstoul({:?} ({:?}), {:?}, {}) => {}",
        nptr,
        w_string,
        endptr,
        base,
        res
    );
    res
}


// Apple strtoll(3). Consume all valid digits even after overflow. Avoid
// reading beyond the first non-digit (a caller can pass a bounded token).
fn strtoll(env: &mut Environment, s: ConstPtr<u8>, end: MutPtr<MutPtr<u8>>, base: i32) -> i64 {
    use crate::libc::errno::ERANGE;
    if !end.is_null() {
        env.mem.write(end, s.cast_mut());
    }
    if base != 0 && !(2..=36).contains(&base) {
        set_errno(env, EINVAL);
        return 0;
    }
    let mut i = 0u32;
    let at = |idx: u32| env.mem.read(s + idx);
    while matches!(at(i), b' ' | 9..=13) {
        i += 1;
    }
    let negative = at(i) == b'-';
    if negative || at(i) == b'+' {
        i += 1;
    }
    let radix = if matches!(base, 0 | 16) && at(i) == b'0'
        && matches!(at(i + 1), b'x' | b'X') && at(i + 2).is_ascii_hexdigit()
    {
        i += 2;
        16
    } else if base == 0 {
        if at(i) == b'0' { 8 } else { 10 }
    } else {
        base as u32
    };
    let start = i;
    let mut value = Some(0i64);
    while let Some(d) = char::from(at(i)).to_digit(radix) {
        let d = i64::from(d);
        value = value.and_then(|n| n.checked_mul(i64::from(radix)))
            .and_then(|n| n.checked_add(if negative { -d } else { d }));
        i += 1;
    }
    if i != start && !end.is_null() {
        env.mem.write(end, (s + i).cast_mut());
    }
    value.unwrap_or_else(|| {
        set_errno(env, ERANGE);
        if negative { i64::MIN } else { i64::MAX }
    })
}

#[test]
fn phase26c_strtoll_boundaries_radices_end_pointer_and_errno() {
    use crate::libc::errno::{get_errno, ERANGE};
    let env = &mut Environment::new_fake_for_test_with_thread();
    assert!(FUNCTIONS.iter().any(|(name, _)| *name == "_strtoll"));
    let end = env.mem.alloc_and_write(MutPtr::<u8>::null());
    for (text, base, want, consumed, err) in [
        (" -9223372036854775808!", 10, i64::MIN, 21, 0),
        ("9223372036854775807", 10, i64::MAX, 19, 0),
        ("922337203685477580999x", 10, i64::MAX, 21, ERANGE),
        ("-9223372036854775809", 10, i64::MIN, 20, ERANGE),
        ("+0xffz", 0, 255, 5, 0), ("0x", 0, 0, 1, 0),
        ("0778", 0, 63, 3, 0), (" z!", 36, 35, 2, 0),
        (" -?", 10, 0, 0, 0), ("1", 37, 0, 0, EINVAL),
    ] {
        let s = env.mem.alloc_and_write_cstr(text.as_bytes());
        set_errno(env, 0);
        assert_eq!(strtoll(env, s.cast_const(), end, base), want);
        assert_eq!(env.mem.read(end), s + consumed);
        assert_eq!(get_errno(env), err);
    }
    let s = env.mem.alloc_and_write_cstr(b"-4294967297");
    assert_eq!(strtoll(env, s.cast_const(), MutPtr::null(), 10), -4294967297);
}

fn wcstoull(env: &mut Environment, s: ConstPtr<wchar_t>, end: MutPtr<MutPtr<wchar_t>>, base: i32) -> u64 {
    use crate::libc::errno::ERANGE;
    if !end.is_null() {
        env.mem.write(end, s.cast_mut());
    }
    if base != 0 && !(2..=36).contains(&base) {
        set_errno(env, EINVAL);
        return 0;
    }
    let mut i = 0u32;
    let at = |idx: u32| u8::try_from(env.mem.read(s + idx)).unwrap_or(0xff);
    while matches!(at(i), b' ' | 9..=13) {
        i += 1;
    }
    let negative = at(i) == b'-';
    if negative || at(i) == b'+' {
        i += 1;
    }
    let radix = if matches!(base, 0 | 16) && at(i) == b'0'
        && matches!(at(i + 1), b'x' | b'X') && at(i + 2).is_ascii_hexdigit()
    {
        i += 2;
        16
    } else if base == 0 {
        if at(i) == b'0' { 8 } else { 10 }
    } else {
        base as u32
    };
    let start = i;
    let mut value = Some(0u64);
    while let Some(d) = char::from(at(i)).to_digit(radix) {
        let d = u64::from(d);
        value = value.and_then(|n| n.checked_mul(u64::from(radix)))
            .and_then(|n| n.checked_add(d));
        i += 1;
    }
    if i != start && !end.is_null() {
        env.mem.write(end, (s + i).cast_mut());
    }
    value.map(|n| if negative { n.wrapping_neg() } else { n }).unwrap_or_else(|| {
        set_errno(env, ERANGE);
        u64::MAX
    })
}

#[test]
fn wide_unsigned_limits_and_end() {
    use crate::libc::errno::{get_errno, ERANGE};
    let env = &mut Environment::new_fake_for_test_with_thread();
    let input: MutPtr<wchar_t> = env.mem.alloc(128).cast();
    let end = env.mem.alloc_and_write(MutPtr::<wchar_t>::null());
    for (text, base, value, consumed, error) in [
        ("18446744073709551615", 10, u64::MAX, 20, 0),
        ("18446744073709551616!", 10, u64::MAX, 20, ERANGE),
        (" -0x2!", 0, u64::MAX - 1, 5, 0),
        ("0129", 0, 10, 3, 0),
        (" +?", 10, 0, 0, 0),
    ] {
        for (i, c) in text.bytes().chain([0]).enumerate() {
            env.mem.write(input + i as u32, c as wchar_t);
        }
        set_errno(env, 0);
        assert_eq!(wcstoull(env, input.cast_const(), end, base), value);
        assert_eq!(env.mem.read(end), input + consumed);
        assert_eq!(get_errno(env), error);
    }
}

fn strtoull(
    env: &mut Environment,
    str: ConstPtr<u8>,
    endptr: MutPtr<MutPtr<u8>>,
    base: i32,
) -> u64 {
    // TODO: handle errno properly
    set_errno(env, 0);

    let parse_res = str_to_int_inner_generic(
        env,
        |env, s, idx| Ok(env.mem.read(s + idx)),
        |_, _, _| (), // could be ignored
        str.cast_mut(),
        0, // starting offset
        base.try_into().unwrap(),
        u32::MAX, // max_length
        |s, base| u64::from_str_radix(s, base).unwrap_or(u64::MAX),
        |num| num.wrapping_neg(),
    );
    match parse_res {
        Ok((res, len)) => {
            if !endptr.is_null() {
                env.mem.write(endptr, (str + len).cast_mut());
            }
            res
        }
        Err(_) => {
            if !endptr.is_null() {
                env.mem.write(endptr, str.cast_mut());
            }
            0
        }
    }
}

fn strtol(env: &mut Environment, str: ConstPtr<u8>, endptr: MutPtr<MutPtr<u8>>, base: i32) -> i32 {
    // TODO: handle errno properly
    set_errno(env, 0);

    match strtol_inner(env, str, base as u32) {
        Ok((res, len)) => {
            if !endptr.is_null() {
                env.mem.write(endptr, (str + len).cast_mut());
            }
            res
        }
        Err(_) => {
            if !endptr.is_null() {
                env.mem.write(endptr, str.cast_mut());
            }
            0
        }
    }
}

fn wcstol(
    env: &mut Environment,
    nptr: ConstPtr<wchar_t>,
    endptr: MutPtr<MutPtr<wchar_t>>,
    base: i32,
) -> i32 {
    if !endptr.is_null() {
        env.mem.write(endptr, nptr.cast_mut());
    }
    if base != 0 && !(2..=36).contains(&base) {
        set_errno(env, EINVAL);
        return 0;
    }

    // C locale. Stop at the first non-digit without converting the remaining
    // wide string to UTF-8. All offsets below count wchar_t elements.
    let at = |i| u32::try_from(env.mem.read(nptr + i)).ok().and_then(char::from_u32);
    let mut i = 0u32;
    while matches!(at(i), Some(' ' | '\t'..='\r')) {
        i += 1;
    }
    let negative = at(i) == Some('-');
    if negative || at(i) == Some('+') {
        i += 1;
    }
    let mut radix = base as u32;
    if at(i) == Some('0') {
        if matches!(radix, 0 | 16) && matches!(at(i + 1), Some('x' | 'X'))
            && at(i + 2).is_some_and(|ch| ch.is_ascii_hexdigit())
        {
            radix = 16;
            i += 2;
        } else if radix == 0 {
            radix = 8;
        }
    } else if radix == 0 {
        radix = 10;
    }
    let start = i;
    let mut value = 0i64;
    while let Some(digit) = at(i).and_then(|ch| ch.to_digit(radix)) {
        value = value.saturating_mul(radix as i64).saturating_add(digit as i64);
        i += 1;
    }
    if i == start {
        return 0;
    }
    if !endptr.is_null() {
        env.mem.write(endptr, (nptr + i).cast_mut());
    }
    if negative {
        value = -value;
    }
    i32::try_from(value).unwrap_or_else(|_| {
        set_errno(env, super::errno::ERANGE);
        if negative { i32::MIN } else { i32::MAX }
    })
}

#[test]
fn phase28_wide_integer_no_digits_prefix_and_range() {
    let env = &mut Environment::new_fake_for_test();
    let end = env.mem.alloc_and_write(MutPtr::<wchar_t>::null());
    for (input, base, expected, consumed, range) in [
        ("", 10, 0, 0, false), ("  -?", 10, 0, 0, false),
        ("0x!", 0, 0, 1, false), (" -0X12\u{e9}", 0, -18, 6, false),
        ("-2147483648", 10, i32::MIN, 11, false),
        ("21474836480.", 10, i32::MAX, 11, true),
    ] {
        let data = env.mem.alloc(64).cast::<wchar_t>();
        for (i, ch) in input.chars().chain(std::iter::once('\0')).enumerate() {
            env.mem.write(data + i as u32, ch as wchar_t);
        }
        set_errno(env, 0);
        assert_eq!(wcstol(env, data.cast_const(), end, base), expected);
        assert_eq!(env.mem.read(end), data + consumed);
        assert_eq!(super::errno::get_errno(env) == super::errno::ERANGE, range);
        env.mem.free(data.cast());
    }
}

fn realpath(
    env: &mut Environment,
    file_name: ConstPtr<u8>,
    resolve_name: MutPtr<u8>,
) -> MutPtr<u8> {
    assert!(!resolve_name.is_null());

    let file_name_str = env.mem.cstr_at_utf8(file_name).unwrap();
    // TOD0: resolve symbolic links
    let resolved = resolve_path(
        GuestPath::new(file_name_str),
        Some(env.fs.working_directory()),
    );
    let result = format!("/{}", resolved.join("/"));
    env.mem
        .bytes_at_mut(resolve_name, result.len() as GuestUSize)
        .copy_from_slice(result.as_bytes());
    env.mem
        .write(resolve_name + result.len() as GuestUSize, b'\0');

    log_dbg!(
        "realpath file_name '{}', resolve_name '{}'",
        env.mem.cstr_at_utf8(file_name).unwrap(),
        env.mem.cstr_at_utf8(resolve_name).unwrap()
    );

    resolve_name
}

pub fn mbstowcs(
    env: &mut Environment,
    pwcs: MutPtr<wchar_t>,
    s: ConstPtr<u8>,
    n: GuestUSize,
) -> GuestUSize {
    // TODO: handle errno properly
    set_errno(env, 0);

    // TODO: support other locales
    let ctype_locale = setlocale(env, LC_CTYPE, Ptr::null());
    assert_eq!(env.mem.read(ctype_locale), b'C');

    let size = strlen(env, s);
    let to_write = size.min(n);
    for i in 0..to_write {
        let c = env.mem.read(s + i);
        env.mem.write(pwcs + i, c as wchar_t);
    }
    if to_write < n {
        env.mem.write(pwcs + to_write, wchar_t::default());
    }
    to_write
}

fn wcstombs(
    env: &mut Environment,
    s: ConstPtr<u8>,
    pwcs: MutPtr<wchar_t>,
    n: GuestUSize,
) -> GuestUSize {
    // TODO: support other locales
    let ctype_locale = setlocale(env, LC_CTYPE, Ptr::null());
    assert_eq!(env.mem.read(ctype_locale), b'C');

    if n == 0 {
        return 0;
    }
    let wcstr = env.mem.wcstr_at(pwcs);
    let len: GuestUSize = wcstr.len() as GuestUSize;
    let len = len.min(n);
    log_dbg!("wcstombs '{}', len {}, n {}", wcstr, len, n);
    env.mem
        .bytes_at_mut(s.cast_mut(), len)
        .copy_from_slice(wcstr.as_bytes());
    if len < n {
        env.mem.write((s + len).cast_mut(), b'\0');
    }
    len
}

fn system(env: &mut Environment, cmd: ConstPtr<u8>) -> i32 {
    if cmd.is_null() {
        log!("TODO: App checked for sh availability with system(NULL), returning 0");
        return 0; // sh is not available!
    }
    log!("system({:?})", env.mem.cstr_at_utf8(cmd));
    todo!()
}

fn fcvt(
    env: &mut Environment,
    value: f64,
    ndigit: i32,
    decpt: MutPtr<i32>,
    sign: MutPtr<i32>,
) -> MutPtr<u8> {
    log_dbg!("fcvt({}, {}, {:?}, {:?})", value, ndigit, decpt, sign);
    assert!(ndigit > 0);
    let fcvt_buf = *env.libc_state.stdlib.fcvt_buf.get_or_insert_with(|| {
        // TODO: 64 is arbitrary chosen
        env.mem.alloc(64).cast()
    });
    env.mem
        .write(sign, if value.is_sign_negative() { 1 } else { 0 });
    if value == 0.0 {
        let ndigit_size = ndigit as GuestUSize;
        assert!(ndigit_size < 64); // TODO
        env.mem.write(decpt, 0);
        env.mem.bytes_at_mut(fcvt_buf, ndigit_size).fill(b'0');
        env.mem.write(fcvt_buf + ndigit_size, b'\0');
        return fcvt_buf;
    }

    let mut formatted = format!("{:.1$}", value.abs(), ndigit as usize);
    assert!(formatted.contains('.'));
    assert!(formatted.len() < 64); // TODO

    let dot_idx = formatted.find('.').unwrap();
    formatted.remove(dot_idx);

    let leading_zeros_trimmed = formatted.trim_start_matches('0');
    let leading_zeros_idx = formatted.len() - leading_zeros_trimmed.len();

    env.mem
        .write(decpt, dot_idx as i32 - leading_zeros_idx as i32);

    let len = leading_zeros_trimmed.len().try_into().unwrap();
    env.mem
        .bytes_at_mut(fcvt_buf, len)
        .copy_from_slice(leading_zeros_trimmed.as_bytes());
    env.mem.write(fcvt_buf + len, b'\0');

    fcvt_buf
}

pub const FUNCTIONS: FunctionExports = &[
    export_c_func!(malloc(_)),
    export_c_func!(malloc_size(_)),
    export_c_func!(calloc(_, _)),
    export_c_func!(valloc(_)),
    export_c_func!(realloc(_, _)),
    export_c_func!(reallocf(_, _)),
    export_c_func!(free(_)),
    export_c_func!(atexit(_)),
    export_c_func!(atoi(_)),
    export_c_func!(atol(_)),
    export_c_func!(atoll(_)),
    export_c_func!(atof(_)),
    export_c_func!(strtod(_, _)),
    export_c_func!(wcstod(_, _)),
    export_c_func!(wcstof(_, _)),
    export_c_func!(strtod_l(_, _, _)),
    export_c_func!(srand(_)),
    export_c_func!(sranddev()),
    export_c_func!(rand()),
    export_c_func!(rand_r(_)),
    export_c_func!(srand48(_)),
    export_c_func!(drand48()),
    export_c_func!(lrand48()),
    export_c_func!(mrand48()),
    export_c_func!(srandom(_)),
    export_c_func!(initstate(_, _, _)),
    export_c_func!(srandomdev()),
    export_c_func!(random()),
    export_c_func!(arc4random()),
    export_c_func!(arc4random_stir()),
    export_c_func!(div(_, _)),
    export_c_func!(getenv(_)),
    export_c_func!(setenv(_, _, _)),
    export_c_func!(unsetenv(_)),
    export_c_func!(exit(_)),
    export_c_func!(_exit(_)),
    export_c_func!(_Exit(_)),
    export_c_func!(__assert_rtn(_, _, _, _)),
    export_c_func!(bsearch(_, _, _, _, _)),
    export_c_func!(strtof(_, _)),
    export_c_func!(strtof_l(_, _, _)),
    export_c_func!(strtoul(_, _, _)),
    export_c_func!(wcstoul(_, _, _)),
    export_c_func!(wcstoull(_, _, _)),
    export_c_func!(strtoull(_, _, _)),
    export_c_func!(strtoll(_, _, _)),
    export_c_func!(strtol(_, _, _)),
    export_c_func!(wcstol(_, _, _)),
    export_c_func!(realpath(_, _)),
    export_c_func_aliased!("realpath$DARWIN_EXTSN", realpath(_, _)),
    export_c_func!(mbstowcs(_, _, _)),
    export_c_func!(wcstombs(_, _, _)),
    export_c_func!(system(_)),
    export_c_func!(fcvt(_, _, _, _)),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phase28_wide_float_keeps_wide_end_position() {
        assert!(FUNCTIONS.iter().any(|(name, _)| *name == "_wcstof"));
        let env = &mut Environment::new_fake_for_test();
        let input: MutPtr<wchar_t> = env.mem.alloc(64).cast();
        let end = env.mem.alloc_and_write(MutPtr::<wchar_t>::null());
        for (s, value, offset) in [(" -2.5x", -2.5f32, 5), ("xyz", 0.0, 0)] {
            for (i, ch) in s.chars().chain(std::iter::once('\0')).enumerate() {
                env.mem.write(input + i as u32, ch as wchar_t);
            }
            assert_eq!(wcstof(env, input.cast_const(), end), value);
            assert_eq!(env.mem.read(end), input + offset);
        }
    }

    #[test]
    fn development_255_wide_string_double_conversion_is_exported() {
        assert!(FUNCTIONS.iter().any(|(name, _)| *name == "_wcstod"));
    }

    #[test]
    fn development_255_wide_string_double_conversion_tracks_the_end_pointer() {
        let mut env = Environment::new_fake_for_test();
        let input: MutPtr<wchar_t> = env.mem.alloc(12 * 4).cast();
        for (index, value) in "  -12.5tail\0".chars().enumerate() {
            env.mem.write(input + index as u32, value as wchar_t);
        }
        let end = env.mem.alloc_and_write(MutPtr::<wchar_t>::null());
        assert_eq!(wcstod(&mut env, input.cast_const(), end), -12.5);
        assert_eq!(env.mem.read(end), input + 7);

        let invalid: MutPtr<wchar_t> = env.mem.alloc(4 * 4).cast();
        for (index, value) in "nope\0".chars().enumerate() {
            env.mem.write(invalid + index as u32, value as wchar_t);
        }
        assert_eq!(wcstod(&mut env, invalid.cast_const(), end), 0.0);
        assert_eq!(env.mem.read(end), invalid);
    }

    #[test]
    fn development_255_random_state_initialization_is_exported() {
        assert!(FUNCTIONS.iter().any(|(name, _)| *name == "_initstate"));
    }

    #[test]
    fn development_255_random_state_initialization_switches_deterministically() {
        let mut env = Environment::new_fake_for_test();
        let too_small: MutPtr<u8> = env.mem.calloc(4).cast();
        assert!(initstate(&mut env, 7, too_small, 4).is_null());
        assert_eq!(crate::libc::errno::get_errno(&mut env), EINVAL);

        let first: MutPtr<u8> = env.mem.calloc(128).cast();
        let default = initstate(&mut env, 0x1234, first, 128);
        assert!(!default.is_null());
        assert_eq!(env.mem.read(first.cast::<u32>()) % 5, 3);
        let first_sequence = [random(&mut env), random(&mut env), random(&mut env)];

        let second: MutPtr<u8> = env.mem.calloc(128).cast();
        assert_eq!(initstate(&mut env, 0x1234, second, 128), first);
        let second_sequence = [random(&mut env), random(&mut env), random(&mut env)];
        assert_eq!(first_sequence, second_sequence);
        assert_ne!(first_sequence, [0; 3]);
    }

    #[test]
    fn atoll_preserves_values_wider_than_guest_long() {
        let mut env = Environment::new_fake_for_test();
        let string = env.mem.alloc_and_write_cstr(b"  -4294967297suffix");
        assert_eq!(atoll(&mut env, string.cast_const()), -4_294_967_297);
        env.mem.free(string.cast());
    }

    #[test]
    fn empty_input_with_autodetected_base_is_a_failed_conversion() {
        let mut env = Environment::new_fake_for_test();
        let input = env.mem.alloc_and_write_cstr(b"");
        assert!(strtol_inner(&mut env, input.cast_const(), 0).is_err());
    }

    #[test]
    fn srandomdev_seeds_the_random_generator() {
        let mut env = Environment::new_fake_for_test();
        set_errno(&mut env, crate::libc::errno::EINVAL);
        srandomdev(&mut env);
        assert_eq!(crate::libc::errno::get_errno(&mut env), 0);
    }
}

/// A simple wrapper around [atof_inner_generic] for the case of C string.
pub fn atof_inner(
    env: &mut Environment,
    s: ConstPtr<u8>,
) -> Result<(f64, u32), <f64 as FromStr>::Err> {
    atof_inner_generic(
        env,
        |env, s, idx| Ok(env.mem.read(s + idx)),
        |_, _, _| (),
        s.cast_mut(),
        0,
    )
}

#[allow(rustdoc::broken_intra_doc_links)] // https://github.com/rust-lang/rust/issues/83049
/// Generic implementation of a conversion helper to `double`.
///
/// `getc_fn` is a callback to get next character from `subject`.
/// 3rd parameter in this callback is a index which is safe to ignore
/// (for example, in case of a file stream).
/// Error signifies an abnormal stop of input,
/// such as [crate::libc::stdio::EOF] in the file stream.
/// Note: `'\0'` does not necessary expect to produce an error!
///
/// `ungetc_fn` is a callback to un-get character from `subject`.
/// Could be ignored entirely (for example, in case of a string).
///
/// `subject` is either C string or file stream (for now).
///
/// `offset` defines an offset in `subject` from which conversion starts.
/// Could be ignored entirely (for example, in case of a file stream).
///
/// Returns a tuple containing the parsed number and the length of the number in
/// the string.
///
/// See also a TODO comment in [str_to_int_inner_generic].
pub fn atof_inner_generic<
    T,
    U,
    F1: Fn(&mut Environment, MutPtr<U>, GuestUSize) -> Result<T, ()>,
    F2: Fn(&mut Environment, MutPtr<U>, u8), // TODO: make last param generic too?
>(
    env: &mut Environment,
    getc_fn: F1,
    ungetc_fn: F2,
    subject: MutPtr<U>,
    offset: GuestUSize,
) -> Result<(f64, u32), <f64 as FromStr>::Err>
where
    u8: From<T>,
{
    let mut whitespace_len = 0;
    let mut len = 0;
    let mut chars = Vec::new();

    // Helper is needed to support early returns on `getc_fn` errors
    // (e.g. EOF in the input stream)
    // We don't care about return of helper because modified vars are
    // captured indirectly.
    let _ = || -> Result<(), ()> {
        // atof() is similar to atoi().
        // FIXME: no C99 hexfloat, INF, NAN support
        match count_whitespace_generic(env, &getc_fn, &ungetc_fn, subject, offset) {
            Ok(count) => {
                whitespace_len = count;
            }
            Err(count) => {
                whitespace_len = count;
                return Err(());
            }
        }

        let maybe_sign: u8 = getc_fn(env, subject, offset + whitespace_len + len)?.into();
        if maybe_sign == b'+' || maybe_sign == b'-' || maybe_sign.is_ascii_digit() {
            chars.push(maybe_sign);
            len += 1;
        } else {
            ungetc_fn(env, subject, maybe_sign);
        }

        let mut curr: u8 = getc_fn(env, subject, offset + whitespace_len + len)?.into();
        while (curr as char).is_ascii_digit() {
            chars.push(curr);
            len += 1;
            curr = getc_fn(env, subject, offset + whitespace_len + len)?.into();
        }

        // TODO: assert C locale
        if curr == b'.' {
            chars.push(curr);
            len += 1;
            curr = getc_fn(env, subject, offset + whitespace_len + len)?.into();
            while (curr as char).is_ascii_digit() {
                chars.push(curr);
                len += 1;
                curr = getc_fn(env, subject, offset + whitespace_len + len)?.into();
            }
        }

        if curr.eq_ignore_ascii_case(&b'e') {
            chars.push(curr);
            len += 1;

            let maybe_sign: u8 = getc_fn(env, subject, offset + whitespace_len + len)?.into();
            if maybe_sign == b'+' || maybe_sign == b'-' || maybe_sign.is_ascii_digit() {
                chars.push(maybe_sign);
                len += 1;
            } else {
                ungetc_fn(env, subject, maybe_sign);
            }

            curr = getc_fn(env, subject, offset + whitespace_len + len)?.into();
            while (curr as char).is_ascii_digit() {
                chars.push(curr);
                len += 1;
                curr = getc_fn(env, subject, offset + whitespace_len + len)?.into();
            }
        }
        ungetc_fn(env, subject, curr);

        assert_eq!(chars.len() as u32, len);
        Ok(())
    }();

    let s = std::str::from_utf8(&chars).unwrap();
    log_dbg!("atof_inner_generic('{}')", s);
    s.parse().map(|result| (result, whitespace_len + len))
}

/// A simple wrapper around [str_to_int_inner_generic]
/// for the case of C string and i32.
pub fn strtol_inner(env: &mut Environment, str: ConstPtr<u8>, base: u32) -> Result<(i32, u32), ()> {
    str_to_int_inner_generic(
        env,
        |env, s, idx| Ok(env.mem.read(s + idx)),
        |_, _, _| (), // could be ignored
        str.cast_mut(),
        0, // starting offset
        base,
        u32::MAX, // max_length
        |s, base| i32::from_str_radix(s, base).unwrap_or(i32::MAX),
        |num| num.checked_mul(-1).unwrap_or(i32::MIN),
    )
}

#[allow(rustdoc::broken_intra_doc_links)] // https://github.com/rust-lang/rust/issues/83049
/// Generic implementation of a conversion helper from string to an integer.
///
/// `getc_fn` is a callback to get next character from `subject`.
/// 3rd parameter in this callback is a index which is safe to ignore
/// (for example, in case of a file stream).
/// Error signifies an abnormal stop of input,
/// such as [crate::libc::stdio::EOF] in the file stream.
/// Note: `'\0'` does not necessary expect to produce an error!
///
/// `ungetc_fn` is a callback to un-get character from `subject`.
/// Could be ignored entirely (for example, in case of a string).
///
/// `subject` is either C string or file stream (for now).
///
/// `offset` defines an offset in `subject` from which conversion starts.
/// Could be ignored entirely (for example, in case of a file stream).
///
/// `base` of conversion.
/// Is mutable because in case of base 0 we need to auto-detect it.
///
/// `from_str_radix_fn` is a callback to actually convert accumulated string
/// to the number.
///
/// `negation_fn` is a callback which specifies how '-' is treated.
///
/// Returns a tuple containing the parsed number in the given base and
/// the length of the number in the string.
///
/// Right now this function is a bit of the mess... We bridge together the
/// worlds of string indexing and file stream processing with questionable
/// results. We have fair amount of integration tests for `strtoul`
/// and `sscanf`/`fscanf`, but some of corner cases are definitely not covered.
/// One idea for cleaning that would be to fully embrace `getc`/`ungetc`
/// approach and get rid of indexing.
/// (Like, let caller to deal with indexing and override `offset` somehow?)
/// TODO: find a more powerful abstraction for generalization
#[allow(clippy::too_many_arguments)]
pub fn str_to_int_inner_generic<
    T,
    U,
    Q,
    F1: Fn(&mut Environment, MutPtr<U>, GuestUSize) -> Result<T, ()>,
    F2: Fn(&mut Environment, MutPtr<U>, u8), // TODO: make last param generic too?
    F3: Fn(&str, u32) -> Q,
    F4: Fn(Q) -> Q,
>(
    env: &mut Environment,
    getc_fn: F1,
    ungetc_fn: F2,
    subject: MutPtr<U>,
    offset: GuestUSize,
    mut base: u32,
    max_length: GuestUSize,
    from_str_radix_fn: F3,
    negation_fn: F4,
) -> Result<(Q, u32), ()>
where
    u8: From<T>,
    Q: Default,
{
    let mut whitespace_len = 0;
    let mut len = 0;
    let mut sign = None;
    let mut prefix_length = 0;
    let mut chars = Vec::new();

    // Helper is needed to support early returns on `getc_fn` errors
    // (e.g. EOF in the input stream)
    // We don't care about return of helper because modified vars are
    // captured indirectly.
    let _ = || -> Result<(), ()> {
        // strtol() doesn't work with a null-terminated string,
        // instead it stops once it hits something that's not a digit,
        // so we have to do some parsing ourselves.
        match count_whitespace_generic(env, &getc_fn, &ungetc_fn, subject, offset) {
            Ok(count) => {
                whitespace_len = count;
            }
            Err(count) => {
                whitespace_len = count;
                return Err(());
            }
        }

        let maybe_sign: u8 = getc_fn(env, subject, offset + whitespace_len + len)?.into();
        if maybe_sign == b'+' || maybe_sign == b'-' {
            sign = Some(maybe_sign);
            prefix_length += 1;
            len += 1;
            if len == max_length {
                return Ok(());
            }
        } else {
            ungetc_fn(env, subject, maybe_sign);
        }
        // A leading zero is a digit even if the width or EOF prevents
        // lookahead. Only reclassify it when we consume a hex prefix.
        if base == 0 || base == 16 {
            let detect = base == 0;
            let curr: u8 = getc_fn(env, subject, offset + whitespace_len + len)?.into();
            if curr == b'0' {
                if detect {
                    base = 8;
                }
                chars.push(curr);
                len += 1;
                if len == max_length {
                    return Ok(());
                }
                let next: u8 = getc_fn(env, subject, offset + whitespace_len + len)?.into();
                if matches!(next, b'x' | b'X') {
                    base = 16;
                    chars.pop();
                    prefix_length += 2;
                    len += 1;
                    if len == max_length {
                        return Ok(());
                    }
                } else {
                    ungetc_fn(env, subject, next);
                }
            } else {
                if detect {
                    base = 10;
                }
                ungetc_fn(env, subject, curr);
            }
        }
        let mut curr: u8 = getc_fn(env, subject, offset + whitespace_len + len)?.into();
        while (curr as char).is_digit(base) {
            chars.push(curr);
            len += 1;
            if len == max_length {
                return Ok(());
            }
            curr = getc_fn(env, subject, offset + whitespace_len + len)?.into();
        }
        ungetc_fn(env, subject, curr);
        assert_eq!(chars.len() as u32, len - prefix_length);
        Ok(())
    }();

    let s = std::str::from_utf8(&chars).unwrap();
    log_dbg!("strtol_inner_generic('{}', {})", s, base);

    // An empty/short input can end before base autodetection completes. That
    // is an ordinary failed conversion, not an invalid explicit base.
    if base == 0 {
        return Err(());
    }
    assert!((2..=36).contains(&base));
    let magnitude_len = len - prefix_length;
    let res = if magnitude_len > 0 {
        // TODO: set errno on range errors
        let mut res = from_str_radix_fn(s, base);
        if sign == Some(b'-') {
            res = negation_fn(res);
        }
        res
    } else {
        return Err(());
    };
    Ok((res, whitespace_len + len))
}
