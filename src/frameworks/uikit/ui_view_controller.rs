/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! `UIViewController`.
//!
//! Resources:
//! - [View Controller Programming Guide for iOS (Legacy)](https://developer.apple.com/library/archive/documentation/WindowsViews/Conceptual/ViewControllerPGforiOSLegacy/BasicViewControllers/BasicViewControllers.html)

use crate::frameworks::core_graphics::cg_affine_transform::CGAffineTransform;
use crate::frameworks::core_graphics::{CGPoint, CGRect};
use crate::frameworks::foundation::ns_objc_runtime::NSStringFromClass;
use crate::frameworks::foundation::ns_string::{from_rust_string, get_static_str, to_rust_string};
use crate::frameworks::foundation::{_nib_archive_decoder, NSInteger, NSUInteger};
use crate::frameworks::uikit::ui_application::{
    UIInterfaceOrientation, UIInterfaceOrientationPortrait,
};
use crate::frameworks::uikit::ui_view::set_view_controller;
use crate::objc::{
    autorelease, id, msg, msg_class, nil, objc_classes, release, retain, todo_objc_setter, Class,
    ClassExports, HostObject, NSZonePtr,
};
use crate::Environment;

pub mod ui_navigation_controller;
pub mod ui_table_view_controller;
pub mod ui_tab_bar_controller;

#[derive(Default)]
pub(crate) struct UIViewControllerHostObject {
    launch_checked: bool,
    decoded_view_pending: bool,
    pub(super) navigation_inset: bool,
    pub(super) archived_full_screen: bool,
    /// The root view.
    /// `UIView*`
    view: id,
    /// Nib name to be used at the load
    /// of the root view, may be nil.
    /// `NSString*`
    nib_name: id,
    /// Bundle to be used for load
    /// of the nib by name, may be nil.
    /// `NSBundle*`
    bundle: id,
    /// Copied NSString title, independently owned by the controller.
    title: id,
    /// Lazily-created UINavigationItem, retained for the controller lifetime.
    navigation_item: id,
    tab_item: id,
    /// The UINavigationController containing this controller. Weak.
    navigation_controller: id,
    /// The view controller this one presents modally, retained.
    modal_view_controller: id,
    /// The view controller presenting this one modally. Weak.
    parent_view_controller: id,
    /// The window's root view, hidden (removed) while a modal view controller
    /// covers it, and its index in the window. Retained.
    covered_view: Option<(id, NSUInteger)>,
    dismissing: bool,
}
impl HostObject for UIViewControllerHostObject {}

// A controller that first appeared in portrait is no longer launching on
// later attachments either. Consume the opportunity before calling guest code.
pub(crate) fn claim_first_mount(env: &mut Environment, controller: id) -> bool {
    if !env.objc.get_host_object(controller)
        .is_some_and(|obj| obj.as_any().is::<UIViewControllerHostObject>()) {
        return false;
    }
    let host = env.objc.borrow_mut::<UIViewControllerHostObject>(controller);
    !std::mem::replace(&mut host.launch_checked, true)
}

// Only controllers decoded with an inline root view skip the lazy load
// path. Wait until outlets are connected and every object has awakened.
pub(super) fn finish_decoded_view(env: &mut Environment, controller: id) {
    if !env.objc.get_host_object(controller)
        .is_some_and(|obj| obj.as_any().is::<UIViewControllerHostObject>()) {
        return;
    }
    let host = env.objc.borrow_mut::<UIViewControllerHostObject>(controller);
    if std::mem::take(&mut host.decoded_view_pending) && host.view != nil {
        if env.options.display_trace {
            log!("embedded28 viewDidLoad {controller:?}");
        }
        () = msg![env; controller viewDidLoad];
    }
}

type UIModalTransitionStyle = NSInteger;

pub const CLASSES: ClassExports = objc_classes! {

(env, this, _cmd);

@implementation UIViewController: UIResponder

+ (id)allocWithZone:(NSZonePtr)_zone {
    let host_object = Box::<UIViewControllerHostObject>::default();
    let obj = env.objc.alloc_object(this, host_object, &mut env.mem);
    // This allocator bypasses NSObject's implementation. Run the same
    // optional guest member hooks after registering the host storage.
    #[cfg(windows)]
    let omit_controller = env.options.test_omit_controller;
    #[cfg(not(windows))]
    let omit_controller = false;
    if env.options.objc_cxx_members && !omit_controller {
        crate::objc::construct_object_members(env, obj, this)
    } else {
        obj
    }
}

// TODO: this should be a designated initializer
- (id)initWithNibName:(id)nib_name // NSString *
               bundle:(id)bundle { // NSBundle *
    retain(env, nib_name);
    retain(env, bundle);

    log_dbg!("[(UIViewController*){:?} initWithNibName:{:?} bundle:{:?}]", this, nib_name, bundle);

    env.objc.borrow_mut::<UIViewControllerHostObject>(this).nib_name = nib_name;
    env.objc.borrow_mut::<UIViewControllerHostObject>(this).bundle = bundle;

    this
}

- (id)initWithCoder:(id)coder {
    let key_ns_string = get_static_str(env, "UIView");
    let view: id = msg![env; coder decodeObjectForKey:key_ns_string];

    if env.options.fit_legacy_gl_root {
        let key = get_static_str(env, "UIWantsFullScreenLayout");
        if msg![env; coder containsValueForKey:key] {
            let wants: bool = msg![env; coder decodeBoolForKey:key];
            env.objc.borrow_mut::<UIViewControllerHostObject>(this).archived_full_screen = wants;
            if env.options.display_trace {
                echo!("Archived controller full-screen request {this:?} = {wants}");
            }
        }
    }

    let key = get_static_str(env, "UITabBarItem");
    if msg![env; coder containsValueForKey:key] {
        let item: id = msg![env; coder decodeObjectForKey:key];
        retain(env,item);
        let old = std::mem::replace(&mut env.objc.borrow_mut::<UIViewControllerHostObject>(this).tab_item,item);
        release(env,old);
    }

    // A detached controller archive can name a view resource unrelated to
    // the class name. Preserve it for lazy loading through get_nib_name.
    let name_key = get_static_str(env, "UINibName");
    let name: id = msg![env; coder decodeObjectForKey:name_key];
    if name != nil {
        let name = retain(env, name);
        let host = env.objc.borrow_mut::<UIViewControllerHostObject>(this);
        let old = std::mem::replace(&mut host.nib_name, name);
        release(env, old);
    }

    if view == nil {
        let this_class: Class = msg![env; this class];
        let coder_class: Class = msg![env; coder class];
        if env.objc.get_class_name(this_class) == "UINavigationController"
            && env.objc.get_class_name(coder_class) == "_touchHLE_NIBArchiveDecoder"
        {
            _nib_archive_decoder::log_current_object_keys(
                env,
                coder,
                "UINavigationController decoded without UIView",
            );
        }
    }

    () = msg![env; this setView:view];
    if view != nil {
        let host = env.objc.borrow_mut::<UIViewControllerHostObject>(this);
        host.decoded_view_pending = host.view == view;
    }

    this
}

- (())dealloc {
    let &UIViewControllerHostObject {
        view,
        nib_name,
        bundle,
        title,
        navigation_item,
        tab_item,
        modal_view_controller,
        covered_view,
        ..
    } = env.objc.borrow(this);
    if modal_view_controller != nil {
        let child = env.objc.borrow_mut::<UIViewControllerHostObject>(modal_view_controller);
        if child.parent_view_controller == this {
            child.parent_view_controller = nil;
        }
    }
    release(env, modal_view_controller);
    if let Some((root, _)) = covered_view {
        release(env, root);
    }

    if view != nil {
        set_view_controller(env, view, nil);
    }
    release(env, view);
    release(env, nib_name);
    release(env, bundle);
    release(env, title);
    release(env, navigation_item);
    release(env, tab_item);

    #[cfg(windows)]
    let omit_controller = env.options.test_omit_controller;
    #[cfg(not(windows))]
    let omit_controller = false;
    if env.options.objc_cxx_members && !omit_controller {
        crate::objc::destroy_object_members(env, this);
    }
    env.objc.dealloc_object(this, &mut env.mem);
}

- (())loadView {
    let bundle: id = env.objc.borrow::<UIViewControllerHostObject>(this).bundle;
    let bundle: id = if bundle == nil {
        msg_class![env; NSBundle mainBundle]
    } else {
        bundle
    };

    let nib_name: id = get_nib_name(env, this, bundle);
    if nib_name != nil {
        // If we do have nib name, try to load it!
        log_dbg!(
            "Load {:?} view controller's view by nib, using name {}", this, to_rust_string(env, nib_name)
        );

        let nib: id = msg_class![env; UINib nibWithNibName:nib_name bundle:bundle];
        release(env, nib_name);

        // The NIB's File's Owner will be substituted by `this`,
        // implicitly loading the view as well
        let _: id = msg![env; nib instantiateWithOwner:this options:nil];

        let view = env.objc.borrow::<UIViewControllerHostObject>(this).view;
        // Having nil view at this point probably mean that
        // out nib's parsing is wrong.
        // Also we assume here the case of a "detached nib file"
        // TODO: support "integrated nib file"
        assert!(view != nil);

        return;
    };

    // As a last resort, use plain UIVIew for the root view
    let class: Class = msg![env; this class];
    log!("Unable to load {:?} {} view controller's view by nib, using plain UIView", this, env.objc.get_class_name(class).to_string());
    let view: id = msg_class![env; UIView alloc];
    // Docs are saying that "an empty UIView" is created,
    // but testing reveals that frame matches the screen one
    // (at least on the simulator)
    let screen: id = msg_class![env; UIScreen mainScreen];
    let app_frame: CGRect = msg![env; screen applicationFrame];
    let view: id = msg![env; view initWithFrame:app_frame];
    () = msg![env; this setView:view];
}

- (())setView:(id)new_view { // UIView*
    let host_obj = env.objc.borrow_mut::<UIViewControllerHostObject>(this);
    if host_obj.view == new_view { return; }
    host_obj.decoded_view_pending = false;
    host_obj.navigation_inset = false;
    let old_view = std::mem::replace(&mut host_obj.view, new_view);
    if old_view != nil {
        set_view_controller(env, old_view, nil);
    }
    if new_view != nil {
        set_view_controller(env, new_view, this);
    }
    retain(env, new_view);
    // An empty presentation wrapper can remain in front of the game
    // when the presenter unloads its view before trying to remove it.
    // Never change normal attachment, replacement, or nonempty content.
    if new_view == nil && old_view != nil {
        let cls = |o| env.objc.try_get_class_name(crate::objc::ObjC::read_isa(o,&env.mem));
        if cls(this) == Some("UIViewController") && cls(old_view) == Some("UIView") {
            if let Some(parent) = super::ui_view::empty_wrapper_parent(env,old_view) {
                if cls(parent) == Some("UIWindow") && (env.options.test_wrapper_detach
                    || super::ui_view::covers_window_drawable(env, parent, old_view)) {
                    () = msg![env; old_view removeFromSuperview];
                }
            }
        }
    }
    release(env, old_view);
}
- (id)view {
    if env.objc.borrow::<UIViewControllerHostObject>(this).view == nil {
        () = msg![env; this loadView];
        () = msg![env; this viewDidLoad];
    }
    // The callback may replace or release the initially loaded view.
    env.objc.borrow::<UIViewControllerHostObject>(this).view
}

// This is intentionally a pure state query: unlike -view, asking whether a
// controller's view is loaded must not cause the view or its nib to load.
- (bool)isViewLoaded {
    env.objc.borrow::<UIViewControllerHostObject>(this).view != nil
}

// Usually overridden by the application
- (())viewDidLoad {
    log_dbg!("[(UIViewController*){:?} viewDidLoad]", this);
}
// Legacy notification after unloading. The code that discards the view
// owns that release. An override can call super without a second release,
// even if the controller has already installed another view.
- (())viewDidUnload {
    #[cfg(windows)]
    if crate::phase1::automated() {
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        if N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)<12 {
            let c = crate::objc::ObjC::read_isa(this,&env.mem);
            log!("coverage26 unload {:?} lr={:#x}",env.objc.try_get_class_name(c),env.cpu.regs()[14]);
        }
    }
    log_dbg!("[(UIViewController*){:?} viewDidUnload]", this);
}
- (())viewWillAppear:(bool)animated {
    log_dbg!("[(UIViewController*){:?} viewWillAppear:{}]", this, animated);
}
- (())viewDidAppear:(bool)animated {
    log_dbg!("[(UIViewController*){:?} viewDidAppear:{}]", this, animated);
}
- (())viewWillDisappear:(bool)animated {
    log_dbg!("[(UIViewController*){:?} viewWillDisappear:{}]", this, animated);
}
- (())viewDidDisappear:(bool)animated {
    log_dbg!("[(UIViewController*){:?} viewDidDisappear:{}]", this, animated);
}

- (())setTitle:(id)title { // NSString *
    let title: id = msg![env; title copy];
    let (old_title, navigation_item) = {
        let host = env.objc.borrow_mut::<UIViewControllerHostObject>(this);
        (std::mem::replace(&mut host.title, title), host.navigation_item)
    };
    release(env, old_title);
    if navigation_item != nil {
        () = msg![env; navigation_item setTitle:title];
    }
}
- (id)title {
    env.objc.borrow::<UIViewControllerHostObject>(this).title
}
- (id)tabBarItem {
    env.objc.borrow::<UIViewControllerHostObject>(this).tab_item
}
- (())setTabBarItem:(id)item {
    retain(env,item);
    let old=std::mem::replace(&mut env.objc.borrow_mut::<UIViewControllerHostObject>(this).tab_item,item);
    release(env,old);
}
- (id)navigationItem {
    let existing = env
        .objc
        .borrow::<UIViewControllerHostObject>(this)
        .navigation_item;
    if existing != nil {
        return existing;
    }

    let title = env.objc.borrow::<UIViewControllerHostObject>(this).title;
    let item: id = msg_class![env; UINavigationItem alloc];
    let item: id = msg![env; item initWithTitle:title];
    env.objc
        .borrow_mut::<UIViewControllerHostObject>(this)
        .navigation_item = item;
    item
}
- (())setEditing:(bool)editing {
    todo_objc_setter!(this, editing);
}
- (())setWantsFullScreenLayout:(bool)wants {
    todo_objc_setter!(this, wants);
}
- (())setHidesBottomBarWhenPushed:(bool)hides {
    todo_objc_setter!(this, hides);
}
- (())setModalTransitionStyle:(UIModalTransitionStyle)style {
    todo_objc_setter!(this, style);
}

- (id)modalViewController {
    env.objc.borrow::<UIViewControllerHostObject>(this).modal_view_controller
}
- (id)navigationController {
    env.objc.borrow::<UIViewControllerHostObject>(this).navigation_controller
}
- (id)parentViewController {
    let host = env.objc.borrow::<UIViewControllerHostObject>(this);
    if host.parent_view_controller != nil {
        host.parent_view_controller
    } else {
        host.navigation_controller
    }
}

// Like iPhone OS 3, the modal view covers the whole window. There's no
// slide animation: it appears and disappears at once.
- (())presentModalViewController:(id)modal // UIViewController*
                         animated:(bool)animated {
    if env.objc.borrow::<UIViewControllerHostObject>(this).dismissing { return; }
    if env.objc.borrow::<UIViewControllerHostObject>(this).modal_view_controller != nil {
        log!("Warning: {:?} is already presenting a modal view controller", this);
        return;
    }
    retain(env, modal);
    env.objc.borrow_mut::<UIViewControllerHostObject>(this).modal_view_controller = modal;
    env.objc.borrow_mut::<UIViewControllerHostObject>(modal).parent_view_controller = this;

    // The root view of the window this controller's view is in.
    let view: id = msg![env; this view];
    let mut window: id = msg![env; view window];
    if window == nil {
        let app: id = msg_class![env; UIApplication sharedApplication];
        window = msg![env; app keyWindow];
    }
    let mut root = view;
    loop {
        let superview: id = msg![env; root superview];
        if superview == window || superview == nil {
            break;
        }
        root = superview;
    }
    let root_superview: id = msg![env; root superview];
    let root = if root_superview == window { root } else { nil };

    let modal_view: id = msg![env; modal view];
    () = msg![env; modal viewWillAppear:animated];
    () = msg![env; this viewWillDisappear:animated];
    if root != nil {
        let transform: CGAffineTransform = msg![env; root transform];
        let bounds: CGRect = msg![env; root bounds];
        let center: CGPoint = msg![env; root center];
        () = msg![env; modal_view setTransform:transform];
        () = msg![env; modal_view setBounds:bounds];
        () = msg![env; modal_view setCenter:center];
        let subviews: id = msg![env; window subviews];
        let index: NSUInteger = msg![env; subviews indexOfObject:root];
        retain(env, root);
        () = msg![env; window addSubview:modal_view];
        let keep_group = super::ui_view::shares_root_with_drawable(env, root, view);
        if keep_group {
            release(env, root);
        } else {
            () = msg![env; root removeFromSuperview];
            env.objc.borrow_mut::<UIViewControllerHostObject>(this).covered_view = Some((root, index));
        }
    } else {
        let screen: id = msg_class![env; UIScreen mainScreen];
        let frame: CGRect = msg![env; screen applicationFrame];
        () = msg![env; modal_view setFrame:frame];
        () = msg![env; window addSubview:modal_view];
    }
    ui_navigation_controller::refresh_presented_nav(env, modal);
    () = msg![env; modal viewDidAppear:animated];
    () = msg![env; this viewDidDisappear:animated];
    #[cfg(windows)]
    if crate::phase1::automated() {
        crate::frameworks::uikit::ui_view::log_bounded_view_hierarchy(env, "p28-present");
    }
}

- (())dismissModalViewControllerAnimated:(bool)animated {
    let host_obj = env.objc.borrow::<UIViewControllerHostObject>(this);
    if host_obj.dismissing { return; }
    let (modal, parent) = (host_obj.modal_view_controller, host_obj.parent_view_controller);
    if modal == nil {
        // Sent to the modal view controller itself: its presenter dismisses it.
        if parent != nil {
            () = msg![env; parent dismissModalViewControllerAnimated:animated];
        }
        return;
    }

    // Dismissing a presenter removes its whole presented suffix. With
    // full-screen modals only the last descendant still has a window.
    // Restoring the intermediate views would also send spurious appearances.
    let mut chain = vec![this, modal];
    let mut visible = modal;
    loop {
        let next = env.objc.borrow::<UIViewControllerHostObject>(visible).modal_view_controller;
        if next == nil { break; }
        assert!(!chain.contains(&next), "cycle in modal presentation");
        chain.push(next);
        visible = next;
    }
    if chain.iter().any(|&c| env.objc.borrow::<UIViewControllerHostObject>(c).dismissing) {
        return;
    }
    retain(env, this);
    for &controller in &chain {
        env.objc.borrow_mut::<UIViewControllerHostObject>(controller).dismissing = true;
    }
    () = msg![env; visible viewWillDisappear:animated];
    () = msg![env; this viewWillAppear:animated];
    let modal_view: id = msg![env; visible view];
    let window: id = msg![env; modal_view window];
    let covered = env.objc.borrow_mut::<UIViewControllerHostObject>(this).covered_view.take();
    if let Some((root, index)) = covered {
        () = msg![env; window insertSubview:root atIndex:(index as NSInteger)];
        release(env, root);
    }
    () = msg![env; modal_view removeFromSuperview];
    () = msg![env; visible viewDidDisappear:animated];
    () = msg![env; this viewDidAppear:animated];

    // Pop from the visible end. Each presentation owns its immediate
    // child and, when replacing a window root, one covered view.
    for pair in chain.windows(2).rev() {
        let (owner, child) = (pair[0],pair[1]);
        let state = env.objc.borrow_mut::<UIViewControllerHostObject>(owner);
        state.modal_view_controller = nil;
        let hidden = state.covered_view.take();
        env.objc.borrow_mut::<UIViewControllerHostObject>(child).parent_view_controller = nil;
        if let Some((covered, _)) = hidden {
            release(env, covered);
        }
        // A modal may be dismissing itself inside a guest callback.
        autorelease(env, child);
    }
    for controller in chain {
        env.objc.borrow_mut::<UIViewControllerHostObject>(controller).dismissing = false;
    }
    release(env, this);
    #[cfg(windows)]
    if crate::phase1::automated() {
        crate::frameworks::uikit::ui_view::log_bounded_view_hierarchy(env, "p28-dismiss");
    }
}
// Diagnostic controller presentation. Delegate playback to the existing
// player, including its preload, autoplay and playback limitations.
- (())presentMoviePlayerViewControllerAnimated:(id)movie {
    let current: id = msg![env; this modalViewController];
    if movie == nil || current != nil { return; }
    let cls: Class = msg_class![env; MPMoviePlayerViewController class];
    let valid: bool = msg![env; movie isKindOfClass:cls];
    if !valid { return; }
    let player: id = msg![env; movie moviePlayer];
    if player == nil { return; }
    retain(env, player);
    () = msg![env; this presentModalViewController:movie animated:true];
    let presented: id = msg![env; this modalViewController];
    if presented == movie {
        () = msg![env; player prepareToPlay];
    }
    release(env, player);
}
- (())dismissMoviePlayerViewControllerAnimated {
    let movie: id = msg![env; this modalViewController];
    if movie == nil { return; }
    let cls: Class = msg_class![env; MPMoviePlayerViewController class];
    let valid: bool = msg![env; movie isKindOfClass:cls];
    if !valid { return; }
    let player: id = msg![env; movie moviePlayer];
    () = msg![env; player stop];
    let presented: id = msg![env; this modalViewController];
    if presented == movie {
        () = msg![env; this dismissModalViewControllerAnimated:true];
    }
}

// The window owns launch geometry. Overrides can call these base hooks
// without triggering a second transform or another round of notifications.
- (())willRotateToInterfaceOrientation:(UIInterfaceOrientation)_target duration:(f64)_duration {
}

- (())willAnimateRotationToInterfaceOrientation:(UIInterfaceOrientation)_target duration:(f64)_duration {
}

- (())didRotateFromInterfaceOrientation:(UIInterfaceOrientation)_previous {
}

- (bool)shouldAutorotateToInterfaceOrientation:(UIInterfaceOrientation)interface_orientation {
    interface_orientation == UIInterfaceOrientationPortrait
}

- (UIInterfaceOrientation)interfaceOrientation {
    let app: id = msg_class![env; UIApplication sharedApplication];
    msg![env; app statusBarOrientation]
}

// UIResponder implementation
// From the Apple UIView docs regarding [UIResponder nextResponder]:
// "UIViewController similarly implements the method
// and returns its viewÃ¢â‚¬â„¢s superview."
// https://developer.apple.com/documentation/uikit/uiresponder/next?language=objc
- (id)nextResponder {
    let view = msg![env; this view];
    let next_responder = msg![env; view superview];
    log_dbg!("[(UIView*){:?} nextResponder] => {:?}", this, next_responder);
    next_responder
}

@end

};

fn set_navigation_controller(env: &mut Environment, controller: id, navigation_controller: id) {
    env.objc
        .borrow_mut::<UIViewControllerHostObject>(controller)
        .navigation_controller = navigation_controller;
}

/// A helper function to resolve suitable NIB name for a `view_controller`
/// in the `bundle`. Returns nil if fails.
///
/// Note: It's a responsibility of a caller to release the returned name
/// if not-nil!
fn get_nib_name(env: &mut Environment, view_controller: id, bundle: id) -> id {
    let provider_nib_name: id = env
        .objc
        .borrow::<UIViewControllerHostObject>(view_controller)
        .nib_name;
    if provider_nib_name != nil {
        // TODO: it's not clear how to handle situation when
        // provided nib name do not exist in the bundle.
        // It probably means that our bundle resource loading
        // is faulty, to check
        assert!(check_nib_exists(env, bundle, provider_nib_name));

        retain(env, provider_nib_name);
        return provider_nib_name;
    };

    let class: Class = msg![env; view_controller class];
    let class_name: id = NSStringFromClass(env, class);
    let class_name_str = to_rust_string(env, class_name);

    if let Some(name) = class_name_str.strip_suffix("Controller") {
        let ns_name: id = from_rust_string(env, name.to_string());
        if check_nib_exists(env, bundle, ns_name) {
            release(env, class_name);
            return ns_name;
        }
    }

    if check_nib_exists(env, bundle, class_name) {
        class_name
    } else {
        release(env, class_name);
        nil
    }
}

/// A helper function to check if `nib_name` NIB actually
/// existing in the `bundle`
fn check_nib_exists(env: &mut Environment, bundle: id, nib_name: id) -> bool {
    let type_: id = get_static_str(env, "nib");
    let res: id = msg![env; bundle pathForResource:nib_name ofType:type_];
    res != nil
}

#[cfg(test)]
pub(crate) const SWAP_TEST: ClassExports = objc_classes! {
    (env, this, _cmd);
    @implementation RootAppearanceProbe: UIViewController
    - (())viewWillAppear:(bool)_animated {
        let view: id = msg![env; this view];
        let window: id = msg![env; view superview];
        let mode: NSInteger = msg![env; view tag];
        () = msg![env; view setTag:(mode + 10)];
        if mode == 1 {
            () = msg![env; window addSubview:view];
        } else if mode == 2 {
            () = msg![env; window setRootViewController:nil];
        } else if mode == 3 {
            let other: id = msg_class![env; UIView new];
            () = msg![env; this setView:other];
            release(env, other);
        } else if mode == 4 {
            let other: id = msg_class![env; UIView new];
            let nested: id = msg_class![env; RootAppearanceProbe new];
            () = msg![env; window addSubview:other];
            () = msg![env; nested setView:other];
            () = msg![env; window setRootViewController:nested];
            release(env, nested);
            release(env, other);
        }
    }
    - (())viewDidAppear:(bool)_animated {
        let view: id = msg![env; this view];
        let tag: NSInteger = msg![env; view tag];
        () = msg![env; view setTag:(tag + 100)];
    }
    @end
    @implementation LaunchRotationProbe: UIViewController
    - (())willRotateToInterfaceOrientation:(UIInterfaceOrientation)target duration:(f64)duration {
        assert_eq!(target, 3);
        assert_eq!(duration, 0.0);
        let view: id = msg![env; this view];
        let tag: NSInteger = msg![env; view tag];
        if tag == 1 {
            let replacement: id = msg_class![env; UIView new];
            () = msg![env; this setView:replacement];
            release(env, replacement);
        } else {
            () = msg![env; view setTag:11i32];
        }
    }
    - (())didRotateFromInterfaceOrientation:(UIInterfaceOrientation)previous {
        assert_eq!(previous, UIInterfaceOrientationPortrait);
        let view: id = msg![env; this view];
        let tag: NSInteger = msg![env; view tag];
        assert_eq!(tag, 12);
        () = msg![env; view setTag:13i32];
    }
    @end
    @implementation PhaseEightReplacingController: UIViewController
    - (())loadView {
        let initial: id = msg_class![env; UIView new];
        () = msg![env; this setView:initial];
        release(env, initial);
    }
    - (())viewDidLoad {
        let original: id = msg![env; this view];
        let owner: id = msg![env; original superview];
        assert_eq!(owner, nil);
        let replacement: id = msg_class![env; UIView new];
        () = msg![env; this setView:replacement];
        release(env, replacement);
    }
    @end
};

#[cfg(test)]
#[test]
fn phase8_view_getter_returns_current_view_after_load_callback() {
    let env = &mut crate::Environment::new_fake_for_test_with_thread();
    let stack = env.mem.alloc(0x10000);
    env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
    let pool: id = msg_class![env; NSAutoreleasePool new];
    let controller: id = msg_class![env; PhaseEightReplacingController new];
    let first: id = msg![env; controller view];
    let second: id = msg![env; controller view];
    assert_ne!(first, nil);
    assert_eq!(first, second);
    release(env, controller);
    release(env, pool);
}

#[cfg(test)]
#[test]
fn phase26_legacy_unload_notification_preserves_controller_state() {
    let env = &mut crate::Environment::new_fake_for_test_with_thread();
    let stack = env.mem.alloc(0x10000);
    env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
    let pool: id = msg_class![env; NSAutoreleasePool new];
    let controller: id = msg_class![env; PhaseEightReplacingController new];
    () = msg![env; controller viewDidUnload];
    let loaded: bool = msg![env; controller isViewLoaded];
    assert!(!loaded);
    let view: id = msg![env; controller view];
    let count: u32 = msg![env; view retainCount];
    () = msg![env; controller viewDidUnload];
    let current: id = msg![env; controller view];
    let after: u32 = msg![env; current retainCount];
    assert_eq!(current, view);
    assert_eq!(after, count);
    () = msg![env; controller setView:nil];
    () = msg![env; controller viewDidUnload];
    let loaded: bool = msg![env; controller isViewLoaded];
    assert!(!loaded);
    release(env, controller);
    release(env, pool);
}


#[test]
fn phase28_parent_dies_before_retained_modal() {
    let env = &mut Environment::new_fake_for_test_with_thread();
    let stack = env.mem.alloc(0x10000);
    env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
    let parent: id = msg_class![env; UIViewController alloc];
    let child: id = msg_class![env; UIViewController alloc];
    retain(env,child);
    env.objc.borrow_mut::<UIViewControllerHostObject>(parent).modal_view_controller = child;
    env.objc.borrow_mut::<UIViewControllerHostObject>(child).parent_view_controller = parent;
    release(env,parent);
    let link: id = msg![env; child parentViewController];
    assert_eq!(link,nil);
    release(env,child);
    env.cpu.regs_mut()[crate::cpu::Cpu::SP] = 0;
    env.mem.free(stack);
}

#[test]
fn phase28_dismissing_lower_presenter_clears_only_its_presented_suffix() {
    use crate::frameworks::core_graphics::CGSize;
    for start in 0..=2 {
        let env = &mut Environment::new_fake_for_test_with_thread();
        env.bundle.set_fake_identity_for_test();
        let stack = env.mem.alloc(0x10000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits()+0x10000;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let frame = CGRect {origin: CGPoint::default(), size: CGSize {width:320.,height:480.}};
        let win: id = msg_class![env; UIWindow alloc];
        let win: id = msg![env; win initWithFrame:frame];
        let mut controllers = [nil;4];
        let mut views = [nil;4];
        for i in 0..4 {
            let c: id = msg_class![env; UIViewController new];
            let v: id = msg_class![env; UIView alloc];
            let v: id = msg![env; v initWithFrame:frame];
            () = msg![env; c setView:v];
            controllers[i] = c;
            views[i] = v;
            if i == 0 {
                () = msg![env; win addSubview:v];
            } else {
                let before = controllers[i - 1];
                () = msg![env; before presentModalViewController:c animated:false];
            }
        }
        let dismiss = controllers[start];
        () = msg![env; dismiss dismissModalViewControllerAnimated:false];
        for i in 0..4 {
            let v = views[i];
            let c = controllers[i];
            let mounted: id = msg![env; v superview];
            assert_eq!(mounted, if i == start {win} else {nil}, "mounted view {i}, start={start}");
            let child: id = msg![env; c modalViewController];
            let parent: id = msg![env; c parentViewController];
            assert_eq!(child, if i < start {controllers[i+1]} else {nil});
            assert_eq!(parent, if i>0 && i<=start {controllers[i-1]} else {nil});
            assert_eq!(env.objc.borrow::<UIViewControllerHostObject>(c).covered_view.is_some(),i<start);
        }
        let first = controllers[0];
        if start>0 {
            () = msg![env; first dismissModalViewControllerAnimated:false];
        }
        let v = views[0];
        () = msg![env; v removeFromSuperview];
        for i in 0..4 {
            release(env,controllers[i]);
            release(env,views[i]);
        }
        release(env,win);
        release(env,pool);
        for obj in controllers.into_iter().chain(views) {
            assert!(env.objc.get_host_object(obj).is_none(),"leaked {obj:?}");
        }
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = 0;
        env.mem.free(stack);
    }
}

#[cfg(test)]
#[test]
fn phase28_unload_only_detaches_empty_window_wrapper_in_trial() {
    for (enabled, has_child, window_parent, expect_remove) in [
        (false,false,true,false), (true,true,true,false),
        (true,false,false,false), (true,false,true,true),
    ] {
        let env = &mut Environment::new_fake_for_test_with_thread();
        env.bundle.set_fake_identity_for_test();
        env.options.test_wrapper_detach = enabled;
        let stack = env.mem.alloc(0x10000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits()+0x10000;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let host: id = if window_parent {
            msg_class![env; UIWindow new]
        } else {
            msg_class![env; UIView new]
        };
        let view: id = msg_class![env; UIView new];
        let controller: id = msg_class![env; UIViewController new];
        () = msg![env; controller setView:view];
        if has_child {
            let child: id = msg_class![env; UIView new];
            () = msg![env; view addSubview:child];
            release(env,child);
        }
        () = msg![env; host addSubview:view];
        () = msg![env; controller setView:nil];
        let parent: id = msg![env; view superview];
        assert_eq!(parent, if expect_remove {nil} else {host});
        let loaded: bool = msg![env; controller isViewLoaded];
        assert!(!loaded);
        () = msg![env; view removeFromSuperview];
        release(env,controller);
        release(env,view);
        release(env,host);
        release(env,pool);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP]=0;
        env.mem.free(stack);
    }
}

#[cfg(test)]
#[test]
fn phase28_embedded_callback_is_once_and_excludes_programmatic_views() {
    let env = &mut crate::Environment::new_fake_for_test_with_thread();
    let stack = env.mem.alloc(0x10000);
    env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
    let pool: id = msg_class![env; NSAutoreleasePool new];
    let controller: id = msg_class![env; PhaseEightReplacingController new];
    let initial: id = msg_class![env; UIView new];
    () = msg![env; controller setView:initial];
    finish_decoded_view(env, initial);
    finish_decoded_view(env, controller);
    let current: id = msg![env; controller view];
    assert_eq!(current, initial);
    env.objc.borrow_mut::<UIViewControllerHostObject>(controller).decoded_view_pending = true;
    finish_decoded_view(env, controller);
    let swapped: id = msg![env; controller view];
    assert_ne!(swapped, initial);
    finish_decoded_view(env, controller);
    let end: id = msg![env; controller view];
    assert_eq!(end, swapped);
    release(env, initial);
    release(env, controller);
    release(env, pool);
}
