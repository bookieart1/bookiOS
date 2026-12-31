/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! Standalone navigation bars mount the top item's title and left control.
//! Controller-managed bars handle their navigation stack separately.

use crate::frameworks::core_graphics::CGRect;
use crate::frameworks::foundation::{ns_array, NSInteger, NSUInteger};
use crate::objc::{
    autorelease, id, impl_HostObject_with_superclass, msg, msg_class, msg_super, nil, objc_classes, release,
    retain, ClassExports, NSZonePtr,
};

#[derive(Default)]
struct UINavigationBarHostObject {
    superclass: super::UIViewHostObject,
    items: Vec<id>,
    managed: bool,
    standard_background: Option<id>,
    observed: id,
    mounted: [id; 2],
    delegate: id,
    bar_style: NSInteger,
    tint_color: id,
    translucent: bool,
}
impl_HostObject_with_superclass!(UINavigationBarHostObject);

pub(crate) fn style_managed_bar(env: &mut crate::Environment, bar: id) {
    let layer: id = msg![env; bar layer];
    let contents: id = msg![env; layer contents];
    let host = env.objc.borrow::<UINavigationBarHostObject>(bar);
    if !host.managed || (contents != nil && Some(contents) != host.standard_background) {
        return;
    }
    let tint = host.tint_color;
    let style = host.bar_style;
    let image = if tint != nil {
        () = msg![env; layer setContents:nil];
        () = msg![env; bar setBackgroundColor:tint];
        nil
    } else {
        let clear: id = msg_class![env; UIColor clearColor];
        () = msg![env; bar setBackgroundColor:clear];
        super::ui_toolbar::navigation_background(env, bar, style)
    };
    let old = env.objc.borrow_mut::<UINavigationBarHostObject>(bar).standard_background.replace(image);
    if let Some(old) = old { release(env, old); }
}

pub(crate) fn mark_managed(env: &mut crate::Environment, bar: id) {
    env.objc.borrow_mut::<UINavigationBarHostObject>(bar).managed = true;
    update_observation(env, bar);
}

fn update_observation(env: &mut crate::Environment, bar: id) {
    use crate::frameworks::uikit::ui_navigation_item::observe_bar;
    if !env.options.navigation_back_control { return; }
    let host = env.objc.borrow_mut::<UINavigationBarHostObject>(bar);
    let next = if host.managed { nil } else { host.items.last().copied().unwrap_or(nil) };
    let old = std::mem::replace(&mut host.observed, next);
    if old == next { return; }
    observe_bar(env, old, bar, false);
    observe_bar(env, next, bar, true);
    () = msg![env; bar setNeedsLayout];
}

fn layout_items(env: &mut crate::Environment, bar: id) {
    use crate::frameworks::core_graphics::{CGPoint, CGSize};
    use crate::frameworks::uikit::ui_bar_item::ui_bar_button_item::UIBarButtonItemHostObject;
    let host = env.objc.borrow::<UINavigationBarHostObject>(bar);
    let item = host.observed;
    let mounted = host.mounted;
    if item == nil && mounted == [nil; 2] { return; }
    let bounds: CGRect = msg![env; bar bounds];
    let left: id = msg![env; item leftBarButtonItem];
    let title: id = msg![env; item titleView];
    let (control, label) = if left != nil {
        env.objc.get_host_object(left).and_then(|o| o.as_any().downcast_ref::<UIBarButtonItemHostObject>())
            .map(|h| (h.custom_view, h.label)).unwrap_or((nil, nil))
    } else { (nil, nil) };
    let tint: id = msg![env; bar tintColor];
    if tint != nil { () = msg![env; bar setBackgroundColor:tint]; }
    for (i, view) in [control, title].into_iter().enumerate() {
        let prior = mounted[i];
        if prior != nil && view != prior {
            env.objc.borrow_mut::<UINavigationBarHostObject>(bar).mounted[i] = nil;
            let parent: id = msg![env; prior superview];
            if parent == bar { () = msg![env; prior removeFromSuperview]; }
            release(env, prior);
        }
        if view == nil { continue; }
        let parent: id = msg![env; view superview];
        if parent != nil && parent != bar { continue; }
        let mut frame: CGRect = msg![env; view frame];
        if i == 0 && label != nil {
            frame.size = CGSize { width: 80.0, height: 36.0 };
            let rect = CGRect { origin: CGPoint::default(), size: frame.size };
            () = msg![env; label setFrame:rect];
        }
        // Reserve space for the actual mounted left control before
        // centering the title, even when it was initialized at full width.
        if i == 1 && control != nil {
            let button: CGRect = msg![env; control frame];
            let inset = button.origin.x + button.size.width + 4.0;
            if bounds.size.width > 2.0 * inset {
                frame.size.width = frame.size.width.min(bounds.size.width - 2.0 * inset);
            }
            let label_class: id = crate::objc::msg_class![env; UILabel class];
            if msg![env; view isKindOfClass:label_class] {
                let align = crate::frameworks::uikit::ui_font::UITextAlignmentCenter;
                () = msg![env; view setTextAlignment:align];
                () = msg![env; view setAdjustsFontSizeToFitWidth:true];
                () = msg![env; view setMinimumFontSize:10.0f32];
            }
        }
        frame.origin.x = if i == 0 { 4.0 } else { (bounds.size.width - frame.size.width) / 2.0 };
        frame.origin.y = (bounds.size.height - frame.size.height) / 2.0;
        () = msg![env; view setFrame:frame];
        if prior != view {
            retain(env, view);
            env.objc.borrow_mut::<UINavigationBarHostObject>(bar).mounted[i] = view;
        }
        if parent == nil { () = msg![env; bar addSubview:view]; }
    }
}

pub const CLASSES: ClassExports = objc_classes! {

(env, this, _cmd);

@implementation UINavigationBar: UIView

+ (id)allocWithZone:(NSZonePtr)_zone {
    env.objc.alloc_object(this, Box::<UINavigationBarHostObject>::default(), &mut env.mem)
}

- (id)initWithFrame:(CGRect)frame {
    msg_super![env; this initWithFrame:frame]
}

- (id)initWithCoder:(id)coder {
    msg_super![env; this initWithCoder:coder]
}

// A navigation bar owns its drawing method. A guest replacing it via
// class_getInstanceMethod must not change UIView drawing for the entire app.
// The standard appearance is supplied by the bar layer in style_managed_bar.
- (())drawRect:(CGRect)_rect {
    msg_super![env; this drawRect:_rect]
}

- (id)delegate {
    env.objc.borrow::<UINavigationBarHostObject>(this).delegate
}
- (())setDelegate:(id)delegate {
    env.objc.borrow_mut::<UINavigationBarHostObject>(this).delegate = delegate;
}

- (id)items {
    let items = env.objc.borrow::<UINavigationBarHostObject>(this).items.clone();
    for item in &items {
        retain(env, *item);
    }
    let array = ns_array::from_vec(env, items);
    autorelease(env, array)
}
- (id)topItem {
    env.objc
        .borrow::<UINavigationBarHostObject>(this)
        .items
        .last()
        .copied()
        .unwrap_or(nil)
}
- (id)backItem {
    let items = &env.objc.borrow::<UINavigationBarHostObject>(this).items;
    if items.len() >= 2 {
        items[items.len() - 2]
    } else {
        nil
    }
}

- (())setItems:(id)items {
    () = msg![env; this setItems:items animated:false];
}
- (())setItems:(id)items animated:(bool)_animated {
    let count: NSUInteger = msg![env; items count];
    let mut new_items = Vec::with_capacity(count as usize);
    for index in 0..count {
        let item: id = msg![env; items objectAtIndex:index];
        retain(env, item);
        new_items.push(item);
    }
    let old_items = std::mem::replace(
        &mut env.objc.borrow_mut::<UINavigationBarHostObject>(this).items,
        new_items,
    );
    update_observation(env, this);
    for item in old_items {
        release(env, item);
    }
}

- (())pushNavigationItem:(id)item animated:(bool)_animated {
    retain(env, item);
    env.objc.borrow_mut::<UINavigationBarHostObject>(this).items.push(item);
    update_observation(env, this);
}
- (id)popNavigationItemAnimated:(bool)_animated {
    let item = env
        .objc
        .borrow_mut::<UINavigationBarHostObject>(this)
        .items
        .pop()
        .unwrap_or(nil);
    if item != nil {
        update_observation(env, this);
        autorelease(env, item);
    }
    item
}

- (NSInteger)barStyle {
    env.objc.borrow::<UINavigationBarHostObject>(this).bar_style
}
- (())setBarStyle:(NSInteger)style {
    env.objc.borrow_mut::<UINavigationBarHostObject>(this).bar_style = style;
    if env.objc.borrow::<UINavigationBarHostObject>(this).standard_background.is_some() {
        style_managed_bar(env, this);
    }
}
- (id)tintColor {
    env.objc.borrow::<UINavigationBarHostObject>(this).tint_color
}
- (())setTintColor:(id)color {
    retain(env, color);
    let old = std::mem::replace(
        &mut env.objc.borrow_mut::<UINavigationBarHostObject>(this).tint_color,
        color,
    );
    release(env, old);
    if env.objc.borrow::<UINavigationBarHostObject>(this).standard_background.is_some() {
        style_managed_bar(env, this);
    }
}
- (bool)isTranslucent {
    env.objc.borrow::<UINavigationBarHostObject>(this).translucent
}
- (())setTranslucent:(bool)translucent {
    env.objc.borrow_mut::<UINavigationBarHostObject>(this).translucent = translucent;
}

- (())layoutSubviews {
    () = msg_super![env; this layoutSubviews];
    layout_items(env, this);
}

- (())dealloc {
    let host = env.objc.borrow::<UINavigationBarHostObject>(this);
    let (observed, mounted) = (host.observed, host.mounted);
    if let Some(image) = host.standard_background { release(env, image); }
    crate::frameworks::uikit::ui_navigation_item::observe_bar(env, observed, this, false);
    for v in mounted { release(env, v); }

    let (items, tint_color) = {
        let host = env.objc.borrow_mut::<UINavigationBarHostObject>(this);
        (std::mem::take(&mut host.items), host.tint_color)
    };
    for item in items {
        release(env, item);
    }
    release(env, tint_color);
    msg_super![env; this dealloc]
}

@end

};

#[test]
fn phase28_standalone_bar_observes_top_and_releases_replaced_title() {
    use crate::objc::msg_class;
    use crate::frameworks::core_graphics::{CGPoint, CGSize};
    let env = &mut crate::Environment::new_fake_for_test_with_thread();
    assert!(env.options.navigation_back_control);
    let stack = env.mem.alloc(0x10000);
    env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
    let pool: id = msg_class![env; NSAutoreleasePool new];
    let bar: id = msg_class![env; UINavigationBar alloc];
    let frame = CGRect { origin: CGPoint::default(), size: CGSize { width:320.0, height:44.0 } };
    let bar: id = msg![env; bar initWithFrame:frame];
    let sel = env.objc.lookup_selector("drawRect:").unwrap();
    assert!(env.objc.object_has_uninherited_method(&env.mem, bar, sel));
    assert!(!super::has_custom_drawing(env, bar));
    let first: id = msg_class![env; UINavigationItem new];
    let second: id = msg_class![env; UINavigationItem new];
    let title: id = msg_class![env; UIView new];
    () = msg![env; bar pushNavigationItem:first animated:false];
    () = msg![env; first setTitleView:title];
    () = msg![env; bar layoutSubviews];
    let p: id = msg![env; title superview];
    assert_eq!(p,bar);
    () = msg![env; bar pushNavigationItem:second animated:false];
    () = msg![env; bar layoutSubviews];
    let p: id = msg![env; title superview];
    assert_eq!(p,nil);
    let popped: id = msg![env; bar popNavigationItemAnimated:false];
    assert_eq!(popped,second);
    () = msg![env; bar layoutSubviews];
    let p: id = msg![env; title superview];
    assert_eq!(p,bar);
    release(env,bar);
    () = msg![env; first setTitleView:nil];
    release(env,title);
    release(env,first);
    release(env,second);
    release(env,pool);
    env.mem.free(stack);
}
