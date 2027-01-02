/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! `UIApplication` and `UIApplicationMain`.

use super::ui_device::*;
use crate::dyld::{export_c_func, ConstantExports, FunctionExports, HostConstant};
use crate::frameworks::core_graphics::cg_geometry::CGRectZero;
use crate::frameworks::core_graphics::{CGPoint, CGRect, CGSize};
use crate::frameworks::foundation::ns_string::{from_rust_string, get_static_str};
use crate::frameworks::foundation::{ns_array, ns_string, NSInteger, NSUInteger};
use crate::mem::MutPtr;
use crate::objc::{
    autorelease, id, msg, msg_class, nil, objc_classes, release, retain, todo_objc_setter,
    msg_send, ClassExports, HostObject, NSZonePtr, SEL,
};
use crate::window::DeviceOrientation;
use crate::Environment;

#[derive(Default)]
pub struct State {
    /// [UIApplication sharedApplication]
    shared_application: Option<id>,
    pub(super) status_bar_hidden: bool,
    is_active: bool,
    remote_notification_types: UIRemoteNotificationType,
}

struct UIApplicationHostObject {
    delegate: id,
    delegate_is_retained: bool,
    scheduled_local_notifications: Vec<id>,
}
impl HostObject for UIApplicationHostObject {}

pub type UIInterfaceOrientation = UIDeviceOrientation;
#[allow(unused)]
pub const UIInterfaceOrientationPortrait: UIInterfaceOrientation = UIDeviceOrientationPortrait;
#[allow(unused)]
pub const UIInterfaceOrientationPortraitUpsideDown: UIInterfaceOrientation =
    UIDeviceOrientationPortraitUpsideDown;
// These are intentionally swapped and documented as such (the UI on the device
// rotates in the opposite direction to how the device is rotated).
pub const UIInterfaceOrientationLandscapeLeft: UIInterfaceOrientation =
    UIDeviceOrientationLandscapeRight;
pub const UIInterfaceOrientationLandscapeRight: UIInterfaceOrientation =
    UIDeviceOrientationLandscapeLeft;

type UIRemoteNotificationType = NSUInteger;
type UIStatusBarAnimation = NSInteger;
type UIStatusBarStyle = NSInteger;

pub const CLASSES: ClassExports = objc_classes! {

(env, this, _cmd);

@implementation UIApplication: UIResponder

// This should only be called by UIApplicationMain
+ (id)allocWithZone:(NSZonePtr)_zone {
    let host_object = Box::new(UIApplicationHostObject {
        delegate: nil,
        delegate_is_retained: false,
        scheduled_local_notifications: Vec::new(),
    });
    env.objc.alloc_static_object(this, host_object, &mut env.mem)
}

+ (id)sharedApplication {
    env.framework_state.uikit.ui_application.shared_application.unwrap_or(nil)
}

// No background execution service is provided. Return the same invalid
// token as the exported UIBackgroundTaskInvalid, without retaining the block.
- (())sendEvent:(id)event {
    crate::frameworks::uikit::ui_touch::send_to_windows(env, event);
}

- (u32)beginBackgroundTaskWithExpirationHandler:(id)_handler {
    u32::MAX
}
- (())endBackgroundTask:(u32)token {
    assert_eq!(token, u32::MAX, "Unknown background task");
}

// This should only be called by UIApplicationMain
- (id)init {
    assert!(env.framework_state.uikit.ui_application.shared_application.is_none());
    env.framework_state.uikit.ui_application.shared_application = Some(this);
    this
}

// This is a singleton, it shouldn't be deallocated.
- (id)retain { this }
- (id)autorelease { this }
- (())release {}

- (bool)sendAction:(SEL)action
                to:(id)target
              from:(id)sender
          forEvent:(id)event {
    if action.is_null() {
        return false;
    }
    let mut receiver = target;
    if receiver == nil {
        receiver = env.framework_state.uikit.ui_responder.first_responder;
        if receiver == nil {
            receiver = msg![env; this keyWindow];
        }
        if receiver == nil {
            receiver = this;
        }
        let mut seen = std::collections::HashSet::new();
        loop {
            if receiver == nil || !seen.insert(receiver) {
                return false;
            }
            if msg![env; receiver respondsToSelector:action] {
                break;
            }
            receiver = msg![env; receiver nextResponder];
        }
    } else if !msg![env; receiver respondsToSelector:action] {
        return false;
    }
    // As with UIControl, use the selector's actual arity for host dispatch.
    match action.as_str(&env.mem).bytes().filter(|&b| b == b':').count() {
        0 => { () = msg_send(env, (receiver, action)); }
        1 => { () = msg_send(env, (receiver, action, sender)); }
        2 => { () = msg_send(env, (receiver, action, sender, event)); }
        _ => return false,
    }
    true
}

- (id)delegate {
    env.objc.borrow::<UIApplicationHostObject>(this).delegate
}
- (())setDelegate:(id)delegate { // something implementing UIApplicationDelegate
    let host_object = env.objc.borrow_mut::<UIApplicationHostObject>(this);
    // This property is quasi-non-retaining: https://stackoverflow.com/a/14271150/736162
    let old_delegate = std::mem::replace(&mut host_object.delegate, delegate);
    if host_object.delegate_is_retained {
        host_object.delegate_is_retained = false;
        if delegate != old_delegate {
            release(env, old_delegate);
        }
    }
}

- (bool)isStatusBarHidden {
    env.framework_state.uikit.ui_application.status_bar_hidden
}
- (())setStatusBarHidden:(bool)hidden {
    env.framework_state.uikit.ui_application.status_bar_hidden = hidden;
}
- (())setStatusBarHidden:(bool)hidden
                animated:(bool)_animated {
    // TODO: animation
    msg![env; this setStatusBarHidden:hidden]
}
- (())setStatusBarHidden:(bool)hidden
           withAnimation:(UIStatusBarAnimation)_animation {
    // TODO: animation
    msg![env; this setStatusBarHidden:hidden]
}

- (())setStatusBarStyle:(UIStatusBarStyle)style {
    todo_objc_setter!(this, style);
}
- (())setStatusBarStyle:(UIStatusBarStyle)style
               animated:(bool)_animated {
    // TODO: animation
    msg![env; this setStatusBarStyle:style]
}

// The animated setter currently performs its rotation synchronously.
- (f64)statusBarOrientationAnimationDuration {
    0.0
}

- (UIInterfaceOrientation)statusBarOrientation {
    match env.window().current_rotation() {
        DeviceOrientation::Portrait => UIDeviceOrientationPortrait,
        DeviceOrientation::PortraitUpsideDown => UIDeviceOrientationPortraitUpsideDown,
        DeviceOrientation::LandscapeLeft => UIDeviceOrientationLandscapeLeft,
        DeviceOrientation::LandscapeRight => UIDeviceOrientationLandscapeRight
    }
}
- (())setStatusBarOrientation:(UIInterfaceOrientation)orientation {
    let prev_orientation = env.window().current_rotation();
    if orientation == UIInterfaceOrientationPortrait
        && matches!(prev_orientation, DeviceOrientation::LandscapeLeft | DeviceOrientation::LandscapeRight)
        && super::ui_view::ui_window::locked_launch_landscape(env)
    {
        if env.options.display_trace { echo!("Kept landscape-only drawable during launch status bar update"); }
        return;
    }
    env.on_parent_stack_in_coroutine(|window, _| {window.rotate_device(match orientation {
        UIDeviceOrientationPortrait => DeviceOrientation::Portrait,
        UIDeviceOrientationPortraitUpsideDown => DeviceOrientation::PortraitUpsideDown,
        UIDeviceOrientationLandscapeLeft => DeviceOrientation::LandscapeLeft,
        UIDeviceOrientationLandscapeRight => DeviceOrientation::LandscapeRight,
        _ => unimplemented!("Orientation {} not handled yet", orientation),
    })});
    if !env.framework_state.uikit.ui_view.ui_window.launch_layout_closed {
        env.framework_state.uikit.ui_view.ui_window.requested_launch_rotation = Some(env.window().current_rotation());
    }
    if env.options.keep_launch_landscape {
        let current = env.window().current_rotation();
        let state = &mut env.framework_state.uikit.ui_view.ui_window;
        if state.launch_layout_closed && !state.first_game_present {
            state.late_rotation = Some(current);
        }
    }
    let current = env.window().current_rotation();
    if prev_orientation != current {
        super::ui_view::ui_window::reconcile_launch_drawable(env, prev_orientation, current);
        generate_device_orientation_notification(env);
    }
}
- (())setStatusBarOrientation:(UIInterfaceOrientation)orientation
                     animated:(bool)_animated {
    // TODO: animation
    msg![env; this setStatusBarOrientation:orientation]
}

- (bool)isIdleTimerDisabled {
    !env.window().is_screen_saver_enabled()
}
- (())setIdleTimerDisabled:(bool)disabled {
    env.on_parent_stack_in_coroutine(|window, _| window.set_screen_saver_enabled(!disabled))
}

- (())setNetworkActivityIndicatorVisible:(bool)visible {
    todo_objc_setter!(this, visible);
}

- (CGRect)statusBarFrame {
    if env.framework_state.uikit.ui_application.status_bar_hidden {
        return CGRectZero;
    }

    // The frame is in screen coordinates, which are always portrait on
    // iPhone OS, so in landscape the bar is a strip down one side.
    let bar_height = 20.0;
    let (width, height) = env.window.as_ref().unwrap().device_family().portrait_size();
    let (width, height) = (width as f32, height as f32);
    let current_rotation = env.window.as_ref().unwrap().current_rotation();

    let (x, y, w, h) = match current_rotation {
        DeviceOrientation::Portrait => (0.0, 0.0, width, bar_height),
        DeviceOrientation::PortraitUpsideDown => (0.0, height - bar_height, width, bar_height),
        // Home button on the right
        DeviceOrientation::LandscapeLeft => (width - bar_height, 0.0, bar_height, height),
        // Home button on the left
        DeviceOrientation::LandscapeRight => (0.0, 0.0, bar_height, height),
    };

    CGRect {
        origin: CGPoint { x, y },
        size: CGSize { width: w, height: h },
    }
}

- (bool)openURL:(id)url { // NSURL
    #[cfg(windows)]
    if crate::phase1::automated() {
        echo!("Pilot blocked an external URL before host dispatch. Stopping this replay.");
        crate::window::set_picker_return_reason(crate::window::PickerReturnReason::ExternalUrl);
        env.return_to_app_picker = true;
        return false;
    }

    // Already quitting: Super Monkey Ball keeps opening the URL every frame!
    if env.return_to_app_picker {
        return true;
    }
    let ns_string = msg![env; url absoluteString];
    let url_string = ns_string::to_rust_string(env, ns_string);
    if let Err(e) = crate::window::open_url(env, &url_string) {
        echo!("App opened URL {:?} unsuccessfully ({}), quitting.", url_string, e);
    } else {
        echo!("App opened URL {:?}, quitting.", url_string);
    }

    // iPhone OS doesn't really do multitasking, so the app expects to close
    // when a URL is opened. Super Monkey Ball doesn't check whether opening
    // failed, so it's probably best to always quit. Return to the app picker
    // rather than exiting: on iOS the URL is opened later, from the run loop,
    // so exiting now would stop it from opening at all.
    crate::window::set_picker_return_reason(crate::window::PickerReturnReason::ExternalUrl);
    notify_will_terminate(env);
    env.return_to_app_picker = true;
    true
}

- (bool)canOpenURL:(id)url { // NSURL
    if url == nil {
        return false;
    }
    let absolute: id = msg![env; url absoluteString];
    if absolute == nil {
        return false;
    }
    let value = ns_string::to_rust_string(env, absolute);
    let Some((scheme, remainder)) = value.split_once(':') else {
        return false;
    };
    // Report the caller's own declared callback schemes without claiming
    // any external application is installed or opening a host URL.
    if env.bundle.declares_url_scheme(scheme) {
        return true;
    }
    if remainder.is_empty() {
        return false;
    }
    matches!(
        scheme.to_ascii_lowercase().as_str(),
        "http" | "https" | "mailto" | "tel"
    )
}

// TODO: ignore touches
-(())beginIgnoringInteractionEvents {
    log!("TODO: ignoring beginIgnoringInteractionEvents");
}
- (bool)isIgnoringInteractionEvents {
    false
}
-(())endIgnoringInteractionEvents {
    log!("TODO: ignoring endIgnoringInteractionEvents");
}

- (id)keyWindow {
    let Some(key_window) = env
        .framework_state
        .uikit
        .ui_view
        .ui_window
        .key_window else {
        return nil;
    };
    assert!(env
        .framework_state
        .uikit
        .ui_view
        .ui_window
        .windows
        .contains(&key_window));
    key_window
}

- (id)windows {
    let windows: Vec<id> = (*env
        .framework_state
        .uikit
        .ui_view
        .ui_window
        .windows).to_vec();
    for window in &windows {
        retain(env, *window);
    }
    let windows = ns_array::from_vec(env, windows);
    #[cfg(windows)]
    if env.options.display_trace && crate::phase1::automated() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static SNAPSHOTS: AtomicUsize = AtomicUsize::new(0);
        if SNAPSHOTS.fetch_add(1, Ordering::Relaxed) < 4 {
            crate::frameworks::foundation::ns_autorelease_pool::trace_snapshot(env, windows);
        }
    }
    autorelease(env, windows)
}

- (())registerForRemoteNotificationTypes:(UIRemoteNotificationType)types {
    env.framework_state.uikit.ui_application.remote_notification_types = types;
}
- (UIRemoteNotificationType)enabledRemoteNotificationTypes {
    env.framework_state.uikit.ui_application.remote_notification_types
}
- (())unregisterForRemoteNotifications {
    env.framework_state.uikit.ui_application.remote_notification_types = 0;
}

- (NSInteger)applicationIconBadgeNumber {
    0 // default value
}
- (())setApplicationIconBadgeNumber:(NSInteger)bn {
    log!("TODO: ignoring setApplicationIconBadgeNumber:{}", bn);
}

- (bool)applicationSupportsShakeToEdit {
    true // default value
}
- (())setApplicationSupportsShakeToEdit:(bool)enable {
    log!("TODO: ignoring setApplicationSupportsShakeToEdit:{}", enable);
}

// UIResponder implementation
// From the Apple UIView docs regarding [UIResponder nextResponder]:
// "The shared UIApplication object normally returns nil, but it returns its
//  app delegate if that object is a subclass of UIResponder and hasnÃ¢â‚¬â„¢t
//  already been called to handle the event."
- (id)nextResponder {
    let delegate = msg![env; this delegate];
    if delegate == nil { return nil; }
    let app_delegate_class = msg![env; delegate class];
    let ui_responder_class = env.objc.get_known_class("UIResponder", &mut env.mem);
    if env.objc.class_is_subclass_of(app_delegate_class, ui_responder_class) {
        // TODO: Send nil if it's already been called to handle the event
        delegate
    } else {
        nil
    }
}

- (())cancelAllLocalNotifications {
    let notifications = std::mem::take(
        &mut env.objc.borrow_mut::<UIApplicationHostObject>(this).scheduled_local_notifications,
    );
    for notification in notifications {
        release(env, notification);
    }
}
- (())scheduleLocalNotification:(id)local_notif { // UILocalNotification *
    assert_ne!(local_notif, nil);
    retain(env, local_notif);
    env.objc
        .borrow_mut::<UIApplicationHostObject>(this)
        .scheduled_local_notifications
        .push(local_notif);
}
- (id)scheduledLocalNotifications {
    let notifications = env
        .objc
        .borrow::<UIApplicationHostObject>(this)
        .scheduled_local_notifications
        .clone();
    for notification in &notifications {
        retain(env, *notification);
    }
    let snapshot = ns_array::from_vec(env, notifications);
    autorelease(env, snapshot)
}
- (())cancelLocalNotification:(id)local_notif {
    let removed = {
        let scheduled = &mut env
            .objc
            .borrow_mut::<UIApplicationHostObject>(this)
            .scheduled_local_notifications;
        scheduled
            .iter()
            .position(|&candidate| candidate == local_notif)
            .map(|position| scheduled.remove(position))
    };
    if let Some(removed) = removed {
        release(env, removed);
    }
}

@end

};

// Registration is weak. An earlier layout callback can remove another
// view and drain its last owner. As in UIView.layoutIfNeeded, pin this
// finite snapshot before delivering any callbacks and release as we go.
// New views join regular layout, never this already-started pass.
fn visit_launch_views(env: &mut Environment, mut visit: impl FnMut(&mut Environment, id)) {
    let registry = &env.framework_state.uikit.ui_view;
    // layoutIfNeeded walks the children itself. Unattached staging views
    // have no hierarchy to render until the application installs them.
    let views = if env.options.test_mounted_layout {
        registry.ui_window.windows.clone()
    } else {
        registry.views.clone()
    };
    for &view in &views {
        retain(env, view);
    }
    for view in views {
        visit(env, view);
        release(env, view);
    }
}

/// `UIApplicationMain`, the entry point of the application.
///
/// This function should never return.
pub(super) fn UIApplicationMain(
    env: &mut Environment,
    _argc: i32,
    _argv: MutPtr<MutPtr<u8>>,
    principal_class_name: id, // NSString*
    delegate_class_name: id,  // NSString*
) {
    // UIKit creates and drains autorelease pools when handling events.
    // It's not clear what granularity this should happen with, but this
    // granularity has already caught several bugs. :)

    let ui_application = {
        let pool: id = msg_class![env; NSAutoreleasePool new];

        let principal_class = if principal_class_name != nil {
            let name = ns_string::to_rust_string(env, principal_class_name);
            env.objc.get_known_class(&name, &mut env.mem)
        } else {
            env.objc.get_known_class("UIApplication", &mut env.mem)
        };
        let ui_application: id = msg![env; principal_class new];

        let device_family = env.options.device_family;
        let main_nib_filename = env
            .bundle
            .main_nib_filename(device_family)
            .map(str::to_owned);
        if let Some(main_nib_filename) = main_nib_filename {
            let ns_main_nib_filename = from_rust_string(env, main_nib_filename.clone());
            // We need to check first if main nib file exists,
            // as `UINib nibWithNibName:bundle:` will crash on nonexistent
            // nib otherwise
            let type_: id = get_static_str(env, "nib");
            let bundle: id = msg_class![env; NSBundle mainBundle];
            let res: id = msg![env; bundle pathForResource:ns_main_nib_filename ofType:type_];
            if res != nil {
                log!(
                    "Loading main nib {:?} from {:?}",
                    main_nib_filename,
                    ns_string::to_rust_string(env, res)
                );
                let nib: id = msg_class![env; UINib nibWithNibName:ns_main_nib_filename bundle:nil];
                release(env, ns_main_nib_filename);
                let _: id = msg![env; nib instantiateWithOwner:ui_application
                                               options:nil];
                // A main nib may supply the only application window before
                // the delegate asks for keyWindow to install its root view.
                let windows = &env.framework_state.uikit.ui_view.ui_window;
                if let [window] = windows.windows.as_slice() {
                    let window = *window;
                    let has_key = windows.key_window.is_some();
                    let count = windows.windows.len();
                    {
                        let level: f32 = msg![env; window windowLevel];
                        let hidden: bool = msg![env; window isHidden];
                        if main_nib_needs_key(has_key, count, level, hidden) {
                            () = msg![env; window makeKeyWindow];
                        }
                    }
                }
            } else {
                log!(
                    "Warning: couldn't load main nib file {:?}",
                    main_nib_filename
                );
            }
        }

        if env.bundle.status_bar_hidden() {
            let _: () = msg![env; ui_application setStatusBarHidden:true];
        }

        let delegate: id = msg![env; ui_application delegate];
        if delegate != nil {
            // The delegate was created while loading the nib file.
            // Retain it so it doesn't get deallocated when the autorelease pool
            // is drained. (See discussion in `setDelegate:`.)
            env.objc
                .borrow_mut::<UIApplicationHostObject>(ui_application)
                .delegate_is_retained = true;
            retain(env, delegate);
        } else {
            assert!(delegate_class_name != nil);
            if msg![env; delegate_class_name isEqual:principal_class_name] {
                // If same non-nil class name is used for both principal and
                // delegate, it means that app is using itself as a delegate
                let _: () = msg![env; ui_application setDelegate:ui_application];
            } else {
                // We have to construct the delegate.
                let name = ns_string::to_rust_string(env, delegate_class_name);
                let class = env.objc.get_known_class(&name, &mut env.mem);
                let delegate: id = msg![env; class new];
                let _: () = msg![env; ui_application setDelegate:delegate];
                assert!(delegate != nil);
            }
        };
        // We can't hang on to the delegate, the guest app may change it at any
        // time.

        let _: () = msg![env; pool drain];

        ui_application
    };

    {
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let delegate: id = msg![env; ui_application delegate];
        env.diagnostic_campaign_event(
            "application-lifecycle",
            "launch-delegate-entry application,delegate",
            [ui_application.to_bits(), delegate.to_bits(), 0, 0, 0, 0, 0, 0],
        );
        // iOS 3+ apps usually use application:didFinishLaunchingWithOptions:,
        // and it seems to be prioritized over applicationDidFinishLaunching:.
        if env.objc.object_has_method_named(
            &env.mem,
            delegate,
            "application:didFinishLaunchingWithOptions:",
        ) {
            let empty_dict: id = msg_class![env; NSDictionary dictionary];
            () = msg![env; delegate application:ui_application didFinishLaunchingWithOptions:empty_dict];
        } else if env.objc.object_has_method_named(
            &env.mem,
            delegate,
            "applicationDidFinishLaunching:",
        ) {
            () = msg![env; delegate applicationDidFinishLaunching:ui_application];
        }
        env.diagnostic_campaign_event(
            "application-lifecycle",
            "launch-delegate-return application,delegate",
            [ui_application.to_bits(), delegate.to_bits(), 0, 0, 0, 0, 0, 0],
        );

        let center: id = msg_class![env; NSNotificationCenter defaultCenter];
        let notif_name = get_static_str(env, UIApplicationDidFinishLaunchingNotification);
        // TODO: launch options in `userInfo` if it'll ever become a concern
        () = msg![env; center postNotificationName:notif_name object:ui_application userInfo:nil];

        crate::frameworks::foundation::ns_autorelease_pool::drain_launch_scope(env, pool);
    }

    // Activation precedes the first forced layout pass. Applications may
    // construct renderer or engine singletons in applicationDidBecomeActive:;
    // forcing layoutSubviews first can enter draw code against uninitialized
    // state. UIKit remains free to perform layout during launch itself, but
    // iDared's synthetic catch-up pass must not invert this lifecycle order.
    env.framework_state.uikit.ui_view.ui_window.launch_layout_closed = true;
    notify_did_become_active(env);

    // Call layoutSubviews on all views in the view hierarchy.
    // See https://medium.com/geekculture/uiview-lifecycle-part-5-faa2d44511c9
    visit_launch_views(env, |env, view| {
        () = msg![env; view layoutIfNeeded];
    });

    // FIXME: There are more messages we should send.

    // TODO: It might be nicer to return from this function (even though it's
    // conceptually noreturn) and set some global flag that changes how the
    // execution works from this point onwards, though the only real advantages
    // would be a prettier backtrace and maybe the quit button not having to
    // panic.
    let run_loop: id = msg_class![env; NSRunLoop mainRunLoop];
    let _: () = msg![env; run_loop run];
}

/// Tell the app it's about to quit and then exit.
pub(super) fn exit(env: &mut Environment) {
    notify_will_terminate(env);
    std::process::exit(0);
}

/// Tell the app it's about to quit, as iPhone OS does when the user presses
/// the Home button: save `NSUserDefaults`, then send
/// `applicationWillResignActive:` and `applicationWillTerminate:` (and their
/// notifications). Many apps save their progress here.
pub(super) fn notify_will_terminate(env: &mut Environment) {
    let ui_application: id = msg_class![env; UIApplication sharedApplication];

    let center: id = msg_class![env; NSNotificationCenter defaultCenter];

    {
        let pool: id = msg_class![env; NSAutoreleasePool new];

        // Skip NSUserDefaults code while in the app picker, otherwise we get
        // a strange error when existing touchHLE due to the fake bundle.
        if !env.is_app_picker {
            // Apple's docs (used to) vaguely mention that `synchronize` is
            // invoked on periodic intervals.
            // Second best - and implemented here - is to save before app exits.
            // TODO: call `synchronize` periodically
            let user_defaults: id = msg_class![env; NSUserDefaults standardUserDefaults];
            let _: bool = msg![env; user_defaults synchronize];
        }

        let _: () = msg![env; pool drain];
    };

    notify_will_resign_active(env);

    {
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let delegate: id = msg![env; ui_application delegate];
        if env
            .objc
            .object_has_method_named(&env.mem, delegate, "applicationWillTerminate:")
        {
            () = msg![env; delegate applicationWillTerminate:ui_application];
        }

        let notif_name = get_static_str(env, UIApplicationWillTerminateNotification);
        () = msg![env; center postNotificationName:notif_name object:ui_application userInfo:nil];

        // Apps often update NSUserDefaults from applicationWillTerminate: or
        // its notification. Flush those last changes too; synchronizing only
        // before the callbacks loses progress written during shutdown.
        if !env.is_app_picker {
            let user_defaults: id = msg_class![env; NSUserDefaults standardUserDefaults];
            let _: bool = msg![env; user_defaults synchronize];
        }

        let _: () = msg![env; pool drain];
    };
}

/// Tell an active guest it is becoming inactive. Unlike termination, this is
/// reversible and must not flush or tear down the guest application.
pub(super) fn notify_will_resign_active(env: &mut Environment) {
    if !env.framework_state.uikit.ui_application.is_active {
        return;
    }
    env.framework_state.uikit.ui_application.is_active = false;

    let pool: id = msg_class![env; NSAutoreleasePool new];
    let ui_application: id = msg_class![env; UIApplication sharedApplication];
    let delegate: id = msg![env; ui_application delegate];
    if env
        .objc
        .object_has_method_named(&env.mem, delegate, "applicationWillResignActive:")
    {
        () = msg![env; delegate applicationWillResignActive:ui_application];
    }

    let center: id = msg_class![env; NSNotificationCenter defaultCenter];
    let notif_name = get_static_str(env, UIApplicationWillResignActiveNotification);
    () = msg![env; center postNotificationName:notif_name object:ui_application userInfo:nil];
    let _: () = msg![env; pool drain];
}

/// Tell an inactive guest it is active again after a host interruption.
pub(super) fn notify_did_become_active(env: &mut Environment) {
    if env.framework_state.uikit.ui_application.is_active {
        return;
    }
    env.framework_state.uikit.ui_application.is_active = true;

    let pool: id = msg_class![env; NSAutoreleasePool new];
    let ui_application: id = msg_class![env; UIApplication sharedApplication];
    let delegate: id = msg![env; ui_application delegate];
    if env
        .objc
        .object_has_method_named(&env.mem, delegate, "applicationDidBecomeActive:")
    {
        () = msg![env; delegate applicationDidBecomeActive:ui_application];
    }

    let center: id = msg_class![env; NSNotificationCenter defaultCenter];
    let notif_name = get_static_str(env, UIApplicationDidBecomeActiveNotification);
    () = msg![env; center postNotificationName:notif_name object:ui_application userInfo:nil];

    // Consume the pending event even when normal orientation delivery is enabled.
    let rotated_root = env.framework_state.uikit.ui_view.ui_window.take_launch_orientation();
    if env
        .framework_state
        .uikit
        .ui_device
        .is_generating_device_orientation_notifications()
        || rotated_root
    {
        // Some games wait for their first device-orientation notification
        // before laying out the window. Seed it after every activation, as a
        // real device can have changed orientation while inactive.
        generate_device_orientation_notification(env);
    }

    let _: () = msg![env; pool drain];
}

/// App life-cycle notifications
const UIApplicationDidFinishLaunchingNotification: &str =
    "UIApplicationDidFinishLaunchingNotification";
const UIApplicationDidBecomeActiveNotification: &str = "UIApplicationDidBecomeActiveNotification";
const UIApplicationDidEnterBackgroundNotification: &str =
    "UIApplicationDidEnterBackgroundNotification";
const UIApplicationWillEnterForegroundNotification: &str =
    "UIApplicationWillEnterForegroundNotification";
const UIApplicationWillResignActiveNotification: &str = "UIApplicationWillResignActiveNotification";
const UIApplicationWillTerminateNotification: &str = "UIApplicationWillTerminateNotification";
/// Other app notifications
const UIApplicationLaunchOptionsRemoteNotificationKey: &str =
    "UIApplicationLaunchOptionsRemoteNotificationKey";
const UIApplicationLaunchOptionsLocalNotificationKey: &str =
    "UIApplicationLaunchOptionsLocalNotificationKey";
const UIApplicationLaunchOptionsURLKey: &str = "UIApplicationLaunchOptionsURLKey";
const UIApplicationDidReceiveMemoryWarningNotification: &str =
    "UIApplicationDidReceiveMemoryWarningNotification";
const UIApplicationWillChangeStatusBarOrientationNotification: &str =
    "UIApplicationWillChangeStatusBarOrientationNotification";
const UIApplicationDidChangeStatusBarOrientationNotification: &str =
    "UIApplicationDidChangeStatusBarOrientationNotification";
const UIApplicationWillChangeStatusBarFrameNotification: &str =
    "UIApplicationWillChangeStatusBarFrameNotification";
const UIApplicationDidChangeStatusBarFrameNotification: &str =
    "UIApplicationDidChangeStatusBarFrameNotification";
const UIApplicationStatusBarOrientationUserInfoKey: &str =
    "UIApplicationStatusBarOrientationUserInfoKey";
const UIApplicationStatusBarFrameUserInfoKey: &str = "UIApplicationStatusBarFrameUserInfoKey";

/// `UIApplicationLaunchOptionsKey` and `NSNotificationName` values.
/// (Both types are strings)
pub const UITrackingRunLoopMode: &str = "UITrackingRunLoopMode";

pub const CONSTANTS: ConstantExports = &[
    ("_UIApplicationSignificantTimeChangeNotification", HostConstant::NSString("UIApplicationSignificantTimeChangeNotification")),
    ("_UITrackingRunLoopMode", HostConstant::NSString(UITrackingRunLoopMode)),
    (
        "_UIBackgroundTaskInvalid",
        HostConstant::Custom(|env| env.mem.alloc_and_write(u32::MAX).cast().cast_const()),
    ),
    (
        "_UIApplicationDidFinishLaunchingNotification",
        HostConstant::NSString(UIApplicationDidFinishLaunchingNotification),
    ),
    (
        "_UIApplicationDidBecomeActiveNotification",
        HostConstant::NSString(UIApplicationDidBecomeActiveNotification),
    ),
    (
        "_UIApplicationDidEnterBackgroundNotification",
        HostConstant::NSString(UIApplicationDidEnterBackgroundNotification),
    ),
    (
        "_UIApplicationWillEnterForegroundNotification",
        HostConstant::NSString(UIApplicationWillEnterForegroundNotification),
    ),
    (
        "_UIApplicationWillResignActiveNotification",
        HostConstant::NSString(UIApplicationWillResignActiveNotification),
    ),
    (
        "_UIApplicationWillTerminateNotification",
        HostConstant::NSString(UIApplicationWillTerminateNotification),
    ),
    (
        "_UIApplicationDidReceiveMemoryWarningNotification",
        HostConstant::NSString(UIApplicationDidReceiveMemoryWarningNotification),
    ),
    (
        "_UIApplicationLaunchOptionsLocalNotificationKey",
        HostConstant::NSString(UIApplicationLaunchOptionsLocalNotificationKey),
    ),
    (
        "_UIApplicationLaunchOptionsRemoteNotificationKey",
        HostConstant::NSString(UIApplicationLaunchOptionsRemoteNotificationKey),
    ),
    (
        "_UIApplicationLaunchOptionsURLKey",
        HostConstant::NSString(UIApplicationLaunchOptionsURLKey),
    ),
    (
        "_UIApplicationWillChangeStatusBarOrientationNotification",
        HostConstant::NSString(UIApplicationWillChangeStatusBarOrientationNotification),
    ),
    (
        "_UIApplicationDidChangeStatusBarOrientationNotification",
        HostConstant::NSString(UIApplicationDidChangeStatusBarOrientationNotification),
    ),
    (
        "_UIApplicationWillChangeStatusBarFrameNotification",
        HostConstant::NSString(UIApplicationWillChangeStatusBarFrameNotification),
    ),
    (
        "_UIApplicationDidChangeStatusBarFrameNotification",
        HostConstant::NSString(UIApplicationDidChangeStatusBarFrameNotification),
    ),
    (
        "_UIApplicationStatusBarOrientationUserInfoKey",
        HostConstant::NSString(UIApplicationStatusBarOrientationUserInfoKey),
    ),
    (
        "_UIApplicationStatusBarFrameUserInfoKey",
        HostConstant::NSString(UIApplicationStatusBarFrameUserInfoKey),
    ),
];

pub const FUNCTIONS: FunctionExports = &[export_c_func!(UIApplicationMain(_, _, _, _))];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phase28_rotation_duration_matches_synchronous_setter() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let app: id = msg_class![env; UIApplication alloc];
        assert_ne!(app, nil);
        let seconds: f64 = msg![env; app statusBarOrientationAnimationDuration];
        assert_eq!(seconds, 0.0);
    }

    #[test]
    fn launch_layout_visits_attached_windows_by_default() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        env.bundle.set_fake_identity_for_test();
        let stack = env.mem.alloc(0x10000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let window: id = msg_class![env; UIWindow new];
        let child: id = msg_class![env; UIView new];
        let staged: id = msg_class![env; UIView new];
        () = msg![env; window addSubview:child];
        () = msg![env; staged setNeedsLayout];
        () = msg![env; child setNeedsLayout];
        assert!(env.options.test_mounted_layout);
        let mut seen = Vec::new();
        visit_launch_views(env, |env, view| {
            seen.push(view);
            () = msg![env; view layoutIfNeeded];
        });
        assert_eq!(seen, [window]);
        assert!(env.objc.borrow::<crate::frameworks::uikit::ui_view::UIViewHostObject>(staged).needs_layout);
        assert!(!env.objc.borrow::<crate::frameworks::uikit::ui_view::UIViewHostObject>(child).needs_layout);
        assert_eq!(env.objc.refcount_for_diagnostics(staged), Some(1));
        () = msg![env; child removeFromSuperview];
        release(env, staged);
        release(env, child);
        release(env, window);
        release(env, pool);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = 0;
        env.mem.free(stack);
    }

    #[test]
    fn phase28_launch_snapshot_pins_later_view_until_visited_once() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        // Exercise snapshot ownership under the old all-views traversal.
        env.options.test_mounted_layout = false;
        let stack = env.mem.alloc(0x10000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let root: id = msg_class![env; UIView new];
        let loading: id = msg_class![env; UIImageView new];
        () = msg![env; root addSubview:loading];
        release(env, loading);
        let mut seen = Vec::new();
        let mut late = nil;
        visit_launch_views(env, |env, view| {
            seen.push(view);
            if view == root {
                () = msg![env; loading removeFromSuperview];
                late = msg_class![env; UIView new];
                assert!(env.objc.get_host_object(loading).is_some());
            }
            () = msg![env; view layoutIfNeeded];
        });
        assert_eq!(seen, [root,loading]);
        release(env, pool);
        assert!(env.objc.get_host_object(loading).is_none());
        assert_eq!(env.objc.refcount_for_diagnostics(root), Some(1));
        release(env,late);
        release(env,root);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = 0;
        env.mem.free(stack);
    }

    #[test]
    fn phase23_background_execution_unavailable() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let app: id = msg_class![env; UIApplication alloc];
        let task: u32 = msg![env; app beginBackgroundTaskWithExpirationHandler:nil];
        assert_eq!(task, u32::MAX);
        () = msg![env; app endBackgroundTask:task];
    }

    #[test]
    fn remote_notification_type_state_round_trips_and_clears() {
        let exported_names: Vec<_> = crate::frameworks::uikit::DYLIB
            .constant_exports
            .iter()
            .flat_map(|exports| exports.iter().map(|(name, _)| *name))
            .collect();
        assert!(exported_names.contains(&"_UIBackgroundTaskInvalid"));

        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let application: id = msg_class![env; UIApplication alloc];
        () = msg![env; application registerForRemoteNotificationTypes:7u32];
        let enabled: UIRemoteNotificationType =
            msg![env; application enabledRemoteNotificationTypes];
        assert_eq!(enabled, 7);
        () = msg![env; application unregisterForRemoteNotifications];
        let enabled: UIRemoteNotificationType =
            msg![env; application enabledRemoteNotificationTypes];
        assert_eq!(enabled, 0);
    }

    #[test]
    fn dev_244_local_notification_registry_snapshots_and_cancels_by_identity() {
        let exported_names: Vec<_> = crate::frameworks::uikit::DYLIB
            .constant_exports
            .iter()
            .flat_map(|exports| exports.iter().map(|(name, _)| *name))
            .collect();
        for required in [
            "_UIScreenDidConnectNotification",
            "_UIScreenDidDisconnectNotification",
            "_UIScreenModeDidChangeNotification",
        ] {
            assert!(exported_names.contains(&required));
        }

        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let application: id = msg_class![env; UIApplication alloc];
        let notification: id = msg_class![env; UILocalNotification new];
        () = msg![env; application scheduleLocalNotification:notification];
        let snapshot: id = msg![env; application scheduledLocalNotifications];
        let count: NSUInteger = msg![env; snapshot count];
        assert_eq!(count, 1);
        () = msg![env; application cancelLocalNotification:notification];
        let snapshot_count_after_cancel: NSUInteger = msg![env; snapshot count];
        assert_eq!(snapshot_count_after_cancel, 1);
        let current: id = msg![env; application scheduledLocalNotifications];
        let current_count: NSUInteger = msg![env; current count];
        assert_eq!(current_count, 0);
        release(env, notification);
        release(env, pool);
    }
}

fn main_nib_needs_key(has_key: bool, count: usize, level: f32, hidden: bool) -> bool {
    !has_key && count == 1 && level == 0.0 && !hidden
}

#[test]
fn phase32_main_nib_key_only_for_single_normal_visible_window() {
    assert!(main_nib_needs_key(false, 1, 0.0, false));
    assert!(!main_nib_needs_key(true, 1, 0.0, false));
    assert!(!main_nib_needs_key(false, 2, 0.0, false));
    assert!(!main_nib_needs_key(false, 0, 0.0, false));
    assert!(!main_nib_needs_key(false, 1, 1000.0, false));
    assert!(!main_nib_needs_key(false, 1, 0.0, true));
}
