/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! `UITableViewCell`.

use crate::frameworks::core_graphics::{CGFloat, CGPoint, CGRect, CGSize};
use crate::frameworks::foundation::NSInteger;
use crate::objc::{
    id, impl_HostObject_with_superclass, msg, msg_class, msg_super, nil, objc_classes, release,
    retain, ClassExports, NSZonePtr,
};

type UITableViewCellStyle = NSInteger;
type UITableViewCellAccessoryType = NSInteger;
type UITableViewCellSelectionStyle = NSInteger;

struct UITableViewCellHostObject {
    superclass: super::UIViewHostObject,
    style: UITableViewCellStyle,
    reuse_identifier: id,
    content_view: id,
    text_label: id,
    detail_text_label: id,
    image_view: id,
    accessory_view: id,
    background_view: id,
    selected_background_view: id,
    accessory_type: UITableViewCellAccessoryType,
    selection_style: UITableViewCellSelectionStyle,
    selected: bool,
    highlighted: bool,
    editing: bool,
    should_indent_while_editing: bool,
    indentation_level: NSInteger,
    indentation_width: CGFloat,
}
impl_HostObject_with_superclass!(UITableViewCellHostObject);

impl Default for UITableViewCellHostObject {
    fn default() -> Self {
        Self {
            superclass: Default::default(),
            style: 0,
            reuse_identifier: nil,
            content_view: nil,
            text_label: nil,
            detail_text_label: nil,
            image_view: nil,
            accessory_view: nil,
            background_view: nil,
            selected_background_view: nil,
            accessory_type: 0,
            selection_style: 1,
            selected: false,
            highlighted: false,
            editing: false,
            should_indent_while_editing: true,
            indentation_level: 0,
            indentation_width: 10.0,
        }
    }
}

fn init_common(env: &mut crate::Environment, this: id, reuse_identifier: id) -> id {
    let reuse_identifier: id = msg![env; reuse_identifier copy];
    let content_view: id = msg_class![env; UITableViewCellContentView new];
    let text_label: id = msg_class![env; UILabel new];
    let detail_text_label: id = msg_class![env; UILabel new];
    // UILabel defaults to white here. The cell owns the row background.
    let clear: id = msg_class![env; UIColor clearColor];
    () = msg![env; text_label setBackgroundColor:clear];
    () = msg![env; detail_text_label setBackgroundColor:clear];
    let image_view: id = msg_class![env; UIImageView new];

    () = msg![env; content_view addSubview:image_view];
    () = msg![env; content_view addSubview:text_label];
    () = msg![env; content_view addSubview:detail_text_label];
    () = msg![env; this addSubview:content_view];

    let host = env.objc.borrow_mut::<UITableViewCellHostObject>(this);
    host.reuse_identifier = reuse_identifier;
    host.content_view = content_view;
    host.text_label = text_label;
    host.detail_text_label = detail_text_label;
    host.image_view = image_view;
    this
}

#[derive(Clone, Copy)]
enum CellPart {
    Background,
    Selection,
    Accessory,
}

fn refresh_selection(env: &mut crate::Environment, this: id) {
    let host = env.objc.borrow::<UITableViewCellHostObject>(this);
    let view = host.selected_background_view;
    if view != nil && view != host.background_view {
        let hidden = host.selection_style == 0 || !(host.selected || host.highlighted);
        () = msg![env; view setHidden:hidden];
    }
}

fn replace_retained_view(env: &mut crate::Environment, this: id, view: id, part: CellPart) {
    if view == this {
        return;
    }
    retain(env, view);
    let old = {
        let host = env.objc.borrow_mut::<UITableViewCellHostObject>(this);
        let slot = match part {
            CellPart::Background => &mut host.background_view,
            CellPart::Selection => &mut host.selected_background_view,
            CellPart::Accessory => &mut host.accessory_view,
        };
        std::mem::replace(slot, view)
    };
    let host = env.objc.borrow::<UITableViewCellHostObject>(this);
    if old != nil && old != host.background_view && old != host.selected_background_view
        && old != host.accessory_view && old != host.content_view
    {
        let parent: id = msg![env; old superview];
        if parent == this {
            () = msg![env; old removeFromSuperview];
        }
    }
    release(env, old);
    // View callbacks can reenter the setter. Use the current slots after removal.
    let host = env.objc.borrow::<UITableViewCellHostObject>(this);
    let current = match part {
        CellPart::Background => host.background_view,
        CellPart::Selection => host.selected_background_view,
        CellPart::Accessory => host.accessory_view,
    };
    if current != nil && current == view && current != host.content_view {
        let bg = host.background_view;
        let parent: id = msg![env; current superview];
        if parent != this {
            match part {
                CellPart::Background => () = msg![env; this insertSubview:current atIndex:0i32],
                CellPart::Selection => {
                    let parent: id = msg![env; bg superview];
                    let index = if parent == this { 1i32 } else { 0i32 };
                    () = msg![env; this insertSubview:current atIndex:index];
                }
                CellPart::Accessory => () = msg![env; this addSubview:current],
            }
        }
    }
    refresh_selection(env, this);
    () = msg![env; this setNeedsLayout];
}

pub const CLASSES: ClassExports = objc_classes! {

(env, this, _cmd);

@implementation UITableViewCellContentView: UIView
@end

@implementation UITableViewCell: UIView

+ (id)allocWithZone:(NSZonePtr)_zone {
    env.objc.alloc_object(this, Box::<UITableViewCellHostObject>::default(), &mut env.mem)
}

- (id)initWithStyle:(UITableViewCellStyle)style reuseIdentifier:(id)reuse_identifier {
    let this: id = msg_super![env; this initWithFrame:(CGRect {
        origin: CGPoint { x: 0.0, y: 0.0 },
        size: CGSize { width: 320.0, height: 44.0 },
    })];
    env.objc.borrow_mut::<UITableViewCellHostObject>(this).style = style;
    init_common(env, this, reuse_identifier)
}

- (id)initWithFrame:(CGRect)frame reuseIdentifier:(id)reuse_identifier {
    let this: id = msg_super![env; this initWithFrame:frame];
    init_common(env, this, reuse_identifier)
}

- (id)initWithCoder:(id)coder {
    let this: id = msg_super![env; this initWithCoder:coder];
    let decode = |env: &mut crate::Environment, name: &'static str| -> id {
        let key = crate::frameworks::foundation::ns_string::get_static_str(env, name);
        msg![env; coder decodeObjectForKey:key]
    };
    let identifier = decode(env, "UIReuseIdentifier");
    let content = decode(env, "UIContentView");
    if content == nil {
        return init_common(env, this, identifier);
    }
    // UIView may already have mounted this subtree from UISubviews.
    // Preserve its outlets and do not cover it with an empty second view.
    retain(env, content);
    let parent: id = msg![env; content superview];
    if parent == nil {
        () = msg![env; this addSubview:content];
    }
    let identifier: id = msg![env; identifier copy];
    let label = decode(env, "UITextLabel");
    let detail = decode(env, "UIDetailTextLabel");
    let image = decode(env, "UIImageView");
    for child in [label, detail, image] { retain(env, child); }
    let host = env.objc.borrow_mut::<UITableViewCellHostObject>(this);
    host.content_view = content;
    host.reuse_identifier = identifier;
    host.text_label = label;
    host.detail_text_label = detail;
    host.image_view = image;
    this
}

- (())dealloc {
    let UITableViewCellHostObject {
        superclass,
        style: _,
        reuse_identifier,
        content_view,
        text_label,
        detail_text_label,
        image_view,
        accessory_view,
        background_view,
        selected_background_view,
        accessory_type: _,
        selection_style: _,
        selected: _,
        highlighted: _,
        editing: _,
        should_indent_while_editing: _,
        indentation_level: _,
        indentation_width: _,
    } = std::mem::take(env.objc.borrow_mut(this));
    // Preserve inherited ownership until the corresponding superclass dealloc.
    env.objc.borrow_mut::<UITableViewCellHostObject>(this).superclass = superclass;
    release(env, reuse_identifier);
    release(env, content_view);
    release(env, text_label);
    release(env, detail_text_label);
    release(env, image_view);
    release(env, accessory_view);
    release(env, background_view);
    release(env, selected_background_view);
    msg_super![env; this dealloc]
}

- (id)reuseIdentifier {
    env.objc.borrow::<UITableViewCellHostObject>(this).reuse_identifier
}
- (id)contentView {
    env.objc.borrow::<UITableViewCellHostObject>(this).content_view
}
- (id)textLabel {
    env.objc.borrow::<UITableViewCellHostObject>(this).text_label
}
- (id)detailTextLabel {
    env.objc.borrow::<UITableViewCellHostObject>(this).detail_text_label
}
- (id)imageView {
    env.objc.borrow::<UITableViewCellHostObject>(this).image_view
}

- (id)text {
    let label = env.objc.borrow::<UITableViewCellHostObject>(this).text_label;
    msg![env; label text]
}
- (())setText:(id)text {
    let label = env.objc.borrow::<UITableViewCellHostObject>(this).text_label;
    () = msg![env; label setText:text];
}
- (id)image {
    let image_view = env.objc.borrow::<UITableViewCellHostObject>(this).image_view;
    msg![env; image_view image]
}
- (())setImage:(id)image {
    let image_view = env.objc.borrow::<UITableViewCellHostObject>(this).image_view;
    () = msg![env; image_view setImage:image];
}

- (UITableViewCellAccessoryType)accessoryType {
    env.objc.borrow::<UITableViewCellHostObject>(this).accessory_type
}
- (())setAccessoryType:(UITableViewCellAccessoryType)accessory_type {
    env.objc.borrow_mut::<UITableViewCellHostObject>(this).accessory_type = accessory_type;
}
- (id)accessoryView {
    env.objc.borrow::<UITableViewCellHostObject>(this).accessory_view
}
- (())setAccessoryView:(id)view {
    replace_retained_view(env, this, view, CellPart::Accessory);
}
- (id)backgroundView {
    env.objc.borrow::<UITableViewCellHostObject>(this).background_view
}
- (())setBackgroundView:(id)view {
    replace_retained_view(env, this, view, CellPart::Background);
}
- (id)selectedBackgroundView {
    env.objc.borrow::<UITableViewCellHostObject>(this).selected_background_view
}
- (())setSelectedBackgroundView:(id)view {
    replace_retained_view(env, this, view, CellPart::Selection);
}

- (UITableViewCellSelectionStyle)selectionStyle {
    env.objc.borrow::<UITableViewCellHostObject>(this).selection_style
}
- (())setSelectionStyle:(UITableViewCellSelectionStyle)style {
    env.objc.borrow_mut::<UITableViewCellHostObject>(this).selection_style = style;
    refresh_selection(env, this);
}
- (bool)isSelected {
    env.objc.borrow::<UITableViewCellHostObject>(this).selected
}
- (())setSelected:(bool)selected {
    () = msg![env; this setSelected:selected animated:false];
}
- (())setSelected:(bool)selected animated:(bool)_animated {
    env.objc.borrow_mut::<UITableViewCellHostObject>(this).selected = selected;
    refresh_selection(env, this);
}
- (bool)isHighlighted {
    env.objc.borrow::<UITableViewCellHostObject>(this).highlighted
}
- (())setHighlighted:(bool)highlighted {
    () = msg![env; this setHighlighted:highlighted animated:false];
}
- (())setHighlighted:(bool)highlighted animated:(bool)_animated {
    env.objc.borrow_mut::<UITableViewCellHostObject>(this).highlighted = highlighted;
    refresh_selection(env, this);
}
- (bool)isEditing {
    env.objc.borrow::<UITableViewCellHostObject>(this).editing
}
- (())setEditing:(bool)editing {
    () = msg![env; this setEditing:editing animated:false];
}
- (())setEditing:(bool)editing animated:(bool)_animated {
    env.objc.borrow_mut::<UITableViewCellHostObject>(this).editing = editing;
}
- (NSInteger)indentationLevel {
    env.objc.borrow::<UITableViewCellHostObject>(this).indentation_level
}
- (())setIndentationLevel:(NSInteger)level {
    env.objc.borrow_mut::<UITableViewCellHostObject>(this).indentation_level = level.max(0);
    () = msg![env; this setNeedsLayout];
}
- (CGFloat)indentationWidth {
    env.objc.borrow::<UITableViewCellHostObject>(this).indentation_width
}
- (())setIndentationWidth:(CGFloat)width {
    env.objc.borrow_mut::<UITableViewCellHostObject>(this).indentation_width = width.max(0.0);
    () = msg![env; this setNeedsLayout];
}
- (bool)shouldIndentWhileEditing {
    env.objc.borrow::<UITableViewCellHostObject>(this).should_indent_while_editing
}
- (())setShouldIndentWhileEditing:(bool)should_indent {
    env.objc.borrow_mut::<UITableViewCellHostObject>(this).should_indent_while_editing = should_indent;
}

- (())prepareForReuse {
    env.objc.borrow_mut::<UITableViewCellHostObject>(this).selected = false;
    env.objc.borrow_mut::<UITableViewCellHostObject>(this).highlighted = false;
    env.objc.borrow_mut::<UITableViewCellHostObject>(this).editing = false;
    refresh_selection(env, this);
}

- (())layoutSubviews {
    let bounds: CGRect = msg![env; this bounds];
    for selected in [false, true] {
        let host = env.objc.borrow::<UITableViewCellHostObject>(this);
        let view = if selected { host.selected_background_view } else { host.background_view };
        if view != nil {
            () = msg![env; view setFrame:bounds];
        }
    }
    let (content_view, text_label, detail_text_label, image_view, accessory_view) = {
        let host = env.objc.borrow::<UITableViewCellHostObject>(this);
        (host.content_view, host.text_label, host.detail_text_label, host.image_view, host.accessory_view)
    };
    let host = env.objc.borrow::<UITableViewCellHostObject>(this);
    let inset = (host.indentation_level as CGFloat * host.indentation_width).min(bounds.size.width.max(0.0));
    let mut content = bounds;
    content.origin.x += inset;
    content.size.width -= inset;
    () = msg![env; content_view setFrame:content];
    let image_width: CGFloat = 40.0;
    () = msg![env; image_view setFrame:(CGRect {
        origin: CGPoint { x: 4.0, y: 4.0 },
        size: CGSize { width: image_width - 8.0, height: (bounds.size.height - 8.0).max(0.0) },
    })];
    let accessory_width = if accessory_view == nil { 0.0 } else { 40.0 };
    let single_line = env.objc.borrow::<UITableViewCellHostObject>(this).style == 0;
    let label_frame = CGRect {
        origin: CGPoint { x: image_width, y: 0.0 },
        size: CGSize {
            width: (content.size.width - image_width - accessory_width).max(0.0),
            height: if single_line { bounds.size.height } else { bounds.size.height / 2.0 },
        },
    };
    () = msg![env; text_label setFrame:label_frame];
    () = msg![env; detail_text_label setFrame:(CGRect {
        origin: CGPoint { x: label_frame.origin.x, y: label_frame.size.height },
        size: CGSize { width: label_frame.size.width, height: bounds.size.height - label_frame.size.height },
    })];
    if accessory_view != nil {
        () = msg![env; accessory_view setFrame:(CGRect {
            origin: CGPoint { x: bounds.size.width - accessory_width, y: 0.0 },
            size: CGSize { width: accessory_width, height: bounds.size.height },
        })];
    }
}

@end

};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frameworks::foundation::ns_string;
    use crate::Environment;

    #[test]
    fn phase28_cell_custom_views_follow_selection_replacement_and_reuse() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let stack = env.mem.alloc(0x1000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x1000;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let cell: id = msg_class![env; UITableViewCell alloc];
        let cell: id = msg![env; cell initWithStyle:0i32 reuseIdentifier:nil];
        let bg: id = msg_class![env; UIView new];
        let sel: id = msg_class![env; UIView new];
        let icon: id = msg_class![env; UIView new];
        () = msg![env; cell setSelectedBackgroundView:sel];
        () = msg![env; cell setBackgroundView:bg];
        () = msg![env; cell setAccessoryView:icon];
        () = msg![env; cell setAccessoryView:icon];
        () = msg![env; cell layoutIfNeeded];
        let content: id = msg![env; cell contentView];
        let children: id = msg![env; cell subviews];
        let count: u32 = msg![env; children count];
        assert_eq!(count, 4);
        for (i, expected) in [bg, sel, content, icon].into_iter().enumerate() {
            let child: id = msg![env; children objectAtIndex:(i as u32)];
            assert_eq!(child, expected);
        }
        let frame: CGRect = msg![env; bg frame];
        let width = frame.size.width;
        assert_eq!(width, 320.0);
        let hidden: bool = msg![env; sel isHidden];
        assert!(hidden);
        () = msg![env; cell setSelected:true];
        let hidden: bool = msg![env; sel isHidden];
        assert!(!hidden);
        () = msg![env; cell setSelectionStyle:0i32];
        let hidden: bool = msg![env; sel isHidden];
        assert!(hidden);
        () = msg![env; cell setSelectionStyle:1i32];
        () = msg![env; cell setHighlighted:true];
        () = msg![env; cell setSelected:false];
        let hidden: bool = msg![env; sel isHidden];
        assert!(!hidden);
        () = msg![env; cell prepareForReuse];
        let hidden: bool = msg![env; sel isHidden];
        assert!(hidden);
        () = msg![env; cell setAccessoryView:nil];
        let parent: id = msg![env; icon superview];
        assert_eq!(parent, nil);
        for item in [bg, sel, icon, cell, pool] {
            release(env, item);
        }
    }

    #[test]
    fn phase28_cell_indentation_defaults_and_round_trip() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let stack = env.mem.alloc(0x1000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x1000;
        let cell: id = msg_class![env; UITableViewCell new];
        let level: NSInteger = msg![env; cell indentationLevel];
        assert_eq!(level, 0);
        () = msg![env; cell setIndentationLevel:2i32];
        () = msg![env; cell setIndentationWidth:8.0f32];
        let level: NSInteger = msg![env; cell indentationLevel];
        let width: CGFloat = msg![env; cell indentationWidth];
        assert_eq!((level,width), (2,8.0));
        release(env, cell);
    }

    #[test]
    fn should_indent_while_editing_defaults_true_and_round_trips() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let stack_size = 0x1000;
        let stack = env.mem.alloc(stack_size);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + stack_size;
        let cell: id = msg_class![env; UITableViewCell new];
        let initial: bool = msg![env; cell shouldIndentWhileEditing];
        assert!(initial);
        () = msg![env; cell setShouldIndentWhileEditing:false];
        let updated: bool = msg![env; cell shouldIndentWhileEditing];
        assert!(!updated);
        release(env, cell);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = 0;
        env.mem.free(stack);
    }

    #[test]
    fn phase8_default_cell_uses_clear_labels_and_full_height_for_title() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let stack = env.mem.alloc(0x10000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let cell: id = msg_class![env; UITableViewCell alloc];
        let cell: id = msg![env; cell initWithStyle:0i32 reuseIdentifier:nil];
        () = msg![env; cell layoutIfNeeded];
        let title: id = msg![env; cell textLabel];
        let detail: id = msg![env; cell detailTextLabel];
        for label in [title, detail] {
            let color: id = msg![env; label backgroundColor];
            let cg: id = msg![env; color CGColor];
            assert_eq!(crate::frameworks::core_graphics::cg_color::to_rgba(&env.objc, cg).3, 0.0);
        }
        let frame: CGRect = msg![env; title frame];
        let height = frame.size.height;
        assert_eq!(height, 44.0);
        release(env, cell);
        release(env, pool);
    }

    #[test]
    fn cell_keeps_identity_state_and_standard_subviews() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let stack = env.mem.alloc(0x1000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x1000;
        let reuse = ns_string::from_rust_string(env, "Cell".to_owned());
        let cell: id = msg_class![env; UITableViewCell alloc];
        let cell: id = msg![env; cell initWithStyle:0i32 reuseIdentifier:reuse];
        let actual: id = msg![env; cell reuseIdentifier];
        assert_eq!(ns_string::to_rust_string(env, actual), "Cell");
        let content_view: id = msg![env; cell contentView];
        let text_label: id = msg![env; cell textLabel];
        let image_view: id = msg![env; cell imageView];
        assert_ne!(content_view, nil);
        assert_ne!(text_label, nil);
        assert_ne!(image_view, nil);
        () = msg![env; cell setSelected:true animated:false];
        let selected: bool = msg![env; cell isSelected];
        assert!(selected);
        () = msg![env; cell setEditing:true animated:true];
        let editing: bool = msg![env; cell isEditing];
        assert!(editing);
        () = msg![env; cell prepareForReuse];
        let editing: bool = msg![env; cell isEditing];
        let selected: bool = msg![env; cell isSelected];
        assert!(!editing);
        assert!(!selected);
        release(env, cell);
        release(env, reuse);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = 0;
        env.mem.free(stack);
    }
}
