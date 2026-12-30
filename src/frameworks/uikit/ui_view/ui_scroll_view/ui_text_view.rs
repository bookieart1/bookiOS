/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! `UITextView`.

use crate::frameworks::core_graphics::cg_context::CGContextSetRGBFillColor;
use crate::frameworks::core_graphics::cg_geometry::CGPointZero;
use crate::frameworks::core_graphics::{CGFloat, CGPoint, CGRect, CGSize};
use crate::frameworks::foundation::ns_string::to_rust_string;
use crate::frameworks::foundation::{NSInteger, NSRange, NSUInteger};
use crate::frameworks::uikit::ui_color;
use crate::frameworks::uikit::ui_font::{
    break_lines_with_font, UILineBreakModeTailTruncation, UILineBreakModeWordWrap, UITextAlignment,
    UITextAlignmentLeft,
};
use crate::frameworks::uikit::ui_graphics::UIGraphicsGetCurrentContext;
use crate::frameworks::uikit::ui_view::ui_control::ui_text_field::UIReturnKeyType;
use crate::objc::{
    id, impl_HostObject_with_superclass, msg, msg_class, msg_super, nil, objc_classes, release,
    retain, todo_objc_setter, ClassExports, NSZonePtr,
};
use crate::Environment;

type UIDataDetectorTypes = NSUInteger;

pub struct UITextViewHostObject {
    superclass: super::UIScrollViewHostObject,
    editable: bool,
    /// `NSString*`
    text: id,
    /// `UIFont*`
    font: id,
    /// `UIColor*`
    text_color: id,
    text_alignment: UITextAlignment,
    keyboard_type: NSInteger,
    keyboard_appearance: NSInteger,
    input_accessory: id,
    automatic_return: bool,
}
impl_HostObject_with_superclass!(UITextViewHostObject);
impl Default for UITextViewHostObject {
    fn default() -> Self {
        UITextViewHostObject {
            superclass: Default::default(),
            editable: false,
            font: nil,
            text: nil,
            text_color: nil,
            text_alignment: UITextAlignmentLeft,
            keyboard_type: 0,
            keyboard_appearance: 0,
            input_accessory: nil,
            automatic_return: false,
        }
    }
}

// Update contentOffset and contentSize when anything that potentially affects
// contentSize like font and text change.
fn update_scroll(env: &mut Environment, this: id) {
    let bounds: CGRect = msg![env; this bounds];
    let bound_size = bounds.size;
    let font: id = msg![env; this font];
    let text: id = msg![env; this text];

    // Calculate our new contentSize
    let calculated_size: CGSize = msg![env; text sizeWithFont:font constrainedToSize:bound_size];
    () = msg![env; this setContentSize:calculated_size];

    // Reset contentOffset if we have now gone out of bounds of contentSize,
    // otherwise ignore.
    let current_content_offset: CGPoint = msg![env; this contentOffset];
    if current_content_offset.x > calculated_size.width - bounds.size.width
        || current_content_offset.y > calculated_size.height - bounds.size.height
    {
        () = msg![env; this setContentOffset:(CGPoint { x: 0.0, y: 0.0 })];
    }
}
pub const CLASSES: ClassExports = objc_classes! {

(env, this, _cmd);

// Older nib archives contain a separate view for the selection region.
// UIView restores its bounds, visibility and interaction flags. There is
// no interactive selection or caret drawing here yet.
@implementation UITextSelectionView: UIView
@end

@implementation UITextView: UIScrollView

+ (id)allocWithZone:(NSZonePtr)_zone {
    let host_object = Box::<UITextViewHostObject>::default();
    env.objc.alloc_object(this, host_object, &mut env.mem)
}

- (id)initWithFrame:(CGRect)frame {
    let this: id = msg_super![env; this initWithFrame:frame];
    // TODO: refactor to a common init with `initWithCoder:`
    // These aren't redundant, the setters fetch the real defaults.
    () = msg![env; this setFont:nil];
    () = msg![env; this setTextColor:nil];
    this
}

- (id)initWithCoder:(id)coder {
    let this: id = msg_super![env; this initWithCoder:coder];
    use crate::frameworks::foundation::ns_string::get_static_str;
    let key = get_static_str(env, "UIFont");
    let font: id = msg![env; coder decodeObjectForKey:key];
    () = msg![env; this setFont:font];
    let key = get_static_str(env, "UITextColor");
    let color: id = msg![env; coder decodeObjectForKey:key];
    () = msg![env; this setTextColor:color];
    let key = get_static_str(env, "UITextAlignment");
    if msg![env; coder containsValueForKey:key] {
        let align: UITextAlignment = msg![env; coder decodeIntegerForKey:key];
        () = msg![env; this setTextAlignment:align];
    }
    let key = get_static_str(env, "UIText");
    let text: id = msg![env; coder decodeObjectForKey:key];
    if text != nil {
        () = msg![env; this setText:text];
    }
    this
}

// Keep the guest's optional toolbar alive while installed. Actual
// presentation above a native keyboard remains a separate responsibility.
- (id)inputAccessoryView {
    env.objc.borrow::<UITextViewHostObject>(this).input_accessory
}
- (())setInputAccessoryView:(id)view {
    crate::objc::retain(env, view);
    let host = env.objc.borrow_mut::<UITextViewHostObject>(this);
    let previous = std::mem::replace(&mut host.input_accessory, view);
    release(env, previous);
}

- (())dealloc {
    let UITextViewHostObject {
        superclass,
        editable: _,
        font,
        text,
        text_color,
        text_alignment: _,
        keyboard_type: _,
        keyboard_appearance: _,
        input_accessory,
        automatic_return: _,
    } = std::mem::take(env.objc.borrow_mut(this));
    // Preserve inherited ownership until the corresponding superclass dealloc.
    env.objc.borrow_mut::<UITextViewHostObject>(this).superclass = superclass;

    release(env, input_accessory);
    release(env, font);
    release(env, text_color);
    release(env, text);
    msg_super![env; this dealloc]
}

- (id)text {
    env.objc.borrow::<UITextViewHostObject>(this).text
}
- (())setText:(id)new_text { // NSString*
    let hostobj  = env.objc.borrow_mut::<UITextViewHostObject>(this);
    let old_text = std::mem::replace(&mut hostobj.text, new_text);
    retain(env, new_text);
    release(env, old_text);
    update_scroll(env,this);
    () = msg![env; this setNeedsDisplay];
}

- (id)textColor {
    env.objc.borrow::<UITextViewHostObject>(this).text_color
}
- (())setTextColor:(id)new_text_color { // UIColor*
    let new_text_color: id = if new_text_color == nil {
        msg_class![env; UIColor blackColor]
    } else {
        new_text_color
    };

    let hostobj  = env.objc.borrow_mut::<UITextViewHostObject>(this);
    let old_text_color = std::mem::replace(&mut hostobj.text_color, new_text_color);
    retain(env, new_text_color);
    release(env, old_text_color);
    () = msg![env; this setNeedsDisplay];
}

- (UITextAlignment)textAlignment {
    env.objc.borrow::<UITextViewHostObject>(this).text_alignment
}
- (())setTextAlignment:(UITextAlignment)new_text_alignment {
    env.objc.borrow_mut::<UITextViewHostObject>(this).text_alignment = new_text_alignment;
    () = msg![env; this setNeedsDisplay];
}

- (id)font {
    env.objc.borrow::<UITextViewHostObject>(this).font
}
- (())setFont:(id)new_font { // UIFont*
    let new_font: id = if new_font == nil {
        // reset to default
        let size: CGFloat = 17.0;
        msg_class![env; UIFont systemFontOfSize:size]
    } else {
        new_font
    };

    let hostobj  = env.objc.borrow_mut::<UITextViewHostObject>(this);
    let old_font = std::mem::replace(&mut hostobj.font, new_font);
    retain(env, new_font);
    release(env, old_font);
    update_scroll(env,this);
    () = msg![env; this setNeedsDisplay];
}

- (())flashScrollIndicators {
    // TODO
}

// TODO: Make editable actually do something
- (bool)isEditable {
    env.objc.borrow::<UITextViewHostObject>(this).editable
}
- (())setEditable:(bool)editable {
    env.objc.borrow_mut::<UITextViewHostObject>(this).editable = editable;
}

- (())scrollRangeToVisible:(NSRange)range {
    let &mut UITextViewHostObject {
        input_accessory: _,
        font,
        text,
        ..
    } = env.objc.borrow_mut(this);

    if range.location > msg![env; text length] {
        return;
    }

    let bounds: CGRect = msg![env; this bounds];
    let bound_size = bounds.size;

    let text = to_rust_string(env, text);

    let lines = break_lines_with_font(env, font, &text, Some((bound_size, UILineBreakModeWordWrap)));

    let mut line_count = 0;
    let mut current_position = 0;

    for (_, line) in lines {
        current_position += line.len();

        if let Some(offset) = text[current_position..].find(|c: char| !c.is_whitespace()) {
            current_position += offset;
        } else {
            current_position = text.len();
        }

        if range.location <= current_position as u32 {
            break;
        }

        line_count += 1;
    }

    let line_height: CGFloat = msg![env; font lineHeight];
    let leading: CGFloat = msg![env; font leading];

    let height_to_range_start = (line_count + 1) as f32 * line_height - leading;

    let content_offset: CGPoint = msg![env; this contentOffset];

    if height_to_range_start - line_height < content_offset.y {
        let new_scroll_y = CGPoint {x: 0.0, y: line_count as f32 * line_height};
        () = msg![env; this setContentOffset:new_scroll_y];
    }
    else if height_to_range_start > content_offset.y + bound_size.height {
        let new_scroll_y = CGPoint {x: 0.0, y: height_to_range_start- bound_size.height};
        () = msg![env; this setContentOffset:new_scroll_y];
    }

    update_scroll(env, this);
}

- (())setReturnKeyType:(UIReturnKeyType)type_ {
    todo_objc_setter!(this, type_);
}

- (bool)enablesReturnKeyAutomatically {
    env.objc.borrow::<UITextViewHostObject>(this).automatic_return
}
- (())setEnablesReturnKeyAutomatically:(bool)enables {
    env.objc.borrow_mut::<UITextViewHostObject>(this).automatic_return = enables;
}

- (NSInteger)keyboardType {
    env.objc.borrow::<UITextViewHostObject>(this).keyboard_type
}

- (())setKeyboardType:(NSInteger)keyboard_type {
    env.objc.borrow_mut::<UITextViewHostObject>(this).keyboard_type = keyboard_type;
}

- (NSInteger)keyboardAppearance {
    env.objc.borrow::<UITextViewHostObject>(this).keyboard_appearance
}

- (())setKeyboardAppearance:(NSInteger)keyboard_appearance {
    env.objc.borrow_mut::<UITextViewHostObject>(this).keyboard_appearance = keyboard_appearance;
}

- (())setDataDetectorTypes:(UIDataDetectorTypes)types {
    todo_objc_setter!(this, types);
}

- (())drawRect:(CGRect)_rect {
    let bounds: CGRect = msg![env; this bounds];
    let context = UIGraphicsGetCurrentContext(env);

    let &mut UITextViewHostObject {
        input_accessory: _,
        superclass: _,
        editable: _,
        font,
        text,
        text_color,
        text_alignment,
        keyboard_type: _,
        keyboard_appearance: _,
        automatic_return: _,
    } = env.objc.borrow_mut(this);

    let (r, g, b, a) = ui_color::get_rgba(&env.objc, text_color);
    CGContextSetRGBFillColor(env, context, r, g, b, a);

    let content_offset: CGPoint = msg![env; this contentOffset];
    let rect = CGRect {
        origin: CGPointZero,
        // If size is not expanded by the offset,
        // the text is rendered truncated.
        size: CGSize {
            width: bounds.size.width + content_offset.x,
            height: bounds.size.height + content_offset.y,
        }
    };

    #[cfg(windows)]
    let rect = if crate::phase1::automated() {
        static COUNT: std::sync::atomic::AtomicUsize=std::sync::atomic::AtomicUsize::new(0);
        if COUNT.fetch_add(1,std::sync::atomic::Ordering::Relaxed)<48 {
            let view_frame: CGRect = msg![env; this frame];
            log!("text28 {this:?} rect={rect:?} frame={view_frame:?} offset={content_offset:?} trial={}",env.options.test_text_inset);
        }
        if env.options.test_text_inset {
            // Diagnostic: test vertical padding before changing measurement
            // or line wrapping. Do not alter the view or hit rectangle.
            let mut r=rect;
            r.origin.y += 8.0;
            r.size.height=(rect.size.height-8.0).max(0.0);
            r
        } else { rect }
    } else { rect };

    log_dbg!("UItextView text rendering in rect {:?}", rect);
    let _size: CGSize = msg![env; text drawInRect:rect
                                         withFont:font
                                    lineBreakMode:UILineBreakModeTailTruncation
                                        alignment:text_alignment];
}

@end

};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frameworks::core_graphics::cg_geometry::CGRectZero;
    use crate::objc::release;

    #[test]
    fn keyboard_traits_keep_their_guest_visible_state() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let stack = env.mem.alloc(0x1000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x1000;
        let text_view: id = msg_class![env; UITextView alloc];
        let text_view: id = msg![env; text_view initWithFrame:CGRectZero];
        () = msg![env; text_view setKeyboardType:7i32];
        () = msg![env; text_view setKeyboardAppearance:1i32];
        let keyboard_type: NSInteger = msg![env; text_view keyboardType];
        let keyboard_appearance: NSInteger = msg![env; text_view keyboardAppearance];
        assert_eq!(keyboard_type, 7);
        assert_eq!(keyboard_appearance, 1);
        release(env, text_view);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = 0;
        env.mem.free(stack);
    }
}


#[test]
fn phase28_accessory_view_is_retained_until_replacement_or_disposal() {
    let env = &mut Environment::new_fake_for_test_with_thread();
    let stack = env.mem.alloc(0x10000);
    env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
    let pool: id = msg_class![env; NSAutoreleasePool new];
    let accessory: id = msg_class![env; UIView new];
    let field: id = msg_class![env; UITextField new];
    let view: id = msg_class![env; UITextView new];
    for owner in [field, view] {
        let initial: id = msg![env; owner inputAccessoryView];
        assert_eq!(initial, nil);
        for next in [accessory, accessory, nil, accessory] {
            () = msg![env; owner setInputAccessoryView:next];
            let read: id = msg![env; owner inputAccessoryView];
            assert_eq!(read, next);
            let expected = if next == nil { 1 } else { 2 };
            assert_eq!(env.objc.refcount_for_diagnostics(accessory), Some(expected));
        }
        release(env, owner);
        assert_eq!(env.objc.refcount_for_diagnostics(accessory), Some(1));
    }
    release(env, accessory);
    release(env, pool);
    env.cpu.regs_mut()[crate::cpu::Cpu::SP] = 0;
    env.mem.free(stack);
}
