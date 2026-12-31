/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! `CGGeometry.h` (`CGPoint`, `CGSize`, `CGRect`, etc)
//!
//! See also [crate::frameworks::uikit::ui_geometry].

use std::ops::{Add, Mul, Sub};

use super::CGFloat;
use crate::abi::{impl_GuestRet_for_large_struct, GuestArg};
use crate::dyld::{export_c_func, ConstantExports, FunctionExports, HostConstant};
use crate::mem::SafeRead;
use crate::Environment;

// Atlas exporters often omit the spaces emitted by Display. Keep the
// delimiters mandatory while allowing whitespace around the numbers.
fn braced(s: &str) -> Result<&str, ()> {
    s.trim()
        .strip_prefix('{')
        .ok_or(())?
        .strip_suffix('}')
        .ok_or(())
}

fn parse_tuple(s: &str) -> Result<(f32, f32), ()> {
    let (a, b) = braced(s)?.split_once(',').ok_or(())?;
    Ok((
        a.trim().parse().map_err(|_| ())?,
        b.trim().parse().map_err(|_| ())?,
    ))
}

#[derive(Copy, Clone, Debug, Default, PartialEq)]
#[repr(C, packed)]
pub struct CGPoint {
    pub x: CGFloat,
    pub y: CGFloat,
}
unsafe impl SafeRead for CGPoint {}
impl_GuestRet_for_large_struct!(CGPoint);
impl GuestArg for CGPoint {
    const REG_COUNT: usize = 2;

    fn from_regs(regs: &[u32]) -> Self {
        CGPoint {
            x: GuestArg::from_regs(&regs[0..1]),
            y: GuestArg::from_regs(&regs[1..2]),
        }
    }
    fn to_regs(self, regs: &mut [u32]) {
        self.x.to_regs(&mut regs[0..1]);
        self.y.to_regs(&mut regs[1..2]);
    }
}
impl std::str::FromStr for CGPoint {
    type Err = ();
    fn from_str(s: &str) -> Result<CGPoint, ()> {
        let (x, y) = parse_tuple(s)?;
        Ok(CGPoint { x, y })
    }
}
impl std::fmt::Display for CGPoint {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> Result<(), std::fmt::Error> {
        let &CGPoint { x, y } = self;
        write!(f, "{{{x}, {y}}}")
    }
}
// Implemented to aid animation code.
// Theres are the operations needed for the interpolation.
impl Mul<f32> for CGPoint {
    type Output = CGPoint;

    fn mul(self, rhs: f32) -> Self::Output {
        CGPoint {
            x: self.x * rhs,
            y: self.y * rhs,
        }
    }
}
impl Add<CGPoint> for CGPoint {
    type Output = CGPoint;

    fn add(self, rhs: CGPoint) -> Self::Output {
        CGPoint {
            x: self.x + rhs.x,
            y: self.y + rhs.y,
        }
    }
}
impl Sub<CGPoint> for CGPoint {
    type Output = CGPoint;

    fn sub(self, rhs: CGPoint) -> Self::Output {
        CGPoint {
            x: self.x - rhs.x,
            y: self.y - rhs.y,
        }
    }
}
// This function is rare because it is usually inlined.
fn CGPointEqualToPoint(_env: &mut Environment, a: CGPoint, b: CGPoint) -> bool {
    a == b
}

pub const CGPointZero: CGPoint = CGPoint { x: 0.0, y: 0.0 };

#[derive(Copy, Clone, Debug, Default, PartialEq)]
#[repr(C, packed)]
pub struct CGSize {
    pub width: CGFloat,
    pub height: CGFloat,
}
unsafe impl SafeRead for CGSize {}
impl_GuestRet_for_large_struct!(CGSize);
impl GuestArg for CGSize {
    const REG_COUNT: usize = 2;

    fn from_regs(regs: &[u32]) -> Self {
        CGSize {
            width: GuestArg::from_regs(&regs[0..1]),
            height: GuestArg::from_regs(&regs[1..2]),
        }
    }
    fn to_regs(self, regs: &mut [u32]) {
        self.width.to_regs(&mut regs[0..1]);
        self.height.to_regs(&mut regs[1..2]);
    }
}
impl std::str::FromStr for CGSize {
    type Err = ();
    fn from_str(s: &str) -> Result<CGSize, ()> {
        let (w, h) = parse_tuple(s)?;
        Ok(CGSize {
            width: w,
            height: h,
        })
    }
}
impl std::fmt::Display for CGSize {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> Result<(), std::fmt::Error> {
        let &CGSize { width, height } = self;
        write!(f, "{{{width}, {height}}}")
    }
}
// Implemented to aid animation code.
// Theres are the operations needed for the interpolation.
impl Mul<f32> for CGSize {
    type Output = CGSize;

    fn mul(self, rhs: f32) -> Self::Output {
        CGSize {
            width: self.width * rhs,
            height: self.height * rhs,
        }
    }
}
impl Add<CGSize> for CGSize {
    type Output = CGSize;

    fn add(self, rhs: CGSize) -> Self::Output {
        CGSize {
            width: self.width + rhs.width,
            height: self.height + rhs.height,
        }
    }
}
impl Sub<CGSize> for CGSize {
    type Output = CGSize;

    fn sub(self, rhs: CGSize) -> Self::Output {
        CGSize {
            width: self.width - rhs.width,
            height: self.height - rhs.height,
        }
    }
}
// This function is rare because it is usually inlined.
fn CGSizeEqualToSize(_env: &mut Environment, a: CGSize, b: CGSize) -> bool {
    a == b
}

pub const CGSizeZero: CGSize = CGSize {
    width: 0.0,
    height: 0.0,
};

#[derive(Copy, Clone, Debug, Default, PartialEq)]
#[repr(C, packed)]
pub struct CGRect {
    pub origin: CGPoint,
    pub size: CGSize,
}
unsafe impl SafeRead for CGRect {}
impl_GuestRet_for_large_struct!(CGRect);
impl GuestArg for CGRect {
    const REG_COUNT: usize = 4;

    fn from_regs(regs: &[u32]) -> Self {
        CGRect {
            origin: GuestArg::from_regs(&regs[0..2]),
            size: GuestArg::from_regs(&regs[2..4]),
        }
    }
    fn to_regs(self, regs: &mut [u32]) {
        self.origin.to_regs(&mut regs[0..2]);
        self.size.to_regs(&mut regs[2..4]);
    }
}
impl std::str::FromStr for CGRect {
    type Err = ();
    fn from_str(s: &str) -> Result<CGRect, ()> {
        let inner = braced(s)?;
        let (origin, rest) = inner.split_at(inner.find('}').ok_or(())? + 1);
        let size = rest.trim_start().strip_prefix(',').ok_or(())?;
        Ok(CGRect {
            origin: origin.parse()?,
            size: size.parse()?,
        })
    }
}
impl std::fmt::Display for CGRect {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> Result<(), std::fmt::Error> {
        let &CGRect { origin, size } = self;
        write!(f, "{{{origin}, {size}}}")
    }
}
// Implemented to aid animation code.
// Theres are the operations needed for the interpolation.
impl Mul<f32> for CGRect {
    type Output = CGRect;

    fn mul(self, rhs: f32) -> Self::Output {
        CGRect {
            origin: self.origin * rhs,
            size: self.size * rhs,
        }
    }
}
impl Add<CGRect> for CGRect {
    type Output = CGRect;

    fn add(self, rhs: CGRect) -> Self::Output {
        CGRect {
            origin: self.origin + rhs.origin,
            size: self.size + rhs.size,
        }
    }
}
impl Sub<CGRect> for CGRect {
    type Output = CGRect;

    fn sub(self, rhs: CGRect) -> Self::Output {
        CGRect {
            origin: self.origin - rhs.origin,
            size: self.size - rhs.size,
        }
    }
}
// This function is rare because it is usually inlined.
fn CGRectEqualToRect(_env: &mut Environment, a: CGRect, b: CGRect) -> bool {
    a == b
}

pub const CGRectZero: CGRect = CGRect {
    origin: CGPointZero,
    size: CGSizeZero,
};

fn CGRectContainsPoint(_env: &mut Environment, rect: CGRect, point: CGPoint) -> bool {
    #[cfg(windows)]
    if _env.options.display_trace && crate::phase1::automated() {
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        if N.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 48 {
            log!("contains28 rect={rect:?} point={point:?} lr={:#x}",_env.cpu.regs()[14]);
        }
    }
    // A reflected rectangle occupies the same area as its standardized
    // form. Preserve the inclusive lower and exclusive upper boundaries.
    let rect = CGRectStandardize(_env, rect);
    rect.origin.x <= point.x
        && rect.origin.x + rect.size.width > point.x
        && rect.origin.y <= point.y
        && rect.origin.y + rect.size.height > point.y
}

#[test]
fn phase28_contains_reflected_rectangles_preserves_half_open_edges() {
    let env = &mut Environment::new_fake_for_test_with_thread();
    for (x, width) in [(2., 8.), (10., -8.)] {
        for (y, height) in [(-6., 6.), (0., -6.)] {
            let rect = CGRect { origin: CGPoint { x, y }, size: CGSize { width, height } };
            for (x, y, hit) in [(2., -6., true), (5., -3., true), (10., -5., false),
                                (9., 0., false), (1., -5., false), (5., -7., false)] {
                assert_eq!(CGRectContainsPoint(env, rect, CGPoint { x, y }), hit);
            }
        }
    }
    let rect = CGRect { origin: CGPoint { x: 0., y: 0. },
                        size: CGSize { width: 20000., height: -20000. } };
    assert!(CGRectContainsPoint(env, rect, CGPoint { x: 10239., y: -9974. }));
    assert!(!CGRectContainsPoint(env, CGRectZero, CGPoint { x: 0., y: 0. }));
    assert!(!CGRectContainsPoint(env, CGRectNull, CGPoint { x: 0., y: 0. }));
}

fn CGRectContainsRect(_env: &mut Environment, outer: CGRect, inner: CGRect) -> bool {
    if outer == CGRectNull
        || inner == CGRectNull
        || outer.size.width <= 0.0
        || outer.size.height <= 0.0
        || inner.size.width <= 0.0
        || inner.size.height <= 0.0
    {
        return false;
    }
    outer.origin.x <= inner.origin.x
        && outer.origin.y <= inner.origin.y
        && outer.origin.x + outer.size.width >= inner.origin.x + inner.size.width
        && outer.origin.y + outer.size.height >= inner.origin.y + inner.size.height
}

fn CGRectIntersectsRect(_env: &mut Environment, rect1: CGRect, rect2: CGRect) -> bool {
    rect1.origin.x.max(rect2.origin.x)
        <= (rect1.origin.x + rect1.size.width).min(rect2.origin.x + rect2.size.width)
        && rect1.origin.y.max(rect2.origin.y)
            <= (rect1.origin.y + rect1.size.height).min(rect2.origin.y + rect2.size.height)
}

pub(super) fn CGRectIntersection(_env: &mut Environment, rect1: CGRect, rect2: CGRect) -> CGRect {
    if rect1 == CGRectNull || rect2 == CGRectNull {
        return CGRectNull;
    }
    assert!(rect1.size.height > 0.0 && rect1.size.width > 0.0); // TODO
    assert!(rect2.size.height > 0.0 && rect2.size.width > 0.0); // TODO
    let x = rect1.origin.x.max(rect2.origin.x);
    let y = rect1.origin.y.max(rect2.origin.y);
    let width = (rect1.origin.x + rect1.size.width).min(rect2.origin.x + rect2.size.width) - x;
    let height = (rect1.origin.y + rect1.size.height).min(rect2.origin.y + rect2.size.height) - y;
    if width < 0.0 || height < 0.0 {
        return CGRectNull;
    }
    assert!(height != 0.0 || width != 0.0); // TODO
    CGRect {
        origin: CGPoint { x, y },
        size: CGSize { width, height },
    }
}

fn CGRectGetMinX(_env: &mut Environment, rect: CGRect) -> CGFloat {
    rect.origin.x
}

fn CGRectGetMidX(_env: &mut Environment, rect: CGRect) -> CGFloat {
    rect.origin.x + rect.size.width / 2.0
}

fn CGRectGetMaxX(_env: &mut Environment, rect: CGRect) -> CGFloat {
    rect.origin.x + rect.size.width
}

fn CGRectGetMinY(_env: &mut Environment, rect: CGRect) -> CGFloat {
    rect.origin.y
}

fn CGRectGetMidY(_env: &mut Environment, rect: CGRect) -> CGFloat {
    rect.origin.y + rect.size.height / 2.0
}

fn CGRectGetMaxY(_env: &mut Environment, rect: CGRect) -> CGFloat {
    rect.origin.y + rect.size.height
}

fn CGRectGetHeight(_env: &mut Environment, rect: CGRect) -> CGFloat {
    rect.size.height
}

fn CGRectGetWidth(_env: &mut Environment, rect: CGRect) -> CGFloat {
    rect.size.width
}

fn CGRectMake(
    _env: &mut Environment,
    x: CGFloat,
    y: CGFloat,
    width: CGFloat,
    height: CGFloat,
) -> CGRect {
    CGRect {
        origin: CGPoint { x, y },
        size: CGSize { width, height },
    }
}

pub const CGRectNull: CGRect = CGRect {
    origin: CGPoint {
        x: f32::INFINITY,
        y: f32::INFINITY,
    },
    size: CGSizeZero,
};

fn CGRectIsNull(_env: &mut Environment, rect: CGRect) -> bool {
    rect == CGRectNull
}

fn CGRectIsEmpty(_env: &mut Environment, rect: CGRect) -> bool {
    // Standardization reverses negative extents without changing emptiness.
    rect == CGRectNull || rect.size.width == 0.0 || rect.size.height == 0.0
}

#[test]
fn phase28_empty_rectangle_includes_zero_axes_and_null() {
    let env = &mut Environment::new_fake_for_test_with_thread();
    assert!(CGRectIsEmpty(env, CGRectNull));
    for (width, height, empty) in [(0., 4., true), (-3., -0., true), (-3., 4., false), (2., 1., false)] {
        let rect = CGRect { origin: CGPoint { x: 1., y: -1. }, size: CGSize { width, height } };
        assert_eq!(CGRectIsEmpty(env, rect), empty);
    }
}

fn CGRectOffset(_env: &mut Environment, rect: CGRect, dx: CGFloat, dy: CGFloat) -> CGRect {
    assert!(rect != CGRectNull); // TODO
    CGRect {
        origin: CGPoint {
            x: rect.origin.x + dx,
            y: rect.origin.y + dy,
        },
        size: rect.size,
    }
}

fn CGRectDivide(
    env: &mut Environment,
    rect: CGRect,
    slice: crate::mem::MutPtr<CGRect>,
    remainder: crate::mem::MutPtr<CGRect>,
    amount: CGFloat,
    edge: u32,
) {
    let mut part = CGRectStandardize(env, rect);
    #[cfg(windows)]
    if env.options.display_trace && crate::phase1::automated() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static EVENTS: AtomicUsize = AtomicUsize::new(0);
        if EVENTS.fetch_add(1, Ordering::Relaxed) < 16 {
            echo!("divide32 lr={:#x} rect={rect:?} amount={amount} edge={edge}", env.cpu.regs()[14]);
        }
    }
    let mut rest = part;
    if part != CGRectNull {
        match edge {
            0 | 2 => {
                part.size.width = amount.max(0.0).min(part.size.width);
                rest.size.width -= part.size.width;
                if edge == 0 {
                    rest.origin.x += part.size.width;
                } else {
                    part.origin.x += rest.size.width;
                }
            }
            1 | 3 => {
                part.size.height = amount.max(0.0).min(part.size.height);
                rest.size.height -= part.size.height;
                if edge == 1 {
                    rest.origin.y += part.size.height;
                } else {
                    part.origin.y += rest.size.height;
                }
            }
            _ => panic!("invalid CGRectEdge {edge}"),
        }
    }
    if !slice.is_null() {
        env.mem.write(slice, part);
    }
    if !remainder.is_null() {
        env.mem.write(remainder, rest);
    }
}

#[test]
fn phase263_divide_all_edges_and_null() {
    let env = &mut Environment::new_fake_for_test_with_thread();
    let part = env.mem.alloc(16).cast();
    let rest = env.mem.alloc(16).cast();
    let r = CGRectMake(env, 4., 6., 8., 10.);
    for (edge, a, b) in [
        (0, (4.,6.,3.,10.), (7.,6.,5.,10.)),
        (1, (4.,6.,8.,3.), (4.,9.,8.,7.)),
        (2, (9.,6.,3.,10.), (4.,6.,5.,10.)),
        (3, (4.,13.,8.,3.), (4.,6.,8.,7.)),
    ] {
        CGRectDivide(env, r, part, rest, 3., edge);
        assert_eq!(env.mem.read(part), CGRectMake(env, a.0, a.1, a.2, a.3));
        assert_eq!(env.mem.read(rest), CGRectMake(env, b.0, b.1, b.2, b.3));
    }
    CGRectDivide(env, r, part, rest, 20., 2);
    assert_eq!(env.mem.read(part), r);
    assert!(env.mem.read(rest).size.width == 0.);
    CGRectDivide(env, CGRectNull, part, rest, 2., 1);
    assert_eq!(env.mem.read(part), CGRectNull);
    assert_eq!(env.mem.read(rest), CGRectNull);
    env.mem.free(part.cast());
    env.mem.free(rest.cast());
}

fn CGRectInset(env: &mut Environment, rect: CGRect, dx: CGFloat, dy: CGFloat) -> CGRect {
    if rect == CGRectNull { return CGRectNull; }
    let rect = CGRectStandardize(env, rect);
    let res = CGRect {
        origin: CGPoint {
            x: rect.origin.x + dx,
            y: rect.origin.y + dy,
        },
        size: CGSize {
            width: rect.size.width - 2.0 * dx,
            height: rect.size.height - 2.0 * dy,
        },
    };
    if res.size.width < 0.0 || res.size.height < 0.0 { CGRectNull } else { res }
}

#[test]
fn phase24_inset_standardizes_and_distinguishes_empty_from_null() {
    let env = &mut Environment::new_fake_for_test_with_thread();
    let r = CGRect { origin: CGPoint { x: 10.0, y: 0.0 }, size: CGSize { width: -10.0, height: 8.0 } };
    assert_eq!(CGRectInset(env, r, 6.0, 0.0), CGRectNull);
    assert_eq!(CGRectInset(env, r, 0.0, 5.0), CGRectNull);
    assert_eq!(CGRectInset(env, CGRectNull, -1.0, -1.0), CGRectNull);
    let a = CGRectInset(env, r, 5.0, -2.0);
    assert_eq!(a.origin, CGPoint { x: 5.0, y: -2.0 });
    assert_eq!(a.size, CGSize { width: 0.0, height: 12.0 });
}

// Preserve the covered area. Each negative extent shifts just its own
// axis to the opposite edge. Zero-sized axes and CGRectNull are unchanged.
fn CGRectStandardize(_env: &mut Environment, mut rect: CGRect) -> CGRect {
    if rect.size.width < 0.0 {
        rect.origin.x += rect.size.width;
        rect.size.width = -rect.size.width;
    }
    if rect.size.height < 0.0 {
        rect.origin.y += rect.size.height;
        rect.size.height = -rect.size.height;
    }
    rect
}

#[test]
fn integral_encloses_reversed_fractional_bounds() {
    let env = &mut Environment::new_fake_for_test_with_thread();
    let input = CGRect { origin: CGPoint { x: 9.25, y: 9.0 }, size: CGSize { width: -18.0, height: -18.0 } };
    let expected = CGRect { origin: CGPoint { x: -9.0, y: -9.0 }, size: CGSize { width: 19.0, height: 18.0 } };
    assert_eq!(CGRectIntegral(env, input), expected);
    assert_eq!(CGRectIntegral(env, expected), expected);
    assert_eq!(CGRectIntegral(env, CGRectNull), CGRectNull);
}

pub(super) fn CGRectIntegral(_env: &mut Environment, rect: CGRect) -> CGRect {
    if rect == CGRectNull {
        return rect;
    }
    let rect = CGRectStandardize(_env, rect);
    let new_x = rect.origin.x.floor();
    let new_y = rect.origin.y.floor();
    let new_width = (rect.origin.x + rect.size.width).ceil() - new_x;
    let new_height = (rect.origin.y + rect.size.height).ceil() - new_y;
    CGRect {
        origin: CGPoint { x: new_x, y: new_y },
        size: CGSize {
            width: new_width,
            height: new_height,
        },
    }
}

pub const FUNCTIONS: FunctionExports = &[
    export_c_func!(CGPointEqualToPoint(_, _)),
    export_c_func!(CGSizeEqualToSize(_, _)),
    export_c_func!(CGRectEqualToRect(_, _)),
    export_c_func!(CGRectContainsPoint(_, _)),
    export_c_func!(CGRectIsEmpty(_)),
    export_c_func!(CGRectContainsRect(_, _)),
    export_c_func!(CGRectIntersectsRect(_, _)),
    export_c_func!(CGRectIntersection(_, _)),
    export_c_func!(CGRectGetMinX(_)),
    export_c_func!(CGRectGetMidX(_)),
    export_c_func!(CGRectGetMaxX(_)),
    export_c_func!(CGRectGetMinY(_)),
    export_c_func!(CGRectGetMidY(_)),
    export_c_func!(CGRectGetMaxY(_)),
    export_c_func!(CGRectGetHeight(_)),
    export_c_func!(CGRectGetWidth(_)),
    export_c_func!(CGRectMake(_, _, _, _)),
    export_c_func!(CGRectIsNull(_)),
    export_c_func!(CGRectOffset(_, _, _)),
    export_c_func!(CGRectDivide(_, _, _, _, _)),
    export_c_func!(CGRectInset(_, _, _)),
    export_c_func!(CGRectStandardize(_)),
    export_c_func!(CGRectIntegral(_)),
];

pub const CONSTANTS: ConstantExports = &[
    (
        "_CGSizeZero",
        HostConstant::Custom(|env| env.mem.alloc_and_write(CGSizeZero).cast().cast_const()),
    ),
    (
        "_CGPointZero",
        HostConstant::Custom(|env| env.mem.alloc_and_write(CGPointZero).cast().cast_const()),
    ),
    (
        "_CGRectZero",
        HostConstant::Custom(|env| env.mem.alloc_and_write(CGRectZero).cast().cast_const()),
    ),
    (
        "_CGRectNull",
        HostConstant::Custom(|env| env.mem.alloc_and_write(CGRectNull).cast().cast_const()),
    ),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dev_245_contains_rect_is_inclusive_but_rejects_empty_and_null_rectangles() {
        let mut env = Environment::new_fake_for_test();
        let outer = CGRectMake(&mut env, 0.0, 0.0, 10.0, 10.0);
        assert!(CGRectContainsRect(&mut env, outer, outer));
        assert!(CGRectContainsRect(
            &mut env,
            outer,
            CGRectMake(&mut Environment::new_fake_for_test(), 2.0, 2.0, 3.0, 4.0)
        ));
        assert!(!CGRectContainsRect(&mut env, outer, CGRectZero));
        assert!(!CGRectContainsRect(&mut env, outer, CGRectNull));
    }
}
