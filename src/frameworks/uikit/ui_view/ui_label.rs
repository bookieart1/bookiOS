/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! `UILabel`.

use crate::frameworks::core_graphics::cg_context::{CGContextRef, CGContextSetRGBFillColor};
use crate::frameworks::core_graphics::{CGFloat, CGPoint, CGRect, CGSize};
use crate::frameworks::foundation::ns_string::get_static_str;
use crate::frameworks::foundation::NSInteger;
use crate::frameworks::uikit::ui_color;
use crate::frameworks::uikit::ui_font::{
    UILineBreakMode, UILineBreakModeTailTruncation, UITextAlignment, UITextAlignmentCenter,
    UITextAlignmentLeft, UITextAlignmentRight,
};

fn measure_label(env: &mut crate::Environment, this: id, size: CGSize, number_of_lines: NSInteger) -> CGSize {
    let text: id = msg![env; this text];
    if text == nil {
        return CGSize { width: 0.0, height: 0.0 };
    }
    let font: id = msg![env; this font];

    let mut calculated_size: CGSize = if number_of_lines == 1 {
        msg![env; text sizeWithFont:font]
    } else {
        msg![env; text sizeWithFont:font
                  constrainedToSize:size
                      lineBreakMode:(env.objc.borrow::<UILabelHostObject>(this).line_break_mode)]
    };

    if number_of_lines > 0 {
        let line_height: CGFloat = msg![env; font lineHeight];
        let max_height = (number_of_lines as CGFloat) * line_height;
        if calculated_size.height > max_height {
            calculated_size.height = max_height;
        }
    }

    calculated_size
}

fn aligned_text_rect(bounds: CGRect, measured: CGSize, alignment: UITextAlignment) -> CGRect {
    let width = measured.width.min(bounds.size.width).max(0.0);
    let height = measured.height.min(bounds.size.height).max(0.0);
    let factor = match alignment {
        UITextAlignmentCenter => 0.5,
        UITextAlignmentRight => 1.0,
        _ => 0.0,
    };
    CGRect {
        origin: CGPoint {
            x: bounds.origin.x + (bounds.size.width - width) * factor,
            y: bounds.origin.y + (bounds.size.height - height) * 0.5,
        },
        size: CGSize { width, height },
    }
}

#[test]
fn phase28_label_rect_preserves_origin_and_limits() {
    let bounds = CGRect { origin: CGPoint { x: 3.0, y: 7.0 }, size: CGSize { width: 60.0, height: 30.0 } };
    for (alignment, x) in [(UITextAlignmentLeft, 3.0), (UITextAlignmentCenter, 23.0), (UITextAlignmentRight, 43.0)] {
        let rect = aligned_text_rect(bounds, CGSize { width: 20.0, height: 10.0 }, alignment);
        assert_eq!((rect.origin.x, rect.origin.y), (x, 17.0));
    }
    let rect = aligned_text_rect(bounds, CGSize { width: 90.0, height: 40.0 }, UITextAlignmentRight);
    assert_eq!((rect.size.width, rect.size.height), (60.0, 30.0));
}

#[cfg(test)]
mod development_255_tests {
    use super::*;
    use crate::objc::{msg, msg_class};
    use crate::Environment;

    #[test]
    fn phase28_keyed_label_preserves_omitted_unlimited_and_finite_rows() {
        use plist::{Dictionary, Uid, Value};
        let env = &mut Environment::new_fake_for_test_with_thread();
        let stack = env.mem.alloc(0x10000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        for (requested, expected) in [(None, 1i32), (Some(0i32), 0), (Some(5), 5)] {
            let mut label = Dictionary::new();
            label.insert("$class".into(), Value::Uid(Uid::new(2)));
            if let Some(lines) = requested {
                label.insert("UINumberOfLines".into(), Value::from(lines));
                label.insert("UIClipsToBounds".into(), Value::from(lines == 0));
                label.insert("UIFont".into(), Value::Uid(Uid::new(3)));
            }
            let mut font = Dictionary::new();
            font.insert("$class".into(), Value::Uid(Uid::new(4)));
            font.insert("UIFontPointSize".into(), Value::from(10.0f64));
            let mut font_class = Dictionary::new();
            font_class.insert("$classname".into(), Value::from("UIFont"));
            let mut class = Dictionary::new();
            class.insert("$classname".into(), Value::from("UILabel"));
            let mut top = Dictionary::new();
            top.insert("root".into(), Value::Uid(Uid::new(1)));
            let mut archive = Dictionary::new();
            archive.insert("$archiver".into(), Value::from("NSKeyedArchiver"));
            archive.insert("$version".into(), Value::from(100000u32));
            archive.insert("$top".into(), Value::Dictionary(top));
            archive.insert("$objects".into(), Value::Array(vec![
                Value::from("$null"), Value::Dictionary(label), Value::Dictionary(class),
                Value::Dictionary(font), Value::Dictionary(font_class)
            ]));
            let mut bytes = vec![];
            Value::Dictionary(archive).to_writer_binary(&mut bytes).unwrap();
            let count = bytes.len() as u32;
            let buffer = env.mem.alloc(count);
            env.mem.bytes_at_mut(buffer.cast(), count).copy_from_slice(&bytes);
            let ptr = buffer.cast_const();
            let data: id = msg_class![env; NSData dataWithBytes:ptr length:count];
            env.mem.free(buffer);
            let result: id = msg_class![env; NSKeyedUnarchiver unarchiveObjectWithData:data];
            let rows: NSInteger = msg![env; result numberOfLines];
            assert_eq!(rows, expected);
            let clip: bool = msg![env; result clipsToBounds];
            assert_eq!(clip, requested == Some(0));
            let font: id = msg![env; result font];
            let size: CGFloat = msg![env; font pointSize];
            assert_eq!(size, if requested.is_some() { 10.0 } else { 17.0 });
        }
        crate::objc::release(env, pool);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = 0;
        env.mem.free(stack);
    }

    #[test]
    fn development_255_label_baseline_adjustment_defaults_and_round_trips() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let stack = env.mem.alloc(0x1000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x1000;
        let label: id = msg_class![env; UILabel new];
        let default_value: UIBaselineAdjustment = msg![env; label baselineAdjustment];
        assert_eq!(default_value, 0);
        () = msg![env; label setBaselineAdjustment:2i32];
        let value: UIBaselineAdjustment = msg![env; label baselineAdjustment];
        assert_eq!(value, 2);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = 0;
        env.mem.free(stack);
    }

    #[test]
    fn development_255_label_init_supplies_historical_text_color() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let stack = env.mem.alloc(0x1000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x1000;
        let label: id = msg_class![env; UILabel new];
        let color: id = msg![env; label textColor];
        assert_ne!(color, nil);
        assert_eq!(ui_color::get_rgba(&env.objc, color), (0.0, 0.0, 0.0, 1.0));
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = 0;
        env.mem.free(stack);
    }
}
use crate::frameworks::uikit::ui_graphics::UIGraphicsGetCurrentContext;
use crate::objc::{
    id, impl_HostObject_with_superclass, msg, msg_class, msg_super, nil, objc_classes, release,
    retain, ClassExports, NSZonePtr,
};

type UIBaselineAdjustment = NSInteger;

pub struct UILabelHostObject {
    superclass: super::UIViewHostObject,
    /// `NSString*`
    text: id,
    /// `UIFont*`
    font: id,
    /// `UIColor*`
    text_color: id,
    /// `UIColor*`
    highlighted_text_color: id,
    /// Optional retained UIColor used by UILabel's historical shadow API.
    shadow_color: id,
    shadow_offset: CGSize,
    highlighted: bool,
    text_alignment: UITextAlignment,
    line_break_mode: UILineBreakMode,
    number_of_lines: NSInteger,
    adjusts_font_size_to_fit_width: bool,
    minimum_font_size: CGFloat,
    baseline_adjustment: UIBaselineAdjustment,
}
impl_HostObject_with_superclass!(UILabelHostObject);
impl Default for UILabelHostObject {
    fn default() -> Self {
        UILabelHostObject {
            superclass: Default::default(),
            text: nil,
            font: nil,
            text_color: nil,
            highlighted_text_color: nil,
            shadow_color: nil,
            shadow_offset: CGSize { width: 0.0, height: -1.0 },
            highlighted: false,
            text_alignment: UITextAlignmentLeft,
            line_break_mode: UILineBreakModeTailTruncation,
            number_of_lines: 1,
            adjusts_font_size_to_fit_width: false,
            minimum_font_size: 0.0,
            baseline_adjustment: 0,
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_label_text(
    env: &mut crate::Environment,
    context: CGContextRef,
    text: id,
    font: id,
    color: id,
    rect: CGRect,
    calculated_size: CGSize,
    single_line: bool,
    text_alignment: UITextAlignment,
    line_break_mode: UILineBreakMode,
) {
    let (r, g, b, a) = ui_color::get_rgba(&env.objc, color);
    CGContextSetRGBFillColor(env, context, r, g, b, a);
    let _size: CGSize = if single_line {
        let x_offset = match text_alignment {
            UITextAlignmentLeft => 0.0,
            UITextAlignmentCenter => 0.5,
            UITextAlignmentRight => 1.0,
            _ => unimplemented!(),
        };
        let point = CGPoint {
            x: rect.origin.x + x_offset * (rect.size.width - calculated_size.width),
            y: rect.origin.y,
        };
        msg![env; text drawAtPoint:point withFont:font]
    } else {
        msg![env; text drawInRect:rect
                         withFont:font
                    lineBreakMode:line_break_mode
                        alignment:text_alignment]
    };
}

pub const CLASSES: ClassExports = objc_classes! {

(env, this, _cmd);

@implementation UILabel: UIView

+ (id)allocWithZone:(NSZonePtr)_zone {
    let host_object = Box::<UILabelHostObject>::default();
    env.objc.alloc_object(this, host_object, &mut env.mem)
}

- (id)initWithCoder:(id)coder {
    let this: id = msg_super![env; this initWithCoder:coder];

    // setFont: retains the decoded font or supplies the default for nil.
    let font_key = get_static_str(env, "UIFont");
    let font: id = msg![env; coder decodeObjectForKey:font_key];
    () = msg![env; this setFont:font];

    // An omitted count means one line. An explicit zero means unlimited.
    // Keep programmatic labels and the archive's single-line default intact.
    let lines_key = get_static_str(env, "UINumberOfLines");
    if msg![env; coder containsValueForKey:lines_key] {
        let count: NSInteger = msg![env; coder decodeIntegerForKey:lines_key];
        if count >= 0 {
            () = msg![env; this setNumberOfLines:count];
        }
    }

    let key_ns_string = get_static_str(env, "UIText");
    let text: id = msg![env; coder decodeObjectForKey:key_ns_string];
    () = msg![env; this setText:text];

    let key_ns_string = get_static_str(env, "UITextColor");
    let text_color: id = msg![env; coder decodeObjectForKey:key_ns_string];
    () = msg![env; this setTextColor:text_color];

    let key_ns_string = get_static_str(env, "UIBackgroundColor");
    let bg_color: id = msg![env; coder decodeObjectForKey:key_ns_string];
    let bg_color = if bg_color == nil {
        // Setting nil to the background color will fall back
        // to a white color, but testing with BoD screens,
        // it seems to use the transparent one
        msg_class![env; UIColor clearColor]
    } else {
        bg_color
    };
    () = msg![env; this setBackgroundColor:bg_color];

    let key_ns_string = get_static_str(env, "UITextAlignment");
    let alignment: NSInteger = msg![env; coder decodeIntegerForKey:key_ns_string];
    () = msg![env; this setTextAlignment:alignment];

    let key_ns_string = get_static_str(env, "UIAdjustsFontSizeToFit");
    let adjusts: bool = msg![env; coder decodeBoolForKey:key_ns_string];
    () = msg![env; this setAdjustsFontSizeToFitWidth:adjusts];

    let key_ns_string = get_static_str(env, "UIMinimumFontSize");
    let minimum: CGFloat = msg![env; coder decodeFloatForKey:key_ns_string];
    () = msg![env; this setMinimumFontSize:minimum];

    // Built-in views don't have user-controlled opaqueness.
    () = msg_super![env; this setOpaque:false];
    this
}

- (id)initWithFrame:(CGRect)frame {
    let this: id = msg_super![env; this initWithFrame:frame];
    // These aren't redundant, the setters fetch the real defaults.
    () = msg![env; this setFont:nil];
    () = msg![env; this setTextColor:nil];
    () = msg![env; this setBackgroundColor:nil];
    // Built-in views don't have user-controlled opaqueness.
    () = msg_super![env; this setOpaque:false];
    // Unlike UIView, touches go through by default.
    () = msg![env; this setUserInteractionEnabled:false];
    this
}

- (())dealloc {
    let &UILabelHostObject {
        superclass: _,
        text,
        font,
        text_color,
        highlighted_text_color,
        shadow_color,
        shadow_offset: _,
        highlighted: _,
        text_alignment: _,
        line_break_mode: _,
        number_of_lines: _,
        adjusts_font_size_to_fit_width: _,
        minimum_font_size: _,
        baseline_adjustment: _,
    } = env.objc.borrow(this);
    release(env, text);
    release(env, font);
    release(env, text_color);
    release(env, highlighted_text_color);
    release(env, shadow_color);
    msg_super![env; this dealloc]
}

// TODO: initWithCoder:

- (id)text {
    env.objc.borrow::<UILabelHostObject>(this).text
}
- (())setText:(id)new_text { // NSString*
    let new_text: id = msg![env; new_text copy];
    #[cfg(windows)]
    if env.options.display_trace && crate::phase1::automated() {
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        use std::sync::atomic::Ordering::Relaxed;

        let mut buf = [0u8;80];
        if let Some(len) = crate::frameworks::foundation::ns_string::copy_diagnostic_utf8(&env.objc,new_text,&mut buf) {
            if len > 2 && N.fetch_add(1,Relaxed)<64 {
                log!("label28 {this:?} {new_text:?} {:x?} lr={:x}",&buf[..len.min(40)],env.cpu.regs()[crate::cpu::Cpu::LR]);
            }
        }
    }
    let old_text = std::mem::replace(
        &mut env.objc.borrow_mut::<UILabelHostObject>(this).text,
        new_text
    );
    release(env, old_text);

    () = msg![env; this setNeedsDisplay];
}

- (id)font {
    env.objc.borrow::<UILabelHostObject>(this).font
}

- (CGRect)textRectForBounds:(CGRect)bounds limitedToNumberOfLines:(NSInteger)number_of_lines {
    let calculated_size = measure_label(env, this, bounds.size, number_of_lines);
    let alignment = env.objc.borrow::<UILabelHostObject>(this).text_alignment;
    aligned_text_rect(bounds, calculated_size, alignment)
}

- (CGSize)sizeThatFits:(CGSize)size {
    let lines = env.objc.borrow::<UILabelHostObject>(this).number_of_lines;
    measure_label(env, this, size, lines)
}

- (())setFont:(id)new_font { // UIFont*
    let new_font: id = if new_font == nil {
        // reset to default
        let size: CGFloat = 17.0;
        msg_class![env; UIFont systemFontOfSize:size]
    } else {
        new_font
    };

    let old_font = std::mem::replace(
        &mut env.objc.borrow_mut::<UILabelHostObject>(this).font,
        new_font
    );
    retain(env, new_font);
    release(env, old_font);

    () = msg![env; this setNeedsDisplay];
}

- (bool)adjustsFontSizeToFitWidth {
    env.objc.borrow::<UILabelHostObject>(this).adjusts_font_size_to_fit_width
}
- (())setAdjustsFontSizeToFitWidth:(bool)adjusts {
    env.objc.borrow_mut::<UILabelHostObject>(this).adjusts_font_size_to_fit_width = adjusts;
    () = msg![env; this setNeedsDisplay];
}

- (CGFloat)minimumFontSize {
    env.objc.borrow::<UILabelHostObject>(this).minimum_font_size
}
- (())setMinimumFontSize:(CGFloat)size {
    env.objc.borrow_mut::<UILabelHostObject>(this).minimum_font_size = size;
    () = msg![env; this setNeedsDisplay];
}

- (id)textColor {
    env.objc.borrow::<UILabelHostObject>(this).text_color
}
- (())setTextColor:(id)new_text_color { // UIFont*
    let new_text_color: id = if new_text_color == nil {
        msg_class![env; UIColor blackColor]
    } else {
        new_text_color
    };

    let old_text_color = std::mem::replace(
        &mut env.objc.borrow_mut::<UILabelHostObject>(this).text_color,
        new_text_color
    );
    retain(env, new_text_color);
    release(env, old_text_color);

    () = msg![env; this setNeedsDisplay];
}

- (id)highlightedTextColor {
    env.objc.borrow::<UILabelHostObject>(this).highlighted_text_color
}
- (())setHighlightedTextColor:(id)new_color {
    let old_color = std::mem::replace(
        &mut env.objc.borrow_mut::<UILabelHostObject>(this).highlighted_text_color,
        new_color
    );
    retain(env, new_color);
    release(env, old_color);
    () = msg![env; this setNeedsDisplay];
}

- (bool)isHighlighted {
    env.objc.borrow::<UILabelHostObject>(this).highlighted
}
- (())setHighlighted:(bool)highlighted {
    env.objc.borrow_mut::<UILabelHostObject>(this).highlighted = highlighted;
    () = msg![env; this setNeedsDisplay];
}

- (())setBackgroundColor:(id)color { // UIColor*
    // This overrides the standard setBackgroundColor: accessor on UIView.
    // UILabel seems to default to white, and setting the background color to
    // nil also just gives white, rather than the normal transparency. I don't
    // know how or why it does that, but overriding this setter seems like a
    // reasonable way to match that behavior.
    let color: id = if color == nil {
        msg_class![env; UIColor whiteColor]
    } else {
        color
    };
    msg_super![env; this setBackgroundColor:color]
}

- (id)shadowColor {
    env.objc.borrow::<UILabelHostObject>(this).shadow_color
}
- (())setShadowColor:(id)color { // UIColor*
    let old_color = std::mem::replace(
        &mut env.objc.borrow_mut::<UILabelHostObject>(this).shadow_color,
        color
    );
    retain(env, color);
    release(env, old_color);
    () = msg![env; this setNeedsDisplay];
}
- (CGSize)shadowOffset {
    env.objc.borrow::<UILabelHostObject>(this).shadow_offset
}
- (())setShadowOffset:(CGSize)value {
    env.objc.borrow_mut::<UILabelHostObject>(this).shadow_offset = value;
    () = msg![env; this setNeedsDisplay];
}

- (())setOpaque:(bool)_opaque {
    // Built-in views don't have user-controlled opaqueness.
}

- (UITextAlignment)textAlignment {
    env.objc.borrow::<UILabelHostObject>(this).text_alignment
}
- (())setTextAlignment:(UITextAlignment)text_alignment { // UIFont*
    env.objc.borrow_mut::<UILabelHostObject>(this).text_alignment = text_alignment;
    () = msg![env; this setNeedsDisplay];
}

- (UILineBreakMode)lineBreakMode {
    env.objc.borrow::<UILabelHostObject>(this).line_break_mode
}
- (())setLineBreakMode:(UILineBreakMode)line_break_mode { // UIFont*
    env.objc.borrow_mut::<UILabelHostObject>(this).line_break_mode = line_break_mode;
    () = msg![env; this setNeedsDisplay];
}

- (NSInteger)numberOfLines {
    env.objc.borrow::<UILabelHostObject>(this).number_of_lines
}
- (())setNumberOfLines:(NSInteger)number {
    env.objc.borrow_mut::<UILabelHostObject>(this).number_of_lines = number;
    () = msg![env; this setNeedsDisplay];
}

- (UIBaselineAdjustment)baselineAdjustment {
    env.objc.borrow::<UILabelHostObject>(this).baseline_adjustment
}
- (())setBaselineAdjustment:(UIBaselineAdjustment)value {
    assert!((0..=2).contains(&value));
    env.objc.borrow_mut::<UILabelHostObject>(this).baseline_adjustment = value;
    () = msg![env; this setNeedsDisplay];
}

- (())drawRect:(CGRect)_rect {
    let bounds: CGRect = msg![env; this bounds];
    () = msg![env; this drawTextInRect:bounds];
}

- (())drawTextInRect:(CGRect)bounds {
    let context = UIGraphicsGetCurrentContext(env);

    let &mut UILabelHostObject {
        superclass: _,
        text,
        font,
        text_color,
        highlighted_text_color,
        shadow_color,
        shadow_offset,
        highlighted,
        text_alignment,
        line_break_mode,
        number_of_lines,
        adjusts_font_size_to_fit_width,
        minimum_font_size,
        baseline_adjustment: _,
    } = env.objc.borrow_mut(this);

    let effective_text_color = if highlighted && highlighted_text_color != nil {
        highlighted_text_color
    } else {
        text_color
    };

    let single_line = number_of_lines == 1;

    let mut calculated_size: CGSize = msg![env; this sizeThatFits:(bounds.size)];

    // Shrink the font a point at a time until the text fits, but not below
    // the minimum size.
    let mut font = font;
    if single_line && adjusts_font_size_to_fit_width && text != nil {
        let mut size: CGFloat = msg![env; font pointSize];
        while calculated_size.width > bounds.size.width && size > minimum_font_size {
            size = (size - 1.0).max(minimum_font_size);
            font = msg![env; font fontWithSize:size];
            calculated_size = msg![env; text sizeWithFont:font];
        }
    }

    // UILabel always vertically centers text
    // (TODO: check whether this is actually a UILabel thing, or a property of
    // UIStringDrawing?)
    let rect = CGRect {
        origin: CGPoint {
            x: bounds.origin.x,
            y: bounds.origin.y + (bounds.size.height - calculated_size.height) / 2.0,
        },
        size: CGSize {
            width: bounds.size.width,
            // This is necessary for when the calculated size is actually larger
            // than the bounds.
            height: calculated_size.height,
        },
    };

    if shadow_color != nil {
        let shadow_rect = CGRect {
            origin: CGPoint {
                x: rect.origin.x + shadow_offset.width,
                y: rect.origin.y + shadow_offset.height,
            },
            size: rect.size,
        };
        draw_label_text(
            env,
            context,
            text,
            font,
            shadow_color,
            shadow_rect,
            calculated_size,
            single_line,
            text_alignment,
            line_break_mode,
        );
    }
    draw_label_text(
        env,
        context,
        text,
        font,
        effective_text_color,
        rect,
        calculated_size,
        single_line,
        text_alignment,
        line_break_mode,
    );
}

@end

};
