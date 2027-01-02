/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! `MPMoviePlayerController` etc.

use crate::dyld::{ConstantExports, HostConstant};
use crate::frameworks::core_graphics::CGRect;
use crate::frameworks::foundation::{ns_string, ns_url, NSInteger, NSTimeInterval};
use crate::frameworks::uikit::ui_device::UIDeviceOrientation;
use crate::objc::{
    id, msg, msg_class, nil, objc_classes, release, retain, todo_objc_setter, ClassExports,
    impl_HostObject_with_superclass, msg_super, HostObject, NSZonePtr,
};
use crate::Environment;
use std::collections::VecDeque;
use std::time::{Duration, Instant};

#[derive(Default)]
pub struct State {
    active_player: Option<id>,
    /// Various apps (e.g. Crash Bandicoot Nitro Kart 3D and Spore Origins)
    /// create or start a player and await some kind of notification, but can't
    /// handle it if that notification happens immediately. This queue lets us
    /// delay such notifications until the app next returns to the run loop,
    /// which seems to be late enough.
    pending_notifications: VecDeque<(&'static str, id, Instant)>,
}
impl State {
    fn get(env: &mut Environment) -> &mut Self {
        &mut env.framework_state.media_player.movie_player
    }
}

type MPMovieScalingMode = NSInteger;
type MPMovieControlStyle = NSInteger;
type MPMovieSourceType = NSInteger;
const MPMovieSourceTypeUnknown: MPMovieSourceType = 0;

type MPMoviePlaybackState = NSInteger;
const STATE_CHANGED: &str = "MPMoviePlayerPlaybackStateDidChangeNotification";
const MPMoviePlaybackStateStopped: MPMoviePlaybackState = 0;
type MPMovieRepeatMode = NSInteger;
const MPMovieRepeatModeNone: MPMovieRepeatMode = 0;

// Values might not be correct, but as these are linked symbol constants, it
// shouldn't matter.
pub const MPMediaPlaybackIsPreparedToPlayDidChangeNotification: &str =
    "MPMediaPlaybackIsPreparedToPlayDidChangeNotification";
pub const MPMoviePlayerPlaybackDidFinishNotification: &str =
    "MPMoviePlayerPlaybackDidFinishNotification";
/// Apparently an undocumented, private API. Spore Origins uses it.
pub const MPMoviePlayerContentPreloadDidFinishNotification: &str =
    "MPMoviePlayerContentPreloadDidFinishNotification";
pub const MPMoviePlayerScalingModeDidChangeNotification: &str =
    "MPMoviePlayerScalingModeDidChangeNotification";
pub const MPMoviePlayerLoadStateDidChangeNotification: &str =
    "MPMoviePlayerLoadStateDidChangeNotification";
pub const MPMoviePlayerDidExitFullscreenNotification: &str =
    "MPMoviePlayerDidExitFullscreenNotification";
pub const MPMoviePlayerWillExitFullscreenNotification: &str =
    "MPMoviePlayerWillExitFullscreenNotification";
// TODO: More notifications?
const MPMoviePlayerPlaybackDidFinishReasonUserInfoKey: &str =
    "MPMoviePlayerPlaybackDidFinishReasonUserInfoKey";

/// `NSNotificationName` values and other constants.
pub const CONSTANTS: ConstantExports = &[
    ("_MPMoviePlayerPlaybackStateDidChangeNotification", HostConstant::NSString(STATE_CHANGED)),
    (
        "_MPMediaPlaybackIsPreparedToPlayDidChangeNotification",
        HostConstant::NSString(MPMediaPlaybackIsPreparedToPlayDidChangeNotification),
    ),
    (
        "_MPMoviePlayerPlaybackDidFinishNotification",
        HostConstant::NSString(MPMoviePlayerPlaybackDidFinishNotification),
    ),
    (
        "_MPMoviePlayerContentPreloadDidFinishNotification",
        HostConstant::NSString(MPMoviePlayerContentPreloadDidFinishNotification),
    ),
    (
        "_MPMoviePlayerScalingModeDidChangeNotification",
        HostConstant::NSString(MPMoviePlayerScalingModeDidChangeNotification),
    ),
    (
        "_MPMoviePlayerLoadStateDidChangeNotification",
        HostConstant::NSString(MPMoviePlayerLoadStateDidChangeNotification),
    ),
    (
        "_MPMoviePlayerWillExitFullscreenNotification",
        HostConstant::NSString(MPMoviePlayerWillExitFullscreenNotification),
    ),
    (
        "_MPMoviePlayerDidExitFullscreenNotification",
        HostConstant::NSString(MPMoviePlayerDidExitFullscreenNotification),
    ),
    (
        "_MPMoviePlayerPlaybackDidFinishReasonUserInfoKey",
        HostConstant::NSString(MPMoviePlayerPlaybackDidFinishReasonUserInfoKey),
    ),
];

struct MPMoviePlayerControllerHostObject {
    // NSURL *
    content_url: id,
    movie_source_type: MPMovieSourceType,
    prepared: bool,
    should_autoplay: bool,
    requested_inline_start: bool,
    initial_position: Option<NSTimeInterval>,
    playback_position: NSTimeInterval,
    paused_remaining: Option<Duration>,
    generation: u64,
    repeat_mode: MPMovieRepeatMode,
    // UIView *, made when first asked for
    view: id,
    // UIView *, made when first asked for
    background_view: id,
    legacy_controls: bool,
    fullscreen: bool,
    playback_window: id,
    finished_controls: id, // one detached legacy overlay snapshot until stop/replay
    previous_key_window: id, // retained during legacy full-screen playback
    modal_owner: id, // weak, cleared by MovieViewController dealloc
}
impl HostObject for MPMoviePlayerControllerHostObject {}

#[derive(Default)]
struct MovieViewController {
    superclass: crate::frameworks::uikit::ui_view_controller::UIViewControllerHostObject,
    player: id,
}
impl_HostObject_with_superclass!(MovieViewController);

fn close_playback_window(env: &mut Environment, player: id) {
    let host = env.objc.borrow_mut::<MPMoviePlayerControllerHostObject>(player);
    let window = std::mem::replace(&mut host.playback_window, nil);
    let previous = std::mem::replace(&mut host.previous_key_window, nil);
    if window != nil {
        () = msg![env; window setHidden:true];
        // Only hand focus back if another window has not already claimed it.
        if env.framework_state.uikit.ui_view.ui_window.key_window == Some(window) {
            () = msg![env; window resignKeyWindow];
            if previous != nil && env.framework_state.uikit.ui_view.ui_window.key_window.is_none() {
                () = msg![env; previous makeKeyWindow];
            }
        }
        release(env, previous);
        release(env, window);
    }
}

pub const CLASSES: ClassExports = objc_classes! {

(env, this, _cmd);

@implementation MPMoviePlayerController: NSObject

// TODO: actual playback

+ (id)allocWithZone:(NSZonePtr)_zone {
    let host_object = Box::new(MPMoviePlayerControllerHostObject {
        content_url: nil,
        movie_source_type: MPMovieSourceTypeUnknown,
        prepared: false,
        should_autoplay: true,
        requested_inline_start: false,
        initial_position: None,
        playback_position: 0.0,
        paused_remaining: None,
        generation: 0,
        repeat_mode: MPMovieRepeatModeNone,
        view: nil,
        background_view: nil,
        legacy_controls: false,
        fullscreen: false,
        playback_window: nil,
        finished_controls: nil,
        previous_key_window: nil,
        modal_owner: nil,
    });
    env.objc.alloc_object(this, host_object, &mut env.mem)
}

- (id)initWithContentURL:(id)url { // NSURL*
    log!(
        "TODO: [(MPMoviePlayerController*){:?} initWithContentURL:{:?} ({:?})]",
        this,
        url,
        ns_url::to_rust_path(env, url),
    );

    retain(env, url);
    env.objc.borrow_mut::<MPMoviePlayerControllerHostObject>(this).content_url = url;

    // Act as if loading immediately completed (Spore Origins waits for this).
    State::get(env).pending_notifications.push_back(
        (MPMoviePlayerContentPreloadDidFinishNotification, this, Instant::now())
    );

    this
}

- (())dealloc {
    let host_obj = env.objc.borrow::<MPMoviePlayerControllerHostObject>(this);
    let (url, view, background_view) = (
        host_obj.content_url,
        host_obj.view,
        host_obj.background_view,
    );
    let controls = host_obj.finished_controls;
    close_playback_window(env, this);
    release(env, controls);
    // Deferred notifications contain borrowed player identities.
    State::get(env).pending_notifications.retain(|&(_, object, _)| object != this);
    release(env, url);
    release(env, view);
    release(env, background_view);

    env.objc.dealloc_object(this, &mut env.mem);
}

- (id)contentURL {
    env.objc.borrow::<MPMoviePlayerControllerHostObject>(this).content_url
}

- (id)backgroundColor {
    msg_class![env; UIColor blackColor] // TODO
}
- (())setBackgroundColor:(id)color { // UIColor*
    todo_objc_setter!(this, color);
}

- (())setScalingMode:(MPMovieScalingMode)mode {
    todo_objc_setter!(this, mode);
}
- (())setUseApplicationAudioSession:(bool)use_session {
    todo_objc_setter!(this, use_session);
}
- (())setControlStyle:(MPMovieControlStyle)style {
    todo_objc_setter!(this, style);
}
- (())setFullscreen:(bool)fullscreen {
    env.objc.borrow_mut::<MPMoviePlayerControllerHostObject>(this).fullscreen = fullscreen;
}
- (bool)isFullscreen {
    env.objc.borrow::<MPMoviePlayerControllerHostObject>(this).fullscreen
}
- (bool)shouldAutoplay {
    env.objc.borrow::<MPMoviePlayerControllerHostObject>(this).should_autoplay
}
- (())setShouldAutoplay:(bool)autoplay {
    let host = env.objc.borrow_mut::<MPMoviePlayerControllerHostObject>(this);
    host.should_autoplay = autoplay;
    host.requested_inline_start = autoplay;
}
- (())setInitialPlaybackTime:(NSTimeInterval)initial_time {
    if !initial_time.is_finite() || initial_time < 0.0 { return; }
    let active = State::get(env).active_player == Some(this);
    let host = env.objc.borrow_mut::<MPMoviePlayerControllerHostObject>(this);
    host.initial_position = Some(initial_time);
    // Inline clients can configure the start after calling play. Reflect
    // their first seek without overwriting a later explicit position.
    if active && host.playback_position == 0.0 {
        host.playback_position = initial_time;
    }
}
- (NSTimeInterval)initialPlaybackTime {
    env.objc.borrow::<MPMoviePlayerControllerHostObject>(this).initial_position.unwrap_or(-1.0)
}

- (MPMovieRepeatMode)repeatMode {
    env.objc.borrow::<MPMoviePlayerControllerHostObject>(this).repeat_mode
}
- (())setRepeatMode:(MPMovieRepeatMode)repeat_mode {
    env.objc.borrow_mut::<MPMoviePlayerControllerHostObject>(this).repeat_mode = repeat_mode;
}

// Whether the content is a file or a stream: only a hint for loading it.
- (MPMovieSourceType)movieSourceType {
    env.objc.borrow::<MPMoviePlayerControllerHostObject>(this).movie_source_type
}
- (())setMovieSourceType:(MPMovieSourceType)source_type {
    env.objc.borrow_mut::<MPMoviePlayerControllerHostObject>(this).movie_source_type =
        source_type;
}

- (id)view {
    let view = env.objc.borrow::<MPMoviePlayerControllerHostObject>(this).view;
    if view != nil {
        return view;
    }

    // MPMoviePlayerController's view property is non-nil on iOS. A number of
    // games configure or embed it before playback begins, so returning nil can
    // turn into a guest-side null dereference before any Objective-C error is
    // visible. The emulator still does not decode video, but it can provide the
    // real UIView contract and the expected screen-sized initial frame.
    let screen: id = msg_class![env; UIScreen mainScreen];
    let frame: CGRect = msg![env; screen applicationFrame];
    let view: id = msg_class![env; UIView alloc];
    let view: id = msg![env; view initWithFrame:frame];
    env.objc.borrow_mut::<MPMoviePlayerControllerHostObject>(this).view = view;
    log!(
        "[(MPMoviePlayerController*){:?} view] created {:?}",
        this,
        view
    );
    view
}

// For the game's own content behind the movie. TODO: it isn't shown, as
// there's no view to put it in yet.
- (id)backgroundView {
    let view = env.objc.borrow::<MPMoviePlayerControllerHostObject>(this).background_view;
    if view != nil {
        return view;
    }
    let view: id = msg_class![env; UIView alloc];
    let view: id = msg![env; view init];
    env.objc.borrow_mut::<MPMoviePlayerControllerHostObject>(this).background_view = view;
    view
}

// No decoder advances the clock yet. Preserve an explicit seek, including
// while inactive, without manufacturing elapsed playback from wall time.
- (NSTimeInterval)currentPlaybackTime {
    env.objc.borrow::<MPMoviePlayerControllerHostObject>(this).playback_position
}
- (())setCurrentPlaybackTime:(NSTimeInterval)time {
    if time.is_finite() && time >= 0.0 {
        env.objc.borrow_mut::<MPMoviePlayerControllerHostObject>(this).playback_position = time;
    }
}

- (MPMoviePlaybackState)playbackState {
    if State::get(env).active_player != Some(this) { MPMoviePlaybackStateStopped }
    else if env.objc.borrow::<MPMoviePlayerControllerHostObject>(this).paused_remaining.is_some() { 2 }
    else { 1 }
}

// Apparently an undocumented, private API, but Spore Origins uses it.
- (())setMovieControlMode:(NSInteger)_mode {
    env.objc.borrow_mut::<MPMoviePlayerControllerHostObject>(this).legacy_controls = true;
}

// Another undocumented one! But some apps may still use it :/
// https://stackoverflow.com/a/1390079/2241008
- (())setOrientation:(UIDeviceOrientation)_orientation animated:(bool)_animated {

}

// MPMediaPlayback implementation
- (bool)isPreparedToPlay {
    env.objc.borrow::<MPMoviePlayerControllerHostObject>(this).prepared
}

- (())prepareToPlay {
    let host = env.objc.borrow_mut::<MPMoviePlayerControllerHostObject>(this);
    if host.content_url == nil { return; }
    if !host.prepared {
        host.prepared = true;
        State::get(env).pending_notifications.push_back(
            (MPMediaPlaybackIsPreparedToPlayDidChangeNotification, this, Instant::now())
        );
    }
    // Some games never call play, and wait for the movie to finish.
    if env.objc.borrow::<MPMoviePlayerControllerHostObject>(this).should_autoplay {
        () = msg![env; this play];
    }
}

- (())play {
    if State::get(env).active_player == Some(this) {
        let host = env.objc.borrow_mut::<MPMoviePlayerControllerHostObject>(this);
        if let Some(remaining) = host.paused_remaining.take() {
            host.generation = host.generation.wrapping_add(1);
            State::get(env).pending_notifications.push_back(
                (MPMoviePlayerPlaybackDidFinishNotification, this, Instant::now() + remaining));
            queue_state_change(env, this);
        }
        return;
    }
    if let Some(old) = State::get(env).active_player {
        let _: () = msg![env; old stop];
    }
    if State::get(env).active_player.is_some() { return; }
    // Movie player is retained by the runtime until it is stopped
    retain(env, this);
    env.framework_state.media_player.movie_player.active_player = Some(this);
    let host = env.objc.borrow_mut::<MPMoviePlayerControllerHostObject>(this);
    host.generation = host.generation.wrapping_add(1);
    if let Some(start) = host.initial_position {
        host.playback_position = start;
    }

    // Pre-inline movie players provided a separate full-screen overlay
    // surface. Clients install skip controls on the key window after play.
    // Keep those controls on the temporary surface, never the game window.
    let host = env.objc.borrow::<MPMoviePlayerControllerHostObject>(this);
    if host.legacy_controls && host.modal_owner == nil && host.view == nil {
        if let Some(parent) = env.framework_state.uikit.ui_view.ui_window.key_window {
            let bounds: CGRect = msg![env; parent bounds];
            let window: id = msg_class![env; UIWindow alloc];
            let window: id = msg![env; window initWithFrame:bounds];
            retain(env, parent);
            let host = env.objc.borrow_mut::<MPMoviePlayerControllerHostObject>(this);
            host.previous_key_window = parent;
            host.playback_window = window;
            () = msg![env; window setHidden:false];
            () = msg![env; window makeKeyWindow];
            // A key-window notification can synchronously stop this player.
            if State::get(env).active_player != Some(this) {
                return;
            }
        }
    }

    // Act as if playback immediately completed after 1 second
    // (various apps wait for this, such as BIA and Hero of Sparta).
    let notif = (MPMoviePlayerPlaybackDidFinishNotification, this, Instant::now().checked_add(Duration::from_millis(1000)).unwrap());
    for (name, obj, _) in &mut State::get(env).pending_notifications {
        // De-duplicate similar notifications. This can happen if app is calling
        // `play` twice on the same player object (case of NOVA2).
        if *name == MPMoviePlayerPlaybackDidFinishNotification && *obj == this {
            return;
        }
    }
    State::get(env).pending_notifications.push_back(notif);
    queue_state_change(env, this);
}

- (())pause {
    if State::get(env).active_player != Some(this) { return; }
    let host = env.objc.borrow_mut::<MPMoviePlayerControllerHostObject>(this);
    if host.paused_remaining.is_some() { return; }
    let mut remaining = Duration::ZERO;
    State::get(env).pending_notifications.retain(|&(name, player, deadline)| {
        if player == this && name == MPMoviePlayerPlaybackDidFinishNotification {
            remaining = deadline.saturating_duration_since(Instant::now());
            return false;
        }
        true
    });
    let host = env.objc.borrow_mut::<MPMoviePlayerControllerHostObject>(this);
    host.paused_remaining = Some(remaining);
    host.generation = host.generation.wrapping_add(1);
    queue_state_change(env, this);
}

- (())stop {
    let host = env.objc.borrow_mut::<MPMoviePlayerControllerHostObject>(this);
    host.prepared = false;
    host.requested_inline_start = false;
    host.paused_remaining = None;
    host.generation = host.generation.wrapping_add(1);
    // Stopping an older controller must not tear down a newer active player.
    // Historical clients commonly keep controllers alive across transitions
    // and send a redundant late stop to the inactive one.
    State::get(env)
        .pending_notifications
        .retain(|&(_, object, _)| object != this);
    let active = State::get(env).active_player == Some(this);
    let controls = std::mem::replace(
        &mut env.objc.borrow_mut::<MPMoviePlayerControllerHostObject>(this).finished_controls, nil);
    if active {
        State::get(env).active_player = None;
        queue_state_change(env, this);
        close_playback_window(env, this);
    }
    // A completed player can still own detached skip controls.
    release(env, controls);
    if active {
        release(env, this);
    }
}

@end

@implementation MPMoviePlayerViewController: UIViewController

+ (id)allocWithZone:(NSZonePtr)_zone {
    env.objc.alloc_object(this, Box::<MovieViewController>::default(), &mut env.mem)
}

// A fullscreen movie can use the presenting orientation. Inheriting the
// base controller's portrait-only default turns the game underneath it.
- (bool)shouldAutorotateToInterfaceOrientation:(UIDeviceOrientation)orientation {
    matches!(orientation, 1..=4)
}

// Expose the same underlying player to callers and the controller view.
// This inherits the existing player's media limitations.
- (id)initWithContentURL:(id)url {
    if url == nil {
        release(env, this);
        return nil;
    }
    let controller: id = msg_super![env; this initWithNibName:nil bundle:nil];
    if controller == nil { return nil; }
    let player: id = msg_class![env; MPMoviePlayerController alloc];
    let player: id = msg![env; player initWithContentURL:url];
    if player == nil {
        release(env, controller);
        return nil;
    }
    env.objc.borrow_mut::<MovieViewController>(controller).player = player;
    env.objc.borrow_mut::<MPMoviePlayerControllerHostObject>(player).modal_owner = controller;
    controller
}

- (id)moviePlayer {
    env.objc.borrow::<MovieViewController>(this).player
}

- (())viewDidAppear:(bool)animated {
    () = msg_super![env; this viewDidAppear:animated];
    // A presented movie controller can be the only playback request. Use
    // the same preparation and completion path as an explicit player call.
    let player = env.objc.borrow::<MovieViewController>(this).player;
    if player != nil && State::get(env).active_player != Some(player) {
        () = msg![env; player prepareToPlay];
    }
}

- (())loadView {
    let player = env.objc.borrow::<MovieViewController>(this).player;
    if player == nil {
        () = msg_super![env; this loadView];
        return;
    }
    let view: id = msg![env; player view];
    () = msg![env; this setView:view];
}

- (())dealloc {
    let player = env.objc.borrow::<MovieViewController>(this).player;
    if player != nil {
        env.objc.borrow_mut::<MPMoviePlayerControllerHostObject>(player).modal_owner = nil;
    }
    release(env, player);
    msg_super![env; this dealloc]
}

@end

};

/// For use by `NSRunLoop` via [super::handle_players]: check movie players'
/// status, send notifications if necessary.
fn queue_state_change(env: &mut Environment, player: id) {
    let pending = &mut State::get(env).pending_notifications;
    pending.retain(|&(name, obj, _)| name != STATE_CHANGED || obj != player);
    pending.push_back((STATE_CHANGED, player, Instant::now()));
}

pub(super) fn handle_players(env: &mut Environment) {
    let mut notifs_to_run = Vec::new();
    let pending_notifs = &mut State::get(env).pending_notifications;
    let mut i = 0;
    while i < pending_notifs.len() {
        let (name_str, object, time) = pending_notifs[i];
        if Instant::now() >= time {
            notifs_to_run.push((name_str, object));
            pending_notifs.remove(i);
        } else {
            i += 1;
        }
    }
    // Deliver state changes before a simultaneous finish, so a pause or
    // replacement from the observer can cancel that pending completion.
    notifs_to_run.sort_by_key(|(name, _)| *name == MPMoviePlayerPlaybackDidFinishNotification);
    // A callback can dispose another controller due in this same batch.
    for &(_, object) in &notifs_to_run {
        retain(env, object);
    }
    let ready: Vec<_> = notifs_to_run.into_iter().map(|(name, obj)| {
        (name, obj, env.objc.borrow::<MPMoviePlayerControllerHostObject>(obj).generation)
    }).collect();
    for (name_str, object, generation) in ready {
        if (name_str == MPMoviePlayerPlaybackDidFinishNotification || name_str == STATE_CHANGED)
            && env.objc.borrow::<MPMoviePlayerControllerHostObject>(object).generation != generation {
            release(env, object);
            continue;
        }

        // A movie presented through a controller has a finite modal
        // lifetime. Tear it down before guest observers start another intro.
        // Inline players and controllers dismissed early are independent.
        if name_str == MPMoviePlayerPlaybackDidFinishNotification &&
            State::get(env).active_player == Some(object) {
            // Retire this playback before observers can start a replacement.
            // The ready batch still holds its own reference through callbacks.
            State::get(env).active_player = None;
            env.objc.borrow_mut::<MPMoviePlayerControllerHostObject>(object).requested_inline_start = false;
            release(env, object);
            // Restore focus before callbacks, but keep the old hierarchy
            // alive while observers remove their unowned skip controls.
            // A callback may start a new player, even on the same controller.
            let finishing_window = env.objc.borrow::<MPMoviePlayerControllerHostObject>(object).playback_window;
            if finishing_window != nil {
                // Some clients remove controls on a subsequent timer tick.
                // Keep only the children, never the hidden window itself.
                let controls: id = msg![env; finishing_window subviews];
                retain(env, controls);
                let old = std::mem::replace(&mut env.objc.borrow_mut::<MPMoviePlayerControllerHostObject>(object).finished_controls, controls);
                release(env, old);
            }
            close_playback_window(env, object);
            let exiting = std::mem::take(&mut env.objc.borrow_mut::<MPMoviePlayerControllerHostObject>(object).fullscreen);
            if exiting {
                let name = ns_string::get_static_str(env, MPMoviePlayerWillExitFullscreenNotification);
                let center: id = msg_class![env; NSNotificationCenter defaultCenter];
                () = msg![env; center postNotificationName:name object:object];
            }
            // An observer may have dismissed and released the controller.
            let owner = env.objc.borrow::<MPMoviePlayerControllerHostObject>(object).modal_owner;
            if owner != nil {
                let parent: id = msg![env; owner parentViewController];
                let current: id = msg![env; parent modalViewController];
                if parent != nil && current == owner
                    && State::get(env).active_player.is_none()
                    && env.objc.borrow::<MPMoviePlayerControllerHostObject>(object).generation == generation
                    && !env.objc.borrow::<MPMoviePlayerControllerHostObject>(object).fullscreen {
                    () = msg![env; parent dismissMoviePlayerViewControllerAnimated];
                }
            }
            if exiting {
                let name = ns_string::get_static_str(env, MPMoviePlayerDidExitFullscreenNotification);
                let center: id = msg_class![env; NSNotificationCenter defaultCenter];
                () = msg![env; center postNotificationName:name object:object];
            }
        }
        if name_str == MPMoviePlayerPlaybackDidFinishNotification {
            let state_name = ns_string::get_static_str(env, STATE_CHANGED);
            let center: id = msg_class![env; NSNotificationCenter defaultCenter];
            () = msg![env; center postNotificationName:state_name object:object];
        }
        let name = ns_string::get_static_str(env, name_str);
        let center: id = msg_class![env; NSNotificationCenter defaultCenter];
        // TODO: should there be some user info attached?
        let _: () = msg![env; center postNotificationName:name object:object];
        // Inline clients can explicitly opt into autoplay during setup
        // without calling prepareToPlay. Let preload observers run first.
        if name_str == MPMoviePlayerContentPreloadDidFinishNotification
            && State::get(env).active_player.is_none()
        {
            let host = env.objc.borrow::<MPMoviePlayerControllerHostObject>(object);
            if host.requested_inline_start && host.modal_owner == nil && host.view != nil {
                // The view may be attached later, after the player becomes ready.
                () = msg![env; object play];
            }
        }
        release(env, object);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phase33_movie_pause_resume_finish_and_replay() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let stack = env.mem.alloc(0x10000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let player: id = msg_class![env; MPMoviePlayerController alloc];
        for _ in 0..2 {
            () = msg![env; player play];
            let playing: NSInteger = msg![env; player playbackState];
            assert_eq!(playing, 1);
            () = msg![env; player pause];
            () = msg![env; player pause];
            handle_players(env);
            let paused: NSInteger = msg![env; player playbackState];
            assert_eq!(paused, 2);
            assert!(State::get(env).pending_notifications.is_empty());
            () = msg![env; player play];
            handle_players(env);
            let pending = &mut State::get(env).pending_notifications;
            assert_eq!(pending.len(), 1);
            assert_eq!(pending[0].0, MPMoviePlayerPlaybackDidFinishNotification);
            pending[0].2 = Instant::now();
            handle_players(env);
            let stopped: NSInteger = msg![env; player playbackState];
            assert_eq!(stopped, 0);
            assert!(State::get(env).active_player.is_none());
        }
        release(env, player);
        release(env, pool);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = 0;
        env.mem.free(stack);
    }

    #[test]
    fn movie_orientation_and_explicit_fullscreen_completion() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let stack = env.mem.alloc(0x10000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let path = ns_string::get_static_str(env, "/intro.mov");
        let url: id = msg_class![env; NSURL fileURLWithPath:path];
        let c: id = msg_class![env; MPMoviePlayerViewController alloc];
        let c: id = msg![env; c initWithContentURL:url];
        for direction in 0i32..=5 {
            let supported: bool = msg![env; c shouldAutorotateToInterfaceOrientation:direction];
            assert_eq!(supported, (1..=4).contains(&direction));
        }
        let player: id = msg![env; c moviePlayer];
        () = msg![env; player play];
        () = msg![env; player setFullscreen:true];
        let before: bool = msg![env; player isFullscreen];
        assert!(before);
        for entry in &mut State::get(env).pending_notifications {
            entry.2 = Instant::now();
        }
        handle_players(env);
        let after: bool = msg![env; player isFullscreen];
        assert!(!after);
        () = msg![env; player stop];
        release(env, c);
        release(env, pool);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = 0;
        env.mem.free(stack);
    }

    #[test]
    fn legacy_movie_window_owns_controls_and_restores_key_on_finish_or_stop() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        env.bundle.set_fake_identity_for_test();
        let stack = env.mem.alloc(0x10000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let main: id = msg_class![env; UIWindow alloc];
        let frame = CGRect::default();
        let main: id = msg![env; main initWithFrame:frame];
        () = msg![env; main makeKeyWindow];
        let player: id = msg_class![env; MPMoviePlayerController new];
        () = msg![env; player play];
        assert_eq!(env.framework_state.uikit.ui_view.ui_window.windows.len(), 1);
        () = msg![env; player stop];
        () = msg![env; player setMovieControlMode:2i32];
        for finish in [true, false] {
            () = msg![env; player play];
            let state = &env.framework_state.uikit.ui_view.ui_window;
            assert_eq!(state.windows.len(), 2);
            let overlay = state.key_window.unwrap();
            assert_ne!(overlay, main);
            let skip: id = msg_class![env; UIControl alloc];
            let skip: id = msg![env; skip initWithFrame:frame];
            () = msg![env; overlay addSubview:skip];
            if finish {
                // The window is the client's only owner. Cleanup comes after
                // the completion callback and the next autorelease drain.
                release(env, skip);
                let inner: id = msg_class![env; NSAutoreleasePool new];
                State::get(env).pending_notifications.front_mut().unwrap().2 = Instant::now();
                handle_players(env);
                release(env, inner);
                assert_eq!(env.framework_state.uikit.ui_view.ui_window.windows.len(), 1);
                assert!(env.objc.get_host_object(skip).is_some());
                () = msg![env; skip removeFromSuperview];
                retain(env, skip);
            }
            () = msg![env; player stop];
            assert_eq!(env.framework_state.uikit.ui_view.ui_window.windows.len(), 1);
            assert_eq!(env.framework_state.uikit.ui_view.ui_window.key_window, Some(main));
            let parent: id = msg![env; skip superview];
            assert_eq!(parent, nil);
            release(env, skip);
            assert!(env.objc.get_host_object(skip).is_none());
        }
        () = msg![env; player play];
        let newer: id = msg_class![env; UIWindow alloc];
        let newer: id = msg![env; newer initWithFrame:frame];
        () = msg![env; newer makeKeyWindow];
        () = msg![env; player stop];
        assert_eq!(env.framework_state.uikit.ui_view.ui_window.key_window, Some(newer));
        release(env, newer);
        release(env, player);
        release(env, main);
        release(env, pool);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = 0;
        env.mem.free(stack);
    }

    #[test]
    fn prepare_posts_once_and_does_not_restart_autoplay() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let stack = env.mem.alloc(0x1000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x1000;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let path = ns_string::get_static_str(env, "/demo.mov");
        let url: id = msg_class![env; NSURL fileURLWithPath:path];
        let p: id = msg_class![env; MPMoviePlayerController alloc];
        let p: id = msg![env; p initWithContentURL:url];
        let ready: bool = msg![env; p isPreparedToPlay];
        assert!(!ready);
        () = msg![env; p prepareToPlay];
        let ready: bool = msg![env; p isPreparedToPlay];
        assert!(ready);
        let pending = State::get(env).pending_notifications.clone();
        assert_eq!(pending.iter().filter(|n| n.0 == MPMediaPlaybackIsPreparedToPlayDidChangeNotification).count(), 1);
        () = msg![env; p prepareToPlay];
        () = msg![env; p play];
        assert_eq!(State::get(env).pending_notifications, pending);
        () = msg![env; p stop];
        let pending = &State::get(env).pending_notifications;
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].0, STATE_CHANGED);
        release(env, p);
        assert!(State::get(env).pending_notifications.is_empty());
        release(env, pool);
    }

    #[test]
    fn phase26c_movie_controller_owns_stable_player_and_cancels_preload() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let stack = env.mem.alloc(0x1000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x1000;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let path = ns_string::get_static_str(env, "/demo.mov");
        let url: id = msg_class![env; NSURL fileURLWithPath:path];
        let c: id = msg_class![env; MPMoviePlayerViewController alloc];
        let c: id = msg![env; c initWithContentURL:url];
        assert_ne!(c, nil);
        let a: id = msg![env; c moviePlayer];
        let b: id = msg![env; c moviePlayer];
        let source: id = msg![env; a contentURL];
        assert_eq!((a,source), (b,url));
        assert_eq!(env.objc.refcount_for_diagnostics(a), Some(1));
        assert_eq!(State::get(env).pending_notifications.len(), 1);
        release(env, c);
        assert!(State::get(env).pending_notifications.is_empty());
        handle_players(env);
        release(env, pool);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = 0;
        env.mem.free(stack);

    }

    #[test]
    fn phase28_movie_modal_ignores_non_movie_and_unrelated_dismissals() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let stack = env.mem.alloc(0x10000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let parent: id = msg_class![env; UIViewController alloc];
        let ordinary: id = msg_class![env; UIViewController alloc];
        () = msg![env; parent presentMoviePlayerViewControllerAnimated:ordinary];
        () = msg![env; parent dismissMoviePlayerViewControllerAnimated];
        let shown: id = msg![env; parent modalViewController];
        assert_eq!(shown, nil);
        assert!(State::get(env).active_player.is_none());
        release(env, ordinary);
        release(env, parent);
        release(env, pool);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = 0;
        env.mem.free(stack);
    }

    #[test]
    fn inline_explicit_autoplay_precedes_attachment_and_respects_opt_out() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let stack = env.mem.alloc(0x10000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let path = ns_string::get_static_str(env, "/intro.mov");
        let url: id = msg_class![env; NSURL fileURLWithPath:path];
        for enabled in [false, true] {
            let player: id = msg_class![env; MPMoviePlayerController alloc];
            let player: id = msg![env; player initWithContentURL:url];
            // Headless fixture has no screen to query for applicationFrame.
            let view: id = msg_class![env; UIView alloc];
            let frame = CGRect::default();
            let view: id = msg![env; view initWithFrame:frame];
            env.objc.borrow_mut::<MPMoviePlayerControllerHostObject>(player).view = view;
            () = msg![env; player setShouldAutoplay:enabled];
            handle_players(env);
            assert_eq!(State::get(env).active_player, enabled.then_some(player));
            () = msg![env; player stop];
            release(env, player);
        }
        release(env, pool);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = 0;
        env.mem.free(stack);
    }

    #[test]
    fn movie_appearance_obeys_autoplay_and_keeps_existing_completion() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let stack = env.mem.alloc(0x10000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let path = ns_string::get_static_str(env, "/intro.mov");
        let url: id = msg_class![env; NSURL fileURLWithPath:path];
        let c: id = msg_class![env; MPMoviePlayerViewController alloc];
        let c: id = msg![env; c initWithContentURL:url];
        let player: id = msg![env; c moviePlayer];
        () = msg![env; player setShouldAutoplay:false];
        () = msg![env; c viewDidAppear:false];
        assert_eq!(State::get(env).active_player, None);
        () = msg![env; player setShouldAutoplay:true];
        () = msg![env; c viewDidAppear:true];
        assert_eq!(State::get(env).active_player, Some(player));
        let pending = State::get(env).pending_notifications.clone();
        () = msg![env; c viewDidAppear:false];
        assert_eq!(State::get(env).pending_notifications, pending);
        () = msg![env; player stop];
        release(env, c);
        release(env, pool);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = 0;
        env.mem.free(stack);
    }

    #[test]
    fn phase28_movie_owner_expires_while_player_retained() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let stack = env.mem.alloc(0x10000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let path = ns_string::get_static_str(env, "/intro.mov");
        let url: id = msg_class![env; NSURL fileURLWithPath:path];
        let c: id = msg_class![env; MPMoviePlayerViewController alloc];
        let c: id = msg![env; c initWithContentURL:url];
        let a: id = msg![env; c moviePlayer];
        retain(env,a);
        assert_eq!(env.objc.borrow::<MPMoviePlayerControllerHostObject>(a).modal_owner, c);
        release(env,c);
        assert_eq!(env.objc.borrow::<MPMoviePlayerControllerHostObject>(a).modal_owner, nil);
        release(env,a);
        assert!(State::get(env).pending_notifications.is_empty());
        release(env,pool);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = 0;
        env.mem.free(stack);
    }

    #[test]
    fn movie_initial_seek_before_and_after_play_is_local() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let a: id = msg_class![env; MPMoviePlayerController alloc];
        let b: id = msg_class![env; MPMoviePlayerController alloc];
        () = msg![env; a setInitialPlaybackTime:2.25f64];
        () = msg![env; a play];
        let t: NSTimeInterval = msg![env; a currentPlaybackTime];
        assert_eq!(t, 2.25);
        () = msg![env; b play];
        () = msg![env; b setInitialPlaybackTime:4.5f64];
        let t: NSTimeInterval = msg![env; b currentPlaybackTime];
        assert_eq!(t, 4.5);
        () = msg![env; b setCurrentPlaybackTime:6.0f64];
        () = msg![env; b setInitialPlaybackTime:3.0f64];
        let t: NSTimeInterval = msg![env; b currentPlaybackTime];
        assert_eq!(t, 6.0);
        () = msg![env; b stop];
        release(env,a);
        release(env,b);
    }

    #[test]
    fn phase3_movie_position_round_trip() {
        let mut e = Environment::new_fake_for_test_with_thread();
        let env = &mut e;
        let player: id = msg_class![env; MPMoviePlayerController alloc];
        let other: id = msg_class![env; MPMoviePlayerController alloc];
        () = msg![env; player setCurrentPlaybackTime:17.125f64];
        let a: NSTimeInterval = msg![env; player currentPlaybackTime];
        let b: NSTimeInterval = msg![env; other currentPlaybackTime];
        assert_eq!((a,b), (17.125,0.0));
        release(env, player);
        release(env, other);
    }

    #[test]
    fn dev_244_movie_repeat_mode_is_paired_state() {
        let exported_names: Vec<_> = crate::frameworks::media_player::DYLIB
            .constant_exports
            .iter()
            .flat_map(|exports| exports.iter().map(|(name, _)| *name))
            .collect();
        assert!(exported_names.contains(
            &"_MPMusicPlayerControllerVolumeDidChangeNotification"
        ));

        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let player: id = msg_class![env; MPMoviePlayerController alloc];
        let initial: MPMovieRepeatMode = msg![env; player repeatMode];
        assert_eq!(initial, MPMovieRepeatModeNone);
        () = msg![env; player setRepeatMode:1i32];
        let repeated: MPMovieRepeatMode = msg![env; player repeatMode];
        assert_eq!(repeated, 1);
        release(env, player);
    }

    #[test]
    fn dev_245_stopping_inactive_movie_does_not_stop_newer_player() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let old: id = msg_class![env; MPMoviePlayerController alloc];
        let new: id = msg_class![env; MPMoviePlayerController alloc];
        () = msg![env; old play];
        () = msg![env; new play];
        () = msg![env; old stop];
        assert_eq!(State::get(env).active_player, Some(new));
        () = msg![env; new stop];
        release(env, old);
        release(env, new);
    }
}
