/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! `UIWindow`.
//!
//! Useful resources:
//! - [Technical Q&A QA1588: Automatic orientation support for iPhone and iPad apps](https://developer.apple.com/library/archive/qa/qa1588/_index.html)
//! - [Technical Q&A QA1688: Why won't my UIViewController rotate with the device?](https://developer.apple.com/library/archive/qa/qa1688/_index.html)

use super::UIViewHostObject;

fn swapped_descendant(env: &crate::Environment, root: id, depth: usize) -> bool {
    if depth > 10 {
        return false;
    }
    let host = env.objc.borrow::<UIViewHostObject>(root);
    let Some(swapped) = crate::frameworks::core_animation::ca_layer::visible_launch_layer(env, host.layer) else {
        return false;
    };
    (host.needs_layout && swapped)
        || host.subviews.iter().any(|v| swapped_descendant(env, *v, depth + 1))
}

// An inverse-rotated full-screen image may have been installed before
// the navigation container became landscape. Detect only the previous
// portrait center. Leave manually positioned children alone.
#[cfg(windows)]
fn align_rotated_art(env: &mut crate::Environment, nav: id, container: id) {
    use crate::frameworks::core_animation::ca_layer::mount_geometry;
    use crate::objc::ObjC;
    let class = |o| env.objc.try_get_class_name(ObjC::read_isa(o,&env.mem));
    if class(nav) != Some("UINavigationController") { return; }
    let root = env.objc.borrow::<UIViewHostObject>(container);
    let (size, rot) = mount_geometry(env,root.layer);
    if size.width <= size.height || (rot.b.abs()-1.).abs() > 0.0001 {return;}
    let mut iter = root.subviews.iter().copied().filter(|&child| class(child)==Some("UIImageView"));
    let Some(child) = iter.next() else {return;};
    if iter.next().is_some() {return;}
    let obj = env.objc.borrow::<UIViewHostObject>(child);
    if !obj.subviews.is_empty() || obj.view_controller == nil {return;}
    let (image, tr) = mount_geometry(env,obj.layer);
    let eq = |a:f32,b:f32| (a-b).abs()<0.001;
    if !(eq(image.width,size.height) && eq(image.height,size.width)
        && eq(tr.a,0.) && eq(tr.d,0.) && eq(tr.b,-rot.b) && eq(tr.c,-rot.c)
        && tr.tx == 0. && tr.ty == 0.) {return;}
    let pos: CGPoint = msg![env; child center];
    if eq(pos.x,image.width/2.) && eq(pos.y,image.height/2.) {
        let center = CGPoint{x:size.width/2.,y:size.height/2.};
        log!("p28-nav-art {child:?} {pos:?} -> {center:?}");
        ()=msg![env;child setCenter:center];
    }
}

fn still_mounted(env: &crate::Environment, window: id, vc: id, view: id) -> bool {
    let host = env.objc.borrow::<UIViewHostObject>(view);
    host.superview == window && host.view_controller == vc
}

fn notify_launch_rotation(
    env: &mut crate::Environment, window: id, vc: id, view: id,
    orientation: UIInterfaceOrientation,
    transform: impl FnOnce(&mut crate::Environment),
) {
    if !still_mounted(env, window, vc, view) { return; }
    // Both callbacks can enter arbitrary application code, including setView:
    // and removeFromSuperview. Never transform a displaced root or send a
    // completion to its successor.
    retain(env, vc);
    retain(env, view);
    let sel = env.objc.register_host_selector(
        "willRotateToInterfaceOrientation:duration:".into(), &mut env.mem);
    let supported: bool = msg![env; vc respondsToSelector:sel];
    if supported && still_mounted(env, window, vc, view) {
        let duration = 0.0f64;
        () = msg![env; vc willRotateToInterfaceOrientation:orientation duration:duration];
    }
    if still_mounted(env, window, vc, view) {
        transform(env);
    }
    if still_mounted(env, window, vc, view) {
        let sel = env.objc.register_host_selector(
            "didRotateFromInterfaceOrientation:".into(), &mut env.mem);
        let supported: bool = msg![env; vc respondsToSelector:sel];
        if supported && still_mounted(env, window, vc, view) {
            () = msg![env; vc didRotateFromInterfaceOrientation:UIInterfaceOrientationPortrait];
        }
    }
    release(env, view);
    release(env, vc);
}
use crate::dyld::{ConstantExports, HostConstant};
use crate::frameworks::core_graphics::cg_affine_transform::CGAffineTransform;
use crate::frameworks::core_graphics::{CGFloat, CGPoint, CGRect};
use crate::frameworks::foundation::ns_string;
use crate::frameworks::uikit::ui_application::{
    UIInterfaceOrientation,
    UIInterfaceOrientationLandscapeLeft, UIInterfaceOrientationLandscapeRight,
    UIInterfaceOrientationPortrait, UIInterfaceOrientationPortraitUpsideDown,
};
use crate::objc::{
    id, msg, msg_class, msg_super, nil, objc_classes, release, retain, ClassExports,
};

#[derive(Default)]
pub struct State {
    /// List of visible windows for internal purposes. Non-retaining!
    ///
    /// This is public because Core Animation also uses it.
    pub windows: Vec<id>,
    /// The most recent window which received `makeKeyAndVisible` message.
    /// Non-retaining!
    pub key_window: Option<id>,
    /// Window levels per window (UIWindowLevel).
    /// Non-retaining!
    pub window_levels: Vec<(id, CGFloat)>,
    /// Strong root-view-controller property for each window.
    pub root_view_controllers: Vec<(id, id)>,
    /// Bounded launch-time evidence for games which create a window but never
    /// produce a visible frame. This is diagnostic only.
    diagnostic_transition_count: u8,
    // The root setter can promote a view already mounted by a nib. Only its
    // matching addSubview: may re-evaluate the initial orientation.
    installing: Option<(id, id, id)>,
    pub(crate) launch_layout_closed: bool,
    pub(crate) launch_drawable_refit: bool,
    pending_gl_rotation: Option<(id, id)>,
    // Only a status bar request from this guest during startup can supply
    // missing declaration evidence. An emulator default is not an app request.
    pub(crate) first_game_present: bool,
    pub(crate) late_rotation: Option<crate::window::DeviceOrientation>,
    pub(crate) requested_launch_rotation: Option<crate::window::DeviceOrientation>,
}

#[cfg(windows)]
pub(crate) fn is_tracked_window(env: &crate::Environment, object: id) -> bool {
    env.framework_state.uikit.ui_view.ui_window.windows.contains(&object)
}

impl State {
    pub(crate) fn take_launch_orientation(&mut self) -> bool {
        self.pending_gl_rotation.take().is_some_and(|(window, controller)| {
            self.key_window == Some(window)
                && self.windows.contains(&window)
                && self.root_view_controllers.contains(&(window, controller))
        })
    }
}

// UIInterfaceOrientation names describe the UI rather than the handset.
// If either landscape is allowed, preserve the actual interface reported
// by statusBarOrientation and the bundle. Keep the legacy behavior when
// the controller imposes a particular direction unless opted in.
fn controller_orientation(
    device: crate::window::DeviceOrientation,
    align: bool,
    supports: [bool; 4],
) -> UIInterfaceOrientation {
    let align = align || supports == [false, false, true, true];
    match device {
        crate::window::DeviceOrientation::Portrait => UIInterfaceOrientationPortrait,
        crate::window::DeviceOrientation::PortraitUpsideDown => UIInterfaceOrientationPortraitUpsideDown,
        crate::window::DeviceOrientation::LandscapeLeft if align => UIInterfaceOrientationLandscapeRight,
        crate::window::DeviceOrientation::LandscapeRight if align => UIInterfaceOrientationLandscapeLeft,
        crate::window::DeviceOrientation::LandscapeLeft => UIInterfaceOrientationLandscapeLeft,
        crate::window::DeviceOrientation::LandscapeRight => UIInterfaceOrientationLandscapeRight,
    }
}

// With both landscapes supported, the controller can be mounted before
// the app chooses its initial direction. Honor a reversal only while the
// single full-screen drawable still has UIKit's own initial quarter turn.
fn reversed_launch_turn(
    before: crate::window::DeviceOrientation,
    after: crate::window::DeviceOrientation,
    installed: Option<CGAffineTransform>,
    actual: CGAffineTransform,
) -> Option<CGAffineTransform> {
    use crate::window::DeviceOrientation::{LandscapeLeft, LandscapeRight};
    let angle = match (before, after) {
        (LandscapeRight, LandscapeLeft) => std::f32::consts::FRAC_PI_2,
        (LandscapeLeft, LandscapeRight) => -std::f32::consts::FRAC_PI_2,
        _ => return None,
    };
    (installed == Some(actual) && actual == CGAffineTransform::make_rotation(-angle))
        .then(|| CGAffineTransform::make_rotation(angle))
}

// A status-bar change during launch need not rotate the presented surface.
// Only protect a single fullscreen landscape-only controller whose turn is
// still UIKit's. A replacement, custom transform or later rotation wins.
pub(crate) fn locked_launch_landscape(env: &crate::Environment) -> bool {
    use crate::frameworks::core_animation::ca_layer::mount_geometry;
    let state = &env.framework_state.uikit.ui_view.ui_window;
    if !state.first_game_present || state.launch_layout_closed { return false; }
    let Some(window) = state.key_window else { return false; };
    let root = env.objc.borrow::<UIViewHostObject>(window);
    let &[view] = root.subviews.as_slice() else { return false; };
    let host = env.objc.borrow::<UIViewHostObject>(view);
    let Some(turn) = host.launch_quarter_turn else { return false; };
    if host.view_controller == nil ||
        env.objc.try_get_class_name(crate::objc::ObjC::read_isa(host.layer, &env.mem)) != Some("CAEAGLLayer")
    { return false; }
    let (bounds, actual) = mount_geometry(env, host.layer);
    let size = mount_geometry(env, root.layer).0;
    actual == turn && rotated_wrapper_matches((size.width, size.height), (bounds.width, bounds.height))
}

pub(crate) fn reconcile_launch_drawable(
    env: &mut crate::Environment,
    before: crate::window::DeviceOrientation,
    after: crate::window::DeviceOrientation,
) {
    use crate::frameworks::core_animation::ca_layer::mount_geometry;
    let state = &env.framework_state.uikit.ui_view.ui_window;
    if state.first_game_present || state.launch_layout_closed { return; }
    let Some(window) = state.key_window else { return; };
    let root = env.objc.borrow::<UIViewHostObject>(window);
    let &[view] = root.subviews.as_slice() else { return; };
    let host = env.objc.borrow::<UIViewHostObject>(view);
    if host.launch_quarter_turn.is_none() || host.view_controller == nil
        || env.objc.try_get_class_name(crate::objc::ObjC::read_isa(host.layer, &env.mem)) != Some("CAEAGLLayer")
    { return; }
    let (bounds, actual) = mount_geometry(env, host.layer);
    let size = mount_geometry(env, root.layer).0;
    if !rotated_wrapper_matches((size.width, size.height), (bounds.width, bounds.height)) { return; }
    if let Some(turn) = reversed_launch_turn(before, after, host.launch_quarter_turn, actual) {
        if env.options.display_trace { echo!("display-trace realigned initial landscape drawable"); }
        () = msg![env; view setTransform:turn];
    }
}

#[test]
fn phase28_launch_reversal_preserves_custom_and_unowned_transforms() {
    use crate::window::DeviceOrientation::*;
    let r = CGAffineTransform::make_rotation(std::f32::consts::FRAC_PI_2);
    let l = CGAffineTransform::make_rotation(-std::f32::consts::FRAC_PI_2);
    assert_eq!(reversed_launch_turn(LandscapeRight, LandscapeLeft, Some(l), l), Some(r));
    assert_eq!(reversed_launch_turn(LandscapeLeft, LandscapeRight, Some(r), r), Some(l));
    assert_eq!(reversed_launch_turn(LandscapeLeft, LandscapeRight, None, r), None);
    assert_eq!(reversed_launch_turn(LandscapeLeft, LandscapeRight, Some(r), l), None);
    assert_eq!(reversed_launch_turn(LandscapeLeft, LandscapeLeft, Some(r), r), None);
    assert_eq!(reversed_launch_turn(Portrait, LandscapeRight, Some(r), r), None);
}

fn landscape_query_reversed(
    initial: crate::window::DeviceOrientation,
    observed: crate::window::DeviceOrientation,
    supports: [bool; 4],
) -> bool {
    use crate::window::DeviceOrientation::{LandscapeLeft, LandscapeRight};
    supports == [false, false, true, true]
        && matches!((initial, observed), (LandscapeLeft, LandscapeRight) | (LandscapeRight, LandscapeLeft))
}

fn restore_self_rotation(
    initial: crate::window::DeviceOrientation,
    requested: Option<crate::window::DeviceOrientation>,
    observed: crate::window::DeviceOrientation,
    supports: [bool; 4],
) -> bool {
    use crate::window::DeviceOrientation::{LandscapeLeft, LandscapeRight};
    requested == Some(initial) && supports == [true, false, false, false]
        && matches!((initial, observed), (LandscapeLeft, LandscapeRight) | (LandscapeRight, LandscapeLeft))
}

fn initial_landscape_pair(window: (f32, f32), surface: (f32, f32)) -> bool {
    window.0 > 0.0 && window.1 > window.0 && surface == (window.1, window.0)
}

fn rotated_wrapper_matches(old: (f32, f32), wrapper: (f32, f32)) -> bool {
    old.0 > 0.0 && old.1 > old.0
        && (wrapper.0 - old.1).abs() < 0.01
        && (wrapper.1 - old.0).abs() < 0.01
}

#[test]
fn rotated_wrapper_excludes_portrait_and_partial_surfaces() {
    assert!(rotated_wrapper_matches((320., 480.), (480., 320.)));
    assert!(rotated_wrapper_matches((320., 480.), (480.001, 320.)));
    assert!(!rotated_wrapper_matches((320., 480.), (320., 480.)));
    assert!(!rotated_wrapper_matches((320., 480.), (480., 300.)));
    assert!(!rotated_wrapper_matches((480., 320.), (320., 480.)));
    assert!(!rotated_wrapper_matches((0., 480.), (480., 0.)));
}

#[test]
fn initial_gl_requires_exact_swap_and_matching_rotation_request_for_late_override() {
    use crate::window::DeviceOrientation::{LandscapeLeft, LandscapeRight};
    assert!(initial_landscape_pair((320., 480.), (480., 320.)));
    for size in [(320., 480.), (480., 319.), (960., 640.)] {
        assert!(!initial_landscape_pair((320., 480.), size));
    }
    assert!(!initial_landscape_pair((320., 320.), (320., 320.)));
    let portrait = [true, false, false, false];
    assert!(explicit_launch_conflict(LandscapeLeft, portrait, false, Some(LandscapeLeft)));
    assert!(!explicit_launch_conflict(LandscapeLeft, portrait, false, Some(LandscapeRight)));
    assert!(!explicit_launch_conflict(LandscapeLeft, portrait, true, Some(LandscapeLeft)));
    assert!(!explicit_launch_conflict(LandscapeLeft, portrait, false, None));
}

fn explicit_launch_conflict(
    device: crate::window::DeviceOrientation,
    supports: [bool; 4],
    declared: bool,
    requested: Option<crate::window::DeviceOrientation>,
) -> bool {
    use crate::window::DeviceOrientation::{LandscapeLeft, LandscapeRight};
    !declared
        && supports == [true, false, false, false]
        && matches!(device, LandscapeLeft | LandscapeRight)
        && requested == Some(device)
}

fn conflicting_launch_policy(
    device: crate::window::DeviceOrientation,
    supports: [bool; 4],
    declarations: &[&str],
    requested: Option<crate::window::DeviceOrientation>,
) -> bool {
    use crate::window::DeviceOrientation::{LandscapeLeft, LandscapeRight};
    let current = match device {
        LandscapeLeft => "UIInterfaceOrientationLandscapeRight",
        LandscapeRight => "UIInterfaceOrientationLandscapeLeft",
        _ => return false,
    };
    requested == Some(device)
        && supports == [true, false, false, false]
        && declarations.contains(&current)
        && declarations.iter().all(|s| matches!(
            *s, "UIInterfaceOrientationLandscapeLeft" | "UIInterfaceOrientationLandscapeRight"
        ))
}

fn choose_initial_controller_orientation(
    current: UIInterfaceOrientation,
    supports: [bool; 4],
) -> Option<UIInterfaceOrientation> {
    let supports_orientation = |orientation: UIInterfaceOrientation| {
        let index = orientation.checked_sub(1).and_then(|value| usize::try_from(value).ok());
        index.and_then(|index| supports.get(index)).copied().unwrap_or(false)
    };
    if supports_orientation(current) {
        return Some(current);
    }
    [
        UIInterfaceOrientationLandscapeLeft,
        UIInterfaceOrientationLandscapeRight,
        UIInterfaceOrientationPortrait,
        UIInterfaceOrientationPortraitUpsideDown,
    ]
    .into_iter()
    .find(|&orientation| supports_orientation(orientation))
}

fn log_startup_window_transition(
    env: &mut crate::Environment,
    event: &'static str,
    window: id,
    related: id,
) {
    const LIMIT: u8 = 24;
    let state = &mut env.framework_state.uikit.ui_view.ui_window;
    if state.diagnostic_transition_count >= LIMIT {
        return;
    }
    state.diagnostic_transition_count += 1;
    log!(
        "bounded UIWindow startup diagnostic #{}/{}: event={} window={:?} related={:?} key-window={:?} known-windows={}",
        state.diagnostic_transition_count,
        LIMIT,
        event,
        window,
        related,
        state.key_window,
        state.windows.len(),
    );
}

// Interface Builder can save a design-time frame for another screen size.
// Only an explicitly full-screen decoded window should adopt the main screen.
fn apply_nib_screen(
    env: &mut crate::Environment,
    window: id,
    resize: bool,
    bounds: impl FnOnce(&mut crate::Environment) -> CGRect,
) {
    if resize {
        let screen = bounds(env);
        let frame: CGRect = msg![env; window frame];
        if screen != frame {
            () = msg![env; window setFrame:screen];
        }
    }
}

fn rotated_strip(
    (w, h): (f32, f32),
    (width, height): (f32, f32),
    t: CGAffineTransform,
) -> bool {
    let quarter = t.a.abs() < 0.0001 && t.d.abs() < 0.0001
        && (t.b.abs() - 1.).abs() < 0.0001 && (t.b + t.c).abs() < 0.0001;
    quarter && width > 0. && height > 0. && w > 0. && h > 0.
        && (((width == h || width == w) && height < w.min(h))
            || ((height == w || height == h) && width < w.min(h)))
}

// A later direct subview can have its own controller without becoming
// the window's orientation owner. Preserve an existing landscape surface
// only when it is still visible and fills the window after its transform.
fn landscape_surface(screen: (f32,f32), size: (f32,f32), t: CGAffineTransform) -> bool {
    screen.0 > 0.0 && screen.1 > screen.0
        && (screen.0 - size.1).abs() < 0.01 && (screen.1 - size.0).abs() < 0.01
        && t.a.abs() < 0.0001 && t.d.abs() < 0.0001
        && (t.b.abs() - 1.0).abs() < 0.0001 && (t.b + t.c).abs() < 0.0001
        && t.tx.abs() < 0.01 && t.ty.abs() < 0.01
}

fn direct_owner(screen: (f32, f32), size: (f32, f32), custom_policy: bool) -> bool {
    !custom_policy && screen.0 > 0.0 && screen.1 > screen.0 && screen == size
}

#[test]
fn landscape_game_keeps_its_orientation_under_default_overlay_only() {
    let screen = (320., 480.);
    assert!(direct_owner(screen, screen, false));
    assert!(!direct_owner(screen, screen, true));
    assert!(!direct_owner(screen, (320., 50.), false));
    assert!(!direct_owner(screen, (480., 320.), false));
}

fn presented_landscape_below(env: &mut crate::Environment, window: id, child: id, vc: id) -> bool {
    use crate::frameworks::core_animation::ca_layer::{mount_geometry, visible_drawable};
    let class = crate::objc::ObjC::read_isa(vc, &env.mem);
    let base = env.objc.get_known_class("UIViewController", &mut env.mem);
    let custom = !env.objc.class_is_subclass_of(class, base)
        || env.objc.lookup_selector("shouldAutorotateToInterfaceOrientation:")
            .map_or(true, |sel| env.objc.class_overrides_method_of_superclass(class, sel, base));
    let parent = env.objc.borrow::<UIViewHostObject>(window);
    let (screen, _) = mount_geometry(env, parent.layer);
    parent.subviews.iter().take_while(|&&v| v != child).any(|&v| {
        let host = env.objc.borrow::<UIViewHostObject>(v);
        // A self-rotating GL game can present directly from a portrait-sized
        // layer without a controller or a compositor pixel copy.
        if let Some(size) = crate::frameworks::core_animation::ca_layer::presented_direct_size(env, host.layer) {
            if direct_owner((screen.width, screen.height), (size.width, size.height), custom) {
                return true;
            }
        }
        if host.view_controller == nil || !visible_drawable(env, host.layer) {
            return false;
        }
        let (size, transform) = mount_geometry(env, host.layer);
        landscape_surface((screen.width, screen.height), (size.width, size.height), transform)
    })
}

#[test]
fn phase28_landscape_owner_must_fill_window_after_rotation() {
    let screen = (320.,480.);
    for angle in [1.,-1.] {
        let turn = CGAffineTransform::make_rotation(angle * std::f32::consts::FRAC_PI_2);
        assert!(landscape_surface(screen, (480.,320.00003), turn));
        assert!(!landscape_surface(screen, (480.,50.), turn));
        assert!(!landscape_surface(screen, (320.,480.), turn));
    }
    assert!(!landscape_surface(screen, (480.,320.), CGAffineTransform::make_rotation(0.)));
}

fn has_rotated_strip(env: &crate::Environment, window: id, child: id) -> bool {
    use crate::frameworks::core_animation::ca_layer::mount_geometry;
    let parent = env.objc.borrow::<UIViewHostObject>(window);
    if parent.subviews.first() == Some(&child) || parent.subviews.len() < 2 {
        return false;
    }
    // Only a secondary controller over another controller that owns the
    // window. A decoration behind a normal root cannot trigger this rule.
    if !parent.subviews.iter().take_while(|&&v| v != child).any(|&v| {
        env.objc.borrow::<UIViewHostObject>(v).view_controller != nil
    }) {
        return false;
    }
    let (screen, _) = mount_geometry(env, parent.layer);
    let (size, transform) = mount_geometry(env, env.objc.borrow::<UIViewHostObject>(child).layer);
    let strip = rotated_strip((screen.width, screen.height), (size.width, size.height), transform);
    #[cfg(windows)]
    if env.options.display_trace && crate::phase1::automated() {
        log!("overlay mount child={child:?} screen={screen:?} size={size:?} transform={transform:?} strip={strip}");
    }
    strip
}

#[test]
fn phase28_only_recognize_rotated_partial_window_strips() {
    let turn = CGAffineTransform::make_rotation(-std::f32::consts::FRAC_PI_2);
    let screen = (320.,480.);
    assert!(rotated_strip(screen, (480.,50.), turn));
    assert!(rotated_strip(screen, (320.,50.), turn));
    assert!(rotated_strip(screen, (50.,320.), turn));
    for size in [(480.,320.), (320.,480.), (300.,250.), (480.,0.), (480.,321.)] {
        assert!(!rotated_strip(screen, size, turn));
    }
    assert!(!rotated_strip(screen,(480.,50.),CGAffineTransform::make_rotation(0.)));
}

// Route either mount through the same lifecycle and orientation checks.
// The caller supplies the original UIView primitive so index zero stays
// underneath existing siblings, including the launch overlay.
fn mount_window_child(
    env: &mut crate::Environment,
    this: id,
    view: id,
    evaluate_rotation: bool,
    insert: impl Fn(&mut crate::Environment),
) {
    log_dbg!("[(UIWindow*){:?} addSubview:{:?}] => ()", this, view);

    if view == nil {
        insert(env);
        return;
    }

    let view_controller = env.objc.borrow::<UIViewHostObject>(view).view_controller;
    if env.bundle.bundle_identifier_optional() == Some("com.majesticsoftware.blot") {
        let window_frame: CGRect = msg![env; this frame];
        let view_frame: CGRect = msg![env; view frame];
        let view_bounds: CGRect = msg![env; view bounds];
        let view_transform: CGAffineTransform = msg![env; view transform];
        log!(
            "Blot display diagnostic: UIWindow mount view={view:?}, window_frame={window_frame:?}, view_frame={view_frame:?}, view_bounds={view_bounds:?}, view_transform={view_transform:?}, view_controller={view_controller:?}"
        );
    }

    if view_controller == nil {
        insert(env);
        return;
    }

    let state = &mut env.framework_state.uikit.ui_view.ui_window;
    let is_root = state.root_view_controllers.contains(&(this, view_controller));
    let installing = is_root && state.installing == Some((this, view_controller, view));
    if installing {
        state.installing = None;
    }
    let host = env.objc.borrow::<UIViewHostObject>(view);
    let attached = host.superview == this;
    let appeared = attached && host.window_appearance;
    if attached && !installing {
        insert(env);
        return;
    }

    if attached {
        let event = if appeared { "promote-visible-root" } else { "install-attached-root" };
        log_startup_window_transition(env, event, this, view);
    }
    let vc = view_controller;
    let first = crate::frameworks::uikit::ui_view_controller::claim_first_mount(env, vc);
    // Claim an attached root before callbacks, including reentrant reorders.
    // A newly attached view gets its flag after removal from the old parent.
    if attached {
        env.objc.borrow_mut::<UIViewHostObject>(view).window_appearance = true;
    }
    retain(env, vc);
    retain(env, view);
    let current = |env: &crate::Environment| {
        let host = env.objc.borrow::<UIViewHostObject>(view);
        host.view_controller == vc && (!is_root ||
            env.framework_state.uikit.ui_view.ui_window.root_view_controllers
                .contains(&(this, vc)))
    };
    if !appeared {
        () = msg![env; vc viewWillAppear:false];
    }
    if current(env) && (!attached || still_mounted(env, this, vc, view)) {
        insert(env);
        if !appeared && current(env) && still_mounted(env, this, vc, view) {
            env.objc.borrow_mut::<UIViewHostObject>(view).window_appearance = true;
            () = msg![env; vc viewDidAppear:false];
        }
    }
    // Orientation queries also enter guest code. Keep both objects alive
    // until the last callback and stop as soon as either has been replaced.
    let mounted = |env: &crate::Environment| current(env) && still_mounted(env, this, vc, view);
    let rotate = |env: &mut crate::Environment| {
        if !mounted(env) || env.window.is_none() { return; }

        // A rotated partial-width or partial-height secondary child
        // already has a guest-defined size. Expanding it here would put
        // a full-screen hit target in front of an interactive sibling.
        if !is_root && has_rotated_strip(env, this, view) { return; }

        // Support initial auto-rotation. UIKit starts launch layout in portrait,
        // then, on iOS 5 and below, asks the visible controller which interface
        // orientations it accepts before showing the window. The Info.plist
        // orientation remains a launch hint, not the controller's final answer.
        // FIXME: It's unclear when and where this auto-rotation is supposed to
        //        happen. It must have something to do with mounting the view
        //        controller to a window, so we do it here. QA1688 (see top of file)
        //        mentions a breaking behaviour change in iOS 6 that makes
        //        auto-rotation rely on rootViewController (a property only found in
        //        iOS 6), so the current implementation is specific to iOS <= 5.
        // A fullscreen drawable can cache the wrong projection without a
        // matching pair of controller callbacks around the initial turn.
        // FIXME: The device orientation stored on env.window can come from one of
        //        three places (user/default options, setStatusBarOrientation: etc,
        //        Info.plist UIInterfaceOrientation etc). It's not clear if these
        //        are really equivalent and should all trigger autorotation.
        let device = env.window().current_rotation();
        let requested = env.framework_state.uikit.ui_view.ui_window.requested_launch_rotation;
        let mut supports = [false; 4];
        for (index, orientation) in [
            UIInterfaceOrientationPortrait, UIInterfaceOrientationPortraitUpsideDown,
            UIInterfaceOrientationLandscapeRight, UIInterfaceOrientationLandscapeLeft,
        ].into_iter().enumerate() {
            let before = env.window().current_rotation();
            supports[index] = msg![env; vc shouldAutorotateToInterfaceOrientation:orientation];
            if env.options.display_trace && before != env.window().current_rotation() {
                let after = env.window().current_rotation();
                let accepted = supports[index];
                echo!("display-trace rotation-query vc={vc:?} asked={orientation} accepted={accepted} from={before:?} to={after:?}");
            }
            if !mounted(env) { return; }
        }
        // Asking about the other landscape can change the guest's own
        // projection and status bar. Finish on the accepted launch side
        // before applying a transform computed from that same side.
        if landscape_query_reversed(device, env.window().current_rotation(), supports) {
            let original = controller_orientation(device, true, supports);
            let _: bool = msg![env; vc shouldAutorotateToInterfaceOrientation:original];
            if !mounted(env) { return; }
            if env.window().current_rotation() != device {
                let application: id = msg_class![env; UIApplication sharedApplication];
                () = msg![env; application setStatusBarOrientation:original];
                if !mounted(env) { return; }
            }
        }
        // Some portrait controllers rotate their own GL content inside a
        // rejected orientation query. Undo the speculative turn through the
        // same callback so the guest and its UIKit overlays agree again.
        if restore_self_rotation(device, requested, env.window().current_rotation(), supports) {
            let original = controller_orientation(device, true, supports);
            let _: bool = msg![env; vc shouldAutorotateToInterfaceOrientation:original];
            if !mounted(env) { return; }
            if env.window().current_rotation() == device {
                if env.options.display_trace { echo!("orientation29 restored self-managed landscape"); }
                return;
            }
        }
        if env.options.display_trace {
            echo!("display-trace controller={vc:?} view={view:?} device={device:?} portrait,upside,right,left={supports:?}");
        }
        if !is_root && supports == [true, false, false, false]
            && matches!(device, crate::window::DeviceOrientation::LandscapeLeft | crate::window::DeviceOrientation::LandscapeRight)
            && presented_landscape_below(env, this, view, vc)
        {
            if env.options.display_trace {
                echo!("display-trace retained landscape for visible drawable below secondary controller");
            }
            return;
        }
        // Check the first game view attached after the launch
        // delegate has returned, before the first guest renderbuffer swap.
        if env.options.keep_launch_landscape && env.framework_state.uikit.ui_view.ui_window.launch_layout_closed {
            let state = &mut env.framework_state.uikit.ui_view.ui_window;
            let pending = state.late_rotation.take();
            if !state.first_game_present && state.key_window == Some(this)
                && explicit_launch_conflict(device,supports,env.bundle.has_orientation_declaration(env.window().device_family()),pending) {
                if env.options.display_trace { echo!("display-trace p28 kept explicit pre-present request on key window"); }
                return;
            }
        }
        if env.options.keep_launch_landscape
            && !env.framework_state.uikit.ui_view.ui_window.launch_layout_closed
            && (conflicting_launch_policy(device, supports, &env.bundle.supported_interface_orientations(env.window().device_family()),
                    env.framework_state.uikit.ui_view.ui_window.requested_launch_rotation)
                || explicit_launch_conflict(device, supports, env.bundle.has_orientation_declaration(env.window().device_family()),
                    env.framework_state.uikit.ui_view.ui_window.requested_launch_rotation))
        {
            if env.options.display_trace {
                echo!("display-trace preserved explicitly requested launch landscape for portrait-only controller");
            }
            return;
        }
        let landscape_only = !supports[0] && !supports[1] && (supports[2] || supports[3]);
        // A legacy nib can attach a landscape drawable before its controller
        // has finished configuring its autorotation policy.
        if !appeared && device == crate::window::DeviceOrientation::Portrait
            && supports == [true, true, false, false]
            && env.framework_state.uikit.ui_view.ui_window.requested_launch_rotation.is_none()
            && !env.framework_state.uikit.ui_view.ui_window.first_game_present
        {
            use crate::frameworks::core_animation::ca_layer::origin_aligned_size;
            let window = env.objc.borrow::<UIViewHostObject>(this);
            let layer = env.objc.borrow::<UIViewHostObject>(view).layer;
            let declared = env.bundle.supported_interface_orientations(env.window().device_family());
            if window.subviews.as_slice() == [view]
                && declared.contains(&"UIInterfaceOrientationLandscapeLeft")
                && declared.contains(&"UIInterfaceOrientationLandscapeRight")
                && env.objc.try_get_class_name(crate::objc::ObjC::read_isa(layer, &env.mem)) == Some("CAEAGLLayer")
                && origin_aligned_size(env, window.layer).zip(origin_aligned_size(env, layer))
                    .is_some_and(|(w,v)| initial_landscape_pair((w.width, w.height), (v.width, v.height)))
            {
                if env.options.display_trace { echo!("display-trace swapped initial GL view"); }
                supports = [false, false, true, true];
            }
        }
        let current_orientation = controller_orientation(
            device, env.options.align_controller_orientation, supports,
        );
        if let Some(orientation) =
            choose_initial_controller_orientation(current_orientation, supports)
        {
            if orientation != current_orientation {
                let application: id = msg_class![env; UIApplication sharedApplication];
                () = msg![env; application setStatusBarOrientation:orientation];
                if !mounted(env) { return; }
            }
            // Opt-in experiment. Keep physical rotation and orientation events,
            // but leave frame and transform to a self-rotating guest.
            if orientation != UIInterfaceOrientationPortrait && !env.options.preserve_controller_geometry {
                let apply_orientation = |env: &mut crate::Environment| {
                    log_dbg!("App requested autorotation; applying orientation transform to view {:?}.", view);
                    let transform = match orientation {
                        UIInterfaceOrientationPortraitUpsideDown => CGAffineTransform::make_rotation(-std::f32::consts::PI),
                        UIInterfaceOrientationLandscapeLeft => CGAffineTransform::make_rotation(-std::f32::consts::FRAC_PI_2),
                        UIInterfaceOrientationLandscapeRight => CGAffineTransform::make_rotation(std::f32::consts::FRAC_PI_2),
                        _ => unimplemented!(),
                    };

                    let mut window_frame: CGRect = msg![env; this frame];
                    // The compositor works in portrait coordinates. If the sole
                    // landscape controller already supplied a full swapped
                    // window, applying its turn inside that frame clips it.
                    if supports == [false, false, true, true]
                        && !env.framework_state.uikit.ui_view.ui_window.first_game_present
                        && window_frame.origin.x == 0. && window_frame.origin.y == 0.
                        && env.objc.borrow::<UIViewHostObject>(this).subviews.as_slice() == [view]
                        && window_frame.size.width > window_frame.size.height
                    {
                        let screen: id = msg_class![env; UIScreen mainScreen];
                        let bounds: CGRect = msg![env; screen bounds];
                        let transform: CGAffineTransform = msg![env; this transform];
                        if initial_landscape_pair((bounds.size.width, bounds.size.height),
                            (window_frame.size.width, window_frame.size.height))
                            && transform == CGAffineTransform::make_rotation(0.)
                        {
                            () = msg![env; this setFrame:bounds];
                            if !mounted(env) { return; }
                            window_frame = msg![env; this frame];
                            if env.options.display_trace { echo!("Normalized landscape window before controller turn"); }
                        }
                    }
                    log_dbg!("Window frame: {window_frame:?}");
                    let view_frame: CGRect = msg![env; view frame];
                    log_dbg!("Old view frame: {view_frame:?}");

                    () = msg![env; view setTransform:transform];
                    if !mounted(env) { return; }

                    // Re-apply the view's old frame to compensate for the rotation
                    // effectively offseting its center position and changing the size.
                    // FIXME: I have no idea if this is how this should be solved, but
                    //        it works for DMC4 Refrain at least.

                    let view_frame: CGRect = msg![env; view frame];
                    log_dbg!("Old view frame after transform: {view_frame:?}");

                    if device == crate::window::DeviceOrientation::Portrait
                        && supports == [false, false, true, true]
                        && !env.framework_state.uikit.ui_view.ui_window.launch_layout_closed
                        && !env.framework_state.uikit.ui_view.ui_window.first_game_present
                    {
                        env.objc.borrow_mut::<UIViewHostObject>(view).launch_quarter_turn = Some(transform);
                    }
                    () = msg![env; view setFrame:window_frame];

                    if !mounted(env) { return; }
                    // During initial controller rotation, a single fullscreen GL
                    // surface can still occupy its wrapper's old portrait bounds.
                    if !env.framework_state.uikit.ui_view.ui_window.first_game_present
                        && !env.framework_state.uikit.ui_view.ui_window.launch_layout_closed
                        && env.objc.borrow::<UIViewHostObject>(this).subviews.as_slice() == [view]
                    {
                        use crate::frameworks::core_animation::ca_layer::{mount_geometry,origin_aligned_size};
                        let wrapper = env.objc.borrow::<UIViewHostObject>(view);
                        let size = mount_geometry(env,wrapper.layer).0;
                        if let [child] = wrapper.subviews.as_slice() {
                            let child = *child;
                            let surface = env.objc.borrow::<UIViewHostObject>(child);
                            if wrapper.autoresizes_subviews && surface.autoresizing_mask == 0
                                && env.objc.try_get_class_name(crate::objc::ObjC::read_isa(surface.layer,&env.mem)) == Some("CAEAGLLayer")
                                && origin_aligned_size(env,surface.layer).is_some_and(|old|
                                    old == window_frame.size
                                    && rotated_wrapper_matches((old.width, old.height), (size.width, size.height)))
                            {
                                let mut frame = window_frame;
                                frame.size.width = window_frame.size.height;
                                frame.size.height = window_frame.size.width;
                                if env.options.display_trace { echo!("geometry37 fit GL surface {child:?} to {frame:?}"); }
                                retain(env,child);
                                () = msg![env; child setFrame:frame];
                                if mounted(env) && env.objc.borrow::<UIViewHostObject>(child).superview == view {
                                    () = msg![env; child layoutIfNeeded];
                                }
                                release(env,child);
                                if !mounted(env) { return; }
                            }
                        }
                    }
                    // A GL root can cache its first scene dimensions as soon as
                    // setRootViewController returns. Flush pending drawable
                    // layout after rotation, before the guest constructs that scene.
                    // Promoting an already-visible child can also resize its
                    // drawable before the first frame. Flush that pending layout
                    // without repeating the controller appearance callbacks.
                    if is_root && !env.framework_state.uikit.ui_view.ui_window.first_game_present
                        && env.objc.borrow::<UIViewHostObject>(view).needs_layout
                    {
                        let layer = env.objc.borrow::<UIViewHostObject>(view).layer;
                        let target: crate::objc::Class = msg_class![env; CAEAGLLayer class];
                        let gl: bool = msg![env; layer isKindOfClass:target];
                        if gl && mounted(env) {
                            if env.options.display_trace { echo!("drawable28 flush rotated root {view:?}"); }
                            // Defer notification until observers installed during launch can
                            // update their projection to match the rotated drawable.
                            let state = &mut env.framework_state.uikit.ui_view.ui_window;
                            if !state.launch_layout_closed && matches!(orientation,
                                UIInterfaceOrientationLandscapeLeft | UIInterfaceOrientationLandscapeRight)
                            {
                                state.pending_gl_rotation = Some((this, view_controller));
                            }
                            () = msg![env; view layoutIfNeeded];
                            if !mounted(env) { return; }
                        }
                    }
                    let view_frame: CGRect = msg![env; view frame];
                    log_dbg!("New view frame after re-applying old view frame: {view_frame:?}");
                    #[cfg(windows)]
                    if env.options.test_nav_art && mounted(env) {
                        align_rotated_art(env,vc,view);
                    }
                    #[cfg(windows)]
                    if crate::phase1::automated() {
                        static SAMPLES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
                        if SAMPLES.fetch_add(1,std::sync::atomic::Ordering::Relaxed) < 2 {
                        crate::frameworks::core_animation::ca_eagl_layer::audit_layers(env,0);
                        }
                    }
                };
                #[cfg(windows)]
                let trial = env.options.launch_rotation_events;
                #[cfg(not(windows))]
                let trial = false;
                let needs_turn = first && landscape_only && !appeared && {
                    use crate::frameworks::core_animation::ca_layer::mount_geometry;
                    let state = &env.framework_state.uikit.ui_view.ui_window;
                    let parent = env.objc.borrow::<UIViewHostObject>(this);
                    let layer = env.objc.borrow::<UIViewHostObject>(view).layer;
                    let (surface, turn) = mount_geometry(env, layer);
                    let size = mount_geometry(env, parent.layer).0;
                    !state.first_game_present && !state.launch_layout_closed
                        && parent.subviews.as_slice() == [view]
                        && size.height > size.width && size.width > 0.0
                        && (surface == size || initial_landscape_pair(
                            (size.width, size.height), (surface.width, surface.height)))
                        && turn == CGAffineTransform::make_rotation(0.)
                        && env.objc.try_get_class_name(crate::objc::ObjC::read_isa(layer, &env.mem)) == Some("CAEAGLLayer")
                };
                if needs_turn || (first && trial) {
                    if env.options.display_trace { echo!("Initial drawable rotation callbacks shared={needs_turn}"); }
                    notify_launch_rotation(env, this, vc, view, orientation, apply_orientation);
                    return;
                }
                apply_orientation(env);
            }
        }
    };
    if evaluate_rotation { rotate(env); }
    release(env, view);
    release(env, vc);
}

// Both the compositor and hit testing consume this back-to-front order.
// Equal-level windows retain their relative order except for the one raised.
fn order_front(state: &mut State, window: id) {
    let Some(index) = state.windows.iter().position(|&w| w == window) else { return };
    let levels = &state.window_levels;
    let level = |w| levels.iter().rev().find(|entry| entry.0 == w)
        .map_or(0.0, |entry| entry.1);
    state.windows.remove(index);
    let index = state.windows.iter().position(|&w| level(w) > level(window))
        .unwrap_or(state.windows.len());
    state.windows.insert(index, window);
}

pub const CLASSES: ClassExports = objc_classes! {

(env, this, _cmd);

@implementation UIWindow: UIView

- (())sendEvent:(id)event {
    crate::frameworks::uikit::ui_touch::send_to_views(env, this, event);
}

// TODO: more?

- (id)initWithFrame:(CGRect)frame {
    let this = msg_super![env; this initWithFrame:frame];
    // Undocumented: windows seem to be hidden by default on iOS, unlike views.
    // Super call to bypass the overriden setter on this class, which would post
    // a notification.
    () = msg_super![env; this setHidden:true];

    let state = &mut env.framework_state.uikit.ui_view.ui_window;
    state.windows.push(this);
    // Default to normal window level (0.0 on iOS)
    state.window_levels.push((this, 0.0));
    order_front(state, this);
    state.root_view_controllers.push((this, nil));

    log_dbg!(
        "New window: {:?}. New list of all windows: {:?}",
        this,
        state.windows,
    );
    log_startup_window_transition(env, "initWithFrame", this, nil);

    this
}

// NSCoding implementation
- (id)initWithCoder:(id)coder {
    // Unlike windows made in code, a nib's window is only hidden if the nib
    // says so (UIHidden), which Interface Builder does unless it's "Visible
    // at Launch". Some games never make their window visible themselves.
    let this = msg_super![env; this initWithCoder:coder];
    let key = ns_string::get_static_str(env, "UIResizesToFullScreen");
    let resize: bool = msg![env; coder decodeBoolForKey:key];
    apply_nib_screen(env, this, resize, |env| {
        let screen: id = msg_class![env; UIScreen mainScreen];
        msg![env; screen bounds]
    });

    let state = &mut env.framework_state.uikit.ui_view.ui_window;
    state.windows.push(this);
    state.window_levels.push((this, 0.0));
    order_front(state, this);
    state.root_view_controllers.push((this, nil));

    log_dbg!(
        "New window: {:?}. New list of all windows: {:?}",
        this,
        state.windows,
    );
    log_startup_window_transition(env, "initWithCoder", this, coder);

    this
}

- (())dealloc {
    let root = {
        let state = &mut env.framework_state.uikit.ui_view.ui_window;

        if let Some(key_window) = state.key_window {
            if key_window == this {
                state.key_window = None;
            }
        }

        let list = &mut state.windows;
        let idx = list.iter().position(|&w| w == this).unwrap();
        list.remove(idx);

        // Remove window level entry for this window
        state.window_levels.retain(|(w, _)| *w != this);

        let root = state
            .root_view_controllers
            .iter()
            .find(|(window, _)| *window == this)
            .map_or(nil, |(_, root)| *root);
        state
            .root_view_controllers
            .retain(|(window, _)| *window != this);

        log_dbg!(
            "Deallocating window {:?}. New list of all windows: {:?}",
            this,
            state.windows,
        );
        root
    };
    release(env, root);
    msg_super![env; this dealloc]
}

- (())setHidden:(bool)is_hidden {
    () = msg_super![env; this setHidden:is_hidden];

    // TODO: post UIWindowDidBecomeVisibleNotification,
    //            UIWindowDidBecomeHiddenNotification
    log_dbg!("[(UIWindow*){:?} setHidden:{:?}]", this, is_hidden);
    log_startup_window_transition(
        env,
        if is_hidden { "setHidden:YES" } else { "setHidden:NO" },
        this,
        nil,
    );
}

- (())makeKeyWindow {
    if let Some(previous) = env.framework_state.uikit.ui_view.ui_window.key_window {
        if previous != this {
            () = msg![env; previous resignKeyWindow];
        }
    }
    env.framework_state.uikit.ui_view.ui_window.key_window = Some(this);
    log_startup_window_transition(env, "makeKeyWindow", this, nil);

    let center: id = msg_class![env; NSNotificationCenter defaultCenter];
    let notif_name = ns_string::get_static_str(env, UIWindowDidBecomeKeyNotification);
    () = msg![env; center postNotificationName:notif_name object:this userInfo:nil];
}

- (())resignKeyWindow {
    if env.framework_state.uikit.ui_view.ui_window.key_window != Some(this) {
        return;
    }
    env.framework_state.uikit.ui_view.ui_window.key_window = None;
    let center: id = msg_class![env; NSNotificationCenter defaultCenter];
    let notif_name = ns_string::get_static_str(env, UIWindowDidResignKeyNotification);
    () = msg![env; center postNotificationName:notif_name object:this userInfo:nil];
}

- (bool)isKeyWindow {
    env.framework_state.uikit.ui_view.ui_window.key_window == Some(this)
}

- (())makeKeyAndVisible {
    // Order before delivering notifications so a reentrant presentation wins.
    order_front(&mut env.framework_state.uikit.ui_view.ui_window, this);
    () = msg![env; this makeKeyWindow];

    // TODO: post UIWindowDidBecomeVisibleNotification
    () = msg![env; this setHidden:false];
    if env.options.layout_swapped_drawable {
        let state = &env.framework_state.uikit.ui_view.ui_window;
        if !state.launch_layout_closed && !state.launch_drawable_refit && state.key_window == Some(this)
            && swapped_descendant(env, this, 0) {
            // Consume before reentrant layout, without ending launch rotation policy.
            env.framework_state.uikit.ui_view.ui_window.launch_drawable_refit = true;
            () = msg![env; this layoutIfNeeded];
            return;
        }
    }
    // Probe only. Early layout may call guest drawing before activation.
    // Keep the normal post-activation pass in ui_application unchanged.
    #[cfg(windows)]
    if env.options.layout_visible_window {
        () = msg![env; this layoutIfNeeded];
    }
}

- (id)rootViewController {
    env.framework_state
        .uikit
        .ui_view
        .ui_window
        .root_view_controllers
        .iter()
        .find(|(window, _)| *window == this)
        .map_or(nil, |(_, controller)| *controller)
}

- (())setRootViewController:(id)controller {
    let old = msg![env; this rootViewController];
    if old == controller {
        return;
    }

    // A nested installation can relinquish the window's ownership while
    // the original setter is still inside guest code.
    retain(env, controller); // root property
    retain(env, controller); // setter transaction
    let entry = env
        .framework_state
        .uikit
        .ui_view
        .ui_window
        .root_view_controllers
        .iter_mut()
        .find(|(window, _)| *window == this)
        .unwrap();
    entry.1 = controller;

    if old != nil {
        let old_view: id = msg![env; old view];
        () = msg![env; old_view removeFromSuperview];
    }
    let current = |env: &crate::Environment| {
        env.framework_state.uikit.ui_view.ui_window.root_view_controllers
            .contains(&(this, controller))
    };
    if controller != nil && current(env) {
        let view: id = msg![env; controller view];
        if view != nil && current(env) {
            retain(env, view);
            let bounds: CGRect = msg![env; this bounds];
            () = msg![env; view setFrame:bounds];
            if current(env) {
                let state = &mut env.framework_state.uikit.ui_view.ui_window;
                let saved = state.installing.replace((this, controller, view));
                () = msg![env; this addSubview:view];
                env.framework_state.uikit.ui_view.ui_window.installing = saved;
            }
            release(env, view);
        }
    }
    release(env, controller);
    release(env, old);
    log_startup_window_transition(env, "setRootViewController", this, controller);
}

// We only model the single main screen
- (id)screen {
    msg_class![env; UIScreen mainScreen]
}
- (())setScreen:(id)screen {
    log_dbg!("[(UIWindow*){:?} setScreen:{:?}]", this, screen);
}

// UIResponder implementation
// From the Apple UIView docs regarding [UIResponder nextResponder]:
// "UIWindow returns the application object."
- (id)nextResponder {
    msg_class![env; UIApplication sharedApplication]
}

- (())addSubview:(id)view {
    mount_window_child(env, this, view, true, |env| {
        () = msg_super![env; this addSubview:view];
    });
}

// Sibling transitions preserve guest geometry. A newly attached
// controller still receives the same appearance callbacks as addSubview:.
- (())insertSubview:(id)view belowSubview:(id)sibling {
    retain(env, sibling);
    mount_window_child(env, this, view, false, |env| {
        // viewWillAppear: can detach the reference view.
        if env.objc.borrow::<UIViewHostObject>(this).subviews.contains(&sibling) {
            () = msg_super![env; this insertSubview:view belowSubview:sibling];
        }
    });
    release(env, sibling);
}

// Sibling transitions preserve guest geometry. A newly attached
// controller still receives the same appearance callbacks as addSubview:.
- (())insertSubview:(id)view aboveSubview:(id)sibling {
    retain(env, sibling);
    mount_window_child(env, this, view, false, |env| {
        // viewWillAppear: can detach the reference view.
        if env.objc.borrow::<UIViewHostObject>(this).subviews.contains(&sibling) {
            () = msg_super![env; this insertSubview:view aboveSubview:sibling];
        }
    });
    release(env, sibling);
}

- (())insertSubview:(id)view atIndex:(i32)index {
    if !env.options.rotate_indexed_window || view == nil ||
        env.objc.borrow::<UIViewHostObject>(view).superview == this {
        () = msg_super![env; this insertSubview:view atIndex:index];
        return;
    }
    mount_window_child(env, this, view, true, |env| {
        () = msg_super![env; this insertSubview:view atIndex:index];
    });
}

- (CGPoint)convertPoint:(CGPoint)point
             fromWindow:(id)other { // UIWindow*
    let this_layer: id = msg![env; this layer];
    // Resolves to nil if other is nil.
    let other_layer: id = msg![env; other layer];
    msg![env; this_layer convertPoint:point fromLayer:other_layer]
}
- (CGPoint)convertPoint:(CGPoint)point
               toWindow:(id)other { // UIWindow*
    let this_layer: id = msg![env; this layer];
    // Resolves to nil if other is nil.
    let other_layer: id = msg![env; other layer];
    msg![env; this_layer convertPoint:point toLayer:other_layer]
}

- (CGFloat)windowLevel {
    let state = &env.framework_state.uikit.ui_view.ui_window;
    if let Some((_, level)) = state.window_levels.iter().rev().find(|(w, _)| *w == this) {
        *level
    } else {
        // Default: normal level
        0.0
    }
}

- (())setWindowLevel:(CGFloat)level {
    let state = &mut env.framework_state.uikit.ui_view.ui_window;

    if let Some((_, stored_level)) = state.window_levels.iter_mut().find(|(w, _)| *w == this) {
        if *stored_level == level { return; }
        *stored_level = level;
    } else {
        state.window_levels.push((this, level));
    }

    log_dbg!("[(UIWindow*){:?} setWindowLevel:{}]", this, level);

    order_front(state, this);
}

@end

};

/// Window life-cycle notifications
/// TODO: more notifications
const UIWindowDidBecomeKeyNotification: &str = "UIWindowDidBecomeKeyNotification";
const UIWindowDidResignKeyNotification: &str = "UIWindowDidResignKeyNotification";
/// Keyboard notifications
/// TODO: more keyboard notifications
// Notification identities and payload keys are required to install
// observers. Only a real keyboard geometry change should emit the event.
pub const UIKeyboardWillChangeFrameNotification: &str = "UIKeyboardWillChangeFrameNotification";
pub const UIKeyboardDidChangeFrameNotification: &str = "UIKeyboardDidChangeFrameNotification";
pub const UIKeyboardFrameBeginUserInfoKey: &str = "UIKeyboardFrameBeginUserInfoKey";
pub const UIKeyboardFrameEndUserInfoKey: &str = "UIKeyboardFrameEndUserInfoKey";
pub const UIKeyboardWillShowNotification: &str = "UIKeyboardWillShowNotification";
pub const UIKeyboardDidShowNotification: &str = "UIKeyboardDidShowNotification";
pub const UIKeyboardWillHideNotification: &str = "UIKeyboardWillHideNotification";
pub const UIKeyboardDidHideNotification: &str = "UIKeyboardDidHideNotification";
pub const UIKeyboardBoundsUserInfoKey: &str = "UIKeyboardBoundsUserInfoKey";
pub const UIKeyboardAnimationDurationUserInfoKey: &str =
    "UIKeyboardAnimationDurationUserInfoKey";
pub const UIKeyboardAnimationCurveUserInfoKey: &str = "UIKeyboardAnimationCurveUserInfoKey";

pub const CONSTANTS: ConstantExports = &[
    (
        "_UIWindowDidBecomeKeyNotification",
        HostConstant::NSString(UIWindowDidBecomeKeyNotification),
    ),
    (
        "_UIWindowDidResignKeyNotification",
        HostConstant::NSString(UIWindowDidResignKeyNotification),
    ),
    (
        "_UIKeyboardWillChangeFrameNotification",
        HostConstant::NSString(UIKeyboardWillChangeFrameNotification),
    ),
    (
        "_UIKeyboardDidChangeFrameNotification",
        HostConstant::NSString(UIKeyboardDidChangeFrameNotification),
    ),
    (
        "_UIKeyboardFrameBeginUserInfoKey",
        HostConstant::NSString(UIKeyboardFrameBeginUserInfoKey),
    ),
    (
        "_UIKeyboardFrameEndUserInfoKey",
        HostConstant::NSString(UIKeyboardFrameEndUserInfoKey),
    ),
    (
        "_UIKeyboardWillShowNotification",
        HostConstant::NSString(UIKeyboardWillShowNotification),
    ),
    (
        "_UIKeyboardDidShowNotification",
        HostConstant::NSString(UIKeyboardDidShowNotification),
    ),
    (
        "_UIKeyboardWillHideNotification",
        HostConstant::NSString(UIKeyboardWillHideNotification),
    ),
    (
        "_UIKeyboardDidHideNotification",
        HostConstant::NSString(UIKeyboardDidHideNotification),
    ),
    (
        "_UIKeyboardBoundsUserInfoKey",
        HostConstant::NSString(UIKeyboardBoundsUserInfoKey),
    ),
    (
        "_UIKeyboardAnimationDurationUserInfoKey",
        HostConstant::NSString(UIKeyboardAnimationDurationUserInfoKey),
    ),
    (
        "_UIKeyboardAnimationCurveUserInfoKey",
        HostConstant::NSString(UIKeyboardAnimationCurveUserInfoKey),
    ),
    (
        "_UIWindowLevelNormal",
        HostConstant::Custom(|env| env.mem.alloc_and_write(0.0f32).cast().cast_const()),
    ),
    (
        "_UIWindowLevelStatusBar",
        HostConstant::Custom(|env| env.mem.alloc_and_write(1000.0f32).cast().cast_const()),
    ),
    (
        "_UIWindowLevelAlert",
        HostConstant::Custom(|env| env.mem.alloc_and_write(2000.0f32).cast().cast_const()),
    ),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phase29_rejected_turn_requires_guest_rotation_during_query() {
        use crate::window::DeviceOrientation::{LandscapeLeft as L, LandscapeRight as R, Portrait as P};
        let policy = [true, false, false, false];
        for (a,b) in [(L,R),(R,L)] {
            let both = [false, false, true, true];
            assert!(landscape_query_reversed(a, b, both));
            assert!(!landscape_query_reversed(a, a, both));
            assert!(!landscape_query_reversed(a, P, both));
            assert!(!landscape_query_reversed(a, b, [false,false,true,false]));
            assert!(!landscape_query_reversed(a, b, policy));
            assert!(restore_self_rotation(a, Some(a), b, policy));
            assert!(!restore_self_rotation(a, None, b, policy));
            assert!(!restore_self_rotation(a, Some(a), a, policy));
            assert!(!restore_self_rotation(a, Some(a), P, policy));
            assert!(!restore_self_rotation(a, Some(a), b, [true,false,true,true]));
        }
    }

    #[test]
    fn phase25_nib_window_resizes_only_when_requested() {
        use crate::frameworks::core_graphics::CGSize;
        let env = &mut crate::Environment::new_fake_for_test_with_thread();
        env.bundle.set_fake_identity_for_test();
        let stack = env.mem.alloc(0x10000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let design = CGRect {
            origin: CGPoint::default(),
            size: CGSize { width: 768.0, height: 1024.0 },
        };
        let phone = CGRect {
            origin: CGPoint::default(),
            size: CGSize { width: 320.0, height: 480.0 },
        };
        let allocated: id = msg_class![env; UIWindow alloc];
        let window: id = msg![env; allocated initWithFrame:design];
        apply_nib_screen(env, window, false, |_| panic!("unexpected screen query"));
        let untouched: CGRect = msg![env; window frame];
        assert_eq!(untouched, design);
        for _ in 0..2 {
            apply_nib_screen(env, window, true, |_| phone);
            let frame: CGRect = msg![env; window frame];
            let bounds: CGRect = msg![env; window bounds];
            let center: CGPoint = msg![env; window center];
            assert_eq!(frame, phone);
            assert_eq!(bounds, phone);
            assert_eq!(center, CGPoint { x: 160.0, y: 240.0 });
        }
        () = msg![env; window release];
        () = msg![env; pool drain];
        env.mem.free(stack);
    }

    #[test]
    fn phase28_key_visible_raises_within_level_only() {
        let env = &mut crate::Environment::new_fake_for_test_with_thread();
        env.bundle.set_fake_identity_for_test();
        let stack = env.mem.alloc(0x10000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let a: id = msg_class![env; UIWindow new];
        let high: id = msg_class![env; UIWindow new];
        () = msg![env; high setWindowLevel:1000.0f32];
        let b: id = msg_class![env; UIWindow new];
        () = msg![env; a makeKeyWindow];
        assert_eq!(env.framework_state.uikit.ui_view.ui_window.windows, [a,b,high]);
        () = msg![env; a makeKeyAndVisible];
        () = msg![env; a makeKeyAndVisible];
        assert_eq!(env.framework_state.uikit.ui_view.ui_window.windows, [b,a,high]);
        () = msg![env; b makeKeyAndVisible];
        assert_eq!(env.framework_state.uikit.ui_view.ui_window.windows, [a,b,high]);
        release(env, b);
        release(env, high);
        release(env, a);
        release(env, pool);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = 0;
        env.mem.free(stack);
    }

    #[test]
    fn phase20_launch_layout_is_automatic_visible_and_once() {
        use crate::frameworks::core_animation::ca_layer::set_launch_storage;
        let env = &mut crate::Environment::new_fake_for_test_with_thread();
        env.bundle.set_fake_identity_for_test();
        let stack = env.mem.alloc(0x10000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let window: id = msg_class![env; UIWindow new];
        let parent: id = msg_class![env; UIView new];
        let child: id = msg_class![env; UIView new];
        () = msg![env; window addSubview:parent];
        () = msg![env; parent addSubview:child];
        let mut bounds = crate::frameworks::core_graphics::cg_geometry::CGRectZero;
        bounds.size.width = 480.0;
        bounds.size.height = 320.00003;
        () = msg![env; child setBounds:bounds];
        let layer = env.objc.borrow::<UIViewHostObject>(child).layer;
        let scale = env.options.scale_hack.get();
        let portrait = Some((320 * scale, 480 * scale));
        assert!(env.options.layout_swapped_drawable);
        env.options.layout_swapped_drawable = false;
        set_launch_storage(env, layer, portrait);
        () = msg![env; window makeKeyAndVisible];
        assert!(env.objc.borrow::<UIViewHostObject>(child).needs_layout);
        env.options.layout_swapped_drawable = true;
        set_launch_storage(env, layer, portrait);
        () = msg![env; parent setHidden:true];
        assert!(!swapped_descendant(env, window, 0));
        () = msg![env; parent setHidden:false];
        set_launch_storage(env, layer, None);
        assert!(!swapped_descendant(env, window, 0));
        set_launch_storage(env, layer, portrait);
        assert!(swapped_descendant(env, window, 0));
        () = msg![env; window makeKeyAndVisible];
        assert!(!env.framework_state.uikit.ui_view.ui_window.launch_layout_closed);
        assert!(env.framework_state.uikit.ui_view.ui_window.launch_drawable_refit);
        assert!(!env.objc.borrow::<UIViewHostObject>(child).needs_layout);
        () = msg![env; child setNeedsLayout];
        () = msg![env; window makeKeyAndVisible];
        assert!(env.objc.borrow::<UIViewHostObject>(child).needs_layout);
        release(env, child);
        release(env, parent);
        release(env, window);
        () = msg![env; pool drain];
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = 0;
        env.mem.free(stack);
    }

    #[cfg(windows)]
    #[test]
    fn phase13_launch_events_are_once_and_stop_on_replacement_or_detach() {
        use crate::frameworks::uikit::ui_view_controller::claim_first_mount;
        let env = &mut crate::Environment::new_fake_for_test_with_thread();
        env.bundle.set_fake_identity_for_test();
        let stack = env.mem.alloc(0x10000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        for mode in 0..3i32 {
            let window: id = msg_class![env; UIWindow new];
            let child: id = msg_class![env; UIView new];
            let vc: id = msg_class![env; LaunchRotationProbe new];
            () = msg![env; window addSubview:child];
            () = msg![env; vc setView:child];
            () = msg![env; child setTag:mode];
            let before: u32 = msg![env; child retainCount];
            assert!(claim_first_mount(env, vc));
            notify_launch_rotation(env, window, vc, child, 3, |env| {
                assert_ne!(mode, 1);
                let tag: i32 = msg![env; child tag];
                assert_eq!(tag, 11);
                if mode == 2 {
                    () = msg![env; child removeFromSuperview];
                } else {
                    () = msg![env; child setTag:12i32];
                }
            });
            let final_tag: i32 = msg![env; child tag];
            assert_eq!(final_tag, [13, 1, 11][mode as usize]);
            let after: u32 = msg![env; child retainCount];
            assert_eq!(after + u32::from(mode != 0), before);
            assert!(!claim_first_mount(env, vc));
            for item in [vc, child, window] { release(env, item); }
        }
        () = msg![env; pool drain];
    }

    #[test]
    fn phase28_window_sibling_transition_appears_once_without_reordering_callbacks() {
        let env = &mut crate::Environment::new_fake_for_test_with_thread();
        env.bundle.set_fake_identity_for_test();
        let stack = env.mem.alloc(0x10000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        for above in [false, true] {
            let window: id = msg_class![env; UIWindow new];
            let view: id = msg_class![env; UIView new];
            let cover: id = msg_class![env; UIView new];
            let vc: id = msg_class![env; RootAppearanceProbe new];
            () = msg![env; vc setView:view];
            () = msg![env; window addSubview:cover];
            for top in [above, !above] {
                if top {
                    () = msg![env; window insertSubview:view aboveSubview:cover];
                } else {
                    () = msg![env; window insertSubview:view belowSubview:cover];
                }
                let expected = if top { [cover, view] } else { [view, cover] };
                assert_eq!(env.objc.borrow::<UIViewHostObject>(window).subviews, expected);
                let tag: i32 = msg![env; view tag];
                assert_eq!(tag, 110);
            }
            for item in [vc, view, cover, window] { release(env, item); }
        }
        () = msg![env; pool drain];
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = 0;
        env.mem.free(stack);
    }

    #[test]
    fn phase26c_visual_indexed_window_mount_retains_order_and_appears_once() {
        let env = &mut crate::Environment::new_fake_for_test_with_thread();
        env.bundle.set_fake_identity_for_test();
        let stack = env.mem.alloc(0x10000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        assert!(env.options.rotate_indexed_window);
        env.options.rotate_indexed_window = false;
        for enabled in [false, true] {
            if enabled {
                assert_eq!(env.options.parse_argument("--rotate-indexed-window"), Ok(true));
            }
            let window: id = msg_class![env; UIWindow new];
            let view: id = msg_class![env; UIView new];
            let cover: id = msg_class![env; UIView new];
            let vc: id = msg_class![env; RootAppearanceProbe new];
            () = msg![env; vc setView:view];
            let before: u32 = msg![env; view retainCount];
            () = msg![env; window addSubview:cover];
            () = msg![env; window insertSubview:view atIndex:0i32];
            assert_eq!(env.objc.borrow::<UIViewHostObject>(window).subviews, [view, cover]);
            () = msg![env; window insertSubview:view atIndex:1i32];
            assert_eq!(env.objc.borrow::<UIViewHostObject>(window).subviews, [cover, view]);
            let tag: i32 = msg![env; view tag];
            assert_eq!(tag, if enabled { 110 } else { 0 });
            let after: u32 = msg![env; view retainCount];
            assert_eq!(after, before + 1);
            for item in [vc, view, cover, window] { release(env, item); }
        }
        () = msg![env; pool drain];
    }

    #[test]
    fn phase16_root_appearance_survives_reorders_and_stops_on_replacement() {
        let env = &mut crate::Environment::new_fake_for_test_with_thread();
        env.bundle.set_fake_identity_for_test();
        let stack = env.mem.alloc(0x10000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        for mode in 0..=5i32 {
            // Give each fixture an independent 24-event diagnostic budget.
            env.framework_state.uikit.ui_view.ui_window.diagnostic_transition_count = 0;
            let window: id = msg_class![env; UIWindow new];
            let view: id = msg_class![env; UIView new];
            let vc: id = msg_class![env; RootAppearanceProbe new];
            let before: u32 = msg![env; vc retainCount];
            () = msg![env; view setTag:mode];
            if mode != 5 { () = msg![env; window addSubview:view]; }
            () = msg![env; vc setView:view];
            // Mode 5 installs a controller that has already appeared.
            if mode == 5 { () = msg![env; window addSubview:view]; }
            () = msg![env; window setRootViewController:vc];
            let root: id = msg![env; window rootViewController];
            if mode == 4 {
                assert!(root != nil && root != vc);
                let replacement: id = msg![env; root view];
                let tag: i32 = msg![env; replacement tag];
                assert_eq!(tag, 110);
            } else if mode == 2 {
                assert_eq!(root, nil);
            } else if mode == 3 {
                let replacement: id = msg![env; vc view];
                let tag: i32 = msg![env; replacement tag];
                assert_eq!(tag, 0);
            } else {
                assert_eq!(root, vc);
                () = msg![env; window setRootViewController:vc];
                () = msg![env; window addSubview:view];
            }
            let state = &env.framework_state.uikit.ui_view.ui_window;
            assert!(state.installing.is_none());
            assert_eq!(state.diagnostic_transition_count, [3, 3, 4, 3, 5, 3][mode as usize]);
            let tag: i32 = msg![env; view tag];
            assert_eq!(tag, [110, 111, 12, 13, 14, 115][mode as usize]);
            () = msg![env; window setRootViewController:nil];
            let after: u32 = msg![env; vc retainCount];
            assert_eq!(after, before);
            for item in [vc, view, window] { release(env, item); }
        }
        () = msg![env; pool drain];
    }

    #[test]
    fn phase11_readding_attached_view_preserves_geometry_and_ownership() {
        let env = &mut crate::Environment::new_fake_for_test_with_thread();
        env.bundle.set_fake_identity_for_test();
        let stack = env.mem.alloc(0x10000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let window: id = msg_class![env; UIWindow new];
        let child: id = msg_class![env; UIView new];
        let other: id = msg_class![env; UIView new];
        let vc: id = msg_class![env; UIViewController new];
        () = msg![env; window addSubview:child];
        () = msg![env; window addSubview:other];
        () = msg![env; vc setView:child];
        let transform = CGAffineTransform::make_rotation(0.25);
        () = msg![env; child setTransform:transform];
        let count: u32 = msg![env; child retainCount];
        () = msg![env; window addSubview:child];
        () = msg![env; window addSubview:child];
        let after: CGAffineTransform = msg![env; child transform];
        let parent: id = msg![env; child superview];
        let final_count: u32 = msg![env; child retainCount];
        assert_eq!(parent, window);
        assert_eq!(count, final_count);
        assert_eq!(env.objc.borrow::<UIViewHostObject>(window).subviews, [other, child]);
        let (a,b) = (after.a, transform.a);
        assert_eq!(a, b);
        for item in [vc, other, child, window] {
            release(env, item);
        }
        () = msg![env; pool drain];
    }

    #[test]
    fn development_255_landscape_only_controller_selects_landscape_at_launch() {
        assert_eq!(
            choose_initial_controller_orientation(
                UIInterfaceOrientationPortrait,
                [false, false, true, true],
            ),
            Some(UIInterfaceOrientationLandscapeLeft)
        );
    }

    #[test]
    fn development_255_portrait_controller_keeps_portrait_at_launch() {
        assert_eq!(
            choose_initial_controller_orientation(
                UIInterfaceOrientationPortrait,
                [true, false, false, false],
            ),
            Some(UIInterfaceOrientationPortrait)
        );
    }

    #[test]
    fn phase26_landscape_preservation_is_automatic_and_requires_an_exact_conflict() {
        use crate::window::DeviceOrientation::*;
        let mut options = crate::options::Options::default();
        assert!(options.keep_launch_landscape);
        assert_eq!(options.parse_argument("--keep-launch-landscape"), Ok(true));
        assert!(options.keep_launch_landscape && options.compare_missing_string);
        let portrait = [true, false, false, false];
        let left = "UIInterfaceOrientationLandscapeLeft";
        let right = "UIInterfaceOrientationLandscapeRight";
        assert!(explicit_launch_conflict(LandscapeLeft, portrait, false, Some(LandscapeLeft)));
        assert!(!explicit_launch_conflict(LandscapeLeft, portrait, false, None));
        assert!(!explicit_launch_conflict(LandscapeLeft, portrait, false, Some(LandscapeRight)));
        assert!(!explicit_launch_conflict(Portrait, portrait, false, Some(Portrait)));
        assert!(!explicit_launch_conflict(LandscapeLeft, portrait, true, Some(LandscapeLeft)));
        assert!(!explicit_launch_conflict(LandscapeLeft, [true; 4], false, Some(LandscapeLeft)));
        assert!(conflicting_launch_policy(LandscapeLeft, portrait, &[left, right], Some(LandscapeLeft)));
        assert!(!conflicting_launch_policy(LandscapeRight, portrait, &[left], None));
        assert!(!conflicting_launch_policy(LandscapeRight, portrait, &[left], Some(LandscapeLeft)));
        assert!(conflicting_launch_policy(LandscapeRight, portrait, &[left], Some(LandscapeRight)));
        assert!(!conflicting_launch_policy(LandscapeLeft, portrait, &[left], Some(LandscapeLeft)));
        assert!(!conflicting_launch_policy(Portrait, portrait, &[left, right], Some(Portrait)));
        assert!(!conflicting_launch_policy(LandscapeRight, portrait, &[], Some(LandscapeRight)));
        assert!(!conflicting_launch_policy(LandscapeRight, portrait, &[left, "UIInterfaceOrientationPortrait"], Some(LandscapeRight)));
        assert!(!conflicting_launch_policy(LandscapeRight, [true; 4], &[left], Some(LandscapeRight)));
    }

    #[test]
    fn launch_orientation_only_once_for_visible_current_root() {
        let mut state = State::default();
        let pair = (id::from_bits(4), id::from_bits(8));
        state.key_window = Some(pair.0);
        state.root_view_controllers.push(pair);
        state.pending_gl_rotation = Some(pair);
        assert!(!state.take_launch_orientation());
        state.windows.push(pair.0);
        assert!(!state.take_launch_orientation());
        state.pending_gl_rotation = Some(pair);
        assert!(state.take_launch_orientation());
        assert!(!state.take_launch_orientation());
        state.pending_gl_rotation = Some(pair);
        state.root_view_controllers.clear();
        assert!(!state.take_launch_orientation());
        state.root_view_controllers.push(pair);
        state.pending_gl_rotation = Some(pair);
        state.key_window = Some(id::from_bits(12));
        assert!(!state.take_launch_orientation());
        state.key_window = Some(pair.0);
        assert!(!state.take_launch_orientation());
    }

    #[test]
    fn development_255_current_accepted_landscape_orientation_is_preserved() {
        assert_eq!(
            choose_initial_controller_orientation(
                UIInterfaceOrientationLandscapeRight,
                [false, false, true, false],
            ),
            Some(UIInterfaceOrientationLandscapeRight)
        );
    }
}

#[test]
fn phase4_controller_agrees_with_status_and_info_plist() {
    use crate::window::DeviceOrientation::*;
    for (device,expected) in [(Portrait,UIInterfaceOrientationPortrait),(PortraitUpsideDown,UIInterfaceOrientationPortraitUpsideDown),(LandscapeLeft,UIInterfaceOrientationLandscapeRight),(LandscapeRight,UIInterfaceOrientationLandscapeLeft)] {
        assert_eq!(controller_orientation(device, true, [true; 4]),expected);
    }
}

#[test]
fn phase10_either_landscape_preserves_the_device_interface() {
    use crate::window::DeviceOrientation::*;
    let both = [false, false, true, true];
    for (device, expected) in [
        (LandscapeLeft, UIInterfaceOrientationLandscapeRight),
        (LandscapeRight, UIInterfaceOrientationLandscapeLeft),
    ] {
        let current = controller_orientation(device, false, both);
        assert_eq!(current, expected);
        assert_eq!(choose_initial_controller_orientation(current, both), Some(expected));
    }
    for device in [Portrait, PortraitUpsideDown] {
        assert_eq!(controller_orientation(device, false, both),
                   controller_orientation(device, true, both));
    }
    for mask in 0..16 {
        let supports = std::array::from_fn(|i| mask & (1 << i) != 0);
        if supports != both {
            assert_eq!(controller_orientation(LandscapeLeft, false, supports),
                       UIInterfaceOrientationLandscapeLeft);
            assert_eq!(controller_orientation(LandscapeRight, false, supports),
                       UIInterfaceOrientationLandscapeRight);
        }
    }
}

#[cfg(windows)]
#[test]
fn phase12_rotation_event_probe_is_independent() {
    let mut options = crate::options::Options::default();
    assert!(!options.launch_rotation_events);
    assert_eq!(options.parse_argument("--launch-rotation-events"), Ok(true));
    assert!(options.launch_rotation_events);
    assert!(!options.layout_visible_window && !options.preserve_controller_geometry);
}

#[cfg(windows)]
#[test]
fn phase10_visible_layout_is_explicit_and_independent() {
    let mut options = crate::options::Options::default();
    assert!(!options.layout_visible_window);
    assert_eq!(options.parse_argument("--align-controller-orientation"), Ok(true));
    assert!(!options.layout_visible_window);
    assert_eq!(options.parse_argument("--layout-visible-window"), Ok(true));
    assert!(options.layout_visible_window);
    assert!(!options.preserve_controller_geometry);
}


#[test]
fn phase28_frame_observer_names_and_payload_keys_are_exported_once() {
    for key in [
        "UIKeyboardWillChangeFrameNotification",
        "UIKeyboardDidChangeFrameNotification",
        "UIKeyboardFrameBeginUserInfoKey",
        "UIKeyboardFrameEndUserInfoKey",
        "UIKeyboardBoundsUserInfoKey",
    ] {
        let symbol = format!("_{key}");
        let mut definitions = CONSTANTS.iter().filter(|(name, _)| *name == symbol.as_str());
        assert!(matches!(definitions.next(), Some((_, HostConstant::NSString(s))) if *s == key));
        assert!(definitions.next().is_none());
    }
}
