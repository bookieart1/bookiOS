/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! `UINavigationController`.

use crate::frameworks::core_graphics::CGRect;
use crate::frameworks::foundation::ns_string::get_static_str;
use crate::frameworks::foundation::{ns_array, NSUInteger};
use crate::objc::{
    autorelease, id, impl_HostObject_with_superclass, msg, msg_class, msg_super, nil,
    objc_classes, release, retain, ClassExports, NSZonePtr, SEL,
};

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::Environment;

    thread_local! {
        static APPEARANCE: std::cell::RefCell<Vec<(id, bool)>> = Default::default();
    }
    pub(crate) const PROBES: ClassExports = objc_classes! {
    (env, this, _cmd);
    @implementation PhaseSevenNavigationProbe: UIViewController
    - (bool)shouldAutorotateToInterfaceOrientation:(i32)ori {
        matches!(ori, 3 | 4)
    }
    - (())viewWillAppear:(bool)_animated {
        APPEARANCE.with(|v| v.borrow_mut().push((this, false)));
    }
    - (())viewDidAppear:(bool)_animated {
        APPEARANCE.with(|v| v.borrow_mut().push((this, true)));
    }
    @end
    };

    #[test]
    fn restored_stack_mounts_previous_screen_and_can_be_replaced() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let stack = env.mem.alloc(0x10000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let nav: id = msg_class![env; UINavigationController alloc];
        let root: id = msg_class![env; PhaseSevenNavigationProbe new];
        let detail: id = msg_class![env; PhaseSevenNavigationProbe new];
        for controller in [nav, root, detail] {
            let view: id = msg_class![env; UIView new];
            () = msg![env; controller setView:view];
            release(env, view);
        }
        let list: id = msg_class![env; NSMutableArray new];
        () = msg![env; list addObject:root];
        () = msg![env; list addObject:detail];
        for animated in [false, true] {
            () = msg![env; nav setViewControllers:list animated:animated];
        }
        let view: id = msg![env; root view];
        let parent: id = msg![env; view superview];
        assert_eq!(parent, nil);
        APPEARANCE.with(|v| v.borrow_mut().clear());
        let popped: id = msg![env; nav popViewControllerAnimated:false];
        assert_eq!(popped, detail);
        let parent: id = msg![env; view superview];
        let container: id = msg![env; nav view];
        assert_eq!(parent, container);
        APPEARANCE.with(|v| assert_eq!(v.borrow().as_slice(), &[(root, false), (root, true)]));
        for value in [list, detail, root, nav, pool] { release(env, value); }
        env.mem.free(stack);
    }

    #[test]
    fn decoded_single_root_waits_for_container_then_appears_once() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let stack = env.mem.alloc(0x10000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let nav: id = msg_class![env; UINavigationController alloc];
        let root: id = msg_class![env; PhaseSevenNavigationProbe new];
        let controllers: id = msg_class![env; NSArray arrayWithObject:root];
        APPEARANCE.with(|v| v.borrow_mut().clear());
        defer_unloaded_root(env, nav);
        () = msg![env; nav setViewControllers:controllers animated:false];
        let top: id = msg![env; nav topViewController];
        assert_eq!(top, root);
        APPEARANCE.with(|v| assert!(v.borrow().is_empty()));
        let container: id = msg_class![env; UIView new];
        let child: id = msg_class![env; UIView new];
        () = msg![env; nav setView:container];
        () = msg![env; root setView:child];
        for _ in 0..2 {
            let _: id = msg![env; nav view];
        }
        APPEARANCE.with(|v| assert_eq!(v.borrow().as_slice(), &[(root, false), (root, true)]));
        for value in [child, container, root, nav, pool] { release(env, value); }
        env.mem.free(stack);
    }

    #[test]
    fn phase23_navigation_queries_visible_orientation() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let stack = env.mem.alloc(0x10000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let nav: id = msg_class![env; UINavigationController alloc];
        for top in [nil, msg_class![env; PhaseSevenNavigationProbe new],
                    msg_class![env; UIViewController new]] {
            if top != nil {
                env.objc.borrow_mut::<UINavigationControllerHostObject>(nav).navigation_stack.push(top);
            }
            let landscape = env.objc.borrow::<UINavigationControllerHostObject>(nav).navigation_stack.len() == 1;
            for ori in 1..=4i32 {
                let allowed: bool = msg![env; nav shouldAutorotateToInterfaceOrientation:ori];
                assert_eq!(allowed, if landscape { ori >= 3 } else { ori == 1 });
            }
        }
        release(env, nav);
        release(env, pool);
    }

    #[test]
    fn phase7_pop_redisplays_only_final_controller() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let stack = env.mem.alloc(0x10000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let nav: id = msg_class![env; UINavigationController alloc];
        let bar: id = msg_class![env; UINavigationBar new];
        env.objc.borrow_mut::<UINavigationControllerHostObject>(nav).navigation_bar = bar;
        let mut ids = Vec::new();
        for _ in 0..4 {
            let vc: id = msg_class![env; PhaseSevenNavigationProbe new];
            let view: id = msg_class![env; UIView new];
            () = msg![env; vc setView:view];
            release(env, view);
            super::super::set_navigation_controller(env, vc, nav);
            env.objc.borrow_mut::<UINavigationControllerHostObject>(nav).navigation_stack.push(vc);
            ids.push(vc);
        }
        APPEARANCE.with(|v| v.borrow_mut().clear());
        let last: id = msg![env; nav popViewControllerAnimated:true];
        assert_eq!(last, ids[3]);
        let _: id = msg![env; nav popToRootViewControllerAnimated:false];
        let unchanged: id = msg![env; nav popViewControllerAnimated:false];
        assert_eq!(unchanged, nil);
        APPEARANCE.with(|v| assert_eq!(v.borrow().as_slice(), &[
            (ids[2], false), (ids[2], true), (ids[0], false), (ids[0], true)
        ]));
        release(env, nav);
        release(env, pool);
    }

    #[test]
    fn controller_observes_container_and_stable_navigation_bar_state() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let root: id = msg_class![env; UIViewController new];
        let nav: id = msg_class![env; UINavigationController alloc];
        super::super::set_navigation_controller(env, root, nav);
        let observed: id = msg![env; root navigationController];
        assert_eq!(observed, nav);

        // Avoid forcing UIView screen/bundle loading in this synthetic host
        // fixture. Supplying an allocated bar directly still exercises the
        // controller's stable ownership and the bar's item-stack contract.
        let bar: id = msg_class![env; UINavigationBar alloc];
        env.objc
            .borrow_mut::<UINavigationControllerHostObject>(nav)
            .navigation_bar = bar;
        let first_bar: id = msg![env; nav navigationBar];
        let second_bar: id = msg![env; nav navigationBar];
        assert_eq!(first_bar, second_bar);
        let root_item: id = msg![env; root navigationItem];
        () = msg![env; first_bar pushNavigationItem:root_item animated:false];
        let top_item: id = msg![env; first_bar topItem];
        assert_eq!(top_item, root_item);

        let child: id = msg_class![env; UIViewController new];
        super::super::set_navigation_controller(env, child, nav);
        let observed: id = msg![env; child navigationController];
        assert_eq!(observed, nav);
        super::super::set_navigation_controller(env, child, nil);
        let observed: id = msg![env; child navigationController];
        assert_eq!(observed, nil);

        super::super::set_navigation_controller(env, root, nil);
        release(env, child);
        release(env, root);
        // `bar` intentionally skipped UIView initialization above, so let the
        // synthetic environment discard it with `nav` instead of invoking
        // UIView's registered-view teardown contract on an unregistered view.
    }

    #[test]
    fn development_256_pop_to_root_returns_popped_controllers_in_stack_order() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let nav: id = msg_class![env; UINavigationController alloc];
        let bar: id = msg_class![env; UINavigationBar alloc];
        env.objc
            .borrow_mut::<UINavigationControllerHostObject>(nav)
            .navigation_bar = bar;

        let root: id = msg_class![env; UIViewController new];
        let middle: id = msg_class![env; UIViewController new];
        let top: id = msg_class![env; UIViewController new];
        for controller in [root, middle, top] {
            retain(env, controller);
            super::super::set_navigation_controller(env, controller, nav);
            env.objc
                .borrow_mut::<UINavigationControllerHostObject>(nav)
                .navigation_stack
                .push(controller);
        }

        let popped: id = msg![env; nav popToRootViewControllerAnimated:false];
        let count: NSUInteger = msg![env; popped count];
        assert_eq!(count, 2);
        let first: id = msg![env; popped objectAtIndex:0u32];
        let second: id = msg![env; popped objectAtIndex:1u32];
        assert_eq!((first, second), (top, middle));
        let remaining: id = msg![env; nav topViewController];
        assert_eq!(remaining, root);
        let middle_navigation: id = msg![env; middle navigationController];
        let top_navigation: id = msg![env; top navigationController];
        assert_eq!((middle_navigation, top_navigation), (nil, nil));

        let none: id = msg![env; nav popToRootViewControllerAnimated:false];
        assert_eq!(none, nil);
    }
}

// TODO: navigation bar and toolbar
// TODO: animations

#[derive(Default)]
struct UINavigationControllerHostObject {
    superclass: super::UIViewControllerHostObject,
    /// something implementing UINavigationControllerDelegate
    delegate: id,
    /// Navigation stack of view controllers, non-retaining
    /// (we explicitly retain/release on push/pop messages)
    navigation_stack: Vec<id>,
    /// Stable UINavigationBar owned by the controller.
    navigation_bar: id,
    /// Retained by this controller in addition to its parent bar.
    back_control: id,
    // Retained by bar while mounted, explicitly by nav across stack changes.
    mounted_left: id,
    defer_root: bool,
    /// Whether the controller's navigation bar is hidden.
    navigation_bar_hidden: bool,
}
impl_HostObject_with_superclass!(UINavigationControllerHostObject);

pub const CLASSES: ClassExports = objc_classes! {

(env, this, _cmd);

@implementation UINavigationController: UIViewController

+ (id)allocWithZone:(NSZonePtr)_zone {
    let host_object = Box::<UINavigationControllerHostObject>::default();
    env.objc.alloc_object(this, host_object, &mut env.mem)
}

- (id)initWithCoder:(id)coder {
    let this: id = msg_super![env; this initWithCoder:coder];

    // Older UIKit nib archives store the navigation bar and controller stack
    // beside the UIViewController's optional UIView. Reconstruct that public
    // state instead of treating a missing UIView as an empty controller.
    // Visibility belongs to the controller, independently of UIHidden on
    // the bar. Restore it before decoding children can mount the first view.
    let hidden_key = get_static_str(env, "UINavigationBarHidden");
    if msg![env; coder containsValueForKey:hidden_key] {
        let hidden: bool = msg![env; coder decodeBoolForKey:hidden_key];
        env.objc.borrow_mut::<UINavigationControllerHostObject>(this).navigation_bar_hidden = hidden;
        if env.options.display_trace {
            log!("restored navigation bar hidden={hidden} from controller archive");
        }
    }
    let navigation_bar_key = get_static_str(env, "UINavigationBar");
    let navigation_bar: id = msg![env; coder decodeObjectForKey:navigation_bar_key];
    if navigation_bar != nil {
        crate::frameworks::uikit::ui_view::ui_navigation_bar::mark_managed(env, navigation_bar);
        retain(env, navigation_bar);
        let old = env
            .objc
            .borrow::<UINavigationControllerHostObject>(this)
            .navigation_bar;
        release(env, old);
        env.objc
            .borrow_mut::<UINavigationControllerHostObject>(this)
            .navigation_bar = navigation_bar;
    }

    let view_controllers_key = get_static_str(env, "UIViewControllers");
    let child_view_controllers_key = get_static_str(env, "UIChildViewControllers");
    let mut controllers: id = msg![env; coder decodeObjectForKey:view_controllers_key];
    if controllers == nil {
        controllers = msg![env; coder decodeObjectForKey:child_view_controllers_key];
    }
    if controllers != nil {
        let count: NSUInteger = msg![env; controllers count];
        if count > 0 {
            // Decoding a lone root must not force its view to appear while
            // the enclosing nib is still restoring outlets and waking owners.
            // Use the same lazy mount as initWithRootViewController:.
            if count == 1 {
                defer_unloaded_root(env, this);
            }
            () = msg![env; this setViewControllers:controllers animated:false];
        }
    }

    this
}

- (id)initWithRootViewController:(id)root_vc { // UIViewController *
    // Retain stack and item state, but allow the caller to finish
    // configuring its navigation item before the root view loads.
    defer_unloaded_root(env, this);
    () = msg![env; this pushViewController:root_vc animated:false];
    this
}

- (())dealloc {
    let (stack, navigation_bar) = {
        let host = env.objc.borrow_mut::<UINavigationControllerHostObject>(this);
        (std::mem::take(&mut host.navigation_stack), host.navigation_bar)
    };
    for controller in stack {
        super::set_navigation_controller(env, controller, nil);
        release(env, controller);
    }
    let button = env.objc.borrow::<UINavigationControllerHostObject>(this).back_control;
    if button != nil {
        () = msg![env; button removeFromSuperview];
        release(env, button);
    }
    let left = env.objc.borrow::<UINavigationControllerHostObject>(this).mounted_left;
    if left != nil {
        () = msg![env; left removeFromSuperview];
        release(env, left);
    }
    release(env, navigation_bar);
    msg_super![env; this dealloc]
}

// weak/non-retaining
- (())setDelegate:(id)delegate { // something implementing UINavigationControllerDelegate
    log_dbg!("[(UINavigationController*){:?} setDelegate:{:?}]", this, delegate);
    let host_object = env.objc.borrow_mut::<UINavigationControllerHostObject>(this);
    host_object.delegate = delegate;
}
- (id)delegate {
    env.objc.borrow::<UINavigationControllerHostObject>(this).delegate
}

- (())pushViewController:(id)view_controller // UIViewController *
                animated:(bool)animated {
    let stack = &mut env.objc.borrow_mut::<UINavigationControllerHostObject>(this).navigation_stack;
    assert!(!stack.contains(&view_controller));
    stack.push(view_controller);
    retain(env, view_controller);
    super::set_navigation_controller(env, view_controller, this);

    let navigation_bar: id = msg![env; this navigationBar];
    let navigation_item: id = msg![env; view_controller navigationItem];
    () = msg![env; navigation_bar pushNavigationItem:navigation_item animated:false];

    let host = env.objc.borrow_mut::<UINavigationControllerHostObject>(this);
    if host.defer_root && host.navigation_stack.len() == 1 { return; }
    host.defer_root = false;
    show_top(env, this, view_controller, animated);
}

- (id)view {
    let view: id = msg_super![env; this view];
    let host = env.objc.borrow_mut::<UINavigationControllerHostObject>(this);
    if std::mem::take(&mut host.defer_root) {
        if let Some(top) = host.navigation_stack.last().copied() {
            show_top(env, this, top, false);
        }
    }
    view
}

// Pre-iOS 6 rotation policy belongs to the visible content. The superclass
// default is portrait only and would mask a landscape-only child.
- (bool)shouldAutorotateToInterfaceOrientation:(i32)orientation {
    let top: id = msg![env; this topViewController];
    if top == nil {
        return msg_super![env; this shouldAutorotateToInterfaceOrientation:orientation];
    }
    assert_ne!(top, this);
    retain(env, top);
    let allowed: bool = msg![env; top shouldAutorotateToInterfaceOrientation:orientation];
    release(env, top);
    allowed
}

- (id)topViewController {
    if let Some(top_vc) = env.objc.borrow::<UINavigationControllerHostObject>(this).navigation_stack.last() {
        *top_vc
    } else {
        nil
    }
}
- (id)visibleViewController {
    msg![env; this topViewController]
}

- (id)popViewControllerAnimated:(bool)animated {
    pop_controllers(env, this, animated, false).first().copied().unwrap_or(nil)
}

- (id)popToRootViewControllerAnimated:(bool)animated {
    let popped = pop_controllers(env, this, animated, true);
    if popped.is_empty() {
        return nil;
    }
    for &controller in &popped {
        retain(env, controller);
    }
    let popped = ns_array::from_vec(env, popped);
    autorelease(env, popped)
}

- (id)viewControllers {
    let vcs = env.objc.borrow::<UINavigationControllerHostObject>(this).navigation_stack.to_vec();
    for vc in &vcs {
        retain(env, *vc);
    }
    let res = ns_array::from_vec(env, vcs);
    autorelease(env, res)
}
- (())setViewControllers:(id)controllers { // NSArray *
    msg![env; this setViewControllers:controllers animated:false]
}

- (())setViewControllers:(id)controllers // NSArray *
                animated:(bool)animated {
    // The transition is synchronous. Forward its animation intent to the delegate and views.

    // Clean existing view controllers
    let self_view = env.objc.borrow::<UINavigationControllerHostObject>(this).superclass.view;
    let mut stack = std::mem::take(&mut env.objc.borrow_mut::<UINavigationControllerHostObject>(this).navigation_stack);
    // TODO: shall we drain in reverse order? does it matter?
    for controller in stack.drain(..) {
        let vc_view = env.objc.borrow::<super::UIViewControllerHostObject>(controller).view;
        // A restored stack only mounts its top controller. Leave unloaded
        // views and any views owned by a different container alone.
        if self_view != nil && vc_view != nil {
            let parent: id = msg![env; vc_view superview];
            if parent == self_view {
                () = msg![env; vc_view removeFromSuperview];
            }
        }

        super::set_navigation_controller(env, controller, nil);
        release(env, controller);
    }
    let navigation_bar: id = msg![env; this navigationBar];
    () = msg![env; navigation_bar setItems:nil animated:false];

    let mut tmp_stack: Vec<id> = Vec::new();
    let count: NSUInteger = msg![env; controllers count];
    // TODO: zero count
    assert!(count > 0);
    for i in 0..(count - 1) {
        let next: id = msg![env; controllers objectAtIndex:i];
        tmp_stack.push(next);
        retain(env, next);
        super::set_navigation_controller(env, next, this);
        let item: id = msg![env; next navigationItem];
        () = msg![env; navigation_bar pushNavigationItem:item animated:false];
    }
    env.objc.borrow_mut::<UINavigationControllerHostObject>(this).navigation_stack = tmp_stack;

    // The n-1 element in the controllers array is special and need to be pushed
    // TODO: double check this behavior
    let last_vc: id = msg![env; controllers objectAtIndex:(count - 1)];
    () = msg![env; this pushViewController:last_vc animated:animated];
}

- (id)navigationBar {
    let existing = env
        .objc
        .borrow::<UINavigationControllerHostObject>(this)
        .navigation_bar;
    if existing != nil {
        return existing;
    }
    let bar: id = msg_class![env; UINavigationBar alloc];
    let frame = CGRect::default();
    let bar: id = msg![env; bar initWithFrame:frame];
    crate::frameworks::uikit::ui_view::ui_navigation_bar::mark_managed(env, bar);
    env.objc
        .borrow_mut::<UINavigationControllerHostObject>(this)
        .navigation_bar = bar;
    bar
}
- (bool)isNavigationBarHidden {
    env.objc.borrow::<UINavigationControllerHostObject>(this).navigation_bar_hidden
}
- (())setNavigationBarHidden:(bool)hidden {
    env.objc.borrow_mut::<UINavigationControllerHostObject>(this).navigation_bar_hidden = hidden;
    refresh_back_control(env, this);
}
- (())_touchHLE_navigationBack:(id)sender {
    let host = env.objc.borrow::<UINavigationControllerHostObject>(this);
    if sender != nil && sender == host.back_control && !host.navigation_bar_hidden {
        let _: id = msg![env; this popViewControllerAnimated:true];
    }
}
- (())setNavigationBarHidden:(bool)hidden
                     animated:(bool)_animated {
    // Bar animations are not implemented. The final visibility state and
    // observable property value are applied synchronously.
    () = msg![env; this setNavigationBarHidden:hidden];
}

@end

};

// Earlier controllers remain attached below the visible view on push. Notify
// the one being revealed exactly once, even if multiple items are removed.
fn pop_controllers(env: &mut crate::Environment, nav: id, animated: bool, root: bool) -> Vec<id> {
    let (popped, destination) = {
        let stack = &mut env.objc.borrow_mut::<UINavigationControllerHostObject>(nav).navigation_stack;
        if stack.len() <= 1 {
            return Vec::new();
        }
        let keep = if root { 1 } else { stack.len() - 1 };
        let popped: Vec<id> = stack.drain(keep..).rev().collect();
        (popped, stack[keep - 1])
    };
    let outgoing = popped[0];
    let visible = env.objc.borrow::<super::UIViewControllerHostObject>(outgoing).view != nil;
    if visible {
        retain(env, destination);
        let _: id = msg![env; destination view];
        () = msg![env; outgoing viewWillDisappear:animated];
        () = msg![env; destination viewWillAppear:animated];
    }
    let bar: id = msg![env; nav navigationBar];
    for &controller in &popped {
        let view = env.objc.borrow::<super::UIViewControllerHostObject>(controller).view;
        if view != nil {
            () = msg![env; view removeFromSuperview];
        }
        let _: id = msg![env; bar popNavigationItemAnimated:false];
    }
    if visible {
        // Restored stacks can have an unmounted destination. Preserve an
        // existing hierarchy on ordinary pops and keep bar controls above it.
        let container = env.objc.borrow::<UINavigationControllerHostObject>(nav).superclass.view;
        let view = env.objc.borrow::<super::UIViewControllerHostObject>(destination).view;
        if container != nil && view != nil {
            let parent: id = msg![env; view superview];
            if parent == nil {
                () = msg![env; container addSubview:view];
            }
        }
    }
    refresh_back_control(env, nav);
    if visible {
        () = msg![env; outgoing viewDidDisappear:animated];
        () = msg![env; destination viewDidAppear:animated];
        release(env, destination);
    }
    for &controller in &popped {
        super::set_navigation_controller(env, controller, nil);
        autorelease(env, controller);
    }
    popped
}

// Reconcile navigation controls after a presentation changes the container.
pub(super) fn refresh_presented_nav(env: &mut crate::Environment, controller: id) {
    if env.options.navigation_back_control &&
        env.objc.get_host_object(controller)
            .is_some_and(|o| o.as_any().is::<UINavigationControllerHostObject>()) {
        refresh_back_control(env, controller);
    }
}

fn defer_unloaded_root(env: &mut crate::Environment, nav: id) {
    let host = env.objc.borrow_mut::<UINavigationControllerHostObject>(nav);
    host.defer_root = host.superclass.view == nil && host.navigation_stack.is_empty();
}

fn show_top(env: &mut crate::Environment, this: id, view_controller: id, animated: bool) {
    // UIKit has loaded the destination view (and therefore delivered its
    // one-time viewDidLoad) before telling the navigation delegate that the
    // controller is about to be shown. Older applications use that ordering
    // to prepare appearance state from outlets populated in viewDidLoad.
    let vc_view: id = msg![env; view_controller view];

    let delegate = env.objc.borrow::<UINavigationControllerHostObject>(this).delegate;
    let sel: SEL = env
        .objc
        .register_host_selector(
            "navigationController:willShowViewController:animated:".to_string(),
            &mut env.mem
        );
    let responds: bool = msg![env; delegate respondsToSelector:sel];
    if responds {
        () = msg![env; delegate navigationController:this willShowViewController:view_controller animated:animated];
    }
    let self_view: id = msg![env; this view];
    // A controller can position children using its own bounds in
    // viewWillAppear, before it reveals the bar. Supply the container
    // size first and let refresh_back_control apply the final inset.
    if env.options.resize_flexible_views && env.options.navigation_back_control
        && env.objc.borrow::<UINavigationControllerHostObject>(this).navigation_stack.len() > 1
        && !env.objc.borrow::<super::UIViewControllerHostObject>(view_controller).archived_full_screen
    {
        let bounds: CGRect = msg![env; self_view bounds];
        let frame: CGRect = msg![env; vc_view frame];
        if frame.origin == bounds.origin && bounds.size.width > 0.0 && bounds.size.height > 44.0
            && frame.size.width > bounds.size.width && frame.size.height > bounds.size.height
        {
            let transform: crate::frameworks::core_graphics::cg_affine_transform::CGAffineTransform = msg![env; vc_view transform];
            if transform.is_identity() {
                env.objc.borrow_mut::<super::UIViewControllerHostObject>(view_controller).navigation_inset = true;
                () = msg![env; vc_view setFrame:bounds];
            }
        }
    }
    // TODO: animations
    () = msg![env; view_controller viewWillAppear:animated];
    () = msg![env; self_view addSubview:vc_view];
    refresh_back_control(env, this);
    () = msg![env; view_controller viewDidAppear:animated];
    let sel: SEL = env
        .objc
        .register_host_selector(
            "navigationController:didShowViewController:animated:".to_string(),
            &mut env.mem
        );
    let responds: bool  = msg![env; delegate respondsToSelector:sel];
    if responds {
        () = msg![env; delegate navigationController:this didShowViewController:view_controller animated:animated];
    }
}

fn refresh_back_control(env: &mut crate::Environment, nav: id) {
    use crate::frameworks::core_graphics::{CGPoint, CGSize};
    use crate::frameworks::uikit::ui_view::ui_control::UIControlEventTouchUpInside;
    if !env.options.navigation_back_control {
        return;
    }
    let host = env.objc.borrow::<UINavigationControllerHostObject>(nav);
    let bar = host.navigation_bar;
    let container = host.superclass.view;
    let mut button = host.back_control;
    let previous_left = host.mounted_left;
    let bar_visible = !host.navigation_bar_hidden;
    let visible = bar_visible && host.navigation_stack.len() > 1;
    let top = host.navigation_stack.last().copied();
    if bar == nil || container == nil {
        return;
    }
    // A controller archived on a larger canvas can exceed the container in
    // both axes. Lay its root out below the opaque bar, leaving fixed-size
    // artwork and controls in their original content coordinates.
    if env.options.resize_flexible_views {
        if let Some(top) = top {
            let controller = env.objc.borrow::<super::UIViewControllerHostObject>(top);
            let view = controller.view;
            let full_screen = controller.archived_full_screen;
            let inset = controller.navigation_inset;
            let owner: id = msg![env; view superview];
            if view != nil && owner == container {
                let transform: crate::frameworks::core_graphics::cg_affine_transform::CGAffineTransform = msg![env; view transform];
                let child: CGRect = msg![env; view frame];
                let bounds: CGRect = msg![env; container bounds];
                let delta = bounds.size.height - child.size.height;
                if inset && !bar_visible && transform.is_identity() {
                    if child.origin.y == bounds.origin.y + 44.0 && delta == 44.0 && child.size.width == bounds.size.width {
                        () = msg![env; view setFrame:bounds];
                    }
                } else if visible && !full_screen && transform.is_identity() && child.origin == bounds.origin
                    && bounds.size.width > 0.0 && bounds.size.height > 44.0
                    && ((child.size.width > bounds.size.width && child.size.height > bounds.size.height)
                        || (inset && child == bounds))
                {
                    let translucent: bool = msg![env; bar isTranslucent];
                    let style: i32 = msg![env; bar barStyle];
                    if !translucent && style != crate::frameworks::uikit::ui_view::ui_toolbar::UIBarStyleBlackTranslucent {
                        let mut content = bounds;
                        content.origin.y += 44.0;
                        content.size.height -= 44.0;
                        env.objc.borrow_mut::<super::UIViewControllerHostObject>(top).navigation_inset = true;
                        () = msg![env; view setFrame:content];
                    }
                } else if !bar_visible && transform.is_identity() && child.origin == bounds.origin
                    && bounds.size.width > 0.0 && child.size.width == bounds.size.width
                    && child.size.height > 0.0 && (delta == 20.0 || delta == 44.0) {
                    log_dbg!("Fitting navigation content {view:?} {child:?} to {bounds:?}");
                    () = msg![env; view setFrame:bounds];
                }
            }
        }
    }
    let parent: id = msg![env; bar superview];
    if parent != nil && parent != container {
        return;
    }
    let item: id = msg![env; bar topItem];
    let previous: id = msg![env; bar backItem];
    let left: id = msg![env; item leftBarButtonItem];
    let hidden: bool = msg![env; item hidesBackButton];
    // Only synthesize placement for a standard title item, never
    // repurpose an arbitrary guest-supplied custom view.
    let (left_control, label) = if left != nil && bar_visible {
        let host = env.objc.get_host_object(left)
            .and_then(|o| o.as_any().downcast_ref::<crate::frameworks::uikit::ui_bar_item::ui_bar_button_item::UIBarButtonItemHostObject>());
        host.filter(|h| h.label != nil).map(|h| (h.custom_view, h.label)).unwrap_or((nil, nil))
    } else {
        (nil, nil)
    };
    if previous_left != nil && previous_left != left_control {
        env.objc.borrow_mut::<UINavigationControllerHostObject>(nav).mounted_left = nil;
        () = msg![env; previous_left removeFromSuperview];
        release(env, previous_left);
    }
    let show_back = visible && !hidden && left == nil && previous != nil && item != nil;
    if button != nil {
        () = msg![env; button setHidden:(!show_back)];
    }
    if !show_back && left_control == nil {
        if (button != nil || previous_left != nil) && parent == container {
            () = msg![env; bar removeFromSuperview];
        }
        return;
    }
    let bounds: CGRect = msg![env; container bounds];
    if bounds.size.width < 100.0 || bounds.size.height < 88.0 {
        return;
    }
    let frame = CGRect {
        origin: bounds.origin,
        size: CGSize { width: bounds.size.width, height: 44.0 },
    };
    () = msg![env; bar setFrame:frame];
    () = msg![env; bar setHidden:false];
    if left_control != nil {
        let tint: id = msg![env; bar tintColor];
        let color = if tint == nil { msg_class![env; UIColor darkGrayColor] } else { tint };
        () = msg![env; bar setBackgroundColor:color];
        let size = CGSize { width: 80.0, height: 38.0 };
        let item_frame = CGRect { origin: CGPoint { x: 4.0, y: 3.0 }, size };
        let text_frame = CGRect { origin: CGPoint::default(), size };
        () = msg![env; left_control setFrame:item_frame];
        () = msg![env; label setFrame:text_frame];
        if previous_left != left_control {
            retain(env, left_control);
            env.objc.borrow_mut::<UINavigationControllerHostObject>(nav).mounted_left = left_control;
            () = msg![env; bar addSubview:left_control];
        }
        if parent == container {
            () = msg![env; container bringSubviewToFront:bar];
        } else {
            () = msg![env; container addSubview:bar];
        }
        return;
    }
    crate::frameworks::uikit::ui_view::ui_navigation_bar::style_managed_bar(env, bar);
    if button == nil {
        let button_frame = CGRect {
            origin: CGPoint { x: 4.0, y: 3.0 },
            size: CGSize { width: 90.0, height: 38.0 },
        };
        button = msg_class![env; UIButton alloc];
        button = msg![env; button initWithFrame:button_frame];
        let style: i32 = msg![env; bar barStyle];
        crate::frameworks::uikit::ui_view::ui_toolbar::navigation_button(env, button, style);
        let font: id = msg_class![env; UIFont boldSystemFontOfSize:14.0f32];
        () = msg![env; button setFont:font];
        let action = env.objc.register_host_selector("_touchHLE_navigationBack:".into(), &mut env.mem);
        () = msg![env; button addTarget:nav action:action forControlEvents:UIControlEventTouchUpInside];
        env.objc.borrow_mut::<UINavigationControllerHostObject>(nav).back_control = button;
        () = msg![env; bar addSubview:button];
    }
    let custom: id = msg![env; previous backBarButtonItem];
    let mut title: id = if custom != nil { msg![env; custom title] } else { msg![env; previous title] };
    let length: u32 = msg![env; title length];
    if length == 0 || length > 9 {
        title = get_static_str(env, "Back");
    }
    () = msg![env; button setTitle:title forState:0u32];
    if parent == container {
        () = msg![env; container bringSubviewToFront:bar];
    } else {
        () = msg![env; container addSubview:bar];
    }
}

#[test]
fn phase28_navigation_root_waits_for_first_view_access() {
    let env = &mut crate::Environment::new_fake_for_test_with_thread();
    let stack = env.mem.alloc(0x10000);
    env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
    let pool: id = msg_class![env; NSAutoreleasePool new];
    let nav: id = msg_class![env; UINavigationController alloc];
    let root: id = msg_class![env; UIViewController new];
    let nav: id = msg![env; nav initWithRootViewController:root];
    let top: id = msg![env; nav topViewController];
    assert_eq!(top, root);
    let loaded: bool = msg![env; root isViewLoaded];
    assert!(!loaded);
    let container: id = msg_class![env; UIView new];
    () = msg![env; nav setView:container];
    let child: id = msg_class![env; UIView new];
    () = msg![env; root setView:child];
    for _ in 0..2 {
        let current: id = msg![env; nav view];
        let parent: id = msg![env; child superview];
        assert_eq!((current, parent), (container, container));
        assert!(!env.objc.borrow::<UINavigationControllerHostObject>(nav).defer_root);
    }
    for value in [child, container, root, nav, pool] { release(env, value); }
    env.mem.free(stack);
}

#[test]
fn phase26b_navigation_back_control_obeys_stack_and_hidden_items() {
    use crate::frameworks::core_graphics::{CGPoint, CGSize};
    use crate::frameworks::uikit::ui_view::ui_control::UIControlEventTouchUpInside;
    let env = &mut crate::Environment::new_fake_for_test_with_thread();
    assert!(env.options.navigation_back_control);
    env.options.navigation_back_control = false;
    let stack = env.mem.alloc(0x10000);
    env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
    let pool: id = msg_class![env; NSAutoreleasePool new];
    let nav: id = msg_class![env; UINavigationController alloc];
    let root: id = msg_class![env; UIViewController new];
    let child: id = msg_class![env; UIViewController new];
    let frame = CGRect {
        origin: CGPoint { x: 0.0, y: 0.0 },
        size: CGSize { width: 480.0, height: 320.0 },
    };
    for vc in [nav, root, child] {
        let view: id = msg_class![env; UIView alloc];
        let view: id = msg![env; view initWithFrame:frame];
        () = msg![env; vc setView:view];
        release(env, view);
    }
    let container: id = msg![env; nav view];
    () = msg![env; nav pushViewController:root animated:false];
    () = msg![env; nav pushViewController:child animated:false];
    let bar: id = msg![env; nav navigationBar];
    let parent: id = msg![env; bar superview];
    assert_eq!(parent, nil);
    env.options.navigation_back_control = true;
    let item: id = msg![env; child navigationItem];
    () = msg![env; item setHidesBackButton:true];
    refresh_back_control(env, nav);
    let parent: id = msg![env; bar superview];
    assert_eq!(parent, nil);
    () = msg![env; item setHidesBackButton:false];
    let custom: id = msg_class![env; UIBarButtonItem new];
    () = msg![env; item setLeftBarButtonItem:custom];
    refresh_back_control(env, nav);
    let parent: id = msg![env; bar superview];
    assert_eq!(parent, nil);
    () = msg![env; item setLeftBarButtonItem:nil];
    release(env, custom);
    for hidden in [false, true, false] {
        () = msg![env; nav setNavigationBarHidden:hidden];
        let parent: id = msg![env; bar superview];
        assert_eq!(parent, if hidden { nil } else { container });
    }
    let button = env.objc.borrow::<UINavigationControllerHostObject>(nav).back_control;
    assert_ne!(button, nil);
    let view: id = msg![env; child view];
    let unchanged: CGRect = msg![env; view frame];
    assert_eq!(unchanged, frame);
    let oversized = CGRect { size: CGSize { width: 800.0, height: 600.0 }, ..frame };
    () = msg![env; view setFrame:oversized];
    () = msg![env; bar setTranslucent:true];
    refresh_back_control(env, nav);
    let untouched: CGRect = msg![env; view frame];
    assert_eq!(untouched, oversized);
    () = msg![env; bar setTranslucent:false];
    refresh_back_control(env, nav);
    let fitted: CGRect = msg![env; view frame];
    assert_eq!((fitted.origin.y, fitted.size.width, fitted.size.height), (44.0, 480.0, 276.0));
    () = msg![env; nav setNavigationBarHidden:true];
    let hidden_frame: CGRect = msg![env; view frame];
    assert_eq!(hidden_frame, frame);
    () = msg![env; nav setNavigationBarHidden:false];
    let shown_frame: CGRect = msg![env; view frame];
    assert_eq!(shown_frame, fitted);
    for v in [bar, button] {
        let layer: id = msg![env; v layer];
        let contents: id = msg![env; layer contents];
        assert_ne!(contents, nil);
    }
    let tint: id = msg_class![env; UIColor redColor];
    () = msg![env; bar setTintColor:tint];
    let layer: id = msg![env; bar layer];
    let contents: id = msg![env; layer contents];
    assert_eq!(contents, nil);
    () = msg![env; bar setTintColor:nil];
    let contents: id = msg![env; layer contents];
    assert_ne!(contents, nil);
    () = msg![env; button sendActionsForControlEvents:UIControlEventTouchUpInside];
    let parent: id = msg![env; bar superview];
    let top: id = msg![env; nav topViewController];
    assert_eq!((parent, top), (nil, root));
    release(env, child);
    release(env, root);
    release(env, nav);
    release(env, pool);
    env.mem.free(stack);
}
