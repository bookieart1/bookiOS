/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! Core Media rational timestamps for 32-bit guests.
//! Layout and ordering follow Apple's CMTime.h (iOS 4 onward).
use crate::abi::{GuestArg, impl_GuestRet_for_large_struct};
use crate::dyld::{HostDylib, HostConstant, export_c_func};
use crate::mem::SafeRead;
use crate::Environment;

#[repr(C, packed)]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
struct Time {
    value: i64,
    scale: i32,
    flags: u32,
    epoch: i64,
}
unsafe impl SafeRead for Time {}
impl GuestArg for Time {
    const REG_COUNT: usize = 6;
    fn from_regs(r: &[u32]) -> Self {
        Self {
            value: GuestArg::from_regs(&r[..2]),
            scale: r[2] as i32,
            flags: r[3],
            epoch: GuestArg::from_regs(&r[4..6]),
        }
    }
    fn to_regs(self, r: &mut [u32]) {
        self.value.to_regs(&mut r[..2]);
        r[2] = self.scale as u32;
        r[3] = self.flags;
        self.epoch.to_regs(&mut r[4..6]);
    }
}
impl_GuestRet_for_large_struct!(Time);

const INVALID: Time = Time { value: 0, scale: 0, flags: 0, epoch: 0 };
const ZERO: Time = Time { scale: 1, flags: 1, ..INVALID };
const POSITIVE: Time = Time { flags: 5, ..INVALID };
const NEGATIVE: Time = Time { flags: 9, ..INVALID };
const INDEFINITE: Time = Time { flags: 17, ..INVALID };

fn CMTimeMakeWithEpoch(_: &mut Environment, value: i64, scale: i32, epoch: i64) -> Time {
    if scale <= 0 { return INVALID; }
    Time { value, scale, flags: 1, epoch }
}
fn CMTimeMake(env: &mut Environment, value: i64, scale: i32) -> Time {
    CMTimeMakeWithEpoch(env, value, scale, 0)
}
fn CMTimeMakeWithSeconds(_: &mut Environment, seconds: f64, mut scale: i32) -> Time {
    if scale <= 0 || seconds.is_nan() { return INVALID; }
    loop {
        let ticks = (seconds * scale as f64).round();
        if (i64::MIN as f64..-(i64::MIN as f64)).contains(&ticks) {
            let value = ticks as i64;
            let rounded = value as f64 / scale as f64 != seconds;
            return Time { value, scale, flags: if rounded { 3 } else { 1 }, epoch: 0 };
        }
        if scale == 1 { return if seconds < 0.0 { NEGATIVE } else { POSITIVE }; }
        scale /= 2;
    }
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Kind { NegativeInfinity, Numeric, Indefinite, PositiveInfinity, Invalid }
fn kind(t: Time) -> Kind {
    match t.flags & 29 {
        9 => Kind::NegativeInfinity,
        1 if t.scale > 0 => Kind::Numeric,
        17 => Kind::Indefinite,
        5 => Kind::PositiveInfinity,
        _ => Kind::Invalid,
    }
}
fn CMTimeGetSeconds(_: &mut Environment, t: Time) -> f64 {
    match kind(t) {
        Kind::Numeric => t.value as f64 / t.scale as f64,
        Kind::PositiveInfinity => f64::INFINITY,
        Kind::NegativeInfinity => f64::NEG_INFINITY,
        _ => f64::NAN,
    }
}
fn CMTimeCompare(_: &mut Environment, a: Time, b: Time) -> i32 {
    let (ka, kb) = (kind(a), kind(b));
    if ka != Kind::Numeric || kb != Kind::Numeric { return ka.cmp(&kb) as i32; }
    // Cross products require up to 95 bits. A float loses adjacent ticks.
    (a.epoch, a.value as i128 * b.scale as i128)
        .cmp(&(b.epoch, b.value as i128 * a.scale as i128)) as i32
}

pub const DYLIB: HostDylib = HostDylib {
    path: "/System/Library/Frameworks/CoreMedia.framework/CoreMedia",
    aliases: &[],
    class_exports: &[],
    constant_exports: &[&[
        ("_kCMTimeZero", HostConstant::Custom(|env| env.mem.alloc_and_write(ZERO).cast().cast_const())),
        ("_kCMTimeInvalid", HostConstant::Custom(|env| env.mem.alloc_and_write(INVALID).cast().cast_const())),
        ("_kCMTimeIndefinite", HostConstant::Custom(|env| env.mem.alloc_and_write(INDEFINITE).cast().cast_const())),
        ("_kCMTimePositiveInfinity", HostConstant::Custom(|env| env.mem.alloc_and_write(POSITIVE).cast().cast_const())),
        ("_kCMTimeNegativeInfinity", HostConstant::Custom(|env| env.mem.alloc_and_write(NEGATIVE).cast().cast_const())),
    ]],
    function_exports: &[&[
        export_c_func!(CMTimeMake(_, _)),
        export_c_func!(CMTimeMakeWithEpoch(_, _, _)),
        export_c_func!(CMTimeMakeWithSeconds(_, _)),
        export_c_func!(CMTimeGetSeconds(_)),
        export_c_func!(CMTimeCompare(_, _)),
    ]],
};

#[test]
fn phase33_media_time_layout_rounding_and_order() {
    let env = &mut Environment::new_fake_for_test();
    assert_eq!(std::mem::size_of::<Time>(), 24);
    let original = CMTimeMakeWithEpoch(env, -12345678900, 600, 3);
    let mut regs = [0; 6];
    original.to_regs(&mut regs);
    assert_eq!(Time::from_regs(&regs), original);
    let t = CMTimeMakeWithSeconds(env, -0.25, 2);
    assert_eq!(t, Time { value: -1, scale: 2, flags: 3, epoch: 0 });
    assert_eq!(CMTimeGetSeconds(env, t), -0.5);
    assert!(CMTimeGetSeconds(env, INVALID).is_nan());
    let large = CMTimeMake(env, i64::MAX, 600);
    let previous = CMTimeMake(env, i64::MAX - 1, 600);
    for pair in [NEGATIVE, t, ZERO, previous, large, original, INDEFINITE, POSITIVE, INVALID].windows(2) {
        assert_eq!(CMTimeCompare(env, pair[0], pair[1]), -1);
        assert_eq!(CMTimeCompare(env, pair[1], pair[0]), 1);
    }
    let half = CMTimeMake(env, -2, 4);
    assert_eq!(CMTimeCompare(env, half, t), 0);
}
