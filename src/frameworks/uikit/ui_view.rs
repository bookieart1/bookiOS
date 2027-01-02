/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! `UIView`.
//!
//! Useful resources:
//! - Apple's [View Programming Guide for iOS](https://developer.apple.com/library/archive/documentation/WindowsViews/Conceptual/ViewPG_iPhoneOS/Introduction/Introduction.html)

pub mod ui_alert_view;
pub mod ui_control;
pub mod ui_image_view;
pub mod ui_label;
pub mod ui_navigation_bar;
pub mod ui_page_control;
pub mod ui_picker_view;
pub mod ui_progress_view;
pub mod ui_scroll_view;
pub mod ui_table_view_cell;
pub mod ui_toolbar;
pub mod ui_web_view;
pub mod ui_window;

use core::panic;
use std::collections::VecDeque;

use super::ui_graphics::{UIGraphicsPopContext, UIGraphicsPushContext};
use crate::frameworks::core_animation::ca_animation::{
    kCAFillModeBackwards, CAMediaTimingFillMode,
};
use crate::frameworks::core_animation::ca_media_timing_function::{
    kCAMediaTimingFunctionEaseIn, kCAMediaTimingFunctionEaseInEaseOut,
    kCAMediaTimingFunctionEaseOut, kCAMediaTimingFunctionLinear,
};
use crate::frameworks::core_animation::ca_transaction;
use crate::frameworks::core_animation::CACurrentMediaTime;
use crate::frameworks::core_foundation::time::CFTimeInterval;
use crate::frameworks::core_graphics::cg_affine_transform::CGAffineTransform;
use crate::frameworks::core_graphics::cg_color::CGColorRef;
use crate::frameworks::core_graphics::cg_context::{CGContextClearRect, CGContextRef};
use crate::frameworks::core_graphics::{CGFloat, CGPoint, CGRect, CGSize};
use crate::frameworks::foundation::ns_string::{from_rust_string, get_static_str, to_rust_string};
use crate::frameworks::foundation::{ns_array, NSInteger, NSTimeInterval, NSUInteger};
use crate::abi::CallFromHost;
use crate::libc::dispatch::{
    copy_block_for_later, dispose_copied_block, invoke_block_synchronously, BlockLiteral, CopiedBlock,
};
use crate::mem::{ConstVoidPtr, GuestUSize, MutPtr};
use crate::objc::{
    autorelease, id, msg, msg_class, msg_send, nil, objc_classes, release, retain,
    todo_objc_setter, Class, ClassExports, HostObject, NSZonePtr, ObjC, SEL,
};
use crate::Environment;

// Internal keys used to store UIView animation parameters in the wrapped
// CATransaction created by beginAnimations, set by the various setAnimation*
// methods, and later read by commitAnimations.
const touchHLE_kCATransactionAnimationId: &str = "_touchHLE_kCATransactionAnimationId";
const touchHLE_kCATransactionAnimationContext: &str = "_touchHLE_kCATransactionAnimationContext";
const touchHLE_kCATransactionAnimationDelay: &str = "_touchHLE_kCATransactionAnimationDelay";
const touchHLE_kCATransactionAnimationRepeatCount: &str =
    "_touchHLE_kCATransactionAnimationRepeatCount";
const touchHLE_kCATransactionAnimationRepeatAutoreverses: &str =
    "_touchHLE_kCATransactionAnimationRepeatAutoreverses";
const touchHLE_kCATransactionAnimationDelegate: &str = "_touchHLE_kCATransactionAnimationDelegate";
const touchHLE_kCATransactionAnimationWillStartSelector: &str =
    "_touchHLE_kCATransactionAnimationWillStartSelector";
const touchHLE_kCATransactionAnimationDidStopSelector: &str =
    "_touchHLE_kCATransactionAnimationDidStopSelector";

type UIViewAnimationCurve = NSInteger;
const UIViewAnimationCurveEaseInOut: UIViewAnimationCurve = 0;
const UIViewAnimationCurveEaseIn: UIViewAnimationCurve = 1;
const UIViewAnimationCurveEaseOut: UIViewAnimationCurve = 2;
const UIViewAnimationCurveLinear: UIViewAnimationCurve = 3;
type UIViewAnimationTransition = NSInteger;
const UIViewAnimationTransitionNone: UIViewAnimationTransition = 0;
const UIViewAnimationTransitionFlipFromLeft: UIViewAnimationTransition = 1;
const UIViewAnimationTransitionFlipFromRight: UIViewAnimationTransition = 2;
const UIViewAnimationTransitionCurlUp: UIViewAnimationTransition = 3;
const UIViewAnimationTransitionCurlDown: UIViewAnimationTransition = 4;

#[derive(Default)]
pub struct State {
    /// List of views for internal purposes. Non-retaining!
    pub(super) views: Vec<id>,
    pub ui_window: ui_window::State,
    pub animation_block_count: usize,
    /// Set by `+[UIView setAnimationsEnabled:NO]`.
    pub animations_disabled: bool,
    completions: VecDeque<(CopiedBlock, bool)>,
    /// Last UIKit lifecycle mutations. This is diagnostic-only, bounded, and
    /// intentionally stores no strong object references.
    recent_view_transitions: VecDeque<ViewTransitionDiagnostic>,
    implode_hit_test_events: u8,
    touch_policy_events: u8,
    /// The intermediary detach in insertSubview is not a second move.
    moving_view: Option<id>,
}

#[derive(Clone, Debug)]
struct ViewTransitionDiagnostic {
    action: &'static str,
    view: id,
    class_name: String,
    superview: id,
    controller: id,
    detail: String,
    pc: u32,
    lr: u32,
}

pub struct UIViewHostObject {
    /// Retain the pattern UIColor while drawing it below drawRect:.
    background_pattern: id,
    /// CALayer or subclass.
    layer: id,
    /// Subviews in back-to-front order. These are strong references.
    subviews: Vec<id>,
    /// The superview. This is a weak reference.
    superview: id,
    /// The view controller that controls this view. This is a weak reference
    view_controller: id,
    /// A UIWindow has begun appearance for this attachment and controller.
    window_appearance: bool,
    launch_quarter_turn: Option<CGAffineTransform>,
    /// Weak storage used by UIWebView's assign delegate property. Keeping this
    /// on the common view host object avoids a parallel side table for the
    /// subclass while leaving ordinary UIViews at nil.
    pub(super) ui_web_view_delegate: id,
    pub(super) web_view_detectors: NSUInteger,
    tag: NSInteger,
    /// UIViewContentMode. ScaleToFill (0) is UIKit's historical default.
    content_mode: NSInteger,
    clears_context_before_drawing: bool,
    user_interaction_enabled: bool,
    multiple_touch_enabled: bool,
    pub(super) exclusive_touch: bool,
    /// Gesture recognizers attached to the view. These are strong references;
    /// each recognizer's view property is weak.
    pub(super) gesture_recognizers: Vec<id>,
    /// Whether `layoutSubviews` should be called before the next frame.
    pub(super) needs_layout: bool,
    laying_out_drawable: bool,
    accessibility_element: bool,
    accessibility_traits: u64,
    autoresizes_subviews: bool,
    autoresizing_mask: u32,
}
impl HostObject for UIViewHostObject {}
impl Default for UIViewHostObject {
    fn default() -> UIViewHostObject {
        // The Default trait is implemented so subclasses will get the same
        // defaults.
        UIViewHostObject {
            layer: nil,
            background_pattern: nil,
            subviews: Vec::new(),
            superview: nil,
            view_controller: nil,
            window_appearance: false,
            launch_quarter_turn: None,
            ui_web_view_delegate: nil,
            web_view_detectors: 1,
            tag: 0,
            content_mode: 0,
            clears_context_before_drawing: true,
            user_interaction_enabled: true,
            multiple_touch_enabled: false,
            exclusive_touch: false,
            gesture_recognizers: Vec::new(),
            needs_layout: true,
            laying_out_drawable: false,
            accessibility_element: false,
            accessibility_traits: 0,
            autoresizes_subviews: true,
            autoresizing_mask: 0,
        }
    }
}

#[derive(Default)]
struct UIViewAnimationDelegateHostObject {
    animation_id: id, // NSString*
    context: ConstVoidPtr,
    delegate: id,
    will_start_selector: Option<SEL>,
    did_stop_selector: Option<SEL>,
    total_animation_count: u32,
    started_animation_count: u32,
    finished_animation_count: u32,
}
impl HostObject for UIViewAnimationDelegateHostObject {}

pub(super) fn empty_wrapper_parent(env: &Environment, view: id) -> Option<id> {
    let host = env.objc.borrow::<UIViewHostObject>(view);
    (host.superview != nil && host.subviews.is_empty() && host.gesture_recognizers.is_empty())
        .then_some(host.superview)
}

// A discarded controller wrapper must not intercept the full-screen surface
// beneath it. Leave other overlays and unrelated window contents alone.
pub(super) fn covers_window_drawable(env: &Environment, parent: id, view: id) -> bool {
    use crate::frameworks::core_animation::ca_layer::origin_aligned_size;
    let window = env.objc.borrow::<UIViewHostObject>(parent);
    let wrapper = env.objc.borrow::<UIViewHostObject>(view);
    if !wrapper.user_interaction_enabled || wrapper.layer == nil || window.layer == nil {
        return false;
    }
    let Some(size) = origin_aligned_size(env, window.layer) else { return false };
    if !(size.width > 0.0 && size.height > 0.0)
        || origin_aligned_size(env, wrapper.layer) != Some(size) {
        return false;
    }
    let Some(index) = window.subviews.iter().position(|&v| v == view) else { return false };
    window.subviews[..index].iter().any(|&v| {
        let layer = env.objc.borrow::<UIViewHostObject>(v).layer;
        layer != nil && env.objc.try_get_class_name(crate::objc::ObjC::read_isa(layer, &env.mem)) == Some("CAEAGLLayer")
            && origin_aligned_size(env, layer) == Some(size)
    })
}

/// A nested presenter may share its window root with a separate GL surface.
/// Removing that whole root would also disconnect the active renderer.
pub(super) fn shares_root_with_drawable(env: &mut Environment, root: id, view: id) -> bool {
    if root == nil || root == view {
        return false;
    }
    let mut branch = view;
    while branch != nil {
        let parent = env.objc.borrow::<UIViewHostObject>(branch).superview;
        if parent == root { break; }
        branch = parent;
    }
    if branch == nil { return false; }
    let siblings = env.objc.borrow::<UIViewHostObject>(root).subviews.clone();
    let gl = env.objc.get_known_class("CAEAGLLayer", &mut env.mem);
    siblings.into_iter().filter(|&v| v != branch).any(|v| {
        let layer = env.objc.borrow::<UIViewHostObject>(v).layer;
        if layer == nil { return false; }
        let class: Class = msg![env; layer class];
        env.objc.class_is_subclass_of(class, gl)
    })
}

#[test]
fn empty_wrapper_unload_only_exposes_matching_drawable_below() {
    let env = &mut Environment::new_fake_for_test_with_thread();
    env.bundle.set_fake_identity_for_test();
    let stack = env.mem.alloc(0x10000);
    env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
    let pool: id = msg_class![env; NSAutoreleasePool new];
    assert!(!env.options.test_wrapper_detach);
    for (below, full, child, remove) in [
        (true,true,false,true), (false,true,false,false),
        (true,false,false,false), (true,true,true,false),
    ] {
        let window: id = msg_class![env; UIWindow new];
        let surface: id = msg_class![env; UIView new];
        let wrapper: id = msg_class![env; UIView new];
        let controller: id = msg_class![env; UIViewController new];
        let gl: id = msg_class![env; CAEAGLLayer new];
        let old = std::mem::replace(&mut env.objc.borrow_mut::<UIViewHostObject>(surface).layer, gl);
        let mut frame = CGRect::default();
        frame.size.width = 320.;
        frame.size.height = 480.;
        () = msg![env; window setFrame:frame];
        () = msg![env; window setHidden:false];
        () = msg![env; surface setFrame:frame];
        if !full { frame.size.height = 240.; }
        () = msg![env; wrapper setFrame:frame];
        () = msg![env; controller setView:wrapper];
        if child {
            let v: id = msg_class![env; UIView new];
            () = msg![env; wrapper addSubview:v];
            release(env,v);
        }
        if below { () = msg![env; window addSubview:surface]; }
        () = msg![env; window addSubview:wrapper];
        if !below { () = msg![env; window addSubview:surface]; }
        () = msg![env; controller setView:nil];
        let parent: id = msg![env; wrapper superview];
        assert_eq!(parent, if remove { nil } else { window });
        () = msg![env; wrapper removeFromSuperview];
        () = msg![env; surface removeFromSuperview];
        () = msg![env; window setHidden:true];
        env.objc.borrow_mut::<UIViewHostObject>(surface).layer = old;
        for o in [gl, controller, wrapper, surface, window] { release(env, o); }
    }
    release(env, pool);
    env.cpu.regs_mut()[crate::cpu::Cpu::SP] = 0;
    env.mem.free(stack);
}

#[test]
fn nested_modal_preserves_only_a_separate_drawable() {
    let env = &mut Environment::new_fake_for_test_with_thread();
    env.bundle.set_fake_identity_for_test();
    let stack = env.mem.alloc(0x10000);
    env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
    let pool: id = msg_class![env; NSAutoreleasePool new];
    let root: id = msg_class![env; UIView new];
    let child: id = msg_class![env; UIView new];
    let other: id = msg_class![env; UIView new];
    () = msg![env; root addSubview:child];
    () = msg![env; root addSubview:other];
    assert!(!shares_root_with_drawable(env, root, child));
    let gl: id = msg_class![env; CAEAGLLayer new];
    let layer = &mut env.objc.borrow_mut::<UIViewHostObject>(other).layer;
    let old = std::mem::replace(layer, gl);
    assert!(shares_root_with_drawable(env, root, child));
    assert!(!shares_root_with_drawable(env, root, other));
    assert!(!shares_root_with_drawable(env, root, root));
    env.objc.borrow_mut::<UIViewHostObject>(other).layer = old;
    release(env, gl);
    release(env, child);
    release(env, other);
    release(env, root);
    release(env, pool);
    env.cpu.regs_mut()[crate::cpu::Cpu::SP] = 0;
    env.mem.free(stack);
}

pub fn set_view_controller(env: &mut Environment, view: id, controller: id) {
    let host_obj = env.objc.borrow_mut::<UIViewHostObject>(view);
    if host_obj.view_controller != controller {
        host_obj.window_appearance = false;
        host_obj.launch_quarter_turn = None;
        host_obj.view_controller = controller;
    }
}

/// Host-only, read-only state used by the bounded input recorder. Reading this
/// never sends guest messages and therefore cannot affect hit testing or view
/// lifecycle behavior.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct DiagnosticState {
    pub superview: id,
    pub layer: id,
    pub controller: id,
    pub interactive: bool,
    pub multiple_touch: bool,
    pub gesture_count: usize,
}

pub(crate) fn diagnostic_state(objc: &ObjC, view: id) -> Option<DiagnosticState> {
    // UIKit controls store the view data in a superclass, often several
    // levels down. Never dispatch messages or assume the object is live.
    let mut object = objc.get_host_object(view)?;
    let host = loop {
        if let Some(view) = object.as_any().downcast_ref::<UIViewHostObject>() {
            break view;
        }
        object = object.as_superclass()?;
    };
    Some(DiagnosticState {
        superview: host.superview,
        layer: host.layer,
        controller: host.view_controller,
        interactive: host.user_interaction_enabled,
        multiple_touch: host.multiple_touch_enabled,
        gesture_count: host.gesture_recognizers.len(),
    })
}

/// Emit a compact snapshot of the visible UIKit tree when the user leaves an
/// unresponsive title. This is deliberately bounded so it can distinguish a
/// missing/hidden/off-screen interface from a stalled run loop without turning
/// ordinary UIKit activity into continuous tracing.
pub(crate) fn log_bounded_view_hierarchy(env: &mut Environment, reason: &str) {
    const MAX_VIEWS: usize = 24;
    const MAX_DEPTH: usize = 8;

    fn visit(env: &mut Environment, view: id, depth: usize, emitted: &mut usize, reason: &str) {
        if view == nil || depth > MAX_DEPTH || *emitted >= MAX_VIEWS {
            return;
        }
        let (layer, subviews, controller, tag, interactive) = {
            let host = env.objc.borrow::<UIViewHostObject>(view);
            (
                host.layer,
                host.subviews.clone(),
                host.view_controller,
                host.tag,
                host.user_interaction_enabled,
            )
        };
        let class: Class = msg![env; view class];
        let class_name = env.objc.get_class_name(class).to_owned();
        let frame: CGRect = msg![env; view frame];
        let hidden: bool = msg![env; view isHidden];
        let alpha: CGFloat = msg![env; view alpha];
        log!(
            "UIKit bounded hierarchy ({reason}) #{}, depth {depth}: view {:?} class {class_name}, frame {}, hidden {hidden}, alpha {alpha}, interactive {interactive}, tag {tag}, controller {:?}, layer {:?}, subviews {}",
            *emitted + 1,
            view,
            frame,
            controller,
            layer,
            subviews.len()
        );
        *emitted += 1;
        for subview in subviews {
            visit(env, subview, depth + 1, emitted, reason);
            if *emitted >= MAX_VIEWS {
                break;
            }
        }
    }

    let windows = env.framework_state.uikit.ui_view.ui_window.windows.clone();
    let mut emitted = 0;
    for window in windows {
        visit(env, window, 0, &mut emitted, reason);
        if emitted >= MAX_VIEWS {
            break;
        }
    }
    log!("UIKit bounded hierarchy ({reason}) complete: emitted {emitted} view(s), cap {MAX_VIEWS}");
}

fn record_view_transition(env: &mut Environment, action: &'static str, view: id, detail: String) {
    const CAPACITY: usize = 32;
    let Some(host) = env
        .objc
        .get_host_object(view)
        .and_then(|object| object.as_any().downcast_ref::<UIViewHostObject>())
    else {
        return;
    };
    let superview = host.superview;
    let controller = host.view_controller;
    let class_name = ObjC::try_read_isa(view, &env.mem)
        .and_then(|class| env.objc.try_get_class_name(class))
        .unwrap_or("<invalid-view>")
        .to_owned();
    let transition = ViewTransitionDiagnostic {
        action,
        view,
        class_name,
        superview,
        controller,
        detail,
        pc: env.cpu.regs()[crate::cpu::Cpu::PC],
        lr: env.cpu.regs()[crate::cpu::Cpu::LR],
    };
    let history = &mut env.framework_state.uikit.ui_view.recent_view_transitions;
    if history.len() == CAPACITY {
        history.pop_front();
    }
    history.push_back(transition);
}

fn log_implode_hit_test(
    env: &mut Environment,
    stage: &str,
    view: id,
    point: CGPoint,
    result: id,
) {
    if env.bundle.bundle_identifier_optional() != Some("com.iugo.Implode") {
        return;
    }
    let sequence = {
        let state = &mut env.framework_state.uikit.ui_view;
        if state.implode_hit_test_events >= 96 {
            return;
        }
        state.implode_hit_test_events += 1;
        state.implode_hit_test_events
    };
    let class_name = ObjC::try_read_isa(view, &env.mem)
        .and_then(|class| env.objc.try_get_class_name(class))
        .unwrap_or("<invalid-view>");
    let x = point.x;
    let y = point.y;
    log!(
        "Implode bounded hit-test diagnostic: sequence={sequence} stage={stage} view={view:?} class={class_name} point=({x:.3},{y:.3}) result={result:?}"
    );
}

/// Dump the last UIKit attachment/visibility mutations when a title is left.
/// This identifies the producer and expected dismissal path of a blocking
/// overlay without changing hit testing or keeping guest objects alive.
pub(crate) fn log_bounded_view_transition_history(env: &Environment, reason: &str) {
    let history = &env.framework_state.uikit.ui_view.recent_view_transitions;
    log!(
        "UIKit bounded transition history ({reason}): newest {}, cap 32",
        history.len()
    );
    for (index, event) in history.iter().enumerate() {
        log!(
            "UIKit transition #{index}: action={} view={:?} class={} superview={:?} controller={:?} detail={} pc={:#010x} lr={:#010x}",
            event.action,
            event.view,
            event.class_name,
            event.superview,
            event.controller,
            event.detail,
            event.pc,
            event.lr,
        );
    }
}

/// Lay out the views in the windows that need it, as UIKit does before
/// drawing each frame.
pub fn layout_if_needed(env: &mut Environment) {
    let windows = env.framework_state.uikit.ui_view.ui_window.windows.clone();
    for window in windows {
        () = msg![env; window layoutIfNeeded];
    }
}

/// Shared parts of `initWithCoder:` and `initWithFrame:`. These can't call
/// `init`: the subclass may have overridden `init` and will not expect to be
/// called here.
///
/// Do not call this in subclasses of `UIView`.
fn init_common(env: &mut Environment, this: id) -> id {
    // A factory-created view may receive initWithFrame: again. Its
    // layer already owns the sublayer tree and the registry holds one
    // non-owning entry. A second entry survives deallocation and can alias
    // an unrelated object when the guest allocator reuses the address.
    if env.objc.borrow::<UIViewHostObject>(this).layer != nil {
        log_dbg!("UIView already initialized: {this:?}");
        return this;
    }

    let view_class: Class = msg![env; this class];
    let layer_class: Class = msg![env; view_class layerClass];
    let layer: id = msg![env; layer_class layer];

    // CALayer is not opaque by default, but UIView is
    () = msg![env; layer setDelegate:this];
    () = msg![env; layer setOpaque:true];

    env.objc.borrow_mut::<UIViewHostObject>(this).layer = layer;
    // Scroll containers clip by default, including subclasses initialized
    // from a nib. Avoid sending an overridable setter during initialization.
    let mut host = env.objc.get_host_object(this);
    while let Some(object) = host {
        if object.as_any().is::<ui_scroll_view::UIScrollViewHostObject>() {
            () = msg![env; layer setMasksToBounds:true];
            break;
        }
        host = object.as_superclass();
    }

    env.framework_state.uikit.ui_view.views.push(this);
    // Schedule custom drawing for first display, without calling an
    // overridable view method on a partially initialized subclass.
    if has_custom_drawing(env, this) {
        () = msg![env; layer setNeedsDisplay];
    }

    this
}

fn has_custom_drawing(env: &mut Environment, this: id) -> bool {
    let class = ObjC::read_isa(this, &env.mem);
    let base = env.objc.get_known_class("UIView", &mut env.mem);
    ["drawRect:", "drawLayer:inContext:"].iter().any(|name| {
        let sel = env.objc.lookup_selector(name).unwrap();
        if !env.objc.class_overrides_method_of_superclass(class, sel, base) {
            return false;
        }
        // The built-in navigation bar draws via layer contents. Only allocate
        // a drawing backing store when a guest supplies its own implementation.
        if *name == "drawRect:" {
            return !env.objc.resolves_to_host_method_on(class, sel, "UINavigationBar");
        }
        true
    })
}

/// The selector set for a UIView animation, or else `default` if the
/// delegate implements it.
fn animation_selector(
    env: &mut Environment,
    delegate: id,
    key: &'static str,
    default: &str,
) -> Option<SEL> {
    let selector: id = msg_class![env; CATransaction valueForKey:(get_static_str(env, key))];
    if selector != nil {
        // NSNull distinguishes an explicit NULL selector from an unset
        // selector. The former disables the callback; only the latter is
        // eligible for the historical default-selector compatibility path.
        let null: id = msg_class![env; NSNull null];
        if selector == null {
            return None;
        }
        let selector = to_rust_string(env, selector);
        return Some(env.objc.lookup_selector(&selector).unwrap());
    }
    let selector = env.objc.lookup_selector(default)?;
    let responds: bool = msg![env; delegate respondsToSelector:selector];
    responds.then_some(selector)
}

// Distribute the change across flexible margins and dimensions in proportion
// to their original lengths. A sole flexible segment gets the entire change.
fn resize_axis(start: CGFloat, length: CGFloat, old: CGFloat, new: CGFloat, mask: u32) -> (CGFloat, CGFloat) {
    let bits = mask & 7;
    if bits == 0 || old == new || old <= 0.0 || new < 0.0 {
        return (start, length);
    }
    let weights = [start.max(0.0), length.max(0.0), (old - start - length).max(0.0)];
    let total: CGFloat = (0..3).filter(|i| bits & (1u32 << i) != 0).map(|i| weights[i]).sum();
    let share = |i: usize| {
        if bits & (1u32 << i) == 0 {
            0.0
        } else if total == 0.0 {
            (new - old) / bits.count_ones() as CGFloat
        } else {
            (new - old) * weights[i] / total
        }
    };
    (start + share(0), (length + share(1)).max(0.0))
}

// During launch the controller may start in portrait with its GL child
// already sized for the incoming landscape bounds. Applying the whole
// rotation delta again would make a 480x320 drawable 640x160.
fn already_fits_rotation(old: CGSize, new: CGSize, frame: CGRect, mask: u32) -> bool {
    mask == 18 && frame.origin == CGPoint::default() && old.width > 0.0
        && old.height > old.width && frame.size.width == old.height
        && frame.size.height == old.width && (new.width - old.height).abs() < 0.01
        && (new.height - old.width).abs() < 0.01
}

#[test]
fn only_skip_full_size_flexible_landscape_surfaces() {
    let old = CGSize { width: 320., height: 480. };
    let new = CGSize { width: 480., height: 320.00003 };
    let frame = CGRect { origin: CGPoint::default(), size: CGSize { width: 480., height: 320. } };
    assert!(already_fits_rotation(old, new, frame, 18));
    assert!(!already_fits_rotation(old, new, CGRect { size: old, ..frame }, 18));
    assert!(!already_fits_rotation(old, new, frame, 2));
    assert!(!already_fits_rotation(old, old, frame, 18));
}

fn resize_children(env: &mut Environment, this: id, old: CGSize, new: CGSize) {
    let parent = env.objc.borrow::<UIViewHostObject>(this);
    if old == new || !parent.autoresizes_subviews || parent.subviews.is_empty() {
        return;
    }
    let children = parent.subviews.clone();
    // A guest frame setter may detach a later sibling during this pass.
    for &child in &children { retain(env, child); }
    for child in children {
        let view = env.objc.borrow::<UIViewHostObject>(child);
        let mask = view.autoresizing_mask;
        if view.superview == this && mask != 0 && view.layer != nil {
            let layer = view.layer;
            let transform: CGAffineTransform = msg![env; layer affineTransform];
            if transform.is_identity() {
                let frame: CGRect = msg![env; layer frame];
                if already_fits_rotation(old, new, frame, mask)
                    && !env.framework_state.uikit.ui_view.ui_window.first_game_present
                    && !env.framework_state.uikit.ui_view.ui_window.launch_layout_closed
                    && env.objc.borrow::<UIViewHostObject>(this).subviews.as_slice() == [child]
                    && env.objc.try_get_class_name(crate::objc::ObjC::read_isa(layer, &env.mem)) == Some("CAEAGLLayer")
                {
                    if env.options.display_trace { log!("preserved existing rotated drawable {child:?}"); }
                    release(env, child);
                    continue;
                }
                let (x, width) = resize_axis(frame.origin.x, frame.size.width, old.width, new.width, mask);
                let (y, height) = resize_axis(frame.origin.y, frame.size.height, old.height, new.height, mask >> 3);
                let next = CGRect { origin: CGPoint { x, y }, size: CGSize { width, height } };
                if next != frame {
                    if env.options.display_trace {
                        log!("flex-child {:?} mask={} {:?} -> {:?}", child, mask, frame, next);
                    }
                    () = msg![env; child setFrame:next];
                }
            }
        }
        release(env, child);
    }
}
// Keep a single copy of the guest completion, even if multiple layer
// properties animate. The animation bodies themselves run synchronously.
#[derive(Default)]
struct AnimationGroup {
    pending: usize,
    interrupted: bool,
    completion: Option<CopiedBlock>,
}
impl HostObject for AnimationGroup {}

fn finish_group(env: &mut Environment, group: id, finished: bool) {
    let state = env.objc.borrow_mut::<AnimationGroup>(group);
    if state.completion.is_none() {
        return;
    }
    state.interrupted |= !finished;
    if state.pending > 0 {
        state.pending -= 1;
    }
    if state.pending == 0 {
        let result = (state.completion.take().unwrap(), !state.interrupted);
        env.framework_state.uikit.ui_view.completions.push_back(result);
    }
}

/// Drain a snapshot only. Completion blocks may themselves enqueue animations.
pub(crate) fn complete_animations(env: &mut Environment) {
    let pending = std::mem::take(&mut env.framework_state.uikit.ui_view.completions);
    for (copy, finished) in pending {
        let block = copy.block();
        let invoke = env.mem.read(block).invoke;
        assert_ne!(invoke.addr_without_thumb_bit(), 0);
        () = invoke.call_from_host(env, (block.cast_void(), finished));
        dispose_copied_block(env, copy);
    }
}

fn animate(
    env: &mut Environment,
    duration: NSTimeInterval,
    delay: NSTimeInterval,
    options: u32,
    animations: MutPtr<BlockLiteral>,
    completion: MutPtr<BlockLiteral>,
) {
    let copy = (!completion.is_null()).then(|| copy_block_for_later(env, completion));
    () = msg_class![env; UIView beginAnimations:nil context:(ConstVoidPtr::null())];
    if duration > 0.0 && !env.framework_state.uikit.ui_view.animations_disabled {
        () = msg_class![env; UIView setAnimationDuration:duration];
    } else {
        () = msg_class![env; CATransaction setDisableActions:true];
    }
    if delay > 0.0 {
        () = msg_class![env; UIView setAnimationDelay:delay];
    }
    if options & (1 << 2) != 0 {
        () = msg_class![env; UIView setAnimationBeginsFromCurrentState:true];
    }
    let curve = ((options >> 16) & 3) as UIViewAnimationCurve;
    if curve != UIViewAnimationCurveEaseInOut {
        () = msg_class![env; UIView setAnimationCurve:curve];
    }
    if !animations.is_null() {
        invoke_block_synchronously(env, animations);
    }
    if let Some(copy) = copy {
        let transaction = ca_transaction::ThreadLocalState::get_current_transaction(env).unwrap();
        let changes = transaction.get_animations();
        if changes.is_empty() || transaction.disables_actions() {
            env.framework_state.uikit.ui_view.completions.push_back((copy, true));
        } else {
            let group: id = msg_class![env; _touchHLE_UIView_BlockGroup new];
            let state = env.objc.borrow_mut::<AnimationGroup>(group);
            state.pending = changes.len();
            state.completion = Some(copy);
            let key = get_static_str(env, "_touchHLE_UIView_BlockGroup");
            () = msg_class![env; CATransaction setValue:group forKey:key];
            release(env, group);
        }
    }
    () = msg_class![env; UIView commitAnimations];
}

pub(crate) fn interrupt_animation_group(env: &mut Environment, group: id) {
    if env.objc.get_host_object(group).is_some_and(|h| h.as_any().is::<AnimationGroup>()) {
        finish_group(env, group, false);
    }
}

// Preserve removeFromSuperview overrides while reparenting. The previous
// marker is restored across nested moves of unrelated views.
fn prepare_insert(env: &mut Environment, view: id, parent: id) -> bool {
    retain(env, view);
    if !env.options.test_move_callbacks {
        () = msg![env; view removeFromSuperview];
        return false;
    }
    let changed = env.objc.borrow::<UIViewHostObject>(view).superview != parent;
    let old = env.framework_state.uikit.ui_view.moving_view.replace(view);
    () = msg![env; view removeFromSuperview];
    env.framework_state.uikit.ui_view.moving_view = old;
    changed
}

fn notify_move(env: &mut Environment, view: id) {
    // A guest callback may synchronously remove the last owning reference.
    retain(env, view);
    () = msg![env; view didMoveToSuperview];
    release(env, view);
}

pub const CLASSES: ClassExports = objc_classes! {

(env, this, _cmd);

@implementation UIView: UIResponder

+ (id)allocWithZone:(NSZonePtr)_zone {
    let host_object = Box::<UIViewHostObject>::default();
    let obj = env.objc.alloc_object(this, host_object, &mut env.mem);
    if env.options.objc_cxx_members {
        crate::objc::construct_object_members(env, obj, this)
    } else {
        obj
    }
}

+ (Class)layerClass {
    env.objc.get_known_class("CALayer", &mut env.mem)
}

+ (bool)areAnimationsEnabled {
    !env.framework_state.uikit.ui_view.animations_disabled
}

+ (())setAnimationsEnabled:(bool)enabled {
    log_dbg!("[UIView setAnimationsEnabled:{}]", enabled);
    env.framework_state.uikit.ui_view.animations_disabled = !enabled;
}

+ (())setAnimationDuration:(NSTimeInterval)duration {
    log_dbg!("[UIView setAnimationDuration:{:?}]", duration);
    () = msg_class![env; CATransaction setAnimationDuration:duration];
}

+ (())setAnimationBeginsFromCurrentState:(bool)begins_from_current_state {
    log_dbg!("[UIView setAnimationBeginsFromCurrentState:{}]", begins_from_current_state);
    ca_transaction::ThreadLocalState::current_transaction_mut(env)
        .set_begins_from_current_state(begins_from_current_state);
}

+ (())setAnimationDelay:(NSTimeInterval)delay {
    log_dbg!("[UIView setAnimationDelay:{:?}]", delay);
    let value: id = msg_class![env; NSNumber numberWithDouble:delay];
    () = msg_class![env; CATransaction setValue:value forKey:(get_static_str(env, touchHLE_kCATransactionAnimationDelay))];
}

+ (())setAnimationCurve:(UIViewAnimationCurve)curve {
    log_dbg!("[UIView setAnimationCurve:{:?}]", curve);
    let timing_function: id = match curve {
        UIViewAnimationCurveEaseInOut => {
            msg_class![env; CAMediaTimingFunction functionWithName:
                (get_static_str(env, kCAMediaTimingFunctionEaseInEaseOut))]
        },
        UIViewAnimationCurveEaseIn => {
            msg_class![env; CAMediaTimingFunction functionWithName:
                (get_static_str(env, kCAMediaTimingFunctionEaseIn))]
        },
        UIViewAnimationCurveEaseOut => {
            msg_class![env; CAMediaTimingFunction functionWithName:
                (get_static_str(env, kCAMediaTimingFunctionEaseOut))]
        },
        UIViewAnimationCurveLinear => {
            msg_class![env; CAMediaTimingFunction functionWithName:
                (get_static_str(env, kCAMediaTimingFunctionLinear))]
        },
        _ => panic!("Unknown UIViewAnimationCurve {:?}", curve),
    };
    () = msg_class![env; CATransaction setAnimationTimingFunction:timing_function];
}

+ (())setAnimationTransition:(UIViewAnimationTransition)transition
                     forView:(id)view
                        cache:(bool)cache {
    log_dbg!("[UIView setAnimationTransition:{} forView:{:?} cache:{}]", transition, view, cache);
    if transition == UIViewAnimationTransitionNone {
        return;
    }
    assert_ne!(view, nil);
    let (transition_type, subtype) = match transition {
        UIViewAnimationTransitionFlipFromLeft => ("push", "fromLeft"),
        UIViewAnimationTransitionFlipFromRight => ("push", "fromRight"),
        UIViewAnimationTransitionCurlUp => ("reveal", "fromTop"),
        UIViewAnimationTransitionCurlDown => ("reveal", "fromBottom"),
        _ => panic!("Unknown UIViewAnimationTransition {transition}"),
    };
    let animation: id = msg_class![env; CATransition new];
    () = msg![env; animation setType:(get_static_str(env, transition_type))];
    () = msg![env; animation setSubtype:(get_static_str(env, subtype))];
    let layer: id = msg![env; view layer];
    () = msg![env; layer addAnimation:animation forKey:(get_static_str(env, "UIViewAnimationTransition"))];
    release(env, animation);
}

+ (())setAnimationRepeatAutoreverses:(bool)repeat_autoreverses {
    log_dbg!("[UIView setAnimationRepeatAutoreverses:{:?}]", repeat_autoreverses);
    let value: id = msg_class![env; NSNumber numberWithBool:repeat_autoreverses];
    () = msg_class![env; CATransaction setValue:value forKey:(get_static_str(env, touchHLE_kCATransactionAnimationRepeatAutoreverses))];
}

+ (())setAnimationRepeatCount:(f32)repeat_count {
    log_dbg!("[UIView setAnimationRepeatCount:{:?}]", repeat_count);
    assert!(repeat_count >= 0.0);
    let value: id = msg_class![env; NSNumber numberWithFloat:repeat_count];
    () = msg_class![env; CATransaction setValue:value forKey:(get_static_str(env, touchHLE_kCATransactionAnimationRepeatCount))];
}

+ (())setAnimationDelegate:(id)delegate {
    log_dbg!("[UIView setAnimationDelegate:{:?}]", delegate);
    // The transaction retains its value, including on replacement.
    () = msg_class![env; CATransaction setValue:delegate forKey:(get_static_str(env, touchHLE_kCATransactionAnimationDelegate))];
}

+ (())setAnimationWillStartSelector:(SEL)selector {
    let value: id = if selector.is_null() {
        log_dbg!("[UIView setAnimationWillStartSelector:NULL]");
        msg_class![env; NSNull null]
    } else {
        let selector_str = selector.as_str(&env.mem);
        log_dbg!("[UIView setAnimationWillStartSelector:{:?} ({})]", selector, selector_str);
        from_rust_string(env, selector_str.to_string())
    };
    () = msg_class![env; CATransaction setValue:value forKey:(get_static_str(env, touchHLE_kCATransactionAnimationWillStartSelector))];
}

+ (())setAnimationDidStopSelector:(SEL)selector {
    let value: id = if selector.is_null() {
        log_dbg!("[UIView setAnimationDidStopSelector:NULL]");
        msg_class![env; NSNull null]
    } else {
        let selector_str = selector.as_str(&env.mem);
        log_dbg!("[UIView setAnimationDidStopSelector:{:?} ({})]", selector, selector_str);
        from_rust_string(env, selector_str.to_string())
    };
    () = msg_class![env; CATransaction setValue:value forKey:(get_static_str(env, touchHLE_kCATransactionAnimationDidStopSelector))];
}

+ (())animateWithDuration:(NSTimeInterval)duration
               animations:(MutPtr<BlockLiteral>)animations {
    animate(env, duration, 0.0, 0, animations, MutPtr::null());
}

+ (())animateWithDuration:(NSTimeInterval)duration
               animations:(MutPtr<BlockLiteral>)animations
               completion:(MutPtr<BlockLiteral>)completion {
    animate(env, duration, 0.0, 0, animations, completion);
}

// Transition effects and repeat/autoreverse are not yet modeled.
+ (())animateWithDuration:(NSTimeInterval)duration
                    delay:(NSTimeInterval)delay
                  options:(u32)options
               animations:(MutPtr<BlockLiteral>)animations
               completion:(MutPtr<BlockLiteral>)completion {
    animate(env, duration, delay, options, animations, completion);
}

+ (())beginAnimations:(id)animation_id // NSString*
              context:(ConstVoidPtr)context {
    log_dbg!("[UIView beginAnimations:{:?} context:{:?}]", animation_id, context);
    () = msg_class![env; CATransaction begin];
    () = msg_class![env; CATransaction setValue:animation_id forKey:(get_static_str(env, touchHLE_kCATransactionAnimationId))];
    if !context.is_null() {
        let context: id = msg_class![env; NSNumber numberWithUnsignedInt:(context.to_bits())];
        () = msg_class![env; CATransaction setValue:context forKey:(get_static_str(env, touchHLE_kCATransactionAnimationContext))];
    }
    // Default values
    () = msg_class![env; UIView setAnimationDuration:0.2];
    () = msg_class![env; UIView setAnimationCurve:UIViewAnimationCurveEaseInOut];

    env.framework_state.uikit.ui_view.animation_block_count += 1;
}

+ (())commitAnimations {
    log_dbg!("[UIView commitAnimations]");
    #[cfg(windows)]
    if env.options.display_trace && crate::phase1::automated() {
        static COUNT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        if COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 16 {
            log!("control26 commit depth={}",env.framework_state.uikit.ui_view.animation_block_count);
        }
    }
    // A commit without a UIView animation block has no matching begin.
    // Never consume an unrelated Core Animation transaction here.
    if env.framework_state.uikit.ui_view.animation_block_count == 0 {
        return;
    }

    // TODO: What if there's interleaved UIView animations and CATransactions?
    let animations = ca_transaction::ThreadLocalState::get_current_transaction(env).unwrap().get_animations();

    let delegate: id = msg_class![env; CATransaction valueForKey:(get_static_str(env, touchHLE_kCATransactionAnimationDelegate))];
    if animations.is_empty() && delegate == nil {
        log_dbg!("[UIView commitAnimations] with no animations and no delegate, skipping");
    } else {
        // Even if the animation block is committed with no animations,
        // we still proceed so the delegate gets called
        let animation_delegate = if delegate == nil {
            let key = get_static_str(env, "_touchHLE_UIView_BlockGroup");
            let group: id = msg_class![env; CATransaction valueForKey:key];
            if group != nil { retain(env, group); }
            group
        } else {
            let animation_delegate = msg_class![env; _touchHLE_UIView_AnimationDelegate new];
            () = msg![env; animation_delegate setDelegate:delegate];
            let animation_id: id = msg_class![env; CATransaction valueForKey:(get_static_str(env, touchHLE_kCATransactionAnimationId))];
            () = msg![env; animation_delegate setAnimationId:animation_id];
            let context: id = msg_class![env; CATransaction valueForKey:(get_static_str(env, touchHLE_kCATransactionAnimationContext))];
            if context != nil {
                let context: u32 = msg![env; context unsignedIntValue];
                let context: ConstVoidPtr = ConstVoidPtr::from_bits(context as GuestUSize);
                () = msg![env; animation_delegate setContext:context];
            }
            // Like iPhone OS, use these selectors by default if the delegate
            // implements them. Old games rely on that.
            let will_start_selector = animation_selector(
                env,
                delegate,
                touchHLE_kCATransactionAnimationWillStartSelector,
                "animationWillStart:context:",
            );
            if let Some(will_start_selector) = will_start_selector {
                () = msg![env; animation_delegate setWillStartSelector:will_start_selector];
            }
            let did_stop_selector = animation_selector(
                env,
                delegate,
                touchHLE_kCATransactionAnimationDidStopSelector,
                "animationDidStop:finished:context:",
            );
            if let Some(did_stop_selector) = did_stop_selector {
                () = msg![env; animation_delegate setDidStopSelector:did_stop_selector];
            }
            let total_animation_count = animations.len() as u32;
            // A no-op transform can leave a legacy UIView transaction with no
            // CAAnimation to signal completion. Schedule one synthetic stop
            // after commit, keeping the adapter alive through the run loop.
            let stop_key = get_static_str(env, touchHLE_kCATransactionAnimationDidStopSelector);
            let explicit_stop: id = msg_class![env; CATransaction valueForKey:stop_key];
            let empty_stop = total_animation_count == 0 && explicit_stop != nil && did_stop_selector.is_some();
            #[cfg(windows)]
            if crate::phase1::probe("audioFlow") {
                log!("transition29 count={total_animation_count} delegate={delegate:?} stop={:?}", did_stop_selector.map(|s| s.as_str(&env.mem)));
            }
            let expected = total_animation_count + u32::from(empty_stop);
            () = msg![env; animation_delegate setTotalAnimationCount:expected];
            if empty_stop {
                let sel = env.objc.register_host_selector("_touchHLE_emptyStop:".to_string(), &mut env.mem);
                () = msg![env; animation_delegate performSelector:sel withObject:nil afterDelay:0.0];
            }
            animation_delegate
        };
        let delay: id = msg_class![env; CATransaction valueForKey:(get_static_str(env, touchHLE_kCATransactionAnimationDelay))];
        let repeat_count: id = msg_class![env; CATransaction valueForKey:(get_static_str(env, touchHLE_kCATransactionAnimationRepeatCount))];
        let repeat_autoreverses: id = msg_class![env; CATransaction valueForKey:(get_static_str(env, touchHLE_kCATransactionAnimationRepeatAutoreverses))];
        for (layer, animation) in animations {
            log_dbg!("[UIView commitAnimations] adding animation {:?} to layer {:?}", animation, layer);
            () = msg![env; animation setDelegate:animation_delegate];
            if delay != nil {
                let delay: f32 = msg![env; delay floatValue];
                let begin_time: CFTimeInterval = CACurrentMediaTime(env) + delay as f64;
                () = msg![env; animation setBeginTime:begin_time];
                let fill_mode: CAMediaTimingFillMode = get_static_str(env, kCAFillModeBackwards);
                () = msg![env; animation setFillMode:fill_mode];
            }
            if repeat_count != nil {
                let repeat_count: f32 = msg![env; repeat_count floatValue];
                () = msg![env; animation setRepeatCount:repeat_count];
            }
            if repeat_autoreverses != nil {
                let repeat_autoreverses: bool = msg![env; repeat_autoreverses boolValue];
                () = msg![env; animation setAutoreverses:repeat_autoreverses];
            }
        }
        // Each animation now owns its delegate. Balance the adapter's +new
        // even when there were no animations to take ownership.
        release(env, animation_delegate);
    }

    () = msg_class![env; CATransaction commit];

    env.framework_state.uikit.ui_view.animation_block_count -= 1;
}

// TODO: accessors etc

// initWithCoder: and initWithFrame: are basically UIView's designated
// initializers. init is not, it's a shortcut for the latter.
// Subclasses need to override both.

- (id)init {
    msg![env; this initWithFrame:(<CGRect as Default>::default())]
}

- (id)initWithFrame:(CGRect)frame {
    let this = init_common(env, this);

    () = msg![env; this setFrame:frame];

    log_dbg!(
        "[(UIView*){:?} initWithFrame:{:?}] => bounds {:?}, center {:?}",
        this,
        frame,
        { let bounds: CGRect = msg![env; this bounds]; bounds },
        { let center: CGPoint = msg![env; this center]; center },
    );

    this
}

// NSCoding implementation
- (id)initWithCoder:(id)coder {
    let this = init_common(env, this);

    // TODO: decode the various other UIView properties

    let key_ns_string = get_static_str(env, "UIBounds");
    let bounds: CGRect = if msg![env; coder containsValueForKey:key_ns_string] {
        msg![env; coder decodeCGRectForKey:key_ns_string]
    } else {
        CGRect::default()
    };

    let key_ns_string = get_static_str(env, "UICenter");
    let center: CGPoint = if msg![env; coder containsValueForKey:key_ns_string] {
        msg![env; coder decodeCGPointForKey:key_ns_string]
    } else {
        CGPoint::default()
    };

    // Some titles cache the initial drawable height while decoding the view.
    // Wait for explicit full-screen intent and proof of the owner's root outlet.
    let (mut bounds, mut center) = (bounds, center);
    if env.options.fit_legacy_gl_root && env.bundle.status_bar_hidden()
        && bounds.origin == CGPoint::default() && center.y == bounds.size.height * 0.5
        && center.x == bounds.size.width * 0.5
        && crate::frameworks::foundation::ns_keyed_unarchiver::current_view_owner(env, coder)
            .is_some_and(|nib| super::ui_nib::full_screen_owner(env, nib))
    {
        let key = get_static_str(env, "UIAutoresizingMask");
        if msg![env; coder containsValueForKey:key] {
            let mask: NSInteger = msg![env; coder decodeIntegerForKey:key];
            let layer = env.objc.borrow::<UIViewHostObject>(this).layer;
            let target: Class = msg_class![env; CAEAGLLayer class];
            let gl: bool = msg![env; layer isKindOfClass:target];
            if gl && mask == 18 && bounds.size == (CGSize { width: 320.0, height: 460.0 }) {
                let screen: id = msg_class![env; UIScreen mainScreen];
                let full: CGRect = msg![env; screen bounds];
                if full.size == (CGSize { width: 320.0, height: 480.0 }) {
                    echo!("legacy-gl-fit full-screen outlet {this:?} 320x460 to 320x480");
                    bounds.size = full.size;
                    center.y = full.size.height * 0.5;
                }
            }
        }
    }

    if env.options.resize_flexible_views {
        let key = get_static_str(env, "UIAutoresizingMask");
        if msg![env; coder containsValueForKey:key] {
            let mask: NSInteger = msg![env; coder decodeIntegerForKey:key];
            env.objc.borrow_mut::<UIViewHostObject>(this).autoresizing_mask = mask as NSUInteger & 63;
        }
        let key = get_static_str(env, "UIAutoresizeSubviews");
        if msg![env; coder containsValueForKey:key] {
            let enabled: bool = msg![env; coder decodeBoolForKey:key];
            env.objc.borrow_mut::<UIViewHostObject>(this).autoresizes_subviews = enabled;
        }
    }

    // An absent key leaves subclass defaults (e.g. scroll views) alone.
    let clip_key = get_static_str(env, "UIClipsToBounds");
    if msg![env; coder containsValueForKey:clip_key] {
        let clip: bool = msg![env; coder decodeBoolForKey:clip_key];
        () = msg![env; this setClipsToBounds:clip];
    }

    let key_ns_string = get_static_str(env, "UIHidden");
    let hidden: bool = msg![env; coder decodeBoolForKey:key_ns_string];

    let key_ns_string = get_static_str(env, "UIOpaque");
    let opaque: bool = msg![env; coder decodeBoolForKey:key_ns_string];

    let key_ns_string = get_static_str(env, "UIAlpha");
    let alpha: CGFloat = if msg![env; coder containsValueForKey:key_ns_string] {
        msg![env; coder decodeFloatForKey:key_ns_string]
    } else {
        1.0
    };

    let key_ns_string = get_static_str(env, "UIBackgroundColor");
    let bg_color: id = msg![env; coder decodeObjectForKey:key_ns_string];

    let key_ns_string = get_static_str(env, "UITag");
    let tag: NSInteger = msg![env; coder decodeIntegerForKey:key_ns_string];

    let key_ns_string = get_static_str(env, "UIMultipleTouchEnabled");
    let multi_touch_enabled: bool = msg![env; coder decodeBoolForKey:key_ns_string];

    let key_ns_string = get_static_str(env, "UIUserInteractionDisabled");
    let user_interaction_disabled: bool = msg![env; coder decodeBoolForKey:key_ns_string];

    let key_ns_string = get_static_str(env, "UISubviews");
    let subviews: id = msg![env; coder decodeObjectForKey:key_ns_string];
    let subview_count: NSUInteger = msg![env; subviews count];

    log_dbg!(
        "[(UIView*){:?} initWithCoder:{:?}] => bounds {}, center {}, hidden {}, bg color {:?}, tag {}, opaque {}, multi touch enabled {}, {} subviews",
        this,
        coder,
        bounds,
        center,
        hidden,
        bg_color,
        tag,
        opaque,
        multi_touch_enabled,
        subview_count,
    );

    () = msg![env; this setBounds:bounds];
    () = msg![env; this setCenter:center];
    () = msg![env; this setHidden:hidden];
    () = msg![env; this setOpaque:opaque];
    () = msg![env; this setAlpha:alpha];
    () = msg![env; this setBackgroundColor:bg_color];
    () = msg![env; this setTag:tag];
    () = msg![env; this setMultipleTouchEnabled:multi_touch_enabled];
    () = msg![env; this setUserInteractionEnabled:(!user_interaction_disabled)];

    for i in 0..subview_count {
        let subview: id = msg![env; subviews objectAtIndex:i];
        () = msg![env; this addSubview:subview];
    }

    this
}

- (NSInteger)tag {
    env.objc.borrow::<UIViewHostObject>(this).tag
}
- (())setTag:(NSInteger)tag {
    env.objc.borrow_mut::<UIViewHostObject>(this).tag = tag;
}

- (NSInteger)contentMode {
    env.objc.borrow::<UIViewHostObject>(this).content_mode
}

- (id)viewWithTag:(NSInteger)tag {
    // Search the receiver and its full subtree in subview order.
    // Iterative traversal keeps deep nib hierarchies off the call stack.
    let mut pending = vec![this];
    while let Some(view) = pending.pop() {
        let node = env.objc.borrow::<UIViewHostObject>(view);
        if node.tag == tag {
            return view;
        }
        pending.extend(node.subviews.iter().rev().copied());
    }
    nil
}

// UIKit accessibility metadata is independent of hit testing. The
// emulator exposes no host accessibility bridge or screen reader.
- (u64)accessibilityTraits {
    env.objc.borrow::<UIViewHostObject>(this).accessibility_traits
}
- (())setAccessibilityTraits:(u64)traits {
    env.objc.borrow_mut::<UIViewHostObject>(this).accessibility_traits = traits;
}
- (bool)isAccessibilityElement {
    env.objc.borrow::<UIViewHostObject>(this).accessibility_element
}
- (())setIsAccessibilityElement:(bool)value {
    env.objc.borrow_mut::<UIViewHostObject>(this).accessibility_element = value;
}

- (bool)isUserInteractionEnabled {
    env.objc.borrow::<UIViewHostObject>(this).user_interaction_enabled
}
- (())setUserInteractionEnabled:(bool)enabled {
    env.objc.borrow_mut::<UIViewHostObject>(this).user_interaction_enabled = enabled;
}

- (bool)isMultipleTouchEnabled {
    env.objc.borrow::<UIViewHostObject>(this).multiple_touch_enabled
}
- (())setMultipleTouchEnabled:(bool)enabled {
    if env.options.display_trace && env.framework_state.uikit.ui_view.touch_policy_events < 32 {
        env.framework_state.uikit.ui_view.touch_policy_events += 1;
        let previous = env.objc.borrow::<UIViewHostObject>(this).multiple_touch_enabled;
        let class = crate::objc::ObjC::try_read_isa(this, &env.mem)
            .and_then(|c| env.objc.try_get_class_name(c)).unwrap_or("unknown");
        log!("touch-policy view={this:?} class={class} previous={previous} enabled={enabled}");
    }
    env.objc.borrow_mut::<UIViewHostObject>(this).multiple_touch_enabled = enabled;
}

- (())addGestureRecognizer:(id)recognizer {
    if recognizer == nil {
        return;
    }
    let old_view: id = msg![env; recognizer view];
    if old_view == this {
        return;
    }
    if old_view != nil {
        () = msg![env; old_view removeGestureRecognizer:recognizer];
    }
    retain(env, recognizer);
    env.objc.borrow_mut::<UIViewHostObject>(this).gesture_recognizers.push(recognizer);
    super::ui_gesture_recognizer::set_view(env, recognizer, this);
}

- (())removeGestureRecognizer:(id)recognizer {
    let host = env.objc.borrow_mut::<UIViewHostObject>(this);
    let Some(index) = host
        .gesture_recognizers
        .iter()
        .position(|&candidate| candidate == recognizer)
    else {
        return;
    };
    host.gesture_recognizers.remove(index);
    super::ui_gesture_recognizer::set_view(env, recognizer, nil);
    release(env, recognizer);
}

- (id)gestureRecognizers {
    let recognizers = env.objc.borrow::<UIViewHostObject>(this).gesture_recognizers.clone();
    for &recognizer in &recognizers {
        retain(env, recognizer);
    }
    let array = crate::frameworks::foundation::ns_array::from_vec(env, recognizers);
    autorelease(env, array)
}

- (())setExclusiveTouch:(bool)exclusive {
    env.objc.borrow_mut::<UIViewHostObject>(this).exclusive_touch = exclusive;
}

- (bool)isExclusiveTouch {
    env.objc.borrow::<UIViewHostObject>(this).exclusive_touch
}

- (())layoutSubviews {
    // On iOS 5.1 and earlier, the default implementation of this method does
    // nothing.
}

- (())setNeedsLayout {
    env.objc.borrow_mut::<UIViewHostObject>(this).needs_layout = true;
}

- (())layoutIfNeeded {
    let host_obj = env.objc.borrow_mut::<UIViewHostObject>(this);
    if host_obj.laying_out_drawable { return; }
    if std::mem::take(&mut host_obj.needs_layout) {
        let layer = host_obj.layer;
        let drawable = layer != nil && env.objc.try_get_class_name(crate::objc::ObjC::read_isa(layer, &env.mem)) == Some("CAEAGLLayer");
        if drawable {
            env.objc.borrow_mut::<UIViewHostObject>(this).laying_out_drawable = true;
        }
        if drawable && env.options.display_trace { log!("Drawable layout begin {:?}", this); }
        () = msg![env; this layoutSubviews];
        if drawable && env.options.display_trace { log!("Drawable layout end {:?}", this); }
        if drawable {
            env.objc.borrow_mut::<UIViewHostObject>(this).laying_out_drawable = false;
        }
    }
    let subviews = env.objc.borrow::<UIViewHostObject>(this).subviews.clone();
    // Laying out one could remove another.
    for &subview in &subviews {
        retain(env, subview);
    }
    for subview in subviews {
        () = msg![env; subview layoutIfNeeded];
        release(env, subview);
    }
}

- (id)superview {
    env.objc.borrow::<UIViewHostObject>(this).superview
}

// A view counts as a descendant of itself, as in UIKit.
- (bool)isDescendantOfView:(id)view {
    let mut current = this;
    while current != nil {
        if current == view {
            return true;
        }
        current = env.objc.borrow::<UIViewHostObject>(current).superview;
    }
    false
}

- (id)window {
    // Looks up window in the superview hierarchy
    // TODO: cache the result somehow?
    let mut window: id = env.objc.borrow::<UIViewHostObject>(this).superview;
    let window_class = env.objc.get_known_class("UIWindow", &mut env.mem);
    while window != nil {
        let current_class: Class = msg![env; window class];
        log_dbg!("maybe window {:?} curr class {}", window, env.objc.get_class_name(current_class));
        if env.objc.class_is_subclass_of(current_class, window_class) {
            break;
        }
        window = env.objc.borrow::<UIViewHostObject>(window).superview;
    }
    log_dbg!("view {:?} has window {:?}", this, window);
    window
}

- (id)subviews {
    let views = env.objc.borrow::<UIViewHostObject>(this).subviews.clone();
    for view in &views {
        retain(env, *view);
    }
    let subs = ns_array::from_vec(env, views);
    autorelease(env, subs)
}

- (())didMoveToSuperview {
}

- (())addSubview:(id)view {
    log_dbg!("[(UIView*){:?} addSubview:{:?}] => ()", this, view);

    if view == nil {
        log_dbg!("Tolerating [(UIView*){:?} addSubview:nil]", this);
        return;
    }

    record_view_transition(env, "add-subview", view, format!("destination={this:?}"));

    let mut changed = false;
    if env.objc.borrow::<UIViewHostObject>(view).superview == this {
        () = msg![env; this bringSubviewToFront:view];
    } else {
        changed = prepare_insert(env, view, this);
        let subview_obj = env.objc.borrow_mut::<UIViewHostObject>(view);
        subview_obj.superview = this;
        let subview_layer = subview_obj.layer;
        let this_obj = env.objc.borrow_mut::<UIViewHostObject>(this);
        this_obj.subviews.push(view);
        let this_layer = this_obj.layer;
        () = msg![env; this_layer addSublayer:subview_layer];
    }
    // A drawable can install an overlay while creating its framebuffer.
    // The current pass already walks new children. Do not enqueue a second
    // framebuffer recreation for that insertion alone. Geometry changes and
    // explicit setNeedsLayout requests still schedule a new pass.
    if !env.objc.borrow::<UIViewHostObject>(this).laying_out_drawable {
        () = msg![env; this setNeedsLayout];
    } else if env.options.display_trace {
        log!("Drawable overlay joined current layout {:?}", this);
    }
    () = msg![env; view setNeedsLayout];
    if changed {
        notify_move(env, view);
    }
}

- (())insertSubview:(id)view atIndex:(NSInteger)index {
    assert!(view != nil);
    assert!(index >= 0);
    let changed = prepare_insert(env, view, this);

    let subview_obj = env.objc.borrow_mut::<UIViewHostObject>(view);
    subview_obj.superview = this;
    let subview_layer = subview_obj.layer;

    let &mut UIViewHostObject {
        ref mut subviews,
        layer: this_layer,
        ..
    } = env.objc.borrow_mut(this);

    // The destination may have lost its last child during removal, or a
    // platform-owned view may be absent. Append above the existing children
    // in that case. Resolve layer position relative to the preceding view.
    let index = (index as usize).min(subviews.len());
    subviews.insert(index, view);

    let previous = subviews[..index].last().copied()
        .map(|view| env.objc.borrow::<UIViewHostObject>(view).layer);
    let slot = crate::frameworks::core_animation::ca_layer::view_insertion_slot(
        env, this_layer, previous, index);
    () = msg![env; this_layer insertSublayer:subview_layer atIndex:slot];
    () = msg![env; this setNeedsLayout];
    () = msg![env; view setNeedsLayout];
    if changed {
        notify_move(env, view);
    }
}

- (())insertSubview:(id)view belowSubview:(id)sibling {
    let changed = prepare_insert(env, view, this);

    let subview_obj = env.objc.borrow_mut::<UIViewHostObject>(view);
    subview_obj.superview = this;
    let subview_layer = subview_obj.layer;

    let sibling_layer = env.objc.borrow_mut::<UIViewHostObject>(sibling).layer;

    let &mut UIViewHostObject {
        ref mut subviews,
        layer: this_layer,
        ..
    } = env.objc.borrow_mut(this);

    let idx = subviews.iter().position(|&subview2| subview2 == sibling).unwrap();
    subviews.insert(idx, view);

    () = msg![env; this_layer insertSublayer:subview_layer below:sibling_layer];
    () = msg![env; this setNeedsLayout];
    () = msg![env; view setNeedsLayout];
    if changed {
        notify_move(env, view);
    }
}

- (())insertSubview:(id)view aboveSubview:(id)sibling {
    assert!(view != nil);
    assert!(sibling != nil);

    let changed = prepare_insert(env, view, this);

    let subview_obj = env.objc.borrow_mut::<UIViewHostObject>(view);
    subview_obj.superview = this;
    let subview_layer = subview_obj.layer;

    let &mut UIViewHostObject {
        ref mut subviews,
        layer: this_layer,
        ..
    } = env.objc.borrow_mut(this);

    let sibling_idx = subviews
        .iter()
        .position(|&candidate| candidate == sibling)
        .expect("insertSubview:aboveSubview: sibling is not a child of the receiver");
    let insertion_idx = sibling_idx + 1;
    subviews.insert(insertion_idx, view);

    let previous = subviews[..insertion_idx].last().copied()
        .map(|view| env.objc.borrow::<UIViewHostObject>(view).layer);
    let slot = crate::frameworks::core_animation::ca_layer::view_insertion_slot(
        env, this_layer, previous, insertion_idx);
    () = msg![env; this_layer insertSublayer:subview_layer atIndex:slot];
    () = msg![env; this setNeedsLayout];
    () = msg![env; view setNeedsLayout];
    if changed {
        notify_move(env, view);
    }
}

- (())exchangeSubviewAtIndex:(NSInteger)i withSubviewAtIndex:(NSInteger)j {
    let host = env.objc.borrow::<UIViewHostObject>(this);
    let (i, j) = (i as usize, j as usize);
    if i == j || i >= host.subviews.len() || j >= host.subviews.len() { return; }
    let parent = host.layer;
    let a = env.objc.borrow::<UIViewHostObject>(host.subviews[i]).layer;
    let b = env.objc.borrow::<UIViewHostObject>(host.subviews[j]).layer;
    if crate::frameworks::core_animation::ca_layer::swap_children(env, parent, a, b) {
        env.objc.borrow_mut::<UIViewHostObject>(this).subviews.swap(i, j);
    }
}

- (())bringSubviewToFront:(id)subview {
    if subview == nil {
        // This happens in Touch & Go LITE. It's probably due to the ad classes
        // being replaced with fakes.
        log_dbg!("Tolerating [{:?} bringSubviewToFront:nil]", this);
        return;
    }

    let &mut UIViewHostObject {
        ref mut subviews,
        layer,
        ..
    } = env.objc.borrow_mut(this);

    let Some(idx) = subviews.iter().position(|&subview2| subview2 == subview) else {
        log_dbg!("Warning: Unable to find the subview {:?} in subviews of {:?}", subview, this);
        return;
    };
    let subview2 = subviews.remove(idx);
    assert!(subview2 == subview);
    subviews.push(subview);

    let subview_layer = env.objc.borrow::<UIViewHostObject>(subview).layer;
    () = msg![env; subview_layer removeFromSuperlayer];
    () = msg![env; layer addSublayer:subview_layer];
}

- (())sendSubviewToBack:(id)subview {
    if subview == nil {
        log_dbg!("Tolerating [{:?} sendSubviewToBack:nil]", this);
        return;
    }

    let &mut UIViewHostObject {
        ref mut subviews,
        layer,
        ..
    } = env.objc.borrow_mut(this);

    let Some(idx) = subviews.iter().position(|&subview2| subview2 == subview) else {
        log_dbg!("Warning: Unable to find the subview {:?} in subviews of {:?}", subview, this);
        return;
    };
    let subview2 = subviews.remove(idx);
    assert!(subview2 == subview);
    subviews.insert(0, subview);

    let subview_layer = env.objc.borrow::<UIViewHostObject>(subview).layer;
    () = msg![env; subview_layer removeFromSuperlayer];
    () = msg![env; layer insertSublayer:subview_layer atIndex:0u32];
}

- (())removeFromSuperview {
    record_view_transition(env, "remove-from-superview", this, String::new());
    let &mut UIViewHostObject {
        ref mut superview,
        layer: this_layer,
        ..
    } = env.objc.borrow_mut(this);
    let superview = std::mem::take(superview);
    if superview == nil {
        return;
    }
    env.objc.borrow_mut::<UIViewHostObject>(this).window_appearance = false;
    env.objc.borrow_mut::<UIViewHostObject>(this).launch_quarter_turn = None;
    () = msg![env; this_layer removeFromSuperlayer];

    let UIViewHostObject { ref mut subviews, .. } = env.objc.borrow_mut(superview);
    let idx = subviews.iter().position(|&subview| subview == this).unwrap();
    let subview = subviews.remove(idx);
    assert!(subview == this);
    if env.options.test_move_callbacks && env.framework_state.uikit.ui_view.moving_view != Some(this) {
        notify_move(env, this);
    }
    release(env, this);
}

- (())dealloc {
    let UIViewHostObject {
        layer,
        background_pattern,
        superview,
        subviews,
        view_controller,
        window_appearance: _,
        launch_quarter_turn: _,
        ui_web_view_delegate: _,
        web_view_detectors: _,
        tag: _,
        content_mode: _,
        clears_context_before_drawing: _,
        user_interaction_enabled: _,
        multiple_touch_enabled: _,
        exclusive_touch: _,
        gesture_recognizers,
        needs_layout: _,
        laying_out_drawable: _,
        accessibility_element: _,
        accessibility_traits: _,
        autoresizes_subviews: _,
        autoresizing_mask: _,
    } = std::mem::take(env.objc.borrow_mut(this));

    release(env, background_pattern);
    release(env, layer);
    assert!(view_controller == nil);
    assert!(superview == nil);
    for subview in subviews {
        let child = env.objc.borrow_mut::<UIViewHostObject>(subview);
        child.superview = nil;
        child.window_appearance = false;
        child.launch_quarter_turn = None;
        release(env, subview);
    }
    for recognizer in gesture_recognizers {
        super::ui_gesture_recognizer::set_view(env, recognizer, nil);
        release(env, recognizer);
    }

    let state = &mut env.framework_state.uikit.ui_view.views;
    state.swap_remove(
        state.iter().position(|&v| v == this).unwrap()
    );

    // These view factories bypass NSObject allocation and teardown. Only
    // objects with completed member initialization have registered hooks.
    if env.options.objc_cxx_members {
        crate::objc::destroy_object_members(env, this);
    }
    env.objc.dealloc_object(this, &mut env.mem);
}

- (id)layer {
    env.objc.borrow_mut::<UIViewHostObject>(this).layer
}

- (bool)isHidden {
    let layer = env.objc.borrow::<UIViewHostObject>(this).layer;
    msg![env; layer isHidden]
}
- (())setHidden:(bool)hidden {
    record_view_transition(env, "set-hidden", this, format!("hidden={hidden}"));
    let layer = env.objc.borrow::<UIViewHostObject>(this).layer;
    msg![env; layer setHidden:hidden]
}

- (bool)clipsToBounds {
    let layer = env.objc.borrow::<UIViewHostObject>(this).layer;
    msg![env; layer masksToBounds]
}
- (bool)isClipsToBounds {
    let layer = env.objc.borrow::<UIViewHostObject>(this).layer;
    msg![env; layer masksToBounds]
}
- (())setClipsToBounds:(bool)clips {
    let layer = env.objc.borrow::<UIViewHostObject>(this).layer;
    () = msg![env; layer setMasksToBounds:clips];
}

- (bool)isOpaque {
    let layer = env.objc.borrow::<UIViewHostObject>(this).layer;
    msg![env; layer isOpaque]
}
- (())setOpaque:(bool)opaque {
    let layer = env.objc.borrow::<UIViewHostObject>(this).layer;
    msg![env; layer setOpaque:opaque]
}

- (CGFloat)alpha {
    let layer = env.objc.borrow::<UIViewHostObject>(this).layer;
    msg![env; layer opacity]
}
- (())setAlpha:(CGFloat)alpha {
    record_view_transition(env, "set-alpha", this, format!("alpha={alpha}"));
    let layer = env.objc.borrow::<UIViewHostObject>(this).layer;
    msg![env; layer setOpacity:alpha]
}

- (id)backgroundColor {
    let pattern = env.objc.borrow::<UIViewHostObject>(this).background_pattern;
    if pattern != nil { return pattern; }
    let layer = env.objc.borrow::<UIViewHostObject>(this).layer;
    let cg_color: CGColorRef = msg![env; layer backgroundColor];
    msg_class![env; UIColor colorWithCGColor:cg_color]
}
- (())setBackgroundColor:(id)color { // UIColor*
    let pattern = if super::ui_color::pattern_image(env, color) != nil {
        retain(env, color)
    } else { nil };
    let host = env.objc.borrow_mut::<UIViewHostObject>(this);
    let old = std::mem::replace(&mut host.background_pattern, pattern);
    let layer = host.layer;
    let cg: CGColorRef = if pattern == nil { msg![env; color CGColor] } else { nil };
    () = msg![env; layer setBackgroundColor:cg];
    if old != nil || pattern != nil {
        () = msg![env; layer setNeedsDisplay];
        release(env, old);
    }
}

- (())setNeedsDisplay {
    // UIView has a method called drawRect: that subclasses override if they
    // need custom drawing. touchHLE's UIView (a CALayerDelegate) provides
    // an implementation of drawLayer:inContext: that calls drawRect:.
    // This maintains a clean separation of UIView and CALayer.
    //
    // To avoid wasting space and time on unnecessary bitmaps and drawing,
    // let's optimize here by only marking the layer as needing display if
    // the UIView's subclass overrides drawRect: or drawLayer:inContext:.
    if has_custom_drawing(env, this) {
        let layer = env.objc.borrow::<UIViewHostObject>(this).layer;
        msg![env; layer setNeedsDisplay]
    }
}

- (())setNeedsDisplayInRect:(CGRect)_rect {
    // CALayer currently tracks whole-layer dirtiness. Invalidating a superset
    // is semantically safe: it preserves UIKit's redraw scheduling without
    // pretending that the requested rectangle was ignored.
    () = msg![env; this setNeedsDisplay];
}

- (CGRect)bounds {
    let layer = env.objc.borrow::<UIViewHostObject>(this).layer;
    msg![env; layer bounds]
}
- (())setBounds:(CGRect)bounds {
    let layer = env.objc.borrow::<UIViewHostObject>(this).layer;
    let old: CGRect = msg![env; layer bounds];
    () = msg![env; layer setBounds:bounds];
    if old.size != bounds.size {
        if env.options.resize_flexible_views {
            resize_children(env, this, old.size, bounds.size);
        }
        () = msg![env; this setNeedsLayout];
        if env.objc.borrow::<UIViewHostObject>(this).background_pattern != nil {
            () = msg![env; layer setNeedsDisplay];
        }
    }
}
- (CGPoint)center {
    // FIXME: what happens if [layer anchorPoint] isn't (0.5, 0.5)?
    let layer = env.objc.borrow::<UIViewHostObject>(this).layer;
    msg![env; layer position]
}
- (())setCenter:(CGPoint)center {
    let layer = env.objc.borrow::<UIViewHostObject>(this).layer;
    msg![env; layer setPosition:center]
}
- (CGRect)frame {
    let layer = env.objc.borrow::<UIViewHostObject>(this).layer;
    msg![env; layer frame]
}
- (())setFrame:(CGRect)frame {
    let layer = env.objc.borrow::<UIViewHostObject>(this).layer;
    let old: CGRect = msg![env; layer frame];
    let old_bounds: Option<CGRect> = if env.options.resize_flexible_views {
        Some(msg![env; layer bounds])
    } else { None };
    () = msg![env; layer setFrame:frame];
    if let Some(before) = old_bounds {
        let after: CGRect = msg![env; layer bounds];
        resize_children(env, this, before.size, after.size);
    }
    if old.size != frame.size {
        () = msg![env; this setNeedsLayout];
        if env.objc.borrow::<UIViewHostObject>(this).background_pattern != nil {
            () = msg![env; layer setNeedsDisplay];
        }
    }
}
- (CGAffineTransform)transform {
    let layer = env.objc.borrow::<UIViewHostObject>(this).layer;
    msg![env; layer affineTransform]
}
- (())setTransform:(CGAffineTransform)transform {
    env.objc.borrow_mut::<UIViewHostObject>(this).launch_quarter_turn = None;
    let layer = env.objc.borrow::<UIViewHostObject>(this).layer;
    msg![env; layer setAffineTransform:transform]
}

- (())setContentMode:(NSInteger)content_mode { // should be UIViewContentMode
    assert!((0..=13).contains(&content_mode), "invalid UIViewContentMode {content_mode}");
    if env.bundle.bundle_identifier_optional() == Some("com.majesticsoftware.blot") {
        let frame: CGRect = msg![env; this frame];
        let bounds: CGRect = msg![env; this bounds];
        log!(
            "Blot display diagnostic: UIView {:?} setContentMode:{} frame={frame:?} bounds={bounds:?}",
            this,
            content_mode,
        );
    }
    env.objc.borrow_mut::<UIViewHostObject>(this).content_mode = content_mode;
}

- (bool)clearsContextBeforeDrawing {
    env.objc.borrow::<UIViewHostObject>(this).clears_context_before_drawing
}
- (())setClearsContextBeforeDrawing:(bool)v {
    env.objc.borrow_mut::<UIViewHostObject>(this).clears_context_before_drawing = v;
}

// Drawing stuff that views should override
- (())drawRect:(CGRect)_rect {
    // default implementation does nothing
}

// CALayerDelegate implementation
- (())drawLayer:(id)layer // CALayer*
      inContext:(CGContextRef)context {
    let mut bounds: CGRect = msg![env; layer bounds];
    bounds.origin = CGPoint { x: 0.0, y: 0.0 }; // FIXME: not tested
    if env.objc.borrow::<UIViewHostObject>(this).clears_context_before_drawing {
        CGContextClearRect(env, context, bounds);
    }
    UIGraphicsPushContext(env, context);
    let pattern = env.objc.borrow::<UIViewHostObject>(this).background_pattern;
    if pattern != nil {
        let tile = super::ui_color::pattern_image(env, pattern);
        () = msg![env; tile drawAsPatternInRect:bounds];
    }
    // A nested view draw temporarily owns a different backing store.
    let previous = env.framework_state.uikit.ui_graphics.view_context.replace(context);
    () = msg![env; this drawRect:bounds];
    env.framework_state.uikit.ui_graphics.view_context = previous;
    UIGraphicsPopContext(env);
}

// Event handling

- (bool)pointInside:(CGPoint)point
          withEvent:(id)_event { // UIEvent* (possibly nil)
    let layer = env.objc.borrow::<UIViewHostObject>(this).layer;
    msg![env; layer containsPoint:point]
}

- (id)hitTest:(CGPoint)point
    withEvent:(id)event { // UIEvent* (possibly nil)
    log_implode_hit_test(env, "enter", this, point, nil);
    if !msg![env; this pointInside:point withEvent:event] {
        log_implode_hit_test(env, "outside", this, point, nil);
        return nil;
    }
    // TODO: avoid copy somehow?
    let subviews = env.objc.borrow::<UIViewHostObject>(this).subviews.clone();
    for subview in subviews.into_iter().rev() { // later views are on top
        let hidden: bool = msg![env; subview isHidden];
        let alpha: CGFloat = msg![env; subview alpha];
        let interactible: bool = msg![env; subview isUserInteractionEnabled];
        if hidden || alpha < 0.01 || !interactible {
           continue;
        }
        let point: CGPoint = msg![env; subview convertPoint:point fromView:this];
        let subview: id = msg![env; subview hitTest:point withEvent:event];
        if subview != nil {
            log_implode_hit_test(env, "descendant", this, point, subview);
            return subview;
        }
    }
    log_implode_hit_test(env, "self", this, point, this);
    this
}

// Ending a view-editing session

- (bool)endEditing:(bool)force {
    assert!(force);
    let responder: id = env.framework_state.uikit.ui_responder.first_responder;
    let class = msg![env; responder class];
    let ui_text_field_class = env.objc.get_known_class("UITextField", &mut env.mem);
    if responder != nil && env.objc.class_is_subclass_of(class, ui_text_field_class) {
        // we need to check if text field is in the current view hierarchy
        let mut to_find = responder;
        while to_find != nil {
            if to_find == this {
                return msg![env; responder resignFirstResponder];
            }
            to_find = msg![env; to_find superview];
        }
    }
    false
}

// UIResponder implementation
// From the Apple UIView docs regarding [UIResponder nextResponder]:
// "UIView implements this method and returns the UIViewController object that
//  manages it (if it has one) or its superview (if it doesnÃ¢â‚¬â„¢t)."
- (id)nextResponder {
    let host_object = env.objc.borrow::<UIViewHostObject>(this);
    if host_object.view_controller != nil {
        host_object.view_controller
    } else {
        host_object.superview
    }
}

// Co-ordinate space conversion

- (CGPoint)convertPoint:(CGPoint)point
               fromView:(id)other { // UIView*
    let this_layer = env.objc.borrow::<UIViewHostObject>(this).layer;
    let other_layer = if other == nil {
        nil
    } else {
        env.objc.borrow::<UIViewHostObject>(other).layer
    };
    msg![env; this_layer convertPoint:point fromLayer:other_layer]
}
- (CGPoint)convertPoint:(CGPoint)point
                 toView:(id)other { // UIView*
    let this_layer = env.objc.borrow::<UIViewHostObject>(this).layer;
    let other_layer = if other == nil {
        nil
    } else {
        env.objc.borrow::<UIViewHostObject>(other).layer
    };
    msg![env; this_layer convertPoint:point toLayer:other_layer]
}
- (CGRect)convertRect:(CGRect)rect
             fromView:(id)other { // UIView*
    let this_layer = env.objc.borrow::<UIViewHostObject>(this).layer;
    let other_layer = if other == nil {
        nil
    } else {
        env.objc.borrow::<UIViewHostObject>(other).layer
    };
    msg![env; this_layer convertRect:rect fromLayer:other_layer]
}
- (CGRect)convertRect:(CGRect)rect
               toView:(id)other { // UIView*
    let this_layer = env.objc.borrow::<UIViewHostObject>(this).layer;
    let other_layer = if other == nil {
        nil
    } else {
        env.objc.borrow::<UIViewHostObject>(other).layer
    };
    msg![env; this_layer convertRect:rect toLayer:other_layer]
}

- (())setAutoresizingMask:(NSUInteger)mask {
    env.objc.borrow_mut::<UIViewHostObject>(this).autoresizing_mask = mask & 63;
}
- (())setAutoresizesSubviews:(bool)enabled {
    env.objc.borrow_mut::<UIViewHostObject>(this).autoresizes_subviews = enabled;
}

- (CGSize)sizeThatFits:(CGSize)size {
    // default implementation, subclasses can override
    size
}
- (())sizeToFit {
    let current_frame: CGRect = msg![env; this frame];
    let current_bounds: CGRect = msg![env; this bounds];
    let size_that_fits: CGSize = msg![env; this sizeThatFits:(current_bounds.size)];

    let new_frame = CGRect {
        origin: current_frame.origin,
        size: size_that_fits,
    };

    () = msg![env; this setFrame:new_frame];
}

- (())setContentScaleFactor:(CGFloat)factor {
    let layer: id = msg![env; this layer];
    let factor = if factor == 0.0 {
        let screen: id = msg_class![env; UIScreen mainScreen];
        msg![env; screen scale]
    } else {
        factor
    };
    let old: CGFloat = msg![env; layer contentsScale];
    if old != factor {
        () = msg![env; layer setContentsScale:factor];
        () = msg![env; this setNeedsLayout];
        () = msg![env; this setNeedsDisplay];
    }
}
- (CGFloat)contentScaleFactor {
    let layer: id = msg![env; this layer];
    msg![env; layer contentsScale]
}

@end

@implementation _touchHLE_UIView_BlockGroup: NSObject

+ (id)alloc {
    env.objc.alloc_object(this, Box::<AnimationGroup>::default(), &mut env.mem)
}

- (())animationDidStop:(id)_animation finished:(bool)finished {
    finish_group(env, this, finished);
}

- (())dealloc {
    if let Some(copy) = env.objc.borrow_mut::<AnimationGroup>(this).completion.take() {
        env.framework_state.uikit.ui_view.completions.push_back((copy, false));
    }
    env.objc.dealloc_object(this, &mut env.mem)
}

@end

@implementation _touchHLE_UIView_AnimationDelegate: NSObject

+ (id)alloc {
    let host_object = Box::<UIViewAnimationDelegateHostObject>::default();
    env.objc.alloc_object(this, host_object, &mut env.mem)
}

- (())setAnimationId:(id)animation_id { // NSString*
    retain(env, animation_id);
    env.objc.borrow_mut::<UIViewAnimationDelegateHostObject>(this).animation_id = animation_id;
}

- (())setContext:(ConstVoidPtr)context {
    env.objc.borrow_mut::<UIViewAnimationDelegateHostObject>(this).context = context;
}

- (())setDelegate:(id)delegate {
    retain(env, delegate);
    env.objc.borrow_mut::<UIViewAnimationDelegateHostObject>(this).delegate = delegate;
}

- (())setWillStartSelector:(SEL)selector {
    env.objc.borrow_mut::<UIViewAnimationDelegateHostObject>(this).will_start_selector = Some(selector);
}

- (())setDidStopSelector:(SEL)selector {
    env.objc.borrow_mut::<UIViewAnimationDelegateHostObject>(this).did_stop_selector = Some(selector);
}

- (())setTotalAnimationCount:(NSUInteger)count {
    env.objc.borrow_mut::<UIViewAnimationDelegateHostObject>(this).total_animation_count = count;
}

- (())dealloc {
    let UIViewAnimationDelegateHostObject {
        animation_id,
        delegate,
        ..
    } = *env.objc.borrow::<UIViewAnimationDelegateHostObject>(this);
    release(env, animation_id);
    release(env, delegate);
    env.objc.dealloc_object(this, &mut env.mem)
}

// CAAnimationDelegate protocol implementation
- (())_touchHLE_emptyStop:(id)_unused {
    () = msg![env; this animationDidStop:nil finished:true];
}

- (())animationDidStart:(id)animation { // CAAnimation*
    let UIViewAnimationDelegateHostObject {
        started_animation_count,
        delegate,
        will_start_selector,
        context,
        animation_id,
        ..
    } = *env.objc.borrow::<UIViewAnimationDelegateHostObject>(this);
    let new_started_animation_count = started_animation_count + 1;
    log_dbg!("[(_touchHLE_UIView_AnimationDelegate*){:?} animationDidStart:{:?}] started_animation_count {} -> {}", this, animation, started_animation_count, new_started_animation_count);
    if started_animation_count == 0 && delegate != nil && will_start_selector.is_some() {
        let will_start_selector = will_start_selector.unwrap();
        log_dbg!("Notifying delegate {:?} {:?} {} with args {:?}, {:?}", delegate, will_start_selector, will_start_selector.as_str(&env.mem), animation_id, context);
        () = msg_send(env, (delegate, will_start_selector, animation_id, context));
    }
    env.objc.borrow_mut::<UIViewAnimationDelegateHostObject>(this).started_animation_count = new_started_animation_count;
}

- (())animationDidStop:(id)animation // CAAnimation*
              finished:(bool)finished {
    assert!(finished);
    let host_object = env.objc.borrow_mut::<UIViewAnimationDelegateHostObject>(this);
    let finished_animation_count = host_object.finished_animation_count;
    let new_finished_animation_count = finished_animation_count + finished as u32;
    log_dbg!("[(_touchHLE_UIView_AnimationDelegate*){:?} animationDidStop:{:?} finished:{}] finished_animation_count {} -> {}", this, animation, finished, finished_animation_count, new_finished_animation_count);
    env.objc.borrow_mut::<UIViewAnimationDelegateHostObject>(this).finished_animation_count = new_finished_animation_count;
    let UIViewAnimationDelegateHostObject {
        total_animation_count,
        finished_animation_count,
        delegate,
        did_stop_selector,
        context,
        animation_id,
        ..
    } = *env.objc.borrow::<UIViewAnimationDelegateHostObject>(this);
    if finished_animation_count == total_animation_count && delegate != nil && did_stop_selector.is_some() {
        #[cfg(windows)]
        if crate::phase1::probe("audioFlow") { log!("transition29 finished delegate={delegate:?}"); }
        let did_stop_selector = did_stop_selector.unwrap();
        let finished: id = msg_class![env; NSNumber numberWithBool:finished];
        log_dbg!("Notifying delegate {:?} {:?} {} with args {:?}, {:?}, {:?}", delegate, did_stop_selector, did_stop_selector.as_str(&env.mem), animation_id, finished, context);
        () = msg_send(env, (delegate, did_stop_selector, animation_id, finished, context));
    }
}

@end

};

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn phase26_unpaired_commit_does_not_consume_another_transaction() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let stack = env.mem.alloc(0x10000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        assert!(!env.options.test_unpaired_view_commit);
        // The unmatched commit must be safe under default settings.
        () = msg_class![env; UIView commitAnimations];
        assert!(ca_transaction::ThreadLocalState::get_current_transaction(env).is_none());
        () = msg_class![env; CATransaction begin];
        () = msg_class![env; UIView commitAnimations];
        assert!(ca_transaction::ThreadLocalState::get_current_transaction(env).is_some());
        let ctx = ConstVoidPtr::null();
        () = msg_class![env; UIView beginAnimations:nil context:ctx];
        () = msg_class![env; UIView beginAnimations:nil context:ctx];
        () = msg_class![env; UIView commitAnimations];
        assert_eq!(env.framework_state.uikit.ui_view.animation_block_count, 1);
        () = msg_class![env; UIView commitAnimations];
        assert_eq!(env.framework_state.uikit.ui_view.animation_block_count, 0);
        assert!(ca_transaction::ThreadLocalState::get_current_transaction(env).is_some());
        () = msg_class![env; CATransaction commit];
        assert!(ca_transaction::ThreadLocalState::get_current_transaction(env).is_none());
        release(env, pool);
        env.mem.free(stack);
    }

    #[test]
    fn phase26b_animation_delegate_replacement_and_empty_commit_balance() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let stack = env.mem.alloc(0x10000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let a: id = msg_class![env; NSObject new];
        let b: id = msg_class![env; NSObject new];
        let ctx = ConstVoidPtr::null();
        for _ in 0..10 {
            () = msg_class![env; UIView beginAnimations:nil context:ctx];
            () = msg_class![env; UIView setAnimationDelegate:a];
            () = msg_class![env; UIView setAnimationDelegate:b];
            () = msg_class![env; UIView commitAnimations];
        }
        release(env, pool);
        let counts = (env.objc.get_refcount(a).get(), env.objc.get_refcount(b).get());
        assert_eq!(counts, (1, 1));
        release(env, a);
        release(env, b);
        env.mem.free(stack);
    }

    #[test]
    fn phase28_initial_drawing_only_for_drawing_views() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let stack = env.mem.alloc(0x10000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let plain: id = msg_class![env; UIView new];
        let custom: id = msg_class![env; UIPageControl new];
        for (view, expected) in [(plain, false), (custom, true)] {
            let layer: id = msg![env; view layer];
            let dirty: bool = msg![env; layer needsDisplay];
            assert_eq!(dirty, expected);
            release(env, view);
        }
        release(env, pool);
        env.mem.free(stack);
    }

    #[test]
    fn phase24_view_scale_updates_its_own_backing_layer() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let stack = env.mem.alloc(0x10000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let view: id = msg_class![env; UIView new];
        let other: id = msg_class![env; UIView new];
        let layer: id = msg![env; view layer];
        let bounds: CGRect = msg![env; view bounds];
        for scale in [2.0f32, 2.0, 1.5, 1.0] {
            () = msg![env; view setContentScaleFactor:scale];
            let actual: CGFloat = msg![env; view contentScaleFactor];
            let backing: CGFloat = msg![env; layer contentsScale];
            let unchanged: CGFloat = msg![env; other contentScaleFactor];
            let after: CGRect = msg![env; view bounds];
            assert_eq!((actual, backing, unchanged, after), (scale, scale, 1.0, bounds));
        }
        for obj in [view, other, pool] {
            release(env, obj);
        }
        env.mem.free(stack);
    }


    #[test]
    fn phase26e_resize_mask_defaults_on_and_respects_disabled_and_fixed_layouts() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        assert!(env.options.resize_flexible_views);
        env.options.resize_flexible_views = false;
        let stack = env.mem.alloc(0x10000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let rect = |x, y, width, height| CGRect {
            origin: CGPoint { x, y }, size: CGSize { width, height },
        };
        let root: id = msg_class![env; UIView new];
        let child: id = msg_class![env; UIView new];
        let button: id = msg_class![env; UIView new];
        let portrait = rect(0., 0., 320., 480.);
        let landscape = rect(0., 0., 480., 320.);
        () = msg![env; root setFrame:portrait];
        () = msg![env; child setFrame:(rect(0., 44., 320., 436.))];
        () = msg![env; button setFrame:(rect(260., 10., 50., 32.))];
        () = msg![env; child addSubview:button];
        () = msg![env; root addSubview:child];
        () = msg![env; child setAutoresizingMask:18u32];
        () = msg![env; button setAutoresizingMask:1u32];
        () = msg![env; root setBounds:landscape];
        let off: CGRect = msg![env; child frame];
        assert_eq!(off, rect(0., 44., 320., 436.));
        () = msg![env; root setBounds:portrait];
        assert_eq!(env.options.parse_argument("--resize-flexible-views"), Ok(true));
        () = msg![env; root setBounds:landscape];
        let grown: CGRect = msg![env; child frame];
        assert_eq!(grown, rect(0., 44., 480., 276.));
        let moved: CGRect = msg![env; button frame];
        assert_eq!(moved, rect(420., 10., 50., 32.));
        () = msg![env; root setBounds:(rect(5., 6., 480., 320.))];
        let same: CGRect = msg![env; child frame];
        assert_eq!(same, grown);
        () = msg![env; root setAutoresizesSubviews:false];
        () = msg![env; root setFrame:portrait];
        let frozen: CGRect = msg![env; child frame];
        assert_eq!(frozen, grown);
        release(env, button);
        release(env, child);
        release(env, root);
        release(env, pool);
    }
    #[test]
    fn phase28_factory_button_second_init_reuses_view_and_weak_slot() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let stack = env.mem.alloc(0x10000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
        for _ in 0..16 {
            let pool: id = msg_class![env; NSAutoreleasePool new];
            let button: id = msg_class![env; UIButton buttonWithType:0i32];
            let original: id = msg![env; button layer];
            let title: id = msg![env; button titleLabel];
            let frame = CGRect { origin: CGPoint { x: 3., y: 4. }, size: CGSize { width: 74., height: 30. } };
            let again: id = msg![env; button initWithFrame:frame];
            let current: id = msg![env; button layer];
            let label: id = msg![env; button titleLabel];
            let actual: CGRect = msg![env; button frame];
            assert_eq!(again,button);
            assert_eq!(current,original);
            assert_eq!(label,title);
            assert_eq!(actual,frame);
            assert_eq!(env.framework_state.uikit.ui_view.views.iter().filter(|&&v|v==button).count(),1);
            release(env,pool);
            assert!(env.objc.get_host_object(button).is_none());
            assert!(!env.framework_state.uikit.ui_view.views.contains(&button));
        }
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = 0;
        env.mem.free(stack);
    }

    #[test]
    fn phase28_teardown_button_releases_layer_and_preserves_external_child() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let stack = env.mem.alloc(0x10000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
        let before = env.framework_state.uikit.ui_view.views.len();
        for _ in 0..16 {
            let pool: id = msg_class![env; NSAutoreleasePool new];
            let button: id = msg_class![env; UIButton new];
            let layer: id = msg![env; button layer];
            let label: id = msg![env; button titleLabel];
            let image: id = msg![env; button imageView];
            retain(env, label);
            release(env,button);
            release(env,pool);
            assert!(env.objc.get_host_object(layer).is_none(), "button backing layer survived");
            assert!(env.objc.get_host_object(image).is_none(), "unowned image view survived");
            let parent: id = msg![env; label superview];
            assert_eq!(parent, nil);
            assert_eq!(env.objc.refcount_for_diagnostics(label),Some(1));
            release(env,label);
            assert_eq!(env.framework_state.uikit.ui_view.views.len(),before);
        }
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = 0;
        env.mem.free(stack);
    }

    #[test]
    fn phase28_controls_drain_nested_view_trees_after_use() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let stack = env.mem.alloc(0x10000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
        let before = env.framework_state.uikit.ui_view.views.len();
        let mut retained = Vec::new();
        for _ in 0..8 {
            let pool: id = msg_class![env; NSAutoreleasePool new];
            let cell: id = msg_class![env; UITableViewCell alloc];
            let cell: id = msg![env; cell initWithStyle:0i32 reuseIdentifier:nil];
            for (name, view) in [
                ("cell",cell),
                ("field",msg_class![env; UITextField new]),
                ("text",msg_class![env; UITextView new]),
                ("switch",msg_class![env; UISwitch new]),
                ("slider",msg_class![env; UISlider new]),
                ("toolbar",msg_class![env; UIToolbar new]),
                ("alert",msg_class![env; UIAlertView new]),
            ] {
                let child: id = msg_class![env; UIView new];
                () = msg![env; view addSubview:child];
                let layer: id = msg![env; view layer];
                release(env,view);
                if env.objc.get_host_object(layer).is_some()
                    || env.objc.refcount_for_diagnostics(child) != Some(1) {
                    retained.push(name);
                } else {
                    let parent: id = msg![env; child superview];
                    assert_eq!(parent,nil);
                }
                release(env,child);
            }
            release(env,pool);
            assert!(retained.is_empty(), "retained view trees: {retained:?}");
            assert_eq!(env.framework_state.uikit.ui_view.views.len(),before);
        }
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = 0;
        env.mem.free(stack);
    }

    #[test]
    fn phase28_recorder_sees_inherited_button_state_without_retaining_it() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let stack = env.mem.alloc(0x10000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let root: id = msg_class![env; UIView new];
        let button: id = msg_class![env; UIButton new];
        () = msg![env; root addSubview:button];
        let layer: id = msg![env; button layer];
        let rc = env.objc.refcount_for_diagnostics(button);
        let state = diagnostic_state(&env.objc,button).unwrap();
        assert_eq!(state.layer,layer);
        assert_eq!(state.superview,root);
        assert!(state.interactive);
        assert_eq!(env.objc.refcount_for_diagnostics(button),rc);
        assert!(diagnostic_state(&env.objc,layer).is_none());
        release(env,button);
        release(env,root);
        release(env,pool);
        assert!(diagnostic_state(&env.objc,button).is_none());
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = 0;
        env.mem.free(stack);
    }

    #[test]
    fn phase7_find_nested_controls_and_forget_detached_subtrees() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let stack = env.mem.alloc(0x10000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let root: id = msg_class![env; UIView new];
        let group: id = msg_class![env; UIView new];
        let leaf: id = msg_class![env; UIView new];
        () = msg![env; group addSubview:leaf];
        () = msg![env; root addSubview:group];
        () = msg![env; group setTag:10i32];
        () = msg![env; leaf setTag:21i32];
        let here: id = msg![env; root viewWithTag:0i32];
        let direct: id = msg![env; root viewWithTag:10i32];
        let nested: id = msg![env; root viewWithTag:21i32];
        assert_eq!((here, direct, nested), (root, group, leaf));
        () = msg![env; group removeFromSuperview];
        let missing: id = msg![env; root viewWithTag:21i32];
        assert_eq!(missing, nil);
        let child: id = msg![env; group viewWithTag:21i32];
        assert_eq!(child, leaf);
        for obj in [leaf, group, root, pool] {
            release(env, obj);
        }
    }

    #[test]
    fn development_255_legacy_view_transition_selector_is_exposed() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let stack = env.mem.alloc(0x1000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x1000;
        () = msg_class![env; UIView setAnimationTransition:UIViewAnimationTransitionNone forView:nil cache:false];
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = 0;
        env.mem.free(stack);
    }

    #[test]
    fn detached_view_converts_points_and_rects_to_and_from_window_coordinates() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let stack = env.mem.alloc(0x1000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x1000;
        let parent_frame = CGRect {
            origin: CGPoint { x: 10.0, y: 20.0 },
            size: CGSize {
                width: 100.0,
                height: 100.0,
            },
        };
        let child_frame = CGRect {
            origin: CGPoint { x: 3.0, y: 4.0 },
            size: CGSize {
                width: 40.0,
                height: 40.0,
            },
        };
        let parent: id = msg_class![env; UIView alloc];
        let parent: id = msg![env; parent initWithFrame:parent_frame];
        let child: id = msg_class![env; UIView alloc];
        let child: id = msg![env; child initWithFrame:child_frame];
        () = msg![env; parent addSubview:child];

        let child_window: id = msg![env; child window];
        assert_eq!(child_window, nil);
        let local_point = CGPoint { x: 1.0, y: 2.0 };
        let window_point: CGPoint = msg![env; child convertPoint:local_point toView:nil];
        assert_eq!(window_point, CGPoint { x: 14.0, y: 26.0 });
        let point_round_trip: CGPoint = msg![env; child convertPoint:window_point fromView:nil];
        assert_eq!(point_round_trip, local_point);

        let local_rect = CGRect {
            origin: local_point,
            size: CGSize {
                width: 5.0,
                height: 6.0,
            },
        };
        let window_rect: CGRect = msg![env; child convertRect:local_rect toView:nil];
        assert_eq!(window_rect.origin, window_point);
        assert_eq!(window_rect.size, local_rect.size);
        let rect_round_trip: CGRect = msg![env; child convertRect:window_rect fromView:nil];
        assert_eq!(rect_round_trip, local_rect);

        release(env, child);
        release(env, parent);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = 0;
        env.mem.free(stack);
    }
}

#[test]
fn phase26e_resize_flexible_axes_and_anchors() {
    assert_eq!(resize_axis(10., 80., 100., 140., 5), (30., 80.));
    assert_eq!(resize_axis(20., 40., 100., 150., 7), (30., 60.));
    assert_eq!(resize_axis(0., 5., 10., 0., 2), (0., 0.));
    assert_eq!(resize_axis(0., 100., 100., 140., 5), (20., 100.));
    assert_eq!(resize_axis(3., 10., 100., 300., 4), (3., 10.));
}

#[test]
fn phase28_accessibility_identity_does_not_disable_touches() {
    let env = &mut crate::Environment::new_fake_for_test_with_thread();
    let stack = env.mem.alloc(0x10000);
    env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
    let pool: id = msg_class![env; NSAutoreleasePool new];
    let a: id = msg_class![env; UIView new];
    let b: id = msg_class![env; UIView new];
    () = msg![env; a setUserInteractionEnabled:true];
    let mask = 0x100002000u64;
    () = msg![env; a setAccessibilityTraits:mask];
    let traits: u64 = msg![env; a accessibilityTraits];
    let untouched: u64 = msg![env; b accessibilityTraits];
    assert_eq!((traits, untouched), (mask, 0));
    for value in [true, false] {
        () = msg![env; a setIsAccessibilityElement:value];
        let read: bool = msg![env; a isAccessibilityElement];
        let other: bool = msg![env; b isAccessibilityElement];
        let interactive: bool = msg![env; a isUserInteractionEnabled];
        assert_eq!((read, other, interactive), (value, false, true));
    }
    release(env, a);
    release(env, b);
    release(env, pool);
    env.mem.free(stack);
}


pub const ACCESSIBILITY_CONSTANTS: crate::dyld::ConstantExports = &[
    ("_UIAccessibilityTraitAllowsDirectInteraction", crate::dyld::HostConstant::Custom(
        |env| env.mem.alloc_and_write(1u64 << 13).cast().cast_const()
    )),
];

#[cfg(test)]
thread_local! {
    static MOVES: std::cell::RefCell<Vec<id>> = const { std::cell::RefCell::new(Vec::new()) };
}

#[cfg(test)]
pub const MOVE_TEST_CLASSES: ClassExports = objc_classes! {
(env, this, _cmd);
@implementation Phase28MoveView: UIView
- (())didMoveToSuperview {
    use crate::objc::msg_super;
    () = msg_super![env; this didMoveToSuperview];
    let parent:id = msg![env; this superview];
    MOVES.with(|calls| calls.borrow_mut().push(parent));
    let tag:NSInteger = msg![env; this tag];
    if parent != nil && tag == 77 {
        () = msg![env; this removeFromSuperview];
    }
}
@end
};

#[test]
fn phase28_view_move_notifies_once_after_each_change_and_handles_removal() {
    let env=&mut Environment::new_fake_for_test_with_thread();
    let stack=env.mem.alloc(0x10000);
    env.cpu.regs_mut()[crate::cpu::Cpu::SP]=stack.to_bits()+0x10000;
    let pool:id=msg_class![env;NSAutoreleasePool new];
    let a:id=msg_class![env;UIView new];
    let b:id=msg_class![env;UIView new];
    let other:id=msg_class![env;UIView new];
    let view:id=msg_class![env;Phase28MoveView new];
    MOVES.with(|calls|calls.borrow_mut().clear());
    assert!(env.options.test_move_callbacks);
    ()=msg![env;a addSubview:view];
    ()=msg![env;view removeFromSuperview];
    MOVES.with(|calls|assert_eq!(calls.take(), [a, nil]));
    ()=msg![env;a addSubview:other];
    ()=msg![env;a addSubview:view];
    ()=msg![env;a addSubview:view];
    ()=msg![env;a insertSubview:view belowSubview:other];
    ()=msg![env;b insertSubview:view atIndex:0i32];
    ()=msg![env;a insertSubview:view aboveSubview:other];
    ()=msg![env;view removeFromSuperview];
    ()=msg![env;view removeFromSuperview];
    ()=msg![env;view setTag:77i32];
    ()=msg![env;b addSubview:view];
    MOVES.with(|calls|assert_eq!(*calls.borrow(),[a,b,a,nil,b,nil]));
    release(env,view);
    assert!(env.objc.get_host_object(view).is_none());
    release(env,other);
    release(env,a);
    release(env,b);
    release(env,pool);
    env.cpu.regs_mut()[crate::cpu::Cpu::SP]=0;
    env.mem.free(stack);
}


#[test]
fn phase33_mixed_layers_hit_front_view() {
    let env = &mut Environment::new_fake_for_test_with_thread();
    let stack = env.mem.alloc(0x10000);
    env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
    let pool: id = msg_class![env; NSAutoreleasePool new];
    let parent: id = msg_class![env; UIView new];
    let back: id = msg_class![env; UIView new];
    let front: id = msg_class![env; UIView new];
    for v in [parent, back, front] {
        let frame = CGRect { origin: CGPoint { x: 0., y: 0. }, size: CGSize { width: 80., height: 80. } };
        () = msg![env; v setFrame:frame];
    }
    let root: id = msg![env; parent layer];
    let decoration: id = msg_class![env; CALayer new];
    () = msg![env; root addSublayer:decoration];
    () = msg![env; parent addSubview:back];
    let point = CGPoint { x: 20., y: 20. };
    for above in [true, false] {
        if above {
            () = msg![env; parent insertSubview:front aboveSubview:back];
        } else {
            () = msg![env; parent insertSubview:front atIndex:1i32];
        }
        let hit: id = msg![env; parent hitTest:point withEvent:nil];
        assert_eq!(hit, front);
        let visible: id = msg![env; root sublayers];
        let last: id = msg![env; visible lastObject];
        let target: id = msg![env; hit layer];
        assert_eq!(last, target);
    }
    for v in [decoration, back, front, parent, pool] { release(env, v); }
    env.cpu.regs_mut()[crate::cpu::Cpu::SP] = 0;
    env.mem.free(stack);
}

#[test]
fn phase263_insert_above_missing_child_and_reorder() {
    let env = &mut Environment::new_fake_for_test_with_thread();
    let stack = env.mem.alloc(0x10000);
    env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
    let pool: id = msg_class![env; NSAutoreleasePool new];
    let parent: id = msg_class![env; UIView new];
    let child: id = msg_class![env; UIView new];
    let other: id = msg_class![env; UIView new];
    () = msg![env; parent insertSubview:child atIndex:1i32];
    () = msg![env; parent insertSubview:child atIndex:1i32];
    () = msg![env; parent insertSubview:other atIndex:0i32];
    assert_eq!(env.objc.borrow::<UIViewHostObject>(parent).subviews, [other, child]);
    let layer: id = msg![env; child layer];
    let actual: id = msg![env; layer superlayer];
    let expected: id = msg![env; parent layer];
    assert_eq!(actual, expected);
    () = msg![env; parent exchangeSubviewAtIndex:0i32 withSubviewAtIndex:1i32];
    assert_eq!(env.objc.borrow::<UIViewHostObject>(parent).subviews, [child, other]);
    let layers: id = msg![env; expected sublayers];
    let first: id = msg![env; layers objectAtIndex:0u32];
    assert_eq!(first, layer);
    let owner: id = msg![env; child superview];
    assert_eq!(owner, parent);
    release(env, other);
    release(env, child);
    release(env, parent);
    release(env, pool);
    env.cpu.regs_mut()[crate::cpu::Cpu::SP] = 0;
    env.mem.free(stack);
}

#[test]
fn phase32_drawable_overlay_preserves_explicit_invalidation() {
    let env = &mut Environment::new_fake_for_test_with_thread();
    let stack = env.mem.alloc(0x10000);
    env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
    let pool: id = msg_class![env; NSAutoreleasePool new];
    let parent: id = msg_class![env; UIView new];
    let child: id = msg_class![env; UIView new];
    let state = env.objc.borrow_mut::<UIViewHostObject>(parent);
    state.laying_out_drawable = true;
    state.needs_layout = false;
    () = msg![env; parent addSubview:child];
    assert!(!env.objc.borrow::<UIViewHostObject>(parent).needs_layout);
    assert!(env.objc.borrow::<UIViewHostObject>(child).needs_layout);
    () = msg![env; parent setNeedsLayout];
    () = msg![env; parent layoutIfNeeded];
    assert!(env.objc.borrow::<UIViewHostObject>(parent).needs_layout);
    env.objc.borrow_mut::<UIViewHostObject>(parent).laying_out_drawable = false;
    () = msg![env; parent layoutIfNeeded];
    assert!(!env.objc.borrow::<UIViewHostObject>(parent).needs_layout);
    assert!(!env.objc.borrow::<UIViewHostObject>(child).needs_layout);
    () = msg![env; parent addSubview:child];
    assert!(env.objc.borrow::<UIViewHostObject>(parent).needs_layout);
    release(env, child);
    release(env, parent);
    release(env, pool);
    env.cpu.regs_mut()[crate::cpu::Cpu::SP] = 0;
    env.mem.free(stack);
}
