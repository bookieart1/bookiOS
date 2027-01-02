/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! `UITextField`.
//!
//! Useful resources:
//! - [UITextFieldDelegate overview](https://developer.apple.com/documentation/uikit/uitextfielddelegate?language=objc)

use super::{
    send_actions, UIControlEventEditingChanged, UIControlEventEditingDidBegin,
    UIControlEventEditingDidEnd, UIControlEventEditingDidEndOnExit,
};
use crate::dyld::{ConstantExports, HostConstant};
use crate::frameworks::core_graphics::{CGFloat, CGPoint, CGRect};
use crate::frameworks::foundation::{ns_string, NSInteger, NSRange, NSUInteger};
use crate::frameworks::uikit::ui_font::{UITextAlignment, UITextAlignmentLeft};
use crate::frameworks::uikit::ui_view::ui_window::{
    UIKeyboardDidHideNotification, UIKeyboardDidShowNotification, UIKeyboardWillHideNotification,
    UIKeyboardWillShowNotification,
};
use crate::impl_HostObject_with_superclass;
use crate::objc::{
    id, msg, msg_class, msg_super, nil, objc_classes, release, todo_objc_setter, ClassExports,
    NSZonePtr, SEL,
};
use crate::Environment;

type UIKeyboardAppearance = NSInteger;
type UIKeyboardType = NSInteger;
pub type UIReturnKeyType = NSInteger;
type UITextAutocapitalizationType = NSInteger;
type UITextAutocorrectionType = NSInteger;

const UITextFieldTextDidChangeNotification: &str = "UITextFieldTextDidChangeNotification";

/// `NSNotificationName` values.
pub const CONSTANTS: ConstantExports = &[(
    "_UITextFieldTextDidChangeNotification",
    HostConstant::NSString(UITextFieldTextDidChangeNotification),
)];

struct UITextFieldHostObject {
    superclass: super::UIControlHostObject,
    delegate: id,
    editing: bool,
    text_label: id,
    backgrounds: [id; 2],
    background_view: id,
    border_style: NSInteger,
    /// Copied, like UIKit's `placeholder` property.
    placeholder: id,
    secure_text_entry: bool,
    input_accessory: id,
    automatic_return: bool,
}
impl_HostObject_with_superclass!(UITextFieldHostObject);
impl Default for UITextFieldHostObject {
    fn default() -> Self {
        UITextFieldHostObject {
            superclass: Default::default(),
            delegate: nil,
            editing: false,
            text_label: nil,
            backgrounds: [nil; 2],
            background_view: nil,
            border_style: 0,
            placeholder: nil,
            secure_text_entry: false,
            input_accessory: nil,
            automatic_return: false,
        }
    }
}

fn refresh_background(env: &mut Environment, field: id) {
    let enabled: bool = msg![env; field isEnabled];
    let host = env.objc.borrow::<UITextFieldHostObject>(field);
    let [normal, disabled] = host.backgrounds;
    let image = if host.border_style == 3 { nil }
        else if !enabled && disabled != nil { disabled } else { normal };
    let mut view = host.background_view;
    if view == nil && image != nil {
        let bounds: CGRect = msg![env; field bounds];
        let alloc: id = msg_class![env; UIImageView alloc];
        view = msg![env; alloc initWithFrame:bounds];
        env.objc.borrow_mut::<UITextFieldHostObject>(field).background_view = view;
        () = msg![env; field insertSubview:view atIndex:0i32];
    }
    if view != nil {
        () = msg![env; view setImage:image];
    }
}

fn set_field_background(env: &mut Environment, field: id, image: id, index: usize) {
    crate::objc::retain(env, image);
    let old = std::mem::replace(
        &mut env.objc.borrow_mut::<UITextFieldHostObject>(field).backgrounds[index], image);
    refresh_background(env, field);
    release(env, old);
}

pub const CLASSES: ClassExports = objc_classes! {

(env, this, _cmd);

@implementation UITextField: UIControl

// TODO: additional rendering (e.g. placeholder, border, clear button, etc.)
// TODO: more properties
// TODO: notifications

+ (id)allocWithZone:(NSZonePtr)_zone {
    let host_object = Box::<UITextFieldHostObject>::default();
    env.objc.alloc_object(this, host_object, &mut env.mem)
}

- (id)initWithFrame:(CGRect)frame {
    let this: id = msg_super![env; this initWithFrame:frame];

    // Borderless fields let their parent or custom background show through.
    // Explicit clearColor also avoids UILabel's fallback to white for nil.
    () = msg![env; this setOpaque:false];
    let bg_color: id = msg_class![env; UIColor clearColor];
    () = msg![env; this setBackgroundColor:bg_color];

    let text_label: id = msg_class![env; UILabel new];
    () = msg![env; text_label setBackgroundColor:bg_color];
    () = msg![env; text_label setTextAlignment:UITextAlignmentLeft];

    let text_color: id = msg_class![env; UIColor blackColor];
    () = msg![env; text_label setTextColor:text_color];

    let host_obj = env.objc.borrow_mut::<UITextFieldHostObject>(this);
    host_obj.text_label = text_label;

    () = msg![env; this addSubview:text_label];

    this
}

- (id)initWithCoder:(id)coder {
    let this: id = msg_super![env; this initWithCoder: coder];

    // TODO: actual decoding of properties

    let text_label: id = msg_class![env; UILabel new];

    let host_obj = env.objc.borrow_mut::<UITextFieldHostObject>(this);
    host_obj.text_label = text_label;

    () = msg![env; this addSubview:text_label];

    this
}

// Keep the guest's optional toolbar alive while installed. Actual
// presentation above a native keyboard remains a separate responsibility.
- (id)inputAccessoryView {
    env.objc.borrow::<UITextFieldHostObject>(this).input_accessory
}
- (())setInputAccessoryView:(id)view {
    crate::objc::retain(env, view);
    let host = env.objc.borrow_mut::<UITextFieldHostObject>(this);
    let previous = std::mem::replace(&mut host.input_accessory, view);
    release(env, previous);
}

- (())dealloc {
    // Focus is non-owning. A form may release its field during a callback
    // without resigning. Never dispatch another key to its former address.
    if env.framework_state.uikit.ui_responder.first_responder == this {
        env.framework_state.uikit.ui_responder.first_responder = nil;
    }
    let UITextFieldHostObject {
        text_label,
        backgrounds,
        background_view,
        placeholder,
        input_accessory,
        superclass,
        ..
    } = std::mem::take(env.objc.borrow_mut(this));
    // Preserve inherited ownership until the corresponding superclass dealloc.
    env.objc.borrow_mut::<UITextFieldHostObject>(this).superclass = superclass;

    release(env, background_view);
    for image in backgrounds { release(env, image); }
    release(env, input_accessory);
    release(env, text_label);
    release(env, placeholder);
    msg_super![env; this dealloc]
}

- (())layoutSubviews {
    let text_label = env.objc.borrow_mut::<UITextFieldHostObject>(this).text_label;
    let bounds: CGRect = msg![env; this bounds];

    let background = env.objc.borrow::<UITextFieldHostObject>(this).background_view;
    if background != nil { () = msg![env; background setFrame:bounds]; }
    () = msg![env; text_label setFrame:bounds];
}

- (id)text {
    let text_label = env.objc.borrow_mut::<UITextFieldHostObject>(this).text_label;
    msg![env; text_label text]
}
- (())setText:(id)text { // NSString*
    let text_label = env.objc.borrow_mut::<UITextFieldHostObject>(this).text_label;
    () = msg![env; text_label setText:text];

    // This will work only if all the text changes will call setText:!
    // This is the case right now.
    // (see `handle_text` and `handle_backspace` helper functions below)
    // TODO: actually check if setText: send this notif on each change
    // (e.g. does it send the notif if text hasn't changed)
    let center: id = msg_class![env; NSNotificationCenter defaultCenter];
    let name = ns_string::get_static_str(env, UITextFieldTextDidChangeNotification);
    // TODO: userInfo
    let _: () = msg![env; center postNotificationName:name object:this userInfo:nil];
}

- (())setTextColor:(id)color { // UIColor*
    let text_label = env.objc.borrow_mut::<UITextFieldHostObject>(this).text_label;
    msg![env; text_label setTextColor:color]
}

- (UITextAlignment)textAlignment {
    let text_label = env.objc.borrow::<UITextFieldHostObject>(this).text_label;
    msg![env; text_label textAlignment]
}

- (())setTextAlignment:(UITextAlignment)text_alignment {
    let text_label = env.objc.borrow_mut::<UITextFieldHostObject>(this).text_label;
    () = msg![env; text_label setTextAlignment:text_alignment];
}

- (())setFont:(id)new_font { // UIFont*
    let text_label = env.objc.borrow_mut::<UITextFieldHostObject>(this).text_label;
    msg![env; text_label setFont:new_font]
}
- (id)font {
    let text_label = env.objc.borrow::<UITextFieldHostObject>(this).text_label;
    msg![env; text_label font]
}

- (())setMinimumFontSize:(CGFloat)size {
    let text_label = env.objc.borrow_mut::<UITextFieldHostObject>(this).text_label;
    () = msg![env; text_label setMinimumFontSize:size];
}

- (())setAdjustsFontSizeToFitWidth:(bool)adjusts {
    // TODO: shrink the text to fit
    todo_objc_setter!(this, adjusts);
}

- (())setClearsOnBeginEditing:(bool)clear {
    todo_objc_setter!(this, clear);
}

- (())setClearButtonMode:(NSInteger)mode {
    todo_objc_setter!(this, mode);
}

- (())setSecureTextEntry:(bool)secure {
    env.objc.borrow_mut::<UITextFieldHostObject>(this).secure_text_entry = secure;
}
- (bool)isSecureTextEntry {
    env.objc.borrow::<UITextFieldHostObject>(this).secure_text_entry
}

- (())setPlaceholder:(id)placeholder { // NSString*
    let placeholder: id = msg![env; placeholder copy];
    let old = std::mem::replace(
        &mut env.objc.borrow_mut::<UITextFieldHostObject>(this).placeholder,
        placeholder,
    );
    release(env, old);
}
- (id)placeholder {
    env.objc.borrow::<UITextFieldHostObject>(this).placeholder
}

- (())setPosition:(CGPoint)position {
    todo_objc_setter!(this, position);
}

// weak/non-retaining
- (())setDelegate:(id)delegate { // something implementing UITextFieldDelegate
    log_dbg!("setDelegate:{:?}", delegate);
    let host_object = env.objc.borrow_mut::<UITextFieldHostObject>(this);
    host_object.delegate = delegate;
}
- (id)delegate {
    env.objc.borrow::<UITextFieldHostObject>(this).delegate
}

// UITextInputTraits implementation
- (())setAutocapitalizationType:(UITextAutocapitalizationType)type_ {
    todo_objc_setter!(this, type_);
}
- (())setAutocorrectionType:(UITextAutocorrectionType)type_ {
    todo_objc_setter!(this, type_);
}
- (())setReturnKeyType:(UIReturnKeyType)type_ {
    todo_objc_setter!(this, type_);
}
- (())setKeyboardAppearance:(UIKeyboardAppearance)appearance {
    todo_objc_setter!(this, appearance);
}
- (())setKeyboardType:(UIKeyboardType)type_ {
    todo_objc_setter!(this, type_);
}
- (())setBorderStyle:(NSInteger)style {
    env.objc.borrow_mut::<UITextFieldHostObject>(this).border_style = style;
    refresh_background(env, this);
}
- (NSInteger)borderStyle {
    env.objc.borrow::<UITextFieldHostObject>(this).border_style
}
- (id)background {
    env.objc.borrow::<UITextFieldHostObject>(this).backgrounds[0]
}
- (())setBackground:(id)image {
    set_field_background(env, this, image, 0);
}
- (id)disabledBackground {
    env.objc.borrow::<UITextFieldHostObject>(this).backgrounds[1]
}
- (())setDisabledBackground:(id)image {
    set_field_background(env, this, image, 1);
}
- (())setEnabled:(bool)enabled {
    () = msg_super![env; this setEnabled:enabled];
    refresh_background(env, this);
}
- (bool)enablesReturnKeyAutomatically {
    env.objc.borrow::<UITextFieldHostObject>(this).automatic_return
}
- (())setEnablesReturnKeyAutomatically:(bool)enables {
    env.objc.borrow_mut::<UITextFieldHostObject>(this).automatic_return = enables;
}

- (())touchesBegan:(id)_touches // NSSet* of UITouch*
         withEvent:(id)_event { // UIEvent*
    if env.options.display_trace && env.window.is_some() {
        let field = this.to_bits();
        let editing = env.objc.borrow::<UITextFieldHostObject>(this).editing;
        env.on_parent_stack_in_coroutine(move |w, _| {
            w.trace_text_focus(if editing { "tap-editing" } else { "tap-inactive" }, field, field);
        });
    }
    let _: bool = msg![env; this becomeFirstResponder];
}

- (bool)isEditing {
    env.objc.borrow::<UITextFieldHostObject>(this).editing
}

- (bool)becomeFirstResponder {
    log_dbg!("becomeFirstResponder");
    let enabled: bool = msg![env; this isEnabled];
    if !enabled { return false; }

    if env.objc.borrow::<UITextFieldHostObject>(this).editing {
        return true;
    }

    let delegate: id = env.objc.borrow::<UITextFieldHostObject>(this).delegate;
    let sel: SEL = env.objc.register_host_selector("textFieldShouldBeginEditing:".to_string(), &mut env.mem);
    let responds: bool = msg![env; delegate respondsToSelector:sel];
    if delegate != nil && responds && !msg![env; delegate textFieldShouldBeginEditing:this] {
        return false;
    }

    // If text is nil, it becomes an empty string
    // on becoming the first responder.
    // This behaviour was validated on the Aspen Simulator
    let text_label = env
        .objc
        .borrow_mut::<UITextFieldHostObject>(this)
        .text_label;
    let curr_text: id = msg![env; text_label text];
    if curr_text == nil {
        let empty = ns_string::get_static_str(env, "");
        () = msg![env; text_label setText:empty];
    }

    let center: id = msg_class![env; NSNotificationCenter defaultCenter];
    let name = ns_string::get_static_str(env, UIKeyboardWillShowNotification);
    // TODO: userInfo
    let _: () = msg![env; center postNotificationName:name object:this userInfo:nil];

    env.framework_state.uikit.ui_responder.first_responder = this;
    let field = this.to_bits();
    env.on_parent_stack_in_coroutine(move |window, _| {
        window.trace_text_focus("start-before", field, field);
        window.start_text_input();
        window.trace_text_focus("start-after", field, field);
    });

    let name = ns_string::get_static_str(env, UIKeyboardDidShowNotification);
    // TODO: userInfo
    let _: () = msg![env; center postNotificationName:name object:this userInfo:nil];

    // TODO: is it the right spot?
    env.objc.borrow_mut::<UITextFieldHostObject>(this).editing = true;

    let sel: SEL = env.objc.register_host_selector("textFieldDidBeginEditing:".to_string(), &mut env.mem);
    if msg![env; delegate respondsToSelector:sel] {
        () = msg![env; delegate textFieldDidBeginEditing:this];
    }
    send_actions(env, this, nil, UIControlEventEditingDidBegin);

    true
}

- (bool)resignFirstResponder {
    log_dbg!("resignFirstResponder");

    if !env.objc.borrow::<UITextFieldHostObject>(this).editing {
        return true;
    }

    let delegate: id = env.objc.borrow::<UITextFieldHostObject>(this).delegate;
    // The begin callback for another field may already have transferred
    // ownership of the keyboard. A late resignation cannot undo that.
    let _held = crate::objc::retain(env, this);
    let sel: SEL = env.objc.register_host_selector("textFieldShouldEndEditing:".to_string(), &mut env.mem);
    let responds: bool = msg![env; delegate respondsToSelector:sel];
    if delegate != nil && responds && !msg![env; delegate textFieldShouldEndEditing:this] {
        release(env, this);
        return false;
    }

    if env.framework_state.uikit.ui_responder.first_responder == this {
        let center: id = msg_class![env; NSNotificationCenter defaultCenter];
        let name = ns_string::get_static_str(env, UIKeyboardWillHideNotification);
        let _: () = msg![env; center postNotificationName:name object:this userInfo:nil];

        // A notification observer can move focus synchronously.
        if env.framework_state.uikit.ui_responder.first_responder == this {
            env.framework_state.uikit.ui_responder.first_responder = nil;
            let field = this.to_bits();
            env.on_parent_stack_in_coroutine(move |window, _| {
                window.stop_text_input();
                window.trace_text_focus("stop-after", field, field);
            });
            let name = ns_string::get_static_str(env, UIKeyboardDidHideNotification);
            let _: () = msg![env; center postNotificationName:name object:this userInfo:nil];
        }
    }

    // TODO: is it the right spot?
    env.objc.borrow_mut::<UITextFieldHostObject>(this).editing = false;

    let delegate = env.objc.borrow::<UITextFieldHostObject>(this).delegate;
    let sel: SEL = env.objc.register_host_selector("textFieldDidEndEditing:".to_string(), &mut env.mem);
    if msg![env; delegate respondsToSelector:sel] {
        () = msg![env; delegate textFieldDidEndEditing:this];
    }
    send_actions(env, this, nil, UIControlEventEditingDidEnd);
    release(env, this);

    true
}

@end

};

pub(crate) fn owns_editing_session(env: &Environment, field: id) -> bool {
    field != nil && env.framework_state.uikit.ui_responder.first_responder == field
        && env.objc.borrow::<UITextFieldHostObject>(field).editing
}

pub fn handle_text(env: &mut Environment, text_field: id, text: String) {
    log_dbg!("Calling handle_text for {:?} with '{}'", text_field, text);
    // SDL delivers committed strings, which can contain multiple UTF-16
    // units. Ask the delegate once about the complete replacement.
    if text.is_empty() {
        return;
    }
    let txt = ns_string::from_rust_string(env, text);

    let text_label = env
        .objc
        .borrow_mut::<UITextFieldHostObject>(text_field)
        .text_label;
    let mut curr_text = msg![env; text_label text];
    if curr_text == nil {
        curr_text = ns_string::get_static_str(env, "");
    }
    log_dbg!(
        "handle_text, curr_text: {}",
        ns_string::to_rust_string(env, curr_text)
    );

    let len = msg![env; curr_text length];
    let range = NSRange {
        location: len,
        length: 0,
    };

    let delegate: id = env
        .objc
        .borrow::<UITextFieldHostObject>(text_field)
        .delegate;
    // A delegate can dismiss the form or replace its text during validation.
    let text_field = crate::objc::retain(env, text_field);
    let curr_text = crate::objc::retain(env, curr_text);
    let sel: SEL = env.objc.register_host_selector(
        String::from("textField:shouldChangeCharactersInRange:replacementString:"),
        &mut env.mem,
    );
    let responds: bool = msg![env; delegate respondsToSelector:sel];
    let should = delegate == nil
        || !responds
        || msg![env; delegate textField:text_field shouldChangeCharactersInRange:range replacementString:txt];
    if should {
        let new_text: id = msg![env; curr_text stringByAppendingString:txt];
        log_dbg!(
            "handle_text, new_text: {}",
            ns_string::to_rust_string(env, new_text)
        );
        // TODO: refactor this to proper update() method
        () = msg![env; text_label setText:new_text];
        () = msg![env; text_field setNeedsDisplay];
        release(env, new_text);
        send_actions(env, text_field, nil, UIControlEventEditingChanged);
    }
    release(env, curr_text);
    release(env, text_field);
    release(env, txt);
}

pub fn handle_backspace(env: &mut Environment, text_field: id) {
    log_dbg!("Calling handle_backspace for {:?}", text_field);
    let text_label = env
        .objc
        .borrow_mut::<UITextFieldHostObject>(text_field)
        .text_label;
    let curr_text: id = msg![env; text_label text];

    let len: NSUInteger = msg![env; curr_text length];
    if len == 0 {
        return;
    }
    // Keep UTF-16 surrogate pairs together. This is scalar deletion,
    // not full composed-character segmentation.
    let mut start = len - 1;
    let last: u16 = msg![env; curr_text characterAtIndex:start];
    if start > 0 && (0xdc00..=0xdfff).contains(&last) {
        let prev: u16 = msg![env; curr_text characterAtIndex:(start - 1)];
        if (0xd800..=0xdbff).contains(&prev) {
            start -= 1;
        }
    }
    let range = NSRange {
        location: start,
        length: len - start,
    };
    let empty = ns_string::get_static_str(env, "");

    let delegate: id = env
        .objc
        .borrow::<UITextFieldHostObject>(text_field)
        .delegate;
    // A delegate can dismiss the form or replace its text during validation.
    let text_field = crate::objc::retain(env, text_field);
    let curr_text = crate::objc::retain(env, curr_text);
    let sel: SEL = env.objc.register_host_selector(
        String::from("textField:shouldChangeCharactersInRange:replacementString:"),
        &mut env.mem,
    );
    let responds: bool = msg![env; delegate respondsToSelector:sel];
    let should = delegate == nil
        || !responds
        || msg![env; delegate textField:text_field shouldChangeCharactersInRange:range replacementString:empty];
    if should {
        // Autoreleased, so not released here.
        let new_text: id = msg![env; curr_text substringToIndex:start];
        log_dbg!(
            "handle_backspace, new_text: {}",
            ns_string::to_rust_string(env, new_text)
        );
        // TODO: refactor this to proper update() method
        () = msg![env; text_label setText:new_text];
        () = msg![env; text_field setNeedsDisplay];
        send_actions(env, text_field, nil, UIControlEventEditingChanged);
    }
    release(env, curr_text);
    release(env, text_field);
}

pub fn handle_return(env: &mut Environment, text_field: id) {
    log_dbg!("Calling handle_return for {:?}", text_field);
    // A delegate may dismiss the form and drop the last UI owner.
    // Keep the original sender alive through the whole Return dispatch.
    let text_field = crate::objc::retain(env, text_field);
    if env.objc.borrow::<UITextFieldHostObject>(text_field).automatic_return {
        let text: id = msg![env; text_field text];
        let length: u32 = msg![env; text length];
        if length == 0 {
            release(env, text_field);
            return;
        }
    }
    let delegate: id = env
        .objc
        .borrow::<UITextFieldHostObject>(text_field)
        .delegate;
    let sel: SEL = env
        .objc
        .register_host_selector("textFieldShouldReturn:".to_string(), &mut env.mem);
    let should = !msg![env; delegate respondsToSelector:sel]
        || msg![env; delegate textFieldShouldReturn:text_field];
    // As on iOS, the keyboard is hidden if anything handles the event.
    if should && send_actions(env, text_field, nil, UIControlEventEditingDidEndOnExit) {
        let _: bool = msg![env; text_field resignFirstResponder];
    }
    release(env, text_field);
}

#[cfg(test)]
pub(crate) const RETURN_TEST: ClassExports = objc_classes! {
    (env, this, _cmd);
    @implementation PhaseSevenFieldDelegate: NSObject
    - (bool)textField:(id)field shouldChangeCharactersInRange:(NSRange)_range replacementString:(id)_replacement {
        () = msg![env; field setDelegate:nil];
        () = msg![env; field setText:nil];
        release(env, field);
        true
    }
    - (bool)textFieldShouldReturn:(id)field {
        () = msg![env; field setDelegate:nil];
        release(env, field); // dismiss the form, dropping its sole ownership
        true
    }
    @end
};

#[test]
fn phase28_field_change_delegate_can_dismiss_while_typing_or_deleting() {
    let env = &mut Environment::new_fake_for_test_with_thread();
    let stack = env.mem.alloc(0x10000);
    env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
    let pool: id = msg_class![env; NSAutoreleasePool new];
    let delegate: id = msg_class![env; PhaseSevenFieldDelegate new];
    for deleting in [false, true] {
        let field: id = msg_class![env; UITextField new];
        handle_text(env, field, "abc".to_owned());
        () = msg![env; field setDelegate:delegate];
        env.framework_state.uikit.ui_responder.first_responder = field;
        if deleting {
            handle_backspace(env, field);
        } else {
            handle_text(env, field, "d".to_owned());
        }
        assert!(env.objc.get_host_object(field).is_none());
        assert_eq!(env.framework_state.uikit.ui_responder.first_responder, nil);
    }
    release(env, delegate);
    () = msg![env; pool drain];
    env.mem.free(stack);
}

#[test]
fn phase28_field_teardown_clears_only_its_own_focus() {
    let env = &mut Environment::new_fake_for_test_with_thread();
    let stack = env.mem.alloc(0x10000);
    env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
    let pool: id = msg_class![env; NSAutoreleasePool new];
    let old: id = msg_class![env; UITextField new];
    let active: id = msg_class![env; UITextField new];
    env.framework_state.uikit.ui_responder.first_responder = active;
    release(env, old);
    assert_eq!(env.framework_state.uikit.ui_responder.first_responder, active);
    release(env, active);
    assert_eq!(env.framework_state.uikit.ui_responder.first_responder, nil);
    () = msg![env; pool drain];
    env.mem.free(stack);
}

#[test]
fn phase28_old_field_resignation_cannot_hide_a_new_keyboard() {
    let env = &mut Environment::new_fake_for_test_with_thread();
    let stack = env.mem.alloc(0x10000);
    env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
    let pool: id = msg_class![env; NSAutoreleasePool new];
    let old: id = msg_class![env; UITextField new];
    let active: id = msg_class![env; UITextField new];
    env.objc.borrow_mut::<UITextFieldHostObject>(old).editing = true;
    env.objc.borrow_mut::<UITextFieldHostObject>(active).editing = true;
    env.framework_state.uikit.ui_responder.first_responder = active;
    assert!(!owns_editing_session(env, old));
    assert!(owns_editing_session(env, active));
    let ok: bool = msg![env; old resignFirstResponder];
    assert!(ok);
    assert_eq!(env.framework_state.uikit.ui_responder.first_responder, active);
    assert!(!env.objc.borrow::<UITextFieldHostObject>(old).editing);
    assert!(env.objc.borrow::<UITextFieldHostObject>(active).editing);
    release(env, old);
    release(env, active);
    () = msg![env; pool drain];
    env.mem.free(stack);
}

#[test]
fn phase28_field_alignment_round_trip() {
    let env = &mut Environment::new_fake_for_test_with_thread();
    let stack = env.mem.alloc(0x10000);
    env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
    let pool: id = msg_class![env; NSAutoreleasePool new];
    let field: id = msg_class![env; UITextField new];
    for alignment in [2, 1, 0] {
        () = msg![env; field setTextAlignment:alignment];
        let actual: UITextAlignment = msg![env; field textAlignment];
        assert_eq!(actual, alignment);
    }
    () = msg![env; field release];
    () = msg![env; pool drain];
    env.mem.free(stack);
}

#[test]
fn phase26b_return_trait_and_empty_field_dispatch() {
    let env = &mut Environment::new_fake_for_test_with_thread();
    let stack = env.mem.alloc(0x10000);
    env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
    let pool: id = msg_class![env; NSAutoreleasePool new];
    let delegate: id = msg_class![env; PhaseSevenFieldDelegate new];
    let field: id = msg_class![env; UITextField new];
    let view: id = msg_class![env; UITextView new];
    for input in [field, view] {
        let initial: bool = msg![env; input enablesReturnKeyAutomatically];
        assert!(!initial);
        for flag in [true, false, true] {
            () = msg![env; input setEnablesReturnKeyAutomatically:flag];
            let actual: bool = msg![env; input enablesReturnKeyAutomatically];
            assert_eq!(actual, flag);
        }
    }
    () = msg![env; field setDelegate:delegate];
    handle_return(env, field);
    assert!(env.objc.get_host_object(field).is_some());
    let text = ns_string::get_static_str(env, " ");
    () = msg![env; field setText:text];
    handle_return(env, field);
    release(env, view);
    release(env, delegate);
    release(env, pool);
    assert!(env.objc.get_host_object(field).is_none());
    env.mem.free(stack);
}

#[test]
fn phase7_return_delegate_can_drop_the_field_owner() {
    let env = &mut Environment::new_fake_for_test_with_thread();
    let stack = env.mem.alloc(0x10000);
    env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
    let pool: id = msg_class![env; NSAutoreleasePool new];
    let delegate: id = msg_class![env; PhaseSevenFieldDelegate new];
    let field: id = msg_class![env; UITextField new];
    () = msg![env; field setDelegate:delegate];
    env.framework_state.uikit.ui_responder.first_responder = field;
    handle_return(env, field);
    release(env, delegate);
    release(env, pool);
    assert!(env.objc.get_host_object(field).is_none());
    assert_eq!(env.framework_state.uikit.ui_responder.first_responder, nil);
}
