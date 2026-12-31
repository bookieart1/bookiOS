/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! `CGPath`
use super::cg_affine_transform::CGAffineTransform;
use super::{CGPoint, CGRect};
use crate::dyld::{export_c_func, FunctionExports};
use crate::frameworks::core_foundation::{CFRelease, CFRetain, CFTypeRef};
use crate::mem::{ConstPtr, GuestUSize};
use crate::objc::{objc_classes, ClassExports, HostObject};
use crate::Environment;

// Note: on iOS SDK side this type is defined as a pointer to an opaque struct
pub type CGMutablePathRef = CFTypeRef;

#[derive(Clone)]
pub struct CGMutablePathHostObject {
    pub path_elements: Vec<CGPathElement>,
    // The renderer flattens curves. Preserve their original control points
    // for CGPathGetBoundingBox without inserting extra drawing commands.
    controls: Vec<CGPoint>,
}
impl HostObject for CGMutablePathHostObject {}

pub const CLASSES: ClassExports = objc_classes! {

(env, this, _cmd);

@implementation _touchHLE_CGMutablePath: NSObject
@end

};

pub type CGPathElementType = i32;
pub const kCGPathElementMoveToPoint: CGPathElementType = 0;
pub const kCGPathElementAddLineToPoint: CGPathElementType = 1;
pub const kCGPathElementCloseSubpath: CGPathElementType = 4;

pub type CGLineCap = i32;
pub const kCGLineCapButt: CGLineCap = 0; // Default
pub const kCGLineCapRound: CGLineCap = 1;
pub const kCGLineCapSquare: CGLineCap = 2;

pub type CGLineJoin = i32;
pub const kCGLineJoinMiter: CGLineJoin = 0; // Default
pub const kCGLineJoinRound: CGLineJoin = 1;
pub const kCGLineJoinBevel: CGLineJoin = 2;

#[derive(Clone)]
pub struct CGPathElement {
    pub points: Vec<CGPoint>,
    pub r#type: CGPathElementType,
}

pub fn CGPathCreateMutable(env: &mut Environment) -> CGMutablePathRef {
    let path_elements: Vec<CGPathElement> = Vec::new();
    let host_obj = Box::new(CGMutablePathHostObject { path_elements, controls: Vec::new() });
    let class = env
        .objc
        .get_known_class("_touchHLE_CGMutablePath", &mut env.mem);
    env.objc.alloc_object(class, host_obj, &mut env.mem)
}

fn CGPathCreateCopy(env: &mut Environment, source: CGMutablePathRef) -> CGMutablePathRef {
    let copy = env.objc.borrow::<CGMutablePathHostObject>(source).clone();
    let path = CGPathCreateMutable(env);
    *env.objc.borrow_mut::<CGMutablePathHostObject>(path) = copy;
    path
}

pub fn CGPathAddPath(
    env: &mut Environment, path: CGMutablePathRef,
    m: ConstPtr<CGAffineTransform>, source: CGMutablePathRef,
) {
    // Snapshot first, including when the path is appended to itself.
    let mut copy = env.objc.borrow::<CGMutablePathHostObject>(source).clone();
    if !m.is_null() {
        let transform = env.mem.read(m);
        let points = copy.path_elements.iter_mut().flat_map(|e| e.points.iter_mut());
        for point in points.chain(&mut copy.controls) {
            *point = transform.apply_to_point(*point);
        }
    }
    let target = env.objc.borrow_mut::<CGMutablePathHostObject>(path);
    target.path_elements.extend(copy.path_elements);
    target.controls.extend(copy.controls);
}

fn CGPathAddRoundedRect(
    env: &mut Environment,
    path: CGMutablePathRef,
    m: ConstPtr<CGAffineTransform>,
    rect: CGRect,
    corner_width: f32,
    corner_height: f32,
) {
    let CGPoint { x, y } = rect.origin;
    let super::CGSize { width, height } = rect.size;
    let (l, r) = (x.min(x + width), x.max(x + width));
    let (b, t) = (y.min(y + height), y.max(y + height));
    let rx = corner_width.max(0.0).min((r - l) * 0.5);
    let ry = corner_height.max(0.0).min((t - b) * 0.5);
    // Clockwise in user space. Cubic quarter-ellipse handles are
    // 4/3 * tan(pi/8) radii from the tangent points.
    let dx = rx * 0.552_284_8;
    let dy = ry * 0.552_284_8;
    CGPathMoveToPoint(env, path, m, l, b + ry);
    for (sx, sy, ax, ay, bx, by, ex, ey) in [
        (l, t-ry, l, t-ry+dy, l+rx-dx, t, l+rx, t),
        (r-rx, t, r-rx+dx, t, r, t-ry+dy, r, t-ry),
        (r, b+ry, r, b+ry-dy, r-rx+dx, b, r-rx, b),
        (l+rx, b, l+rx-dx, b, l, b+ry-dy, l, b+ry),
    ] {
        CGPathAddLineToPoint(env, path, m, sx, sy);
        if rx > 0.0 && ry > 0.0 {
            CGPathAddCurveToPoint(env, path, m, ax, ay, bx, by, ex, ey);
        } else {
            CGPathAddLineToPoint(env, path, m, ex, ey);
        }
    }
    CGPathCloseSubpath(env, path);
}

fn CGPathAddRect(
    env: &mut Environment, path: CGMutablePathRef,
    m: ConstPtr<CGAffineTransform>, rect: CGRect,
) {
    let CGPoint { x, y } = rect.origin;
    let super::CGSize { width, height } = rect.size;
    CGPathMoveToPoint(env, path, m, x, y);
    CGPathAddLineToPoint(env, path, m, x + width, y);
    CGPathAddLineToPoint(env, path, m, x + width, y + height);
    CGPathAddLineToPoint(env, path, m, x, y + height);
    CGPathCloseSubpath(env, path);
}

pub fn CGPathRetain(env: &mut Environment, path: CGMutablePathRef) -> CGMutablePathRef {
    if !path.is_null() {
        CFRetain(env, path)
    } else {
        path
    }
}
pub fn CGPathRelease(env: &mut Environment, path: CGMutablePathRef) {
    if !path.is_null() {
        CFRelease(env, path);
    }
}

/// Apply the optional transform that CGPath's adding functions take.
fn transformed(env: &Environment, m: ConstPtr<CGAffineTransform>, point: CGPoint) -> CGPoint {
    if m.is_null() {
        point
    } else {
        env.mem.read(m).apply_to_point(point)
    }
}

fn add_element(
    env: &mut Environment,
    path: CGMutablePathRef,
    type_: CGPathElementType,
    point: CGPoint,
) {
    env.objc
        .borrow_mut::<CGMutablePathHostObject>(path)
        .path_elements
        .push(CGPathElement {
            points: vec![point],
            r#type: type_,
        });
}

pub fn CGPathMoveToPoint(
    env: &mut Environment,
    path: CGMutablePathRef,
    m: ConstPtr<CGAffineTransform>,
    x: f32,
    y: f32,
) {
    let point = transformed(env, m, CGPoint { x, y });
    add_element(env, path, kCGPathElementMoveToPoint, point);
}

pub fn CGPathAddLineToPoint(
    env: &mut Environment,
    path: CGMutablePathRef,
    m: ConstPtr<CGAffineTransform>,
    x: f32,
    y: f32,
) {
    let point = transformed(env, m, CGPoint { x, y });
    add_element(env, path, kCGPathElementAddLineToPoint, point);
}

// Match the path renderer's flattened representation. Construct in
// user space before applying the optional affine transform to each vertex.
pub fn CGPathAddArc(
    env: &mut Environment, path: CGMutablePathRef, m: ConstPtr<CGAffineTransform>,
    x: f32, y: f32, radius: f32, start: f32, end: f32, clockwise: bool,
) {
    use std::f32::consts::TAU;
    let delta = end - start;
    if radius <= 0.0 || ![x,y,radius,start,end,delta].iter().all(|v| v.is_finite()) {
        return;
    }
    let sign = if clockwise { -1.0 } else { 1.0 };
    let sweep = if delta.abs() >= TAU { sign * TAU }
                else { sign * (sign * delta).rem_euclid(TAU) };
    let point = |angle: f32| CGPoint {
        x: x + radius * angle.cos(), y: y + radius * angle.sin()
    };
    let first = transformed(env, m, point(start));
    let current = current_and_subpath_start(
        &env.objc.borrow::<CGMutablePathHostObject>(path).path_elements).0;
    if current != Some(first) {
        add_element(env, path, if current.is_none() { kCGPathElementMoveToPoint }
                              else { kCGPathElementAddLineToPoint }, first);
    }
    let count = (sweep.abs() * 64.0 / TAU).ceil() as usize;
    for i in 1..=count {
        let v = if i == count && sweep.abs() == TAU { first } else {
            transformed(env, m, point(start + sweep * (i as f32 / count as f32)))
        };
        add_element(env, path, kCGPathElementAddLineToPoint, v);
    }
}

pub fn CGPathAddEllipseInRect(
    env: &mut Environment,
    path: CGMutablePathRef,
    m: ConstPtr<CGAffineTransform>,
    rect: CGRect,
) {
    if !rect.origin.x.is_finite()
        || !rect.origin.y.is_finite()
        || !rect.size.width.is_finite()
        || !rect.size.height.is_finite()
        || rect.size.width <= 0.0
        || rect.size.height <= 0.0
    {
        return;
    }
    const SEGMENTS: usize = 32;
    let center_x = rect.origin.x + rect.size.width / 2.0;
    let center_y = rect.origin.y + rect.size.height / 2.0;
    let radius_x = rect.size.width / 2.0;
    let radius_y = rect.size.height / 2.0;
    for step in 0..SEGMENTS {
        let angle = std::f32::consts::TAU * step as f32 / SEGMENTS as f32;
        let x = center_x + radius_x * angle.cos();
        let y = center_y + radius_y * angle.sin();
        if step == 0 {
            CGPathMoveToPoint(env, path, m, x, y);
        } else {
            CGPathAddLineToPoint(env, path, m, x, y);
        }
    }
    CGPathCloseSubpath(env, path);
}

/// Add a cubic Bézier curve. The current renderer consumes flattened moves and
/// lines, so retain the curve's shape as a bounded 16-segment polyline rather
/// than introducing an element type that existing consumers cannot render.
pub fn CGPathAddCurveToPoint(
    env: &mut Environment,
    path: CGMutablePathRef,
    m: ConstPtr<CGAffineTransform>,
    cp1x: f32,
    cp1y: f32,
    cp2x: f32,
    cp2y: f32,
    x: f32,
    y: f32,
) {
    let control1 = transformed(env, m, CGPoint { x: cp1x, y: cp1y });
    let control2 = transformed(env, m, CGPoint { x: cp2x, y: cp2y });
    let end = transformed(env, m, CGPoint { x, y });
    let current = current_and_subpath_start(
        &env.objc
            .borrow::<CGMutablePathHostObject>(path)
            .path_elements,
    )
    .0;
    let Some(start) = current else {
        CGPathMoveToPoint(env, path, ConstPtr::null(), end.x, end.y);
        return;
    };

    env.objc.borrow_mut::<CGMutablePathHostObject>(path)
        .controls.extend([control1, control2]);
    const SEGMENTS: usize = 16;
    for segment in 1..=SEGMENTS {
        let t = segment as f32 / SEGMENTS as f32;
        let one_minus_t = 1.0 - t;
        let point = CGPoint {
            x: one_minus_t.powi(3) * start.x
                + 3.0 * one_minus_t.powi(2) * t * control1.x
                + 3.0 * one_minus_t * t.powi(2) * control2.x
                + t.powi(3) * end.x,
            y: one_minus_t.powi(3) * start.y
                + 3.0 * one_minus_t.powi(2) * t * control1.y
                + 3.0 * one_minus_t * t.powi(2) * control2.y
                + t.powi(3) * end.y,
        };
        add_element(env, path, kCGPathElementAddLineToPoint, point);
    }
}

pub fn CGPathAddQuadCurveToPoint(
    env: &mut Environment, path: CGMutablePathRef, m: ConstPtr<CGAffineTransform>,
    cx: f32, cy: f32, x: f32, y: f32,
) {
    let control = transformed(env, m, CGPoint { x: cx, y: cy });
    let end = transformed(env, m, CGPoint { x, y });
    let host = env.objc.borrow_mut::<CGMutablePathHostObject>(path);
    let Some(start) = current_and_subpath_start(&host.path_elements).0 else {
        add_element(env, path, kCGPathElementMoveToPoint, end);
        return;
    };
    host.controls.push(control);
    for i in 1..=16 {
        let t = i as f32 / 16.0;
        let u = 1.0 - t;
        let point = CGPoint {
            x: u*u*start.x + 2.0*u*t*control.x + t*t*end.x,
            y: u*u*start.y + 2.0*u*t*control.y + t*t*end.y,
        };
        add_element(env, path, kCGPathElementAddLineToPoint, point);
    }
}

fn CGPathContainsPoint(
    env: &mut Environment,
    path: CGMutablePathRef,
    m: ConstPtr<CGAffineTransform>,
    point: CGPoint,
    even_odd: bool,
) -> bool {
    // Optional hit regions can be absent. Keep invalid non-null handles
    // distinguishable from an absent or empty region.
    if path.is_null() {
        return false;
    }
    let transform = if m.is_null() {
        super::cg_affine_transform::CGAffineTransformIdentity
    } else {
        env.mem.read(m)
    };
    let elements = &env.objc.borrow::<CGMutablePathHostObject>(path).path_elements;
    super::cg_context::clip_path_from_elements(elements, transform)
        .is_some_and(|path| path.contains_rule(point, even_odd))
}

pub fn CGPathGetBoundingBox(env: &mut Environment, path: CGMutablePathRef) -> CGRect {
    let host = env.objc.borrow::<CGMutablePathHostObject>(path);
    let mut points = host.path_elements.iter().flat_map(|e| e.points.iter())
        .chain(&host.controls)
        .filter(|p| p.x.is_finite() && p.y.is_finite());
    let Some(&first) = points.next() else {
        return super::cg_geometry::CGRectNull;
    };
    let (mut min, mut max) = (first, first);
    for point in points {
        min.x = min.x.min(point.x);
        min.y = min.y.min(point.y);
        max.x = max.x.max(point.x);
        max.y = max.y.max(point.y);
    }
    CGRect {
        origin: min,
        size: super::CGSize { width: max.x - min.x, height: max.y - min.y },
    }
}

fn current_and_subpath_start(
    path_elements: &[CGPathElement],
) -> (Option<CGPoint>, Option<CGPoint>) {
    let mut current = None;
    let mut subpath_start = None;
    for element in path_elements {
        match element.r#type {
            kCGPathElementMoveToPoint => {
                current = element.points.first().copied();
                subpath_start = current;
            }
            kCGPathElementAddLineToPoint => current = element.points.first().copied(),
            kCGPathElementCloseSubpath => current = subpath_start,
            _ => unreachable!(),
        }
    }
    (current, subpath_start)
}

/// Close the current subpath. As in Core Graphics, the close element itself
/// contains no points; consumers use the latest move-to point to materialize
/// the closing segment.
pub fn CGPathCloseSubpath(env: &mut Environment, path: CGMutablePathRef) {
    let can_close = {
        let host_object = env.objc.borrow::<CGMutablePathHostObject>(path);
        !host_object
            .path_elements
            .last()
            .is_some_and(|element| element.r#type == kCGPathElementCloseSubpath)
            && current_and_subpath_start(&host_object.path_elements)
                .1
                .is_some()
    };

    if can_close {
        env.objc
            .borrow_mut::<CGMutablePathHostObject>(path)
            .path_elements
            .push(CGPathElement {
                points: Vec::new(),
                r#type: kCGPathElementCloseSubpath,
            });
    }
}

pub fn CGPathGetCurrentPoint(env: &mut Environment, path: CGMutablePathRef) -> CGPoint {
    current_and_subpath_start(
        &env.objc
            .borrow::<CGMutablePathHostObject>(path)
            .path_elements,
    )
    .0
    .unwrap_or_default()
}

/// Add a line followed by the circular arc tangent to the lines from the
/// current point to `point1` and from `point1` to `point2`.
///
/// The path renderer currently consumes moves and lines, so the arc is stored
/// as a short polyline. This preserves it for drawing and path animations
/// without introducing a curve element that existing consumers cannot read.
pub fn CGPathAddArcToPoint(
    env: &mut Environment,
    path: CGMutablePathRef,
    m: ConstPtr<CGAffineTransform>,
    x1: f32,
    y1: f32,
    x2: f32,
    y2: f32,
    radius: f32,
) {
    let point1 = transformed(env, m, CGPoint { x: x1, y: y1 });
    let point2 = transformed(env, m, CGPoint { x: x2, y: y2 });
    let current = current_and_subpath_start(
        &env.objc
            .borrow::<CGMutablePathHostObject>(path)
            .path_elements,
    )
    .0;

    let Some(current) = current else {
        add_element(env, path, kCGPathElementMoveToPoint, point1);
        return;
    };

    // Work in the path's stored coordinate space. This is exact for the
    // overwhelmingly common null transform. For an affine transform, scale
    // the radius by the mean transformed basis-vector length.
    let radius = if m.is_null() {
        radius
    } else {
        let transform = env.mem.read(m);
        let x_scale = transform.a.hypot(transform.b);
        let y_scale = transform.c.hypot(transform.d);
        radius * (x_scale + y_scale) * 0.5
    };

    for point in arc_to_points(current, point1, point2, radius) {
        add_element(env, path, kCGPathElementAddLineToPoint, point);
    }
}

fn arc_to_points(current: CGPoint, point1: CGPoint, point2: CGPoint, radius: f32) -> Vec<CGPoint> {
    const EPSILON: f32 = 1.0e-6;

    let from_corner = CGPoint {
        x: current.x - point1.x,
        y: current.y - point1.y,
    };
    let to_next = CGPoint {
        x: point2.x - point1.x,
        y: point2.y - point1.y,
    };
    let from_len = from_corner.x.hypot(from_corner.y);
    let to_len = to_next.x.hypot(to_next.y);
    if radius <= 0.0 || from_len <= EPSILON || to_len <= EPSILON {
        return vec![point1];
    }

    let from = CGPoint {
        x: from_corner.x / from_len,
        y: from_corner.y / from_len,
    };
    let to = CGPoint {
        x: to_next.x / to_len,
        y: to_next.y / to_len,
    };
    let dot = (from.x * to.x + from.y * to.y).clamp(-1.0, 1.0);
    let angle = dot.acos();
    let half_angle = angle * 0.5;
    let sin_half = half_angle.sin();
    let tan_half = half_angle.tan();
    let cross = from.x * to.y - from.y * to.x;
    if sin_half.abs() <= EPSILON || tan_half.abs() <= EPSILON || cross.abs() <= EPSILON {
        return vec![point1];
    }

    let tangent_distance = radius / tan_half;
    let tangent1 = CGPoint {
        x: point1.x + from.x * tangent_distance,
        y: point1.y + from.y * tangent_distance,
    };
    let tangent2 = CGPoint {
        x: point1.x + to.x * tangent_distance,
        y: point1.y + to.y * tangent_distance,
    };
    let bisector_scale = (2.0 + 2.0 * dot).sqrt();
    if bisector_scale <= EPSILON {
        return vec![point1];
    }
    let bisector = CGPoint {
        x: (from.x + to.x) / bisector_scale,
        y: (from.y + to.y) / bisector_scale,
    };
    let center_distance = radius / sin_half;
    let center = CGPoint {
        x: point1.x + bisector.x * center_distance,
        y: point1.y + bisector.y * center_distance,
    };

    let start_angle = (tangent1.y - center.y).atan2(tangent1.x - center.x);
    let end_angle = (tangent2.y - center.y).atan2(tangent2.x - center.x);
    let mut sweep = end_angle - start_angle;
    if cross < 0.0 {
        while sweep < 0.0 {
            sweep += std::f32::consts::TAU;
        }
    } else {
        while sweep > 0.0 {
            sweep -= std::f32::consts::TAU;
        }
    }

    let segment_count = (sweep.abs() / (std::f32::consts::PI / 16.0))
        .ceil()
        .max(1.0) as usize;
    let mut points = Vec::with_capacity(segment_count + 1);
    points.push(tangent1);
    for i in 1..=segment_count {
        let angle = start_angle + sweep * i as f32 / segment_count as f32;
        points.push(CGPoint {
            x: center.x + radius * angle.cos(),
            y: center.y + radius * angle.sin(),
        });
    }
    *points.last_mut().unwrap() = tangent2;
    points
}

/// Like Apple's: a move to the first point, then lines to the others.
pub fn CGPathAddLines(
    env: &mut Environment,
    path: CGMutablePathRef,
    m: ConstPtr<CGAffineTransform>,
    points: ConstPtr<CGPoint>,
    count: GuestUSize,
) {
    for i in 0..count {
        let point = transformed(env, m, env.mem.read(points + i));
        let type_ = if i == 0 {
            kCGPathElementMoveToPoint
        } else {
            kCGPathElementAddLineToPoint
        };
        add_element(env, path, type_, point);
    }
}

/// The points of a flattened path made of moves, lines and closed subpaths,
/// for keyframe animations. A close operation contributes the subpath's first
/// point so interpolation follows the closing segment.
pub fn path_points(env: &Environment, path: CGMutablePathRef) -> Vec<CGPoint> {
    let host_obj = env.objc.borrow::<CGMutablePathHostObject>(path);
    let mut points = Vec::new();
    let mut subpath_start = None;
    for element in &host_obj.path_elements {
        match element.r#type {
            kCGPathElementMoveToPoint => {
                subpath_start = element.points.first().copied();
                points.extend(subpath_start);
            }
            kCGPathElementAddLineToPoint => points.extend(element.points.first().copied()),
            kCGPathElementCloseSubpath => points.extend(subpath_start),
            _ => unreachable!(),
        }
    }
    points
}

pub const FUNCTIONS: FunctionExports = &[
    export_c_func!(CGPathCreateMutable()),
    export_c_func!(CGPathCreateCopy(_)),
    export_c_func!(CGPathAddRoundedRect(_, _, _, _, _)),
    export_c_func!(CGPathAddRect(_, _, _)),
    export_c_func!(CGPathAddPath(_, _, _)),
    export_c_func!(CGPathRetain(_)),
    export_c_func!(CGPathRelease(_)),
    export_c_func!(CGPathMoveToPoint(_, _, _, _)),
    export_c_func!(CGPathAddLineToPoint(_, _, _, _)),
    export_c_func!(CGPathAddEllipseInRect(_, _, _)),
    export_c_func!(CGPathAddCurveToPoint(_, _, _, _, _, _, _, _)),
    export_c_func!(CGPathCloseSubpath(_)),
    export_c_func!(CGPathGetCurrentPoint(_)),
    export_c_func!(CGPathGetBoundingBox(_)),
    export_c_func!(CGPathContainsPoint(_, _, _, _)),
    export_c_func!(CGPathAddQuadCurveToPoint(_, _, _, _, _, _)),
    export_c_func!(CGPathAddArc(_, _, _, _, _, _, _, _)),
    export_c_func!(CGPathAddArcToPoint(_, _, _, _, _, _, _)),
    export_c_func!(CGPathAddLines(_, _, _, _)),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phase28_rounded_rect_clamps_corners_before_transformation() {
        use super::super::CGSize;
        let env = &mut Environment::new_fake_for_test_with_thread();
        let path = CGPathCreateMutable(env);
        let rect = CGRect {
            origin: CGPoint { x: 0., y: 0. },
            size: CGSize { width: 12., height: 8. },
        };
        let rot = env.mem.alloc_and_write(CGAffineTransform {
            a: 0., b: 1., c: -1., d: 0., tx: 8., ty: 0.,
        });
        CGPathAddRoundedRect(env, path, rot.cast_const(), rect, 3., 20.);
        env.mem.free(rot.cast());
        let m = ConstPtr::null();
        assert_eq!(CGPathGetBoundingBox(env, path), CGRect {
            size: CGSize { width: 8., height: 12. }, ..rect
        });
        assert_eq!(CGPathGetCurrentPoint(env, path), CGPoint { x: 4., y: 0. });
        assert!(CGPathContainsPoint(env, path, m, CGPoint { x: 4., y: 6. }, false));
        for x in [0.1, 7.9] {
            for y in [0.1, 11.9] {
                assert!(!CGPathContainsPoint(env, path, m, CGPoint { x, y }, true));
            }
        }
        CGPathRelease(env, path);
    }

    #[test]
    fn phase28_path_hit_testing_matches_transformed_fill_rules() {
        use super::super::CGSize;
        let env = &mut Environment::new_fake_for_test_with_thread();
        let path = CGPathCreateMutable(env);
        let inside = CGPoint { x: 3.0, y: 3.0 };
        let m = ConstPtr::null();
        for even_odd in [false, true] {
            assert!(!CGPathContainsPoint(env, CGMutablePathRef::null(), m, inside, even_odd));
        }
        assert!(!CGPathContainsPoint(env, path, m, inside, false));
        for inset in [0.0, 2.0] {
            let side = 10.0 - 2.0 * inset;
            CGPathAddRect(env, path, m, CGRect {
                origin: CGPoint { x: inset, y: inset },
                size: CGSize { width: side, height: side },
            });
        }
        assert!(CGPathContainsPoint(env, path, m, inside, false));
        assert!(!CGPathContainsPoint(env, path, m, inside, true));
        let shift = env.mem.alloc_and_write(CGAffineTransform {
            tx: 20.0, ..super::super::cg_affine_transform::CGAffineTransformIdentity
        });
        let shifted = CGPoint { x: 21.0, y: 3.0 };
        assert!(!CGPathContainsPoint(env, path, shift.cast_const(), inside, false));
        assert!(CGPathContainsPoint(env, path, shift.cast_const(), shifted, true));
        assert!(!CGPathContainsPoint(env, path, m, shifted, false));
        env.mem.free(shift.cast());
        CGPathRelease(env, path);
    }

    #[test]
    fn phase28_path_copy_append_transform_and_self_append() {
        use super::super::CGSize;
        let env = &mut Environment::new_fake_for_test_with_thread();
        let src = CGPathCreateMutable(env);
        let rect = CGRect {
            origin: CGPoint { x: 2.0, y: 3.0 },
            size: CGSize { width: 4.0, height: 5.0 },
        };
        CGPathAddRect(env, src, ConstPtr::null(), rect);
        let copy = CGPathCreateCopy(env, src);
        CGPathMoveToPoint(env, src, ConstPtr::null(), 100.0, 100.0);
        CGPathRelease(env, src);
        assert_eq!(CGPathGetBoundingBox(env, copy), rect);
        let dest = CGPathCreateMutable(env);
        let matrix = env.mem.alloc_and_write(CGAffineTransform {
            a: 0.0, b: 1.0, c: -1.0, d: 0.0, tx: 12.0, ty: -1.0,
        });
        CGPathAddPath(env, dest, matrix.cast_const(), copy);
        CGPathRelease(env, copy);
        env.mem.free(matrix.cast());
        let expected = CGRect {
            origin: CGPoint { x: 4.0, y: 1.0 },
            size: CGSize { width: 5.0, height: 4.0 },
        };
        assert_eq!(CGPathGetBoundingBox(env, dest), expected);
        assert_eq!(CGPathGetCurrentPoint(env, dest), CGPoint { x: 9.0, y: 1.0 });
        CGPathAddPath(env, dest, ConstPtr::null(), dest);
        assert_eq!(path_points(env, dest).len(), 10);
        assert_eq!(CGPathGetBoundingBox(env, dest), expected);
        CGPathRelease(env, dest);
    }

    #[test]
    fn phase28_path_bounds_keep_controls_out_of_rendered_polyline() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let path = CGPathCreateMutable(env);
        assert_eq!(CGPathGetBoundingBox(env, path), super::super::cg_geometry::CGRectNull);
        let m = ConstPtr::null();
        CGPathMoveToPoint(env, path, m, 0.0, 0.0);
        CGPathAddQuadCurveToPoint(env, path, m, 4.0, -16.0, 8.0, 0.0);
        let points = path_points(env, path);
        assert_eq!(points[8], CGPoint { x: 4.0, y: -8.0 });
        assert_eq!(points.len(), 17);
        CGPathAddCurveToPoint(env, path, m, 12.0, 32.0, -2.0, 12.0, 10.0, 0.0);
        CGPathCloseSubpath(env, path);
        let bounds = CGPathGetBoundingBox(env, path);
        assert_eq!(bounds, CGRect {
            origin: CGPoint { x: -2.0, y: -16.0 },
            size: super::super::CGSize { width: 14.0, height: 48.0 },
        });
        assert_eq!(CGPathGetCurrentPoint(env, path), CGPoint::default());
        CGPathRelease(env, path);
    }

    #[test]
    fn quarter_circle_arc_is_tangent_to_both_lines() {
        let points = arc_to_points(
            CGPoint { x: 0.0, y: 0.0 },
            CGPoint { x: 1.0, y: 0.0 },
            CGPoint { x: 1.0, y: 1.0 },
            0.25,
        );
        let first = points.first().unwrap();
        let last = points.last().unwrap();
        assert!((first.x - 0.75).abs() < 1.0e-5);
        assert!(first.y.abs() < 1.0e-5);
        assert!((last.x - 1.0).abs() < 1.0e-5);
        assert!((last.y - 0.25).abs() < 1.0e-5);
        assert!(points.len() > 2);
    }

    #[test]
    fn degenerate_arc_falls_back_to_the_corner() {
        assert_eq!(
            arc_to_points(
                CGPoint { x: 0.0, y: 0.0 },
                CGPoint { x: 1.0, y: 0.0 },
                CGPoint { x: 2.0, y: 0.0 },
                1.0,
            ),
            vec![CGPoint { x: 1.0, y: 0.0 }]
        );
    }

    #[test]
    fn close_element_has_no_points_and_restores_subpath_start() {
        assert_eq!(kCGPathElementCloseSubpath, 4);
        let elements = vec![
            CGPathElement {
                points: vec![CGPoint { x: 2.0, y: 3.0 }],
                r#type: kCGPathElementMoveToPoint,
            },
            CGPathElement {
                points: vec![CGPoint { x: 5.0, y: 7.0 }],
                r#type: kCGPathElementAddLineToPoint,
            },
            CGPathElement {
                points: Vec::new(),
                r#type: kCGPathElementCloseSubpath,
            },
        ];
        assert_eq!(
            current_and_subpath_start(&elements),
            (
                Some(CGPoint { x: 2.0, y: 3.0 }),
                Some(CGPoint { x: 2.0, y: 3.0 })
            )
        );
    }

    #[test]
    fn phase28_arc_direction_connection_and_full_circle() {
        use std::f32::consts::{FRAC_PI_2,TAU};
        let mut e = Environment::new_fake_for_test_with_thread();
        for (cw, end) in [(false, FRAC_PI_2), (true, -FRAC_PI_2)] {
            let p = CGPathCreateMutable(&mut e);
            CGPathAddArc(&mut e,p,ConstPtr::null(),5.,3.,2.,0.,end,cw);
            let result = CGPathGetCurrentPoint(&mut e,p);
            assert!((result.x-5.).abs()<0.001);
            assert!((result.y-if cw {1.} else {5.}).abs()<0.001);
            let n=e.objc.borrow::<CGMutablePathHostObject>(p).path_elements.len();
            assert_eq!(n,17);
            CGPathAddArc(&mut e,p,ConstPtr::null(),1.,2.,4.,0.,TAU,cw);
            assert_eq!(CGPathGetCurrentPoint(&mut e,p),CGPoint{x:5.,y:2.});
            assert_eq!(e.objc.borrow::<CGMutablePathHostObject>(p).path_elements.len(),n+65);
            CGPathRelease(&mut e,p);
        }
    }

    #[test]
    fn current_point_tracks_moves_lines_and_closed_subpaths() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let path = CGPathCreateMutable(&mut env);
        assert_eq!(CGPathGetCurrentPoint(&mut env, path), CGPoint::default());
        CGPathMoveToPoint(&mut env, path, ConstPtr::null(), 2.0, 3.0);
        assert_eq!(
            CGPathGetCurrentPoint(&mut env, path),
            CGPoint { x: 2.0, y: 3.0 }
        );
        CGPathAddLineToPoint(&mut env, path, ConstPtr::null(), 5.0, 7.0);
        assert_eq!(
            CGPathGetCurrentPoint(&mut env, path),
            CGPoint { x: 5.0, y: 7.0 }
        );
        CGPathCloseSubpath(&mut env, path);
        assert_eq!(
            CGPathGetCurrentPoint(&mut env, path),
            CGPoint { x: 2.0, y: 3.0 }
        );
        CGPathRelease(&mut env, path);
    }

    #[test]
    fn cubic_curve_is_bounded_and_reaches_its_endpoint() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let path = CGPathCreateMutable(&mut env);
        CGPathMoveToPoint(&mut env, path, ConstPtr::null(), 0.0, 0.0);
        CGPathAddCurveToPoint(
            &mut env,
            path,
            ConstPtr::null(),
            0.0,
            1.0,
            1.0,
            1.0,
            1.0,
            0.0,
        );
        let points = path_points(&env, path);
        assert_eq!(points.len(), 17);
        assert_eq!(points.last(), Some(&CGPoint { x: 1.0, y: 0.0 }));
        assert!((points[8].x - 0.5).abs() < 1.0e-5);
        assert!((points[8].y - 0.75).abs() < 1.0e-5);
        CGPathRelease(&mut env, path);
    }

    #[test]
    fn dev_245_ellipse_is_a_closed_bounded_polyline() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let path = CGPathCreateMutable(&mut env);
        CGPathAddEllipseInRect(
            &mut env,
            path,
            ConstPtr::null(),
            CGRect {
                origin: CGPoint { x: 2.0, y: 4.0 },
                size: super::super::CGSize {
                    width: 6.0,
                    height: 2.0,
                },
            },
        );
        let points = path_points(&env, path);
        assert_eq!(points.len(), 33);
        assert_eq!(points.first(), points.last());
        assert_eq!(points[0], CGPoint { x: 8.0, y: 5.0 });
        CGPathRelease(&mut env, path);
    }
}
