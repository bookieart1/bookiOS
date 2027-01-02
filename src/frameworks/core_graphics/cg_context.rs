/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! `CGContext.h`

use super::cg_affine_transform::{CGAffineTransform, CGAffineTransformIdentity};
use super::cg_bitmap_context::{
    CGBitmapContextDrawer, CGBitmapContextGetHeight,
};
use super::cg_color::CGColorRef;
use super::cg_color_space::{
    kCGColorSpaceModelMonochrome, kCGColorSpaceModelRGB, CGColorSpaceGetModel, CGColorSpaceRef,
};
use super::cg_font::{
    CGFontCreateWithFontName, CGFontHostObject, CGFontRef, CGFontRelease, CGFontRetain, CGGlyph,
};
use super::cg_gradient::{CGGradientHostObject, CGGradientRef};
use super::cg_image::CGImageRef;
use super::cg_path::{
    kCGLineCapButt, kCGLineCapRound, kCGLineCapSquare, kCGLineJoinBevel, kCGLineJoinMiter,
    kCGLineJoinRound, kCGPathElementAddLineToPoint, kCGPathElementCloseSubpath,
    kCGPathElementMoveToPoint, CGLineCap, CGLineJoin, CGMutablePathHostObject, CGMutablePathRef,
    CGPathCloseSubpath, CGPathCreateMutable, CGPathElement,
};
use super::{cg_bitmap_context, cg_color, CGFloat, CGPoint, CGRect, CGSize};
use crate::dyld::{export_c_func, FunctionExports};
use crate::frameworks::core_foundation::{CFRelease, CFRetain, CFTypeRef};
use crate::frameworks::foundation::ns_string::from_rust_string;
use crate::frameworks::uikit;
use crate::mem::{ConstPtr, ConstVoidPtr, GuestUSize};
use crate::objc::{objc_classes, release, ClassExports, HostObject};
use crate::Environment;
use encoding_rs::Encoding;

type CGInterpolationQuality = i32;
type CGColorRenderingIntent = i32;
const K_CG_RENDERING_INTENT_DEFAULT: CGColorRenderingIntent = 0;
const K_CG_RENDERING_INTENT_ABSOLUTE_COLORIMETRIC: CGColorRenderingIntent = 1;
const K_CG_RENDERING_INTENT_RELATIVE_COLORIMETRIC: CGColorRenderingIntent = 2;
const K_CG_RENDERING_INTENT_PERCEPTUAL: CGColorRenderingIntent = 3;
const K_CG_RENDERING_INTENT_SATURATION: CGColorRenderingIntent = 4;
type CGGradientDrawingOptions = u32;
const K_CG_GRADIENT_DRAWS_BEFORE_START_LOCATION: CGGradientDrawingOptions = 1;
const K_CG_GRADIENT_DRAWS_AFTER_END_LOCATION: CGGradientDrawingOptions = 2;

type CGTextDrawingMode = i32;
pub(super) const kCGTextFill: CGTextDrawingMode = 0;
const kCGTextStroke: CGTextDrawingMode = 1;
const kCGTextFillStroke: CGTextDrawingMode = 2;
const kCGTextInvisible: CGTextDrawingMode = 3;
const kCGTextFillClip: CGTextDrawingMode = 4;
const kCGTextStrokeClip: CGTextDrawingMode = 5;
const kCGTextFillStrokeClip: CGTextDrawingMode = 6;
const kCGTextClip: CGTextDrawingMode = 7;

type CGTextEncoding = i32;
const kCGEncodingFontSpecific: CGTextEncoding = 0;
const kCGEncodingMacRoman: CGTextEncoding = 1;

pub type CGBlendMode = i32;
pub const kCGBlendModeNormal: CGBlendMode = 0;
pub const kCGBlendModeMultiply: CGBlendMode = 1;
pub const kCGBlendModeScreen: CGBlendMode = 2;
pub const kCGBlendModeOverlay: CGBlendMode = 3;
pub const kCGBlendModeDarken: CGBlendMode = 4;
pub const kCGBlendModeLighten: CGBlendMode = 5;
pub const kCGBlendModeColorDodge: CGBlendMode = 6;
pub const kCGBlendModeColorBurn: CGBlendMode = 7;
pub const kCGBlendModeSoftLight: CGBlendMode = 8;
pub const kCGBlendModeHardLight: CGBlendMode = 9;
pub const kCGBlendModeDifference: CGBlendMode = 10;
pub const kCGBlendModeExclusion: CGBlendMode = 11;
pub const kCGBlendModeHue: CGBlendMode = 12;
pub const kCGBlendModeSaturation: CGBlendMode = 13;
pub const kCGBlendModeColor: CGBlendMode = 14;
pub const kCGBlendModeLuminosity: CGBlendMode = 15;
pub const kCGBlendModeClear: CGBlendMode = 16;
pub const kCGBlendModeCopy: CGBlendMode = 17;
pub const kCGBlendModeSourceIn: CGBlendMode = 18;
pub const kCGBlendModeSourceOut: CGBlendMode = 19;
pub const kCGBlendModeSourceAtop: CGBlendMode = 20;
pub const kCGBlendModeDestinationOver: CGBlendMode = 21;
pub const kCGBlendModeDestinationIn: CGBlendMode = 22;
pub const kCGBlendModeDestinationOut: CGBlendMode = 23;
pub const kCGBlendModeDestinationAtop: CGBlendMode = 24;
pub const kCGBlendModeXOR: CGBlendMode = 25;
pub const kCGBlendModePlusDarker: CGBlendMode = 26;
pub const kCGBlendModePlusLighter: CGBlendMode = 27;

// Helper function for logging blend modes
// It also allowes us to define blend mode conststs we are not using yet!
pub(super) fn blend_mode_name(mode: CGBlendMode) -> &'static str {
    match mode {
        kCGBlendModeNormal => "Normal",
        kCGBlendModeMultiply => "Multiply",
        kCGBlendModeScreen => "Screen",
        kCGBlendModeOverlay => "Overlay",
        kCGBlendModeDarken => "Darken",
        kCGBlendModeLighten => "Lighten",
        kCGBlendModeColorDodge => "ColorDodge",
        kCGBlendModeColorBurn => "ColorBurn",
        kCGBlendModeSoftLight => "SoftLight",
        kCGBlendModeHardLight => "HardLight",
        kCGBlendModeDifference => "Difference",
        kCGBlendModeExclusion => "Exclusion",
        kCGBlendModeHue => "Hue",
        kCGBlendModeSaturation => "Saturation",
        kCGBlendModeColor => "Color",
        kCGBlendModeLuminosity => "Luminosity",
        kCGBlendModeClear => "Clear",
        kCGBlendModeCopy => "Copy",
        kCGBlendModeSourceIn => "SourceIn",
        kCGBlendModeSourceOut => "SourceOut",
        kCGBlendModeSourceAtop => "SourceAtop",
        kCGBlendModeDestinationOver => "DestinationOver",
        kCGBlendModeDestinationIn => "DestinationIn",
        kCGBlendModeDestinationOut => "DestinationOut",
        kCGBlendModeDestinationAtop => "DestinationAtop",
        kCGBlendModeXOR => "XOR",
        kCGBlendModePlusDarker => "PlusDarker",
        kCGBlendModePlusLighter => "PlusLighter",
        _ => "Unknown",
    }
}

pub const CLASSES: ClassExports = objc_classes! {

(env, this, _cmd);

// CGContext seems to be a CFType-based type, but in our implementation those
// are just Objective-C types, so we need a class for it, but its name is not
// visible anywhere.
@implementation _touchHLE_CGContext: NSObject

- (())dealloc {
    let host_obj = env.objc.borrow::<CGContextHostObject>(this);
    let CGContextSubclass::CGBitmapContext(bitmap_data) = host_obj.subclass;
    if bitmap_data.data_is_owned {
        env.mem.free(bitmap_data.data);
    }
    let font = host_obj.font;
    let path = host_obj.path;
    let groups = std::mem::take(&mut env.objc.borrow_mut::<CGContextHostObject>(this).groups);
    for group in groups {
        if group.parent.data_is_owned {
            env.mem.free(group.parent.data);
        }
    }
    super::cg_path::CGPathRelease(env, path);
    CGFontRelease(env, font);

    env.objc.dealloc_object(this, &mut env.mem)
}

@end

};

/// One clipping operation, stored in device-space coordinates. Successive
/// operations are intersected by requiring a pixel to be inside every entry.
/// Each entry may contain several subpaths; their combined nonzero winding
/// number determines whether the pixel is inside that operation.
#[derive(Clone, Debug)]
pub(super) struct ClipPath {
    subpaths: Vec<Vec<CGPoint>>,
    bounds: CGRect,
    image: Option<ClipImage>,
    even_odd: bool,
}

#[derive(Clone, Debug)]
struct ClipImage {
    samples: std::rc::Rc<[u8]>,
    width: u32,
    height: u32,
    rect: CGRect,
    device_to_user: CGAffineTransform,
}

impl ClipPath {
    /// Freeze the transform at clip time. Nearest sampling agrees with
    /// draw_image. Successive alpha clips multiply their coverage.
    pub(super) fn coverage(&self, point: CGPoint) -> CGFloat {
        let Some(mask) = &self.image else {
            return if self.contains(point) { 1.0 } else { 0.0 };
        };
        let p = mask.device_to_user.apply_to_point(point);
        let u = (p.x - mask.rect.origin.x) / mask.rect.size.width;
        let v = (p.y - mask.rect.origin.y) / mask.rect.size.height;
        if !(0.0..1.0).contains(&u) || !(0.0..1.0).contains(&v) {
            return 0.0;
        }
        let x = ((u * mask.width as f32) as u32).min(mask.width - 1);
        let y = mask.height - 1 - ((v * mask.height as f32) as u32).min(mask.height - 1);
        mask.samples[y as usize * mask.width as usize + x as usize] as f32 / 255.0
    }

    fn from_subpaths(subpaths: Vec<Vec<CGPoint>>) -> Self {
        let mut points = subpaths.iter().flatten();
        let first = points.next().copied().unwrap_or_default();
        let (mut min_x, mut max_x) = (first.x, first.x);
        let (mut min_y, mut max_y) = (first.y, first.y);
        for point in points {
            min_x = min_x.min(point.x);
            max_x = max_x.max(point.x);
            min_y = min_y.min(point.y);
            max_y = max_y.max(point.y);
        }
        ClipPath {
            subpaths,
            image: None,
            even_odd: false,
            bounds: CGRect {
                origin: CGPoint { x: min_x, y: min_y },
                size: CGSize {
                    width: max_x - min_x,
                    height: max_y - min_y,
                },
            },
        }
    }

    /// Test the nonzero winding rule at a device-space point.
    pub(super) fn contains(&self, point: CGPoint) -> bool {
        self.contains_rule(point, self.even_odd)
    }

    pub(super) fn contains_rule(&self, point: CGPoint, even_odd: bool) -> bool {
        if self.subpaths.is_empty()
            || point.x < self.bounds.origin.x
            || point.y < self.bounds.origin.y
            || point.x > self.bounds.origin.x + self.bounds.size.width
            || point.y > self.bounds.origin.y + self.bounds.size.height
        {
            return false;
        }

        let mut winding = 0i32;
        for subpath in &self.subpaths {
            if subpath.len() < 3 {
                continue;
            }
            for (&start, &end) in subpath
                .iter()
                .zip(subpath.iter().cycle().skip(1))
                .take(subpath.len())
            {
                let side = (end.x - start.x) * (point.y - start.y)
                    - (point.x - start.x) * (end.y - start.y);
                if start.y <= point.y {
                    if end.y > point.y && side > 0.0 {
                        winding += 1;
                    }
                } else if end.y <= point.y && side < 0.0 {
                    winding -= 1;
                }
            }
        }
        if even_odd { winding % 2 != 0 } else { winding != 0 }
    }
}

pub(super) fn clip_path_from_elements(
    elements: &[CGPathElement],
    transform: CGAffineTransform,
) -> Option<ClipPath> {
    if elements.is_empty() {
        return None;
    }

    let mut subpaths = Vec::new();
    let mut current = Vec::new();
    for element in elements {
        match element.r#type {
            kCGPathElementMoveToPoint => {
                if !current.is_empty() {
                    subpaths.push(std::mem::take(&mut current));
                }
                if let Some(&point) = element.points.first() {
                    current.push(transform.apply_to_point(point));
                }
            }
            kCGPathElementAddLineToPoint => {
                if let Some(&point) = element.points.first() {
                    current.push(transform.apply_to_point(point));
                }
            }
            kCGPathElementCloseSubpath => {
                if !current.is_empty() {
                    subpaths.push(std::mem::take(&mut current));
                }
            }
            _ => unimplemented!("clipping this Core Graphics path element"),
        }
    }
    if !current.is_empty() {
        subpaths.push(current);
    }

    Some(ClipPath::from_subpaths(subpaths))
}

#[derive(Clone, Copy)]
pub(super) struct Shadow {
    pub offset: CGSize,
    pub blur: CGFloat,
    pub color: (CGFloat, CGFloat, CGFloat, CGFloat),
}

// TODO: keep more states saved once they are implemented
type ContextState = (
    (CGFloat, CGFloat, CGFloat, CGFloat), // RGB fill color
    CGAffineTransform,                    // transform
    CGFontRef,                            // font
    CGFloat,                              // font size
    CGBlendMode,                          // blend mode
    CGLineCap,                            // line cap
    CGLineJoin,                           // line join
    CGFloat,                              // miter limit
    CGColorRenderingIntent,               // rendering intent
    (CGFloat, CGFloat, CGFloat, CGFloat), // RGB stroke color
    Vec<ClipPath>,                        // clipping path intersections
    CGTextDrawingMode,                    // text drawing mode
    CGTextEncoding,                       // legacy byte-to-glyph encoding
    bool,                                 // should antialias
    Option<Shadow>,
    CGFloat,                              // line width
    CGFloat,                              // global opacity
    bool, // DeviceGray fill
    bool, // DeviceGray stroke
);

pub(super) struct CGContextHostObject {
    pub(super) fill_gray: bool,
    pub(super) stroke_gray: bool,
    pub(super) groups: Vec<cg_bitmap_context::TransparencyGroup>,
    pub(super) global_alpha: CGFloat,
    pub(super) shadow: Option<Shadow>,
    pub(super) subclass: CGContextSubclass,
    pub(super) rgb_fill_color: (CGFloat, CGFloat, CGFloat, CGFloat),
    pub(super) font: CGFontRef,
    pub(super) font_size: CGFloat,
    /// Current transform.
    pub(super) transform: CGAffineTransform,
    pub(super) blend_mode: CGBlendMode,
    /// Text transform.
    pub(super) text_transform: Option<CGAffineTransform>,
    /// Current text position in user-space coordinates. The text matrix and
    /// position are context attributes rather than saved graphics state.
    pub(super) text_position: CGPoint,
    pub(super) text_drawing_mode: CGTextDrawingMode,
    pub(super) text_encoding: CGTextEncoding,
    /// Line/Path data
    pub(super) line_cap: CGLineCap,
    pub(super) line_join: CGLineJoin,
    pub(super) miter_limit: CGFloat,
    pub(super) line_width: CGFloat,
    pub(super) rendering_intent: CGColorRenderingIntent,
    pub(super) state_stack: Vec<ContextState>,
    pub(super) rgb_stroke_color: (CGFloat, CGFloat, CGFloat, CGFloat),
    pub(super) path: CGMutablePathRef,
    pub(super) clip_paths: Vec<ClipPath>,
    pub(super) should_antialias: bool,
    pub(super) allows_antialiasing: bool,
}
impl HostObject for CGContextHostObject {}

pub(super) enum CGContextSubclass {
    CGBitmapContext(cg_bitmap_context::CGBitmapContextData),
}

pub type CGContextRef = CFTypeRef;

pub fn CGContextFlush(_env: &mut Environment, ctx: CGContextRef) {
    log!("TODO: CGContextFlush(ctx={:?})", ctx);
}

pub fn CGContextRelease(env: &mut Environment, c: CGContextRef) {
    if !c.is_null() {
        CFRelease(env, c);
    }
}
pub fn CGContextRetain(env: &mut Environment, c: CGContextRef) -> CGContextRef {
    if !c.is_null() {
        CFRetain(env, c)
    } else {
        c
    }
}

fn CGContextBeginPath(env: &mut Environment, context: CGContextRef) {
    let new_path = CGPathCreateMutable(env);
    let old_path = std::mem::replace(
        &mut env.objc.borrow_mut::<CGContextHostObject>(context).path,
        new_path,
    );
    if !old_path.is_null() {
        CFRelease(env, old_path);
    }
}

fn CGContextDrawLinearGradient(
    env: &mut Environment,
    context: CGContextRef,
    gradient: CGGradientRef,
    start: CGPoint,
    end: CGPoint,
    options: CGGradientDrawingOptions,
) {
    assert!(!gradient.is_null());
    let stops = env
        .objc
        .borrow::<CGGradientHostObject>(gradient)
        .stops
        .clone();
    if stops.is_empty() {
        return;
    }
    let dx = end.x - start.x;
    let dy = end.y - start.y;
    let length_squared = dx * dx + dy * dy;
    if length_squared == 0.0 {
        return;
    }
    let mut drawer = CGBitmapContextDrawer::new(&env.objc, &mut env.mem, context);
    drawer.paint(|drawer| {
        for y in 0..drawer.height() as i32 {
            for x in 0..drawer.width() as i32 {
                let point = drawer.user_point_at_pixel(x, y);
                let raw_t = ((point.x - start.x) * dx + (point.y - start.y) * dy) / length_squared;
                if (raw_t < 0.0 && options & K_CG_GRADIENT_DRAWS_BEFORE_START_LOCATION == 0)
                    || (raw_t > 1.0 && options & K_CG_GRADIENT_DRAWS_AFTER_END_LOCATION == 0)
                {
                    continue;
                }
                let t = raw_t.clamp(0.0, 1.0);
                let mut lower = stops[0];
                let mut upper = stops[stops.len() - 1];
                for pair in stops.windows(2) {
                    if t >= pair[0].0 && t <= pair[1].0 {
                        lower = pair[0];
                        upper = pair[1];
                        break;
                    }
                }
                let span = upper.0 - lower.0;
                let u = if span > 0.0 {
                    ((t - lower.0) / span).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let lerp = |a: CGFloat, b: CGFloat| a + (b - a) * u;
                let srgb = (
                    lerp(lower.1 .0, upper.1 .0),
                    lerp(lower.1 .1, upper.1 .1),
                    lerp(lower.1 .2, upper.1 .2),
                    lerp(lower.1 .3, upper.1 .3),
                );
                let color = drawer.linear_color(srgb);
                drawer.put_pixel((x, y), color, true);
            }
        }
    });

}

pub fn CGContextSelectFont(
    env: &mut Environment,
    ctx: CGContextRef,
    name_ptr: ConstVoidPtr, // const char * (guest)
    size: CGFloat,
    encoding: i32, // CGTextEncoding
) {
    assert!(matches!(
        encoding,
        kCGEncodingFontSpecific | kCGEncodingMacRoman
    ));
    if name_ptr.is_null() {
        return;
    }
    let name = env
        .mem
        .cstr_at_utf8(name_ptr.cast())
        .expect("CGContextSelectFont font name is not UTF-8")
        .to_owned();
    let name_string = from_rust_string(env, name.clone());
    let font = CGFontCreateWithFontName(env, name_string);
    release(env, name_string);
    if font.is_null() {
        log!("CGContextSelectFont: no font named {name:?}");
        return;
    }

    CGContextSetFont(env, ctx, font);
    CGContextSetFontSize(env, ctx, size);
    CGFontRelease(env, font);
    env.objc
        .borrow_mut::<CGContextHostObject>(ctx)
        .text_encoding = encoding;
}

fn CGContextSetBlendMode(env: &mut Environment, context: CGContextRef, blend_mode: CGBlendMode) {
    env.objc
        .borrow_mut::<CGContextHostObject>(context)
        .blend_mode = blend_mode;
}

// The bitmap stores RGBA, but each paint has its own component layout.
// Switching spaces resets that paint even for another space of the same model.
fn device_gray(env: &mut Environment, space: CGColorSpaceRef) -> bool {
    let model = CGColorSpaceGetModel(env, space);
    assert!(model == kCGColorSpaceModelMonochrome || model == kCGColorSpaceModelRGB);
    model == kCGColorSpaceModelMonochrome
}

fn paint_components(env: &mut Environment, p: ConstPtr<CGFloat>, gray: bool)
    -> (CGFloat, CGFloat, CGFloat, CGFloat)
{
    let first = env.mem.read(p);
    let second = env.mem.read(p + 1);
    if gray {
        (first, first, first, second)
    } else {
        (first, second, env.mem.read(p + 2), env.mem.read(p + 3))
    }
}

fn CGContextSetFillColorSpace(env: &mut Environment, context: CGContextRef, space: CGColorSpaceRef) {
    let gray = device_gray(env, space);
    let state = env.objc.borrow_mut::<CGContextHostObject>(context);
    state.fill_gray = gray;
    state.rgb_fill_color = (0., 0., 0., 1.);
}

fn CGContextSetFillColor(env: &mut Environment, context: CGContextRef, p: ConstPtr<CGFloat>) {
    let gray = env.objc.borrow::<CGContextHostObject>(context).fill_gray;
    let color = paint_components(env, p, gray);
    env.objc.borrow_mut::<CGContextHostObject>(context).rgb_fill_color = color;
}

fn CGContextSetStrokeColorSpace(env: &mut Environment, context: CGContextRef, space: CGColorSpaceRef) {
    let gray = device_gray(env, space);
    let state = env.objc.borrow_mut::<CGContextHostObject>(context);
    state.stroke_gray = gray;
    state.rgb_stroke_color = (0., 0., 0., 1.);
}

fn CGContextSetStrokeColor(env: &mut Environment, context: CGContextRef, p: ConstPtr<CGFloat>) {
    let gray = env.objc.borrow::<CGContextHostObject>(context).stroke_gray;
    let color = paint_components(env, p, gray);
    env.objc.borrow_mut::<CGContextHostObject>(context).rgb_stroke_color = color;
}

pub fn CGContextSetCharacterSpacing(_env: &mut Environment, ctx: CGContextRef, spacing: CGFloat) {
    log!(
        "TODO: CGContextSetCharacterSpacing(ctx={:?}, spacing={})",
        ctx,
        spacing
    );
}

fn CGContextSetFillColorWithColor(env: &mut Environment, context: CGContextRef, color: CGColorRef) {
    let (r, g, b, a) = cg_color::to_rgba(&env.objc, color);
    CGContextSetRGBFillColor(env, context, r, g, b, a)
}

pub fn CGContextSetRGBFillColor(
    env: &mut Environment,
    context: CGContextRef,
    red: CGFloat,
    green: CGFloat,
    blue: CGFloat,
    alpha: CGFloat,
) {
    let color = (red, green, blue, alpha);
    let state = env.objc.borrow_mut::<CGContextHostObject>(context);
    state.rgb_fill_color = color;
    state.fill_gray = false;
}

fn CGContextSetGrayFillColor(
    env: &mut Environment,
    context: CGContextRef,
    gray: CGFloat,
    alpha: CGFloat,
) {
    // A rejected empty bitmap has no drawing state. Never substitute
    // the parent context, and leave non-null invalid handles strict.
    if context.is_null() {
        return;
    }
    let color = (gray, gray, gray, alpha);
    let state = env.objc.borrow_mut::<CGContextHostObject>(context);
    state.rgb_fill_color = color;
    state.fill_gray = true;
}

fn CGContextSetGrayStrokeColor(
    env: &mut Environment,
    context: CGContextRef,
    gray: CGFloat,
    alpha: CGFloat,
) {
    let state = env.objc.borrow_mut::<CGContextHostObject>(context);
    state.rgb_stroke_color = (gray, gray, gray, alpha);
    state.stroke_gray = true;
}

fn CGContextSetRGBStrokeColor(
    env: &mut Environment,
    context: CGContextRef,
    r: CGFloat,
    g: CGFloat,
    b: CGFloat,
    a: CGFloat,
) {
    let color = (r, g, b, a);
    let state = env.objc.borrow_mut::<CGContextHostObject>(context);
    state.rgb_stroke_color = color;
    state.stroke_gray = false;
}

// Store color components by value. The caller can release the CGColor
// immediately, including when a saved state still refers to this shadow.
fn CGContextSetShadow(env: &mut Environment, context: CGContextRef, offset: CGSize, blur: CGFloat) {
    env.objc.borrow_mut::<CGContextHostObject>(context).shadow = Some(Shadow {
        offset, blur, color: (0.0, 0.0, 0.0, 1.0 / 3.0),
    });
}

fn CGContextSetShadowWithColor(
    env: &mut Environment,
    context: CGContextRef,
    offset: CGSize,
    blur: CGFloat,
    color: CGColorRef,
) {
    let shadow = (!color.is_null()).then(|| Shadow {
        offset, blur, color: cg_color::to_rgba(&env.objc, color),
    });
    env.objc.borrow_mut::<CGContextHostObject>(context).shadow = shadow;
}

// UIKit frames are one user unit *inside* the rectangle, independent
// of line width, cap and join. Keep the pending path untouched.
pub(crate) fn paint_ui_rect(
    env: &mut Environment, context: CGContextRef, rect: CGRect, mode: CGBlendMode, frame: bool,
) {
    let CGSize { width: w, height: h } = rect.size;
    if context.is_null() || w <= 0. || h <= 0. { return; }
    CGContextSaveGState(env, context);
    CGContextSetBlendMode(env, context, mode);
    if frame {
        let state = env.objc.borrow_mut::<CGContextHostObject>(context);
        state.rgb_fill_color = state.rgb_stroke_color;
        state.fill_gray = state.stroke_gray;
    }
    if frame && w > 2. && h > 2. {
        let CGPoint { x, y } = rect.origin;
        // Disjoint edges avoid blending translucent corners twice.
        for (x, y, width, height) in [
            (x, y, w, 1.), (x, y + h - 1., w, 1.),
            (x, y + 1., 1., h - 2.), (x + w - 1., y + 1., 1., h - 2.),
        ] {
            CGContextFillRect(env, context, CGRect {
                origin: CGPoint { x, y }, size: CGSize { width, height },
            });
        }
    } else {
        CGContextFillRect(env, context, rect);
    }
    CGContextRestoreGState(env, context);
}

pub fn CGContextFillRect(env: &mut Environment, context: CGContextRef, rect: CGRect) {
    cg_bitmap_context::fill_rect(env, context, rect, /* clear: */ false);
}

/// Fill the current path with the nonzero winding rule and then clear it.
/// Path points are transformed to device space at draw time, matching the
/// existing clipping and bitmap drawing machinery.
// Stroke each subpath as a union of consistently wound outline pieces.
// Build in user space so nonuniform scales apply to the pen as well as the
// centerline. Filling once prevents dark seams on translucent strokes.
fn stroke_polygons(elements: &[CGPathElement], state: &CGContextHostObject) -> Vec<Vec<CGPoint>> {
    let half = state.line_width * 0.5;
    let mut shapes = Vec::new();
    let mut push = |mut pts: Vec<CGPoint>| {
        let area: f32 = pts
            .iter()
            .zip(pts.iter().cycle().skip(1))
            .map(|(a, b)| a.x * b.y - a.y * b.x)
            .sum();
        if area == 0. || !area.is_finite() {
            return;
        }
        if area < 0. {
            pts.reverse();
        }
        shapes.push(pts);
    };
    let shift = |p: CGPoint, v: (f32, f32), d: f32| CGPoint {
        x: p.x + v.0 * d,
        y: p.y + v.1 * d,
    };
    let circle = |p: CGPoint| {
        (0..32)
            .map(|i| {
                let (s, c) = (std::f32::consts::TAU * i as f32 / 32.).sin_cos();
                shift(p, (c, s), half)
            })
            .collect::<Vec<_>>()
    };
    let mut draw = |points: &mut Vec<CGPoint>, closed: bool| {
        if points.len() < 2 {
            return;
        }
        points.dedup_by(|a, b| a.x == b.x && a.y == b.y);
        if closed && points.len() > 1 {
            let (a, b) = (points[0], points[points.len() - 1]);
            if a.x == b.x && a.y == b.y {
                points.pop();
            }
        }
        let n = points.len();
        if n < 2 {
            if state.line_cap == kCGLineCapRound && !closed {
                push(circle(points[0]));
            }
            return;
        }
        let count = if closed { n } else { n - 1 };
        let mut normals = Vec::with_capacity(count);
        for i in 0..count {
            let (mut a, mut b) = (points[i], points[(i + 1) % n]);
            let (dx, dy) = (b.x - a.x, b.y - a.y);
            let len = dx.hypot(dy);
            if !(len > 0. && len.is_finite()) {
                return;
            }
            let unit = (dx / len, dy / len);
            let normal = (-unit.1, unit.0);
            normals.push(normal);
            if !closed && state.line_cap == kCGLineCapSquare {
                if i == 0 {
                    a = shift(a, unit, -half);
                }
                if i + 1 == count {
                    b = shift(b, unit, half);
                }
            }
            push(vec![
                shift(a, normal, half),
                shift(a, normal, -half),
                shift(b, normal, -half),
                shift(b, normal, half),
            ]);
        }
        if !closed && state.line_cap == kCGLineCapRound {
            push(circle(points[0]));
            push(circle(points[n - 1]));
        }
        for i in (if closed { 0 } else { 1 })..count {
            let p = points[i];
            let (a, b) = (normals[(i + count - 1) % count], normals[i]);
            if state.line_join == kCGLineJoinRound {
                push(circle(p));
                continue;
            }
            let cross = a.0 * b.1 - a.1 * b.0;
            if cross.abs() < 1e-6 {
                continue;
            }
            let d = -half * cross.signum();
            let mut wedge = vec![p, shift(p, a, d)];
            let denom = 1. + a.0 * b.0 + a.1 * b.1;
            if state.line_join == kCGLineJoinMiter
                && denom > 0.
                && 2. <= state.miter_limit * state.miter_limit * denom
            {
                wedge.push(shift(p, (a.0 + b.0, a.1 + b.1), d / denom));
            }
            wedge.push(shift(p, b, d));
            push(wedge);
        }
    };
    let mut points = Vec::new();
    for elem in elements {
        match elem.r#type {
            kCGPathElementMoveToPoint => {
                draw(&mut points, false);
                points.clear();
                points.push(elem.points[0]);
            }
            kCGPathElementAddLineToPoint => points.push(elem.points[0]),
            kCGPathElementCloseSubpath => {
                draw(&mut points, true);
                points.truncate(1);
            }
            _ => unimplemented!("stroke of curved path element"),
        }
    }
    draw(&mut points, false);
    shapes
}

fn stroke_outline(elements: &[CGPathElement], state: &CGContextHostObject) -> ClipPath {
    let mut shapes = stroke_polygons(elements, state);
    for v in shapes.iter_mut().flatten() {
        *v = state.transform.apply_to_point(*v);
    }
    ClipPath::from_subpaths(shapes)
}

// Retain the outline in user coordinates. The next fill or clip applies
// the current transform, just as it does for a hand-built path.
fn CGContextReplacePathWithStrokedPath(env: &mut Environment, context: CGContextRef) {
    let state = env.objc.borrow::<CGContextHostObject>(context);
    if state.path.is_null() {
        return;
    }
    let elements = &env.objc.borrow::<CGMutablePathHostObject>(state.path).path_elements;
    let shapes = stroke_polygons(elements, state);
    CGContextBeginPath(env, context);
    for polygon in shapes {
        let Some((first, rest)) = polygon.split_first() else { continue };
        CGContextMoveToPoint(env, context, first.x, first.y);
        for v in rest {
            CGContextAddLineToPoint(env, context, v.x, v.y);
        }
        CGContextClosePath(env, context);
    }
}

// Immediate rectangle drawing must leave the caller's current path intact.
fn CGContextStrokeRect(env: &mut Environment, context: CGContextRef, rect: CGRect) {
    // Quartz discards the pending path and consumes the rectangle.
    CGContextBeginPath(env, context);
    CGContextAddRect(env, context, rect);
    CGContextStrokePath(env, context);
}

fn CGContextStrokeRectWithWidth(
    env: &mut Environment, context: CGContextRef, rect: CGRect, width: CGFloat,
) {
    let old = env.objc.borrow::<CGContextHostObject>(context).line_width;
    CGContextSetLineWidth(env, context, width);
    CGContextStrokeRect(env, context, rect);
    env.objc.borrow_mut::<CGContextHostObject>(context).line_width = old;
}

fn CGContextStrokePath(env: &mut Environment, context: CGContextRef) {
    CGContextDrawPath(env, context, 2);
}

fn CGContextStrokeLineSegments(
    env: &mut Environment, context: CGContextRef, points: ConstPtr<CGPoint>, count: u32,
) {
    // Each pair is a separate subpath. Core Graphics clears the current path.
    CGContextBeginPath(env, context);
    for pair in 0..count / 2 {
        let start = env.mem.read(points + pair * 2);
        let end = env.mem.read(points + (pair * 2 + 1));
        CGContextMoveToPoint(env, context, start.x, start.y);
        CGContextAddLineToPoint(env, context, end.x, end.y);
    }
    if count >= 2 {
        CGContextStrokePath(env, context);
    }
}

fn CGContextEOFillPath(env: &mut Environment, context: CGContextRef) {
    CGContextDrawPath(env, context, 1);
}

fn CGContextFillPath(env: &mut Environment, context: CGContextRef) {
    CGContextDrawPath(env, context, 0);
}

fn CGContextDrawPath(env: &mut Environment, context: CGContextRef, mode: u32) {
    let (paint_fill, even_odd, paint_stroke) = match mode {
        0 => (true, false, false),
        1 => (true, true, false),
        2 => (false, false, true),
        3 => (true, false, true),
        4 => (true, true, true),
        _ => panic!("unknown path drawing mode {mode}"),
    };
    let state = env.objc.borrow::<CGContextHostObject>(context);
    if state.path.is_null() {
        return;
    }
    let elements = &env
        .objc
        .borrow::<CGMutablePathHostObject>(state.path)
        .path_elements;
    let fill = if paint_fill {
        clip_path_from_elements(elements, state.transform)
    } else {
        None
    };
    let outline = paint_stroke.then(|| stroke_outline(elements, state));
    let stroke_color = state.rgb_stroke_color;
    CGContextBeginPath(env, context);
    let mut drawer = CGBitmapContextDrawer::new(&env.objc, &mut env.mem, context);
    let foreground = drawer.rgb_fill_color();
    let border = drawer.linear_color(stroke_color);
    drawer.paint(|drawer| {
        for (path, color, parity) in [(&fill, foreground, even_odd), (&outline, border, false)] {
            let Some(path) = path else { continue };
            let b = path.bounds;
            let x0 = b.origin.x.floor().max(0.) as i32;
            let y0 = b.origin.y.floor().max(0.) as i32;
            let x1 = (b.origin.x + b.size.width)
                .ceil()
                .min(drawer.width() as f32) as i32;
            let y1 = (b.origin.y + b.size.height)
                .ceil()
                .min(drawer.height() as f32) as i32;
            for y in y0..y1 {
                for x in x0..x1 {
                    if path.contains_rule(
                        CGPoint {
                            x: x as f32 + 0.5,
                            y: y as f32 + 0.5,
                        },
                        parity,
                    ) {
                        drawer.put_pixel((x, y), color, true);
                    }
                }
            }
        }
    });
}

pub fn CGContextClearRect(env: &mut Environment, context: CGContextRef, rect: CGRect) {
    cg_bitmap_context::fill_rect(env, context, rect, /* clear: */ true);
}

pub fn CGContextFillEllipseInRect(env: &mut Environment, context: CGContextRef, rect: CGRect) {
    cg_bitmap_context::fill_ellipse(env, context, rect);
}

fn CGContextClipToMask(
    env: &mut Environment,
    context: CGContextRef,
    rect: CGRect,
    image: CGImageRef,
) {
    let transform = env.objc.borrow::<CGContextHostObject>(context).transform;
    let (width, height, samples) = super::cg_image::clip_samples(&env.objc, image);
    #[cfg(windows)]
    if env.options.display_trace && crate::phase1::automated() {
        static COUNT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        if COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 10 {
            log!("coverage26 mask {width}x{height} rect={rect:?} transparent={} opaque={}", samples.iter().filter(|v| **v == 0).count(), samples.iter().filter(|v| **v == 255).count());
        }
    }
    let determinant = transform.a * transform.d - transform.b * transform.c;
    let mut clip = ClipPath::from_subpaths(Vec::new());
    if width != 0 && height != 0 && determinant.is_finite() && determinant != 0.0 {
        clip.image = Some(ClipImage {
            samples, width, height, rect, device_to_user: transform.invert(),
        });
    }
    env.objc.borrow_mut::<CGContextHostObject>(context).clip_paths.push(clip);
}

pub fn CGContextClipToRect(env: &mut Environment, context: CGContextRef, rect: CGRect) {
    #[cfg(windows)]
    if env.options.display_trace && crate::phase1::automated() {
        static COUNT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        if COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 10 {
            log!("coverage26 rectangle {rect:?}");
        }
    }
    let transform = env.objc.borrow::<CGContextHostObject>(context).transform;
    let corners = vec![
        rect.origin,
        CGPoint {
            x: rect.origin.x + rect.size.width,
            y: rect.origin.y,
        },
        CGPoint {
            x: rect.origin.x + rect.size.width,
            y: rect.origin.y + rect.size.height,
        },
        CGPoint {
            x: rect.origin.x,
            y: rect.origin.y + rect.size.height,
        },
    ]
    .into_iter()
    .map(|point| transform.apply_to_point(point))
    .collect();
    env.objc
        .borrow_mut::<CGContextHostObject>(context)
        .clip_paths
        .push(ClipPath::from_subpaths(vec![corners]));
}

/// Intersect the current clipping path with the current path using the
/// nonzero winding rule, then reset the current path. Open subpaths are closed
/// implicitly by [ClipPath::contains].
fn CGContextClip(env: &mut Environment, context: CGContextRef) {
    clip_with_rule(env, context, false);
}

fn CGContextEOClip(env: &mut Environment, context: CGContextRef) {
    clip_with_rule(env, context, true);
}

fn clip_with_rule(env: &mut Environment, context: CGContextRef, even_odd: bool) {
    let (path, transform) = {
        let host = env.objc.borrow::<CGContextHostObject>(context);
        (host.path, host.transform)
    };
    if path.is_null() {
        return;
    }
    let elements = env
        .objc
        .borrow::<CGMutablePathHostObject>(path)
        .path_elements
        .clone();
    let Some(mut clip) = clip_path_from_elements(&elements, transform) else {
        return;
    };
    clip.even_odd = even_odd;
    env.objc.borrow_mut::<CGContextHostObject>(context).clip_paths.push(clip);
    CGContextBeginPath(env, context);
}

pub fn CGContextConcatCTM(
    env: &mut Environment,
    context: CGContextRef,
    transform: CGAffineTransform,
) {
    log_dbg!("CGContextConcatCTM({:?})", transform);
    let host_obj = env.objc.borrow_mut::<CGContextHostObject>(context);
    host_obj.transform = transform.concat(host_obj.transform);
}
// Intersect the frozen device-space bounds before converting back into
// current user space. Conservative for nonrectangular or rotated clips.
fn CGContextGetClipBoundingBox(env: &mut Environment, context: CGContextRef) -> CGRect {
    let mut right = cg_bitmap_context::CGBitmapContextGetWidth(env, context) as CGFloat;
    let mut top = CGBitmapContextGetHeight(env, context) as CGFloat;
    let (mut left, mut bottom) = (0.0f32, 0.0f32);
    let state = env.objc.borrow::<CGContextHostObject>(context);
    for clip in &state.clip_paths {
        let b = clip.bounds;
        left = left.max(b.origin.x);
        bottom = bottom.max(b.origin.y);
        right = right.min(b.origin.x + b.size.width);
        top = top.min(b.origin.y + b.size.height);
    }
    if right <= left || top <= bottom {
        return super::cg_geometry::CGRectNull;
    }
    state.transform.invert().apply_to_rect(CGRect {
        origin: CGPoint { x: left, y: bottom },
        size: CGSize { width: right-left, height: top-bottom },
    })
}

pub fn CGContextGetCTM(env: &mut Environment, context: CGContextRef) -> CGAffineTransform {
    let res = env.objc.borrow::<CGContextHostObject>(context).transform;
    log_dbg!("CGContextGetCTM() => {:?}", res);
    res
}
/// Not a real Core Graphics function: replaces the CTM, for host code that
/// changes it temporarily.
pub fn set_ctm(env: &mut Environment, context: CGContextRef, transform: CGAffineTransform) {
    env.objc
        .borrow_mut::<CGContextHostObject>(context)
        .transform = transform;
}
pub fn CGContextGetUserSpaceToDeviceSpaceTransform(
    env: &mut Environment,
    context: CGContextRef,
) -> CGAffineTransform {
    let ctm = CGContextGetCTM(env, context);
    let host_obj = env.objc.borrow::<CGContextHostObject>(context);
    #[allow(unreachable_patterns)]
    match &host_obj.subclass {
        CGContextSubclass::CGBitmapContext(_) => {
            let height = CGBitmapContextGetHeight(env, context) as CGFloat;
            let flip = CGAffineTransform {
                a: 1.0,
                b: 0.0,
                c: 0.0,
                d: -1.0,
                tx: 0.0,
                ty: height,
            };
            flip.concat(ctm)
        }
        _ => ctm,
    }
}
pub fn CGContextRotateCTM(env: &mut Environment, context: CGContextRef, angle: CGFloat) {
    log_dbg!("CGContextRotateCTM({:?})", angle);
    let host_obj = env.objc.borrow_mut::<CGContextHostObject>(context);
    host_obj.transform = host_obj.transform.rotate(angle);
}
pub fn CGContextScaleCTM(env: &mut Environment, context: CGContextRef, x: CGFloat, y: CGFloat) {
    log_dbg!("CGContextScaleCTM({:?})", (x, y));
    if context.is_null() {
        return;
    }
    let host_obj = env.objc.borrow_mut::<CGContextHostObject>(context);
    host_obj.transform = host_obj.transform.scale(x, y);
}
pub fn CGContextTranslateCTM(
    env: &mut Environment,
    context: CGContextRef,
    tx: CGFloat,
    ty: CGFloat,
) {
    log_dbg!("CGContextTranslateCTM({:?})", (tx, ty));
    if context.is_null() {
        return;
    }
    let host_obj = env.objc.borrow_mut::<CGContextHostObject>(context);
    host_obj.transform = host_obj.transform.translate(tx, ty);
}

pub fn CGContextDrawImage(
    env: &mut Environment,
    context: CGContextRef,
    rect: CGRect,
    image: CGImageRef,
) {
    if image.is_null() {
        return;
    }
    cg_bitmap_context::draw_image(env, context, rect, image);
}

pub fn CGContextSaveGState(env: &mut Environment, context: CGContextRef) {
    let host_obj = env.objc.borrow_mut::<CGContextHostObject>(context);
    host_obj.state_stack.push((
        host_obj.rgb_fill_color,
        host_obj.transform,
        host_obj.font,
        host_obj.font_size,
        host_obj.blend_mode,
        host_obj.line_cap,
        host_obj.line_join,
        host_obj.miter_limit,
        host_obj.rendering_intent,
        host_obj.rgb_stroke_color,
        host_obj.clip_paths.clone(),
        host_obj.text_drawing_mode,
        host_obj.text_encoding,
        host_obj.should_antialias,
        host_obj.shadow,
        host_obj.line_width,
        host_obj.global_alpha,
        host_obj.fill_gray,
        host_obj.stroke_gray,
    ));
    CGFontRetain(env, env.objc.borrow::<CGContextHostObject>(context).font);
}

pub fn CGContextRestoreGState(env: &mut Environment, context: CGContextRef) {
    // We need to release _old_ font, there are 2 cases:
    // - font hasn't been set between save/restore -> this release corresponds
    // the font retain from save
    // - font has been set between save/restore -> we need to release old font
    // retained on the set
    CGFontRelease(env, env.objc.borrow::<CGContextHostObject>(context).font);
    let host_obj = env.objc.borrow_mut::<CGContextHostObject>(context);
    let state = host_obj.state_stack.pop().unwrap();
    host_obj.rgb_fill_color = state.0;
    host_obj.transform = state.1;
    host_obj.font = state.2;
    host_obj.font_size = state.3;
    host_obj.blend_mode = state.4;
    host_obj.line_cap = state.5;
    host_obj.line_join = state.6;
    host_obj.miter_limit = state.7;
    host_obj.rendering_intent = state.8;
    host_obj.rgb_stroke_color = state.9;
    host_obj.clip_paths = state.10;
    host_obj.text_drawing_mode = state.11;
    host_obj.text_encoding = state.12;
    host_obj.should_antialias = state.13;
    host_obj.shadow = state.14;
    host_obj.line_width = state.15;
    host_obj.global_alpha = state.16;
    host_obj.fill_gray = state.17;
    host_obj.stroke_gray = state.18;
}

fn CGContextSetInterpolationQuality(
    _env: &mut Environment,
    context: CGContextRef,
    quality: CGInterpolationQuality,
) {
    log!(
        "TODO: CGContextSetInterpolationQuality({:?}, {:?})",
        context,
        quality
    );
}
fn CGContextSetAllowsAntialiasing(env: &mut Environment, context: CGContextRef, allow: bool) {
    env.objc
        .borrow_mut::<CGContextHostObject>(context)
        .allows_antialiasing = allow;
}

fn CGContextSetShouldAntialias(env: &mut Environment, context: CGContextRef, should: bool) {
    env.objc
        .borrow_mut::<CGContextHostObject>(context)
        .should_antialias = should;
    env.diagnostic_campaign_event(
        "core-graphics",
        "CGContextSetShouldAntialias context,value",
        [context.to_bits(), u32::from(should), 0, 0, 0, 0, 0, 0],
    );
}

fn CGContextSetShouldSmoothFonts(_env: &mut Environment, context: CGContextRef, should: bool) {
    log!(
        "TODO: CGContextSetShouldSmoothFonts({:?}, {})",
        context,
        should
    );
}

fn CGContextSetAlpha(env: &mut Environment, context: CGContextRef, alpha: CGFloat) {
    if alpha.is_finite() {
        env.objc.borrow_mut::<CGContextHostObject>(context).global_alpha = alpha.clamp(0.0, 1.0);
    }
}

pub(crate) fn CGContextMultiplyAlpha(env: &mut Environment, ctx: CGContextRef, opacity: CGFloat) {
    let alpha = env.objc.borrow::<CGContextHostObject>(ctx).global_alpha;
    CGContextSetAlpha(env, ctx, alpha * opacity);
}

pub(crate) fn CGContextBeginTransparencyLayer(env: &mut Environment, context: CGContextRef, _info: CFTypeRef) {
    cg_bitmap_context::begin_group(env, context);
}

pub(crate) fn CGContextEndTransparencyLayer(env: &mut Environment, context: CGContextRef) {
    cg_bitmap_context::end_group(env, context);
}

fn CGContextSetFont(env: &mut Environment, context: CGContextRef, font: CGFontRef) {
    CGFontRetain(env, font);
    let old_font = env.objc.borrow_mut::<CGContextHostObject>(context).font;
    CGFontRelease(env, old_font);
    env.objc.borrow_mut::<CGContextHostObject>(context).font = font;
}

fn CGContextSetFontSize(env: &mut Environment, context: CGContextRef, size: CGFloat) {
    env.objc
        .borrow_mut::<CGContextHostObject>(context)
        .font_size = size;
}

fn CGContextSetTextDrawingMode(
    env: &mut Environment,
    context: CGContextRef,
    mode: CGTextDrawingMode,
) {
    assert!((kCGTextFill..=kCGTextClip).contains(&mode));
    env.objc
        .borrow_mut::<CGContextHostObject>(context)
        .text_drawing_mode = mode;
}

fn text_mode_draws_fill(mode: CGTextDrawingMode) -> bool {
    matches!(
        mode,
        kCGTextFill | kCGTextFillStroke | kCGTextFillClip | kCGTextFillStrokeClip
    )
}

fn CGContextSetTextMatrix(
    env: &mut Environment,
    context: CGContextRef,
    transform: CGAffineTransform,
) {
    log_dbg!("CGContextSetTextMatrix({:?})", transform);
    env.objc
        .borrow_mut::<CGContextHostObject>(context)
        .text_transform = Some(transform);
}

fn CGContextSetTextPosition(env: &mut Environment, context: CGContextRef, x: CGFloat, y: CGFloat) {
    env.objc
        .borrow_mut::<CGContextHostObject>(context)
        .text_position = CGPoint { x, y };
}

fn CGContextGetTextPosition(env: &mut Environment, context: CGContextRef) -> CGPoint {
    env.objc
        .borrow::<CGContextHostObject>(context)
        .text_position
}

fn advanced_text_position(
    origin: CGPoint,
    horizontal_advance: CGFloat,
    text_transform: CGAffineTransform,
) -> CGPoint {
    let transformed_advance = text_transform.apply_to_size(CGSize {
        width: horizontal_advance,
        height: 0.0,
    });
    CGPoint {
        x: origin.x + transformed_advance.width,
        y: origin.y + transformed_advance.height,
    }
}

#[cfg(test)]
mod text_drawing_mode_tests {
    use super::*;

    #[test]
    fn only_modes_with_a_fill_component_rasterize_with_current_support() {
        assert!(text_mode_draws_fill(kCGTextFill));
        assert!(!text_mode_draws_fill(kCGTextStroke));
        assert!(text_mode_draws_fill(kCGTextFillStroke));
        assert!(!text_mode_draws_fill(kCGTextInvisible));
        assert!(text_mode_draws_fill(kCGTextFillClip));
        assert!(!text_mode_draws_fill(kCGTextStrokeClip));
        assert!(text_mode_draws_fill(kCGTextFillStrokeClip));
        assert!(!text_mode_draws_fill(kCGTextClip));
    }

    #[test]
    fn mac_roman_decoder_preserves_ascii_text() {
        assert_eq!(
            decode_mac_roman(b"Cube"),
            vec![b'C' as u16, b'u' as u16, b'b' as u16, b'e' as u16]
        );
    }

    #[test]
    fn text_advance_follows_the_linear_text_transform() {
        let origin = CGPoint { x: 3.0, y: 5.0 };
        let transform = CGAffineTransform {
            a: 0.0,
            b: 2.0,
            c: -1.0,
            d: 0.0,
            tx: 99.0,
            ty: 101.0,
        };
        assert_eq!(
            advanced_text_position(origin, 4.0, transform),
            CGPoint { x: 3.0, y: 13.0 }
        );
    }
}

#[cfg(test)]
mod dev_246_graphics_state_tests {
    use super::*;
    use crate::frameworks::core_graphics::cg_bitmap_context::CGBitmapContextCreate;
    use crate::frameworks::core_graphics::cg_image::kCGImageAlphaOnly;
    use crate::mem::Ptr;

    #[test]
    fn phase28_path_drawing_geometry_preserves_fill_color_and_consumes_once() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let data = env.mem.calloc(48 * 18);
        let ctx = CGBitmapContextCreate(env, data, 48, 18, 8, 48, Ptr::null(), kCGImageAlphaOnly);
        CGContextSetLineWidth(env, ctx, 2.);
        CGContextSetLineCap(env, ctx, kCGLineCapRound);
        CGContextSetGrayStrokeColor(env, ctx, 0.8, 0.5);
        CGContextSetRGBFillColor(env, ctx, 0.1, 0.2, 0.4, 1.);
        CGContextMoveToPoint(env, ctx, 4., 9.);
        for (a, b, c, d) in [
            (4., 4., 24., 4.),
            (44., 4., 44., 9.),
            (44., 14., 24., 14.),
            (4., 14., 4., 9.),
        ] {
            CGContextAddArcToPoint(env, ctx, a, b, c, d, 2.);
        }
        CGContextClosePath(env, ctx);
        CGContextDrawPath(env, ctx, 3);
        let px = env.mem.bytes_at(data.cast(), 48 * 18);
        assert_eq!(px[2 * 48 + 24], 0);
        assert!((126..=129).contains(&px[3 * 48 + 24]));
        assert!((126..=129).contains(&px[9 * 48 + 3]));
        assert_eq!(px[3 * 48 + 3], 0);
        assert_eq!(px[9 * 48 + 24], 255);
        let state = env.objc.borrow::<CGContextHostObject>(ctx);
        assert_eq!(state.rgb_fill_color, (0.1, 0.2, 0.4, 1.));
        assert!(env
            .objc
            .borrow::<CGMutablePathHostObject>(state.path)
            .path_elements
            .is_empty());
        CGContextStrokePath(env, ctx);
        assert!((126..=129).contains(&env.mem.bytes_at(data.cast(), 48 * 18)[9 * 48 + 3]));
        CGContextRelease(env, ctx);
        env.mem.free(data);
    }
    #[test]
    fn phase28_eo_clip_keeps_same_winding_hole_and_restores_state() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let data = env.mem.calloc(16*16);
        let ctx = CGBitmapContextCreate(env,data,16,16,8,16,Ptr::null(),kCGImageAlphaOnly);
        for eo in [true,false] {
            CGContextSaveGState(env,ctx);
            for (x,w) in [(1.,14.),(5.,6.)] {
                CGContextAddRect(env,ctx,CGRect { origin: CGPoint{x,y:x}, size: CGSize{width:w,height:w} });
            }
            if eo { CGContextEOClip(env,ctx); } else { CGContextClip(env,ctx); }
            let state = env.objc.borrow::<CGContextHostObject>(ctx);
            assert_eq!(state.clip_paths.len(),1);
            let clip = &state.clip_paths[0];
            assert_eq!(clip.coverage(CGPoint{x:8.,y:8.}),if eo {0.} else {1.});
            assert_eq!(clip.coverage(CGPoint{x:3.,y:3.}),1.);
            assert!(env.objc.borrow::<CGMutablePathHostObject>(state.path).path_elements.is_empty());
            CGContextRestoreGState(env,ctx);
        }
        CGContextRelease(env,ctx);
        env.mem.free(data);
    }

    #[test]
    fn phase33_context_arc_ellipse_and_clip() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let data = env.mem.calloc(24 * 24);
        let ctx = CGBitmapContextCreate(env, data, 24, 24, 8, 24, Ptr::null(), kCGImageAlphaOnly);
        CGContextSetRGBFillColor(env, ctx, 1., 1., 1., 1.);
        CGContextClipToRect(env, ctx, CGRect {
            origin: CGPoint { x: 0., y: 0. }, size: CGSize { width: 12., height: 24. }
        });
        for shape in 0..3 {
            if shape == 2 {
                CGContextAddEllipseInRect(env, ctx, CGRect {
                    origin: CGPoint { x: 4., y: 4. }, size: CGSize { width: 16., height: 16. }
                });
            } else {
                CGContextAddArc(env, ctx, 12., 12., 8., 0., std::f32::consts::TAU, shape);
            }
            CGContextFillPath(env, ctx);
            let pixels = env.mem.bytes_at(data.cast(), 576);
            assert_eq!(pixels[12 * 24 + 9], 255);
            assert_eq!(pixels[12 * 24 + 14], 0);
            assert_eq!(pixels[1], 0);
            env.mem.bytes_at_mut(data.cast(), 576).fill(0);
        }
        CGContextRelease(env, ctx);
        env.mem.free(data);
    }

    #[test]
    fn phase28_replaced_stroke_defers_paint_and_matches_nonzero_fill() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let data = env.mem.calloc(24 * 24);
        let ctx = CGBitmapContextCreate(env, data, 24, 24, 8, 24, Ptr::null(), kCGImageAlphaOnly);
        CGContextSetRGBStrokeColor(env, ctx, 1., 1., 1., 1.);
        CGContextSetRGBFillColor(env, ctx, 1., 1., 1., 1.);
        CGContextScaleCTM(env, ctx, 2., 1.);
        CGContextReplacePathWithStrokedPath(env, ctx);
        let mut expected = Vec::new();
        for replace in [false, true] {
            CGContextSetLineWidth(env, ctx, 2.);
            CGContextMoveToPoint(env, ctx, 2., 3.);
            CGContextAddLineToPoint(env, ctx, 8., 3.);
            CGContextAddLineToPoint(env, ctx, 8., 18.);
            if replace {
                CGContextReplacePathWithStrokedPath(env, ctx);
                assert!(env.mem.bytes_at(data.cast(), 576).iter().all(|v| *v == 0));
                CGContextSetLineWidth(env, ctx, 8.);
                CGContextDrawPath(env, ctx, 0);
                assert_eq!(env.mem.bytes_at(data.cast(), 576), expected.as_slice());
            } else {
                CGContextStrokePath(env, ctx);
                expected = env.mem.bytes_at(data.cast(), 576).to_vec();
                assert!(expected.contains(&255));
                env.mem.bytes_at_mut(data.cast(), 576).fill(0);
            }
        }
        CGContextRelease(env, ctx);
        env.mem.free(data);
    }

    #[test]
    fn phase28_independent_line_segments_clear_path_without_connectors() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let data = env.mem.calloc(24 * 24);
        let ctx = CGBitmapContextCreate(env, data, 24, 24, 8, 24, Ptr::null(), kCGImageAlphaOnly);
        CGContextSetRGBStrokeColor(env, ctx, 1., 1., 1., 1.);
        CGContextSetLineWidth(env, ctx, 2.);
        CGContextMoveToPoint(env, ctx, 12., 0.);
        CGContextAddLineToPoint(env, ctx, 12., 24.);
        let points = env.mem.alloc(32).cast::<CGPoint>();
        for (i, (x, y)) in [(4., 4.), (4., 20.), (20., 4.), (20., 20.)].into_iter().enumerate() {
            env.mem.write(points + i as u32, CGPoint { x, y });
        }
        CGContextStrokeLineSegments(env, ctx, points.cast_const(), 4);
        let path = writable_path(env, ctx);
        assert!(env.objc.borrow::<CGMutablePathHostObject>(path).path_elements.is_empty());
        let px = env.mem.bytes_at(data.cast(), 24 * 24);
        assert_eq!((px[12*24+4], px[12*24+20], px[12*24+12]), (255, 255, 0));
        env.mem.free(points.cast());
        CGContextRelease(env, ctx);
        env.mem.free(data);
    }

    #[test]
    fn phase33_stroke_rect_clears_pending_path_and_preserves_interior() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let data = env.mem.calloc(24 * 24);
        let ctx = CGBitmapContextCreate(env, data, 24, 24, 8, 24, Ptr::null(), kCGImageAlphaOnly);
        CGContextSetRGBStrokeColor(env, ctx, 1., 1., 1., 1.);
        CGContextSetLineWidth(env, ctx, 2.);
        CGContextMoveToPoint(env,ctx,1.,1.);
        CGContextStrokeRect(env,ctx,CGRect {
            origin: CGPoint { x: 5., y: 5. }, size: CGSize { width: 14., height: 14. }
        });
        let path = writable_path(env,ctx);
        assert!(env.objc.borrow::<CGMutablePathHostObject>(path).path_elements.is_empty());
        let px = env.mem.bytes_at(data.cast(),24*24);
        assert_eq!(px[12*24+5],255);
        assert_eq!(px[12*24+12],0);
        assert_eq!(px[12*24+1],0);
        CGContextRelease(env,ctx);
        env.mem.free(data);
    }

    #[test]
    fn phase28_stroke_cap_join_and_alpha_at_the_corner() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let data = env.mem.calloc(24 * 24);
        let ctx = CGBitmapContextCreate(env, data, 24, 24, 8, 24, Ptr::null(), kCGImageAlphaOnly);
        CGContextSetRGBStrokeColor(env, ctx, 1., 1., 1., 0.5);
        CGContextSetLineWidth(env, ctx, 6.);
        for (cap, join, limit, cap_axis, cap_corner, far_join) in [
            (kCGLineCapButt, kCGLineJoinMiter, 10., false, false, true),
            (kCGLineCapSquare, kCGLineJoinBevel, 10., true, true, false),
            (kCGLineCapRound, kCGLineJoinRound, 10., true, false, false),
            (kCGLineCapButt, kCGLineJoinMiter, 1., false, false, false),
        ] {
            env.mem.bytes_at_mut(data.cast(), 576).fill(0);
            CGContextSetLineCap(env, ctx, cap);
            CGContextSetLineJoin(env, ctx, join);
            CGContextSetMiterLimit(env, ctx, limit);
            CGContextMoveToPoint(env, ctx, 6., 6.);
            CGContextAddLineToPoint(env, ctx, 16., 6.);
            CGContextAddLineToPoint(env, ctx, 16., 16.);
            CGContextStrokePath(env, ctx);
            let pixels = env.mem.bytes_at(data.cast(), 576);
            // Bitmap storage is top-down.
            let a = |x: usize, y: usize| pixels[(23 - y) * 24 + x];
            assert_eq!(a(3, 6) > 0, cap_axis);
            assert_eq!(a(3, 3) > 0, cap_corner);
            assert_eq!(a(18, 3) > 0, far_join);
            assert!((126..=129).contains(&a(14, 7)));
            assert_eq!(a(12, 9), 0);
        }
        CGContextRelease(env, ctx);
        env.mem.free(data);
    }
    #[test]
    fn phase28_rects_append_and_preserve_winding() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let data = env.mem.calloc(16 * 16);
        let ctx = CGBitmapContextCreate(env, data, 16, 16, 8, 16, Ptr::null(), kCGImageAlphaOnly);
        CGContextSetRGBFillColor(env, ctx, 1., 1., 1., 1.);
        let rect = |x,y,width,height| CGRect { origin: CGPoint{x,y}, size: CGSize{width,height} };
        CGContextAddRect(env, ctx, rect(1.,1.,14.,14.));
        CGContextAddRect(env, ctx, rect(11.,5.,-6.,6.));
        CGContextDrawPath(env, ctx, 0);
        let px = env.mem.bytes_at(data.cast(), 256);
        assert_eq!((px[8*16], px[8*16+2], px[8*16+8]), (0,255,0));
        CGContextRelease(env, ctx);
        env.mem.free(data);
    }

    #[test]
    fn phase28_path_even_odd_and_nonzero_distinguish_nested_subpaths() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let data = env.mem.calloc(16 * 16);
        let ctx = CGBitmapContextCreate(env, data, 16, 16, 8, 16, Ptr::null(), kCGImageAlphaOnly);
        CGContextSetRGBFillColor(env, ctx, 1., 1., 1., 1.);
        for mode in [1, 4, 0] {
            env.mem.bytes_at_mut(data.cast(), 256).fill(0);
            for (a, b) in [(1., 15.), (5., 11.)] {
                CGContextMoveToPoint(env, ctx, a, a);
                CGContextAddLineToPoint(env, ctx, b, a);
                CGContextAddLineToPoint(env, ctx, b, b);
                CGContextAddLineToPoint(env, ctx, a, b);
                CGContextClosePath(env, ctx);
            }
            CGContextDrawPath(env, ctx, mode);
            let px = env.mem.bytes_at(data.cast(), 256);
            assert_eq!(px[8 * 16 + 3], 255);
            assert_eq!(px[8 * 16 + 8], if mode == 0 { 255 } else { 0 });
        }
        CGContextRelease(env, ctx);
        env.mem.free(data);
    }

    #[test]
    fn phase28_context_releases_consumed_and_final_paths() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let data = env.mem.calloc(64);
        let ctx = CGBitmapContextCreate(env, data, 8, 8, 8, 8, Ptr::null(), kCGImageAlphaOnly);
        CGContextMoveToPoint(env, ctx, 0., 0.);
        CGContextAddLineToPoint(env, ctx, 7., 0.);
        CGContextAddLineToPoint(env, ctx, 7., 7.);
        CGContextClosePath(env, ctx);
        let clipped = env.objc.borrow::<CGContextHostObject>(ctx).path;
        CGContextClip(env, ctx);
        assert!(env.objc.get_host_object(clipped).is_none());
        CGContextMoveToPoint(env, ctx, 2., 1.);
        CGContextAddLineToPoint(env, ctx, 6., 4.);
        CGContextSetLineCap(env, ctx, kCGLineCapRound);
        let stroked = env.objc.borrow::<CGContextHostObject>(ctx).path;
        CGContextStrokePath(env, ctx);
        assert!(env.objc.get_host_object(stroked).is_none());
        let last = env.objc.borrow::<CGContextHostObject>(ctx).path;
        assert!(env.objc.get_host_object(last).is_some());
        CGContextRelease(env, ctx);
        assert!(env.objc.get_host_object(last).is_none());
        env.mem.free(data);
    }

    #[test]
    fn phase28_glyph_runs_start_at_text_position_and_advance_without_drawing_invisible_text() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let data = env.mem.calloc(64 * 64);
        let ctx = CGBitmapContextCreate(env, data, 64, 64, 8, 64, Ptr::null(), kCGImageAlphaOnly);
        let name = from_rust_string(env, "Helvetica".to_owned());
        let font = CGFontCreateWithFontName(env, name);
        let glyph = env.objc.borrow::<CGFontHostObject>(font).font.glyph_id_for_char(65);
        let glyphs = env.mem.alloc_and_write(glyph.0);
        CGContextSetFont(env, ctx, font);
        CGFontRelease(env, font);
        release(env, name);
        CGContextSetFontSize(env, ctx, 14.);
        CGContextSetTextPosition(env, ctx, 5., 30.);
        CGContextSetTextDrawingMode(env, ctx, kCGTextInvisible);
        CGContextShowGlyphs(env, ctx, ConstPtr::null(), 0);
        assert_eq!({ CGContextGetTextPosition(env, ctx).x }, 5.);
        CGContextShowGlyphs(env, ctx, glyphs.cast_const(), 1);
        let pos = CGContextGetTextPosition(env, ctx);
        assert!(pos.x > 5.);
        assert_eq!({ pos.y }, 30.);
        assert!(env.mem.bytes_at(data.cast(), 4096).iter().all(|a| *a == 0));
        CGContextSetTextDrawingMode(env, ctx, kCGTextFill);
        CGContextSetRGBFillColor(env, ctx, 1., 1., 1., 1.);
        CGContextShowGlyphs(env, ctx, glyphs.cast_const(), 1);
        let end = CGContextGetTextPosition(env, ctx);
        assert!((end.x - pos.x - (pos.x - 5.)).abs() < 0.001);
        let pixels = env.mem.bytes_at(data.cast(), 4096);
        assert!(pixels.iter().any(|a| *a != 0));
        assert!(pixels.chunks(64).all(|row| row[..10].iter().all(|a| *a == 0)));
        CGContextRelease(env, ctx);
        env.mem.free(glyphs.cast());
        env.mem.free(data);
    }

    #[test]
    fn phase28_context_arcs_append_to_latest_subpath_and_transform_once() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let data = env.mem.calloc(16 * 8);
        let ctx = CGBitmapContextCreate(env,data,16,8,8,16,Ptr::null(),kCGImageAlphaOnly);
        CGContextTranslateCTM(env,ctx,4.,0.);
        CGContextSetRGBFillColor(env,ctx,1.,1.,1.,1.);
        CGContextMoveToPoint(env,ctx,0.,0.);
        CGContextMoveToPoint(env,ctx,0.,4.);
        CGContextAddArcToPoint(env,ctx,0.,8.,8.,8.,4.);
        let path = env.objc.borrow::<CGContextHostObject>(ctx).path;
        let current = super::super::cg_path::CGPathGetCurrentPoint(env,path);
        assert!((current.x-4.).abs()<0.01 && (current.y-8.).abs()<0.01);
        CGContextAddLineToPoint(env,ctx,8.,8.);
        CGContextAddLineToPoint(env,ctx,8.,0.);
        CGContextAddLineToPoint(env,ctx,0.,0.);
        CGContextClosePath(env,ctx);
        CGContextFillPath(env,ctx);
        let bytes=env.mem.bytes_at(data.cast(),16*8);
        assert_eq!(bytes[4],0);
        assert!(bytes[9]>245 && bytes[4*16+5]>245);
        assert_eq!(bytes[4*16+2],0);
        assert_eq!(bytes[4*16+13],0);
        CGContextRelease(env,ctx);
        env.mem.free(data);
    }

    #[test]
    fn phase28_group_applies_alpha_once_restores_target_and_honors_padding() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let data = env.mem.alloc(4);
        env.mem.bytes_at_mut(data.cast(), 4).copy_from_slice(&[0, 0, 0, 123]);
        let ctx = CGBitmapContextCreate(env, data, 3, 1, 8, 4, Ptr::null(), kCGImageAlphaOnly);
        let area = |x| CGRect { origin: CGPoint { x, y: 0. }, size: CGSize { width: 2., height: 1. } };
        CGContextSetRGBFillColor(env,ctx,1.,0.,0.,1.);
        CGContextSetAlpha(env, ctx, 0.5);
        CGContextSaveGState(env,ctx);
        CGContextSetAlpha(env,ctx,0.1);
        CGContextRestoreGState(env,ctx);
        CGContextBeginTransparencyLayer(env,ctx,Ptr::null());
        CGContextFillRect(env,ctx,area(0.));
        CGContextBeginTransparencyLayer(env,ctx,Ptr::null());
        CGContextFillRect(env,ctx,area(1.));
        CGContextEndTransparencyLayer(env,ctx);
        assert_eq!(env.mem.bytes_at(data.cast(),4),[0,0,0,123]);
        CGContextEndTransparencyLayer(env,ctx);
        assert_eq!(env.mem.bytes_at(data.cast(),4),[127,127,127,123]);
        CGContextFillRect(env,ctx,area(0.));
        assert_eq!(env.mem.bytes_at(data.cast(),4),[191,191,127,123]);
        CGContextBeginTransparencyLayer(env,ctx,Ptr::null());
        CGContextRelease(env,ctx);
        assert_eq!(env.mem.bytes_at(data.cast(),4),[191,191,127,123]);
        env.mem.free(data);
    }

    #[test]
    fn phase28_group_opacity_respects_an_opaque_target_and_clip() {
        use crate::frameworks::core_graphics::{
            cg_color_space::{CGColorSpaceCreateDeviceRGB, CGColorSpaceRelease},
            cg_image::kCGImageAlphaNoneSkipLast,
        };
        let env = &mut Environment::new_fake_for_test_with_thread();
        let data = env.mem.calloc(12);
        let rgb = CGColorSpaceCreateDeviceRGB(env);
        let ctx = CGBitmapContextCreate(env,data,2,1,8,12,rgb,kCGImageAlphaNoneSkipLast);
        CGColorSpaceRelease(env,rgb);
        let area = |w| CGRect { origin: CGPoint::default(), size: CGSize { width:w, height:1. } };
        CGContextSetRGBFillColor(env,ctx,0.,0.,1.,1.);
        CGContextFillRect(env,ctx,area(2.));
        CGContextClipToRect(env,ctx,area(1.));
        CGContextSetAlpha(env,ctx,0.5);
        CGContextBeginTransparencyLayer(env,ctx,Ptr::null());
        CGContextSetRGBFillColor(env,ctx,1.,0.,0.,1.);
        CGContextFillRect(env,ctx,area(2.));
        CGContextEndTransparencyLayer(env,ctx);
        let row = env.mem.bytes_at(data.cast(),12);
        assert!((175..=195).contains(&row[0]) && (175..=195).contains(&row[2]));
        assert!(row[4] == 0 && row[6] >= 253);
        assert_eq!(&row[8..], &[0;4]);
        CGContextRelease(env,ctx);
        env.mem.free(data);
    }

    #[test]
    fn phase28_group_rgba_shadow_is_cast_once_by_overlapping_draws() {
        use crate::frameworks::core_graphics::{
            cg_color_space::{CGColorSpaceCreateDeviceRGB, CGColorSpaceRelease},
            cg_image::kCGImageAlphaPremultipliedLast,
        };
        let env = &mut Environment::new_fake_for_test_with_thread();
        let data = env.mem.calloc(16);
        let rgb = CGColorSpaceCreateDeviceRGB(env);
        let ctx = CGBitmapContextCreate(env,data,3,1,8,16,rgb,kCGImageAlphaPremultipliedLast);
        CGColorSpaceRelease(env,rgb);
        let area = CGRect { origin: CGPoint::default(), size: CGSize { width: 1., height: 1. } };
        CGContextSetShadow(env,ctx,CGSize { width:1., height:0. },0.);
        CGContextBeginTransparencyLayer(env,ctx,Ptr::null());
        CGContextSetRGBFillColor(env,ctx,1.,0.,0.,1.);
        CGContextFillRect(env,ctx,area);
        CGContextSetRGBFillColor(env,ctx,0.,1.,0.,1.);
        CGContextFillRect(env,ctx,area);
        CGContextEndTransparencyLayer(env,ctx);
        let row = env.mem.bytes_at(data.cast(),16);
        assert!(row[1] >= 253 && row[3] == 255);
        assert!((84..=86).contains(&row[7]));
        assert_eq!(&row[8..], &[0;8]);
        CGContextRelease(env,ctx);
        env.mem.free(data);
    }

    #[test]
    fn phase28_clip_bounds_follow_saved_device_clip_and_current_user_space() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let data = env.mem.alloc(32);
        let ctx = CGBitmapContextCreate(env, data, 8, 4, 8, 8, Ptr::null(), kCGImageAlphaOnly);
        let rect = |x,y,width,height| CGRect { origin: CGPoint{x,y}, size: CGSize{width,height} };
        assert_eq!(CGContextGetClipBoundingBox(env, ctx), rect(0.,0.,8.,4.));
        CGContextSaveGState(env, ctx);
        CGContextClipToRect(env, ctx, rect(2.,1.,10.,2.));
        CGContextScaleCTM(env, ctx, 2.,1.);
        assert_eq!(CGContextGetClipBoundingBox(env, ctx), rect(1.,1.,3.,2.));
        CGContextClipToRect(env, ctx, rect(4.,0.,1.,2.));
        assert_eq!(CGContextGetClipBoundingBox(env, ctx), crate::frameworks::core_graphics::cg_geometry::CGRectNull);
        CGContextRestoreGState(env, ctx);
        assert_eq!(CGContextGetClipBoundingBox(env, ctx), rect(0.,0.,8.,4.));
        CGContextRelease(env, ctx);
        env.mem.free(data);
    }

    #[test]
    fn phase28_line_width_survives_nested_graphics_states() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let data = env.mem.alloc(16);
        let ctx = CGBitmapContextCreate(env, data, 4, 4, 8, 4, Ptr::null(), kCGImageAlphaOnly);
        assert_eq!(env.objc.borrow::<CGContextHostObject>(ctx).line_width, 1.0);
        CGContextSaveGState(env, ctx);
        CGContextSetLineWidth(env, ctx, 0.375);
        CGContextSetLineWidth(env, ctx, 0.0);
        assert_eq!(env.objc.borrow::<CGContextHostObject>(ctx).line_width, 0.375);
        CGContextSaveGState(env, ctx);
        CGContextSetLineWidth(env, ctx, 2.0);
        CGContextRestoreGState(env, ctx);
        assert_eq!(env.objc.borrow::<CGContextHostObject>(ctx).line_width, 0.375);
        CGContextRestoreGState(env, ctx);
        assert_eq!(env.objc.borrow::<CGContextHostObject>(ctx).line_width, 1.0);
        CFRelease(env, ctx);
        env.mem.free(data);
    }

    #[test]
    fn phase26_mask_alpha_intersects_restores_and_owns_coverage() {
        use crate::frameworks::core_graphics::cg_image::{CGImageRelease, from_image};
        use crate::image::Image;
        let env = &mut Environment::new_fake_for_test_with_thread();
        let data = env.mem.alloc(6);
        env.mem.bytes_at_mut(data.cast(), 6).copy_from_slice(&[0, 0, 19, 0, 0, 29]);
        let ctx = CGBitmapContextCreate(env, data, 2, 2, 8, 3, Ptr::null(), kCGImageAlphaOnly);
        let area = CGRect {
            origin: CGPoint { x: 0.0, y: 0.0 },
            size: CGSize { width: 2.0, height: 2.0 },
        };
        let mask = from_image(env, Image::from_pixel_vec(vec![
            0,0,0,255, 0,0,0,0, 0,0,0,128, 0,0,0,64,
        ], (2, 2)));
        CGContextSetRGBFillColor(env, ctx, 1.0, 0.0, 0.0, 1.0);
        CGContextSaveGState(env, ctx);
        CGContextClipToMask(env, ctx, area, mask);
        CGContextSaveGState(env, ctx);
        CGContextClipToMask(env, ctx, area, mask);
        CGImageRelease(env, mask);
        CGContextFillRect(env, ctx, area);
        assert_eq!(env.mem.bytes_at(data.cast(), 6), [255, 0, 19, 64, 16, 29]);
        CGContextRestoreGState(env, ctx);
        env.mem.bytes_at_mut(data.cast(), 6).fill(255);
        CGContextClearRect(env, ctx, area);
        let pixels = env.mem.bytes_at(data.cast(), 6);
        assert_eq!(pixels[0..3], [0, 255, 255]);
        assert!(pixels[3].abs_diff(127) <= 1 && pixels[4].abs_diff(191) <= 1);
        CGContextRestoreGState(env, ctx);
        CGContextFillRect(env, ctx, area);
        assert_eq!(env.mem.bytes_at(data.cast(), 6), [255; 6]);
        CFRelease(env, ctx);
        env.mem.free(data);
    }

    #[test]
    fn phase26_gray_clip_uses_frozen_coordinates_and_normal_samples() {
        use crate::frameworks::core_graphics::cg_image::{CGImageRelease, from_gray_snapshot};
        use crate::image::Image;
        let env = &mut Environment::new_fake_for_test_with_thread();
        let data = env.mem.alloc(6);
        env.mem.bytes_at_mut(data.cast(), 6).fill(0);
        let ctx = CGBitmapContextCreate(env, data, 3, 2, 8, 3, Ptr::null(), kCGImageAlphaOnly);
        let area = CGRect {
            origin: CGPoint { x: 0.0, y: 0.0 },
            size: CGSize { width: 2.0, height: 2.0 },
        };
        let mask = from_gray_snapshot(env, Image::from_pixel_vec(vec![
            0,0,0,255, 255,255,255,255,
        ], (1, 2)));
        CGContextTranslateCTM(env, ctx, 1.0, 2.0);
        CGContextScaleCTM(env, ctx, 1.0, -1.0);
        CGContextClipToMask(env, ctx, area, mask);
        CGImageRelease(env, mask);
        CGContextScaleCTM(env, ctx, 1.0, -1.0);
        CGContextTranslateCTM(env, ctx, -1.0, -2.0);
        CGContextClipToRect(env, ctx, area);
        CGContextSetRGBFillColor(env, ctx, 0.0, 0.0, 1.0, 1.0);
        let mut full = area;
        full.size.width = 3.0;
        CGContextFillRect(env, ctx, full);
        assert_eq!(env.mem.bytes_at(data.cast(), 6), [0, 255, 0, 0, 0, 0]);
        CFRelease(env, ctx);
        env.mem.free(data);
    }

    #[test]
    fn phase16_empty_bitmap_setup_does_not_mutate_parent() {
        use crate::frameworks::uikit::ui_graphics::{
            UIGraphicsGetCurrentContext, UIGraphicsPopContext, UIGraphicsPushContext,
        };
        let env = &mut Environment::new_fake_for_test_with_thread();
        let parent = CGBitmapContextCreate(
            env, Ptr::null(), 3, 5, 8, 0, Ptr::null(), kCGImageAlphaOnly,
        );
        UIGraphicsPushContext(env, parent);
        CGContextSetGrayFillColor(env, parent, 0.25, 0.5);
        let saved = CGContextGetCTM(env, parent);
        let empty = CGBitmapContextCreate(
            env, Ptr::null(), 0, 0, 8, 0, Ptr::null(), kCGImageAlphaOnly,
        );
        assert!(empty.is_null());
        CGContextSetGrayFillColor(env, empty, 1.0, 1.0);
        CGContextTranslateCTM(env, empty, 0.0, 5.0);
        CGContextScaleCTM(env, empty, 1.0, -1.0);
        UIGraphicsPushContext(env, empty);
        assert!(UIGraphicsGetCurrentContext(env).is_null());
        UIGraphicsPopContext(env);
        assert_eq!(UIGraphicsGetCurrentContext(env), parent);
        assert_eq!(CGContextGetCTM(env, parent), saved);
        assert_eq!(
            env.objc.borrow::<CGContextHostObject>(parent).rgb_fill_color,
            (0.25, 0.25, 0.25, 0.5)
        );
        UIGraphicsPopContext(env);
        CGContextRelease(env, parent);
    }

    #[test]
    fn development_255_miter_limit_setter_is_exported() {
        assert!(FUNCTIONS
            .iter()
            .any(|(name, _)| *name == "_CGContextSetMiterLimit"));
    }

    #[test]
    fn line_join_and_rendering_intent_follow_save_restore_state() {
        let mut env = Environment::new_fake_for_test();
        let context = CGBitmapContextCreate(
            &mut env,
            Ptr::null(),
            2,
            2,
            8,
            0,
            Ptr::null(),
            kCGImageAlphaOnly,
        );
        CGContextSetLineJoin(&mut env, context, kCGLineJoinRound);
        CGContextSetRenderingIntent(
            &mut env,
            context,
            K_CG_RENDERING_INTENT_RELATIVE_COLORIMETRIC,
        );
        CGContextSaveGState(&mut env, context);
        CGContextSetLineJoin(&mut env, context, kCGLineJoinBevel);
        CGContextSetRenderingIntent(&mut env, context, K_CG_RENDERING_INTENT_SATURATION);
        CGContextRestoreGState(&mut env, context);

        let state = env.objc.borrow::<CGContextHostObject>(context);
        assert_eq!(state.line_join, kCGLineJoinRound);
        assert_eq!(
            state.rendering_intent,
            K_CG_RENDERING_INTENT_RELATIVE_COLORIMETRIC
        );
        CGContextRelease(&mut env, context);
    }
}

fn CGContextShowGlyphs(
    env: &mut Environment,
    context: CGContextRef,
    glyphs: ConstPtr<CGGlyph>,
    count: GuestUSize,
) {
    if count == 0 {
        return;
    }
    let pos = CGContextGetTextPosition(env, context);
    CGContextShowGlyphsAtPoint(env, context, pos.x, pos.y, glyphs, count);
}

fn CGContextShowGlyphsAtPoint(
    env: &mut Environment,
    context: CGContextRef,
    x: CGFloat,
    y: CGFloat,
    glyphs: ConstPtr<CGGlyph>,
    count: GuestUSize,
) {
    let mut glyph_ids = Vec::new();
    for i in 0..count {
        let glyph_id = env.mem.read(glyphs + i);
        glyph_ids.push(rusttype::GlyphId(glyph_id));
    }
    CGContextShowGlyphIdsAtPoint(env, context, x, y, glyph_ids)
}

fn CGContextShowTextAtPoint(
    env: &mut Environment,
    context: CGContextRef,
    x: CGFloat,
    y: CGFloat,
    text: ConstPtr<u8>,
    length: GuestUSize,
) {
    let encoding = env
        .objc
        .borrow::<CGContextHostObject>(context)
        .text_encoding;
    let bytes = env.mem.bytes_at(text.cast(), length).to_vec();
    let font_ref = env.objc.borrow::<CGContextHostObject>(context).font;
    if font_ref.is_null() {
        log!("CGContextShowTextAtPoint called without a selected font");
        return;
    }
    let font = &env.objc.borrow::<CGFontHostObject>(font_ref).font;
    let glyph_ids = match encoding {
        // Font-specific text treats each byte as the font's glyph index.
        kCGEncodingFontSpecific => bytes
            .into_iter()
            .map(|byte| rusttype::GlyphId(byte.into()))
            .collect(),
        kCGEncodingMacRoman => decode_mac_roman(&bytes)
            .into_iter()
            .map(|unit| font.glyph_id_for_char(unit))
            .collect(),
        _ => unreachable!(),
    };
    CGContextShowGlyphIdsAtPoint(env, context, x, y, glyph_ids)
}

fn decode_mac_roman(bytes: &[u8]) -> Vec<u16> {
    let encoding = Encoding::for_label(b"macintosh").expect("encoding_rs has Macintosh");
    let (decoded, _, _) = encoding.decode(bytes);
    decoded.encode_utf16().collect()
}

fn CGContextShowGlyphIdsAtPoint(
    env: &mut Environment,
    context: CGContextRef,
    x: CGFloat,
    y: CGFloat,
    glyph_ids: Vec<rusttype::GlyphId>,
) {
    let (text_drawing_mode, font_ref, font_size, text_transform) = {
        let host = env.objc.borrow::<CGContextHostObject>(context);
        (
            host.text_drawing_mode,
            host.font,
            host.font_size,
            host.text_transform.unwrap_or(CGAffineTransformIdentity),
        )
    };
    if font_ref.is_null() {
        log!("CGContext text drawing called without a selected font");
        return;
    }

    let horizontal_advance = env
        .objc
        .borrow::<CGFontHostObject>(font_ref)
        .font
        .glyphs_horizontal_advance(font_size, glyph_ids.iter().copied());
    let origin = CGPoint { x, y };
    let text_position = advanced_text_position(origin, horizontal_advance, text_transform);
    env.objc
        .borrow_mut::<CGContextHostObject>(context)
        .text_position = text_position;

    if matches!(text_drawing_mode, kCGTextInvisible | kCGTextClip) {
        return;
    }
    if !text_mode_draws_fill(text_drawing_mode) {
        if matches!(text_drawing_mode, kCGTextStroke | kCGTextStrokeClip) {
            log!("TODO: stroke-only Core Graphics text drawing");
        }
        // Stroke-only modes are valid, but touchHLE does not rasterize them.
        return;
    }
    if matches!(text_drawing_mode, kCGTextFillClip | kCGTextFillStrokeClip) {
        log!("TODO: Core Graphics text clipping");
    }

    let font = &env.objc.borrow::<CGFontHostObject>(font_ref).font;

    let mut drawer = CGBitmapContextDrawer::new(&env.objc, &mut env.mem, context);
    let fill_color = drawer.rgb_fill_color();

    drawer.paint(|drawer| {
        font.draw_glyphs(
            font_size,
            glyph_ids.iter().copied(),
            (x, y),
            text_transform,
            |raster_glyph| {
                uikit::ui_font::draw_font_glyph(
                    drawer,
                    raster_glyph,
                    fill_color,
                    /* clip_x: */ None,
                    /* clip_y: */ None,
                )
            },
        );
    });

}

fn CGContextShowGlyphsAtPositions(
    env: &mut Environment,
    context: CGContextRef,
    glyphs: ConstPtr<CGGlyph>,
    positions: ConstPtr<CGPoint>,
    count: GuestUSize,
) {
    let text_transform = env
        .objc
        .borrow::<CGContextHostObject>(context)
        .text_transform
        .unwrap_or(CGAffineTransformIdentity);
    assert!(text_transform.tx == 0.0 && text_transform.ty == 0.0); // TODO

    for i in 0..count {
        let glyph_ptr = glyphs + i;
        let point = env.mem.read(positions + i);
        let transformed_point = text_transform.apply_to_point(point);
        CGContextShowGlyphsAtPoint(
            env,
            context,
            transformed_point.x,
            transformed_point.y,
            glyph_ptr,
            1,
        );
    }
}

fn CGContextSetLineCap(env: &mut Environment, context: CGContextRef, cap: CGLineCap) {
    log_dbg!("CGContextSetLineCap({:?}, {})", context, cap);

    assert!(cap == kCGLineCapButt || cap == kCGLineCapRound || cap == kCGLineCapSquare);
    env.objc.borrow_mut::<CGContextHostObject>(context).line_cap = cap;
}

fn CGContextSetLineJoin(env: &mut Environment, context: CGContextRef, join: CGLineJoin) {
    assert!(matches!(
        join,
        kCGLineJoinMiter | kCGLineJoinRound | kCGLineJoinBevel
    ));
    env.objc
        .borrow_mut::<CGContextHostObject>(context)
        .line_join = join;
}

fn CGContextSetMiterLimit(env: &mut Environment, context: CGContextRef, limit: CGFloat) {
    assert!(limit > 0.0 && limit.is_finite());
    env.objc
        .borrow_mut::<CGContextHostObject>(context)
        .miter_limit = limit;
}

fn CGContextSetRenderingIntent(
    env: &mut Environment,
    context: CGContextRef,
    intent: CGColorRenderingIntent,
) {
    assert!(matches!(
        intent,
        K_CG_RENDERING_INTENT_DEFAULT
            | K_CG_RENDERING_INTENT_ABSOLUTE_COLORIMETRIC
            | K_CG_RENDERING_INTENT_RELATIVE_COLORIMETRIC
            | K_CG_RENDERING_INTENT_PERCEPTUAL
            | K_CG_RENDERING_INTENT_SATURATION
    ));
    // The bitmap backend works in one RGB space, so the intent currently has
    // no additional conversion to select. It is nevertheless part of the
    // graphics state and must survive save/restore correctly.
    env.objc
        .borrow_mut::<CGContextHostObject>(context)
        .rendering_intent = intent;
}

fn CGContextSetLineWidth(env: &mut Environment, context: CGContextRef, width: CGFloat) {
    log_dbg!("CGContextSetLineWidth({:?}, {})", context, width);

    // Preserve the last usable stroke width for zero-width requests. This
    // matches the tested fallback without changing positive fractional widths.
    if width == 0.0 {
        return;
    }
    assert!(width > 0.0);
    env.objc
        .borrow_mut::<CGContextHostObject>(context)
        .line_width = width;
}

fn CGContextSetStrokeColorWithColor(
    env: &mut Environment,
    context: CGContextRef,
    color: CGColorRef,
) {
    let (r, g, b, a) = cg_color::to_rgba(&env.objc, color);
    CGContextSetRGBStrokeColor(env, context, r, g, b, a)
}

// Store all segments in user space. The renderer transforms the whole
// path when filling, clipping or stroking it.
fn writable_path(env: &mut Environment, context: CGContextRef) -> CGMutablePathRef {
    if env.objc.borrow::<CGContextHostObject>(context).path.is_null() {
        CGContextBeginPath(env, context);
    }
    env.objc.borrow::<CGContextHostObject>(context).path
}

fn CGContextMoveToPoint(env: &mut Environment, context: CGContextRef, x: CGFloat, y: CGFloat) {
    let path = writable_path(env, context);
    super::cg_path::CGPathMoveToPoint(env, path, ConstPtr::null(), x, y);
}

fn CGContextAddLineToPoint(env: &mut Environment, context: CGContextRef, x: CGFloat, y: CGFloat) {
    let path = writable_path(env, context);
    super::cg_path::CGPathAddLineToPoint(env, path, ConstPtr::null(), x, y);
}

fn CGContextAddArc(
    env: &mut Environment, context: CGContextRef,
    x: CGFloat, y: CGFloat, radius: CGFloat, start: CGFloat, end: CGFloat, clockwise: i32,
) {
    let path = writable_path(env, context);
    super::cg_path::CGPathAddArc(env, path, ConstPtr::null(), x, y, radius, start, end, clockwise != 0);
}

fn CGContextAddEllipseInRect(
    env: &mut Environment, context: CGContextRef,
    rect: CGRect,
) {
    let path = writable_path(env, context);
    super::cg_path::CGPathAddEllipseInRect(env, path, ConstPtr::null(), rect);
}

fn CGContextAddCurveToPoint(
    env: &mut Environment, context: CGContextRef,
    c1x: CGFloat, c1y: CGFloat, c2x: CGFloat, c2y: CGFloat, x: CGFloat, y: CGFloat,
) {
    let path = writable_path(env, context);
    super::cg_path::CGPathAddCurveToPoint(env, path, ConstPtr::null(), c1x, c1y, c2x, c2y, x, y);
}

fn CGContextAddQuadCurveToPoint(
    env: &mut Environment, context: CGContextRef,
    cx: CGFloat, cy: CGFloat, x: CGFloat, y: CGFloat,
) {
    let path = writable_path(env, context);
    super::cg_path::CGPathAddQuadCurveToPoint(env, path, ConstPtr::null(), cx, cy, x, y);
}

fn CGContextAddLines(
    env: &mut Environment, context: CGContextRef,
    points: ConstPtr<CGPoint>, count: GuestUSize,
) {
    let path = writable_path(env, context);
    super::cg_path::CGPathAddLines(env, path, ConstPtr::null(), points, count);
}

fn CGContextAddArcToPoint(
    env: &mut Environment,
    context: CGContextRef,
    x1: CGFloat,
    y1: CGFloat,
    x2: CGFloat,
    y2: CGFloat,
    radius: CGFloat,
) {
    let path = writable_path(env, context);
    super::cg_path::CGPathAddArcToPoint(env, path, ConstPtr::null(), x1, y1, x2, y2, radius);
}

fn CGContextAddRect(env: &mut Environment, ctx: CGContextRef, rect: CGRect) {
    let CGPoint { x, y } = rect.origin;
    let CGSize { width, height } = rect.size;
    CGContextMoveToPoint(env, ctx, x, y);
    CGContextAddLineToPoint(env, ctx, x + width, y);
    CGContextAddLineToPoint(env, ctx, x + width, y + height);
    CGContextAddLineToPoint(env, ctx, x, y + height);
    CGContextClosePath(env, ctx);
}

fn CGContextClosePath(env: &mut Environment, context: CGContextRef) {
    log_dbg!("CGContextClosePath({:?})", context);
    let path = env.objc.borrow::<CGContextHostObject>(context).path;
    if !path.is_null() {
        CGPathCloseSubpath(env, path);
    }
}

/// Append a path object to the context's current path without drawing it.
///
/// Core Graphics path objects are immutable from the caller's perspective, so
/// the context must copy the elements rather than retain the source as its
/// mutable current path. Coordinates remain in user space here; the context's
/// transform is applied later when the current path is rendered.
fn CGContextAddPath(env: &mut Environment, context: CGContextRef, path: CGMutablePathRef) {
    log_dbg!("CGContextAddPath({:?}, {:?})", context, path);
    assert!(!path.is_null());

    let mut current_path = env.objc.borrow::<CGContextHostObject>(context).path;
    if current_path.is_null() {
        current_path = CGPathCreateMutable(env);
        env.objc.borrow_mut::<CGContextHostObject>(context).path = current_path;
    }
    super::cg_path::CGPathAddPath(env, current_path, crate::mem::ConstPtr::null(), path);
}



#[cfg(test)]
mod clipping_tests {
    use super::*;

    fn point(x: CGFloat, y: CGFloat) -> CGPoint {
        CGPoint { x, y }
    }

    #[test]
    fn nonzero_winding_combines_subpaths_and_honors_holes() {
        let outer = vec![
            point(0.0, 0.0),
            point(10.0, 0.0),
            point(10.0, 10.0),
            point(0.0, 10.0),
        ];
        let reverse_inner = vec![
            point(3.0, 3.0),
            point(3.0, 7.0),
            point(7.0, 7.0),
            point(7.0, 3.0),
        ];
        let clip = ClipPath::from_subpaths(vec![outer, reverse_inner]);

        assert!(clip.contains(point(1.0, 1.0)));
        assert!(!clip.contains(point(5.0, 5.0)));
        assert!(!clip.contains(point(11.0, 5.0)));
    }

    #[test]
    fn current_path_points_are_frozen_in_transformed_device_space() {
        let elements = vec![
            CGPathElement {
                points: vec![point(0.0, 0.0)],
                r#type: kCGPathElementMoveToPoint,
            },
            CGPathElement {
                points: vec![point(2.0, 0.0)],
                r#type: kCGPathElementAddLineToPoint,
            },
            CGPathElement {
                points: vec![point(2.0, 2.0)],
                r#type: kCGPathElementAddLineToPoint,
            },
            CGPathElement {
                points: vec![point(0.0, 2.0)],
                r#type: kCGPathElementAddLineToPoint,
            },
        ];
        let clip =
            clip_path_from_elements(&elements, CGAffineTransform::make_translation(5.0, 7.0))
                .unwrap();

        assert!(clip.contains(point(6.0, 8.0)));
        assert!(!clip.contains(point(1.0, 1.0)));
    }
}

pub const FUNCTIONS: FunctionExports = &[
    export_c_func!(CGContextBeginPath(_)),
    export_c_func!(CGContextDrawLinearGradient(_, _, _, _, _)),
    export_c_func!(CGContextFlush(_)),
    export_c_func!(CGContextRetain(_)),
    export_c_func!(CGContextSelectFont(_, _, _, _)),
    export_c_func!(CGContextRelease(_)),
    export_c_func!(CGContextSetBlendMode(_, _)),
    export_c_func!(CGContextSetFillColor(_, _)),
    export_c_func!(CGContextSetStrokeColor(_, _)),
    export_c_func!(CGContextSetStrokeColorSpace(_, _)),
    export_c_func!(CGContextSetFillColorSpace(_, _)),
    export_c_func!(CGContextSetCharacterSpacing(_, _)),
    export_c_func!(CGContextSetFillColorWithColor(_, _)),
    export_c_func!(CGContextSetRGBFillColor(_, _, _, _, _)),
    export_c_func!(CGContextSetGrayFillColor(_, _, _)),
    export_c_func!(CGContextSetGrayStrokeColor(_, _, _)),
    export_c_func!(CGContextSetStrokeColorWithColor(_, _)),
    export_c_func!(CGContextSetRGBStrokeColor(_, _, _, _, _)),
    export_c_func!(CGContextSetShadow(_, _, _)),
    export_c_func!(CGContextSetShadowWithColor(_, _, _, _)),
    export_c_func!(CGContextFillRect(_, _)),
    export_c_func!(CGContextFillPath(_)),
    export_c_func!(CGContextEOFillPath(_)),
    export_c_func!(CGContextDrawPath(_, _)),
    export_c_func!(CGContextClearRect(_, _)),
    export_c_func!(CGContextClip(_)),
    export_c_func!(CGContextEOClip(_)),
    export_c_func!(CGContextClipToRect(_, _)),
    export_c_func!(CGContextClipToMask(_, _, _)),
    export_c_func!(CGContextConcatCTM(_, _)),
    export_c_func!(CGContextGetClipBoundingBox(_)),
    export_c_func!(CGContextGetCTM(_)),
    export_c_func!(CGContextGetUserSpaceToDeviceSpaceTransform(_)),
    export_c_func!(CGContextRotateCTM(_, _)),
    export_c_func!(CGContextScaleCTM(_, _, _)),
    export_c_func!(CGContextTranslateCTM(_, _, _)),
    export_c_func!(CGContextDrawImage(_, _, _)),
    export_c_func!(CGContextSaveGState(_)),
    export_c_func!(CGContextRestoreGState(_)),
    export_c_func!(CGContextSetInterpolationQuality(_, _)),
    export_c_func!(CGContextSetAllowsAntialiasing(_, _)),
    export_c_func!(CGContextSetShouldAntialias(_, _)),
    export_c_func!(CGContextSetShouldSmoothFonts(_, _)),
    export_c_func!(CGContextSetAlpha(_, _)),
    export_c_func!(CGContextBeginTransparencyLayer(_, _)),
    export_c_func!(CGContextEndTransparencyLayer(_)),
    export_c_func!(CGContextSetFont(_, _)),
    export_c_func!(CGContextSetFontSize(_, _)),
    export_c_func!(CGContextSetTextDrawingMode(_, _)),
    export_c_func!(CGContextSetTextMatrix(_, _)),
    export_c_func!(CGContextSetTextPosition(_, _, _)),
    export_c_func!(CGContextGetTextPosition(_)),
    export_c_func!(CGContextShowGlyphs(_, _, _)),
    export_c_func!(CGContextShowGlyphsAtPoint(_, _, _, _, _)),
    export_c_func!(CGContextShowGlyphsAtPositions(_, _, _, _)),
    export_c_func!(CGContextShowTextAtPoint(_, _, _, _, _)),
    export_c_func!(CGContextSetLineCap(_, _)),
    export_c_func!(CGContextSetLineJoin(_, _)),
    export_c_func!(CGContextSetMiterLimit(_, _)),
    export_c_func!(CGContextSetRenderingIntent(_, _)),
    export_c_func!(CGContextSetLineWidth(_, _)),
    export_c_func!(CGContextAddRect(_, _)),
    export_c_func!(CGContextMoveToPoint(_, _, _)),
    export_c_func!(CGContextAddLineToPoint(_, _, _)),
    export_c_func!(CGContextAddArc(_, _, _, _, _, _, _)),
    export_c_func!(CGContextAddEllipseInRect(_, _)),
    export_c_func!(CGContextAddCurveToPoint(_, _, _, _, _, _, _)),
    export_c_func!(CGContextAddQuadCurveToPoint(_, _, _, _, _)),
    export_c_func!(CGContextAddLines(_, _, _)),
    export_c_func!(CGContextAddArcToPoint(_, _, _, _, _, _)),
    export_c_func!(CGContextClosePath(_)),
    export_c_func!(CGContextAddPath(_, _)),
    export_c_func!(CGContextStrokePath(_)),
    export_c_func!(CGContextStrokeLineSegments(_, _, _)),
    export_c_func!(CGContextReplacePathWithStrokedPath(_)),
    export_c_func!(CGContextStrokeRect(_, _)),
    export_c_func!(CGContextStrokeRectWithWidth(_, _, _)),
    export_c_func!(CGContextFillEllipseInRect(_, _)),
];
