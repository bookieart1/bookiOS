/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! `NSRunLoop`.
//!
//! Resources:
//! - Apple's [Threading Programming Guide](https://developer.apple.com/library/archive/documentation/Cocoa/Conceptual/Multithreading/Introduction/Introduction.html)

use super::{ns_string, ns_timer, NSTimeInterval, NSUInteger};
use crate::dyld::{ConstantExports, HostConstant};
use crate::environment::ThreadId;
use crate::frameworks::audio_toolbox::audio_queue::{handle_audio_queue, AudioQueueRef};
use crate::frameworks::audio_toolbox::audio_unit::{render_audio_unit, AudioUnit};
use crate::frameworks::core_animation::ca_transaction;
use crate::frameworks::core_foundation::cf_run_loop::{
    kCFRunLoopCommonModes, kCFRunLoopDefaultMode, CFRunLoopRef,
};
use crate::frameworks::{core_animation, media_player, uikit};
use crate::libc::semaphore::{host_create_semaphore, sem_post, sem_t};
use crate::mem::MutPtr;
use crate::objc::{
    id, msg, msg_class, msg_send, msg_send_no_type_checking, nil, objc_classes, release, retain,
    Class, ClassExports, HostObject, SEL,
};
use crate::Environment;
use std::collections::VecDeque;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// `NSString*`
pub type NSRunLoopMode = id;
// FIXME: Maybe this shouldn't be the same value? See: https://developer.apple.com/library/archive/documentation/Cocoa/Conceptual/Multithreading/RunLoopManagement/RunLoopManagement.html
pub const NSRunLoopCommonModes: &str = kCFRunLoopCommonModes;
pub const NSDefaultRunLoopMode: &str = kCFRunLoopDefaultMode;

pub const CONSTANTS: ConstantExports = &[
    (
        "_NSRunLoopCommonModes",
        HostConstant::NSString(NSRunLoopCommonModes),
    ),
    (
        "_NSDefaultRunLoopMode",
        HostConstant::NSString(NSDefaultRunLoopMode),
    ),
];

#[derive(Default)]
pub struct ThreadLocalState {
    run_loop: id,
}

// One retain and one firing slot even if the same timer is registered
// in several modes. Common membership also covers tracking on the main loop.
const DEFAULT_TIMER: u8 = 1;
const TRACKING_TIMER: u8 = 2;
const COMMON_TIMER: u8 = 4;

struct TimerRegistration {
    timer: id,
    modes: u8,
}

impl TimerRegistration {
    fn active(&self, tracking: bool, main: bool) -> bool {
        let modes = if tracking {
            TRACKING_TIMER | if main { COMMON_TIMER } else { 0 }
        } else {
            DEFAULT_TIMER | COMMON_TIMER
        };
        self.modes & modes != 0
    }
}

fn timer_mode(env: &mut Environment, mode: id) -> Option<u8> {
    for (name, bit) in [
        (NSDefaultRunLoopMode, DEFAULT_TIMER),
        (NSRunLoopCommonModes, COMMON_TIMER),
        (uikit::ui_application::UITrackingRunLoopMode, TRACKING_TIMER),
    ] {
        let key = ns_string::get_static_str(env, name);
        if msg![env; mode isEqualToString:key] {
            return Some(bit);
        }
    }
    None
}

struct NSRunLoopHostObject {
    audio_units: Vec<AudioUnit>,
    /// Weak reference. Audio queue must remove itself when destroyed (TODO).
    /// They are in no particular order.
    audio_queues: Vec<AudioQueueRef>,
    /// Objects to run for performSelector:onThread:(afterDelay:/waitUntilDone:)
    selector_objects: VecDeque<ObjectSelectorSource>,
    /// Strong references to `NSTimer*` in no particular order. Timers are owned
    /// by the run loop. The timer must remove itself when invalidated.
    timers: Vec<TimerRegistration>,
    /// Strong references to `NSPort*` objects scheduled on this run loop.
    /// Mach-message delivery is not emulated yet, but retaining the ports and
    /// keeping the loop alive matches the lifecycle older apps expect.
    ports: Vec<id>,
    /// Strong references to source-0 `CFRunLoopSource` objects. Mode-specific
    /// membership and callbacks are kept by the source object itself.
    sources: Vec<id>,
    /// Set by `CFRunLoopStop`, cleared when the run loop stops.
    stopped: bool,
}
impl HostObject for NSRunLoopHostObject {}

#[derive(Clone, Debug)]
struct ObjectSelectorSource {
    target: id,
    borrowed_finalizer: bool,
    selector: SEL,
    argument: id,
    // None represents an unrepresentably distant deadline. The request
    // remains retained and cancellable without ever becoming immediately due.
    due_by: Option<Instant>,
    order: NSUInteger,
    // Used for waitUntilDone:, (uses NULL if not waiting)
    semaphore: MutPtr<sem_t>,
}

pub const CLASSES: ClassExports = objc_classes! {

(env, this, _cmd);

@implementation NSRunLoop: NSObject

+ (id)mainRunLoop {
    run_loop_for_thread(env, this, 0)
}

+ (id)currentRunLoop {
    run_loop_for_thread(env, this, env.current_thread)
}

// TODO: more accessors

- (id) retain { this }
- (()) release {}
- (id) autorelease { this }

- (CFRunLoopRef)getCFRunLoop {
    // In our implementation these are the same type (they aren't in Apple's).
    this
}

- (())cancelPerformSelectorsWithTarget:(id)target {
    cancel_all_perform_requests_for_target(env, this, target);
}

- (())performSelector:(SEL)selector
                target:(id)target
              argument:(id)argument
                 order:(NSUInteger)order
                 modes:(id)modes {
    // Mode-specific queues are not distinguished yet, but an empty modes
    // array schedules nothing. This preserves the observable next-iteration,
    // ordering and ownership contracts without pretending to emulate private
    // run-loop modes separately.
    let mode_count: NSUInteger = if modes == nil {
        0
    } else {
        msg![env; modes count]
    };
    if mode_count == 0 {
        return;
    }
    add_perform_request_with_order(env, this, target, selector, argument, Some(0.0), false, order);
}

- (())addTimer:(id)timer // NSTimer*
       forMode:(NSRunLoopMode)mode {
    let bit = timer_mode(env, mode).expect("Unsupported timer mode");
    let timers = &mut env.objc.borrow_mut::<NSRunLoopHostObject>(this).timers;
    if let Some(entry) = timers.iter_mut().find(|entry| entry.timer == timer) {
        entry.modes |= bit;
        return;
    }
    retain(env, timer);
    env.objc.borrow_mut::<NSRunLoopHostObject>(this).timers.push(
        TimerRegistration { timer, modes: bit },
    );
    ns_timer::set_run_loop(env, timer, this);
}

- (())addPort:(id)port
       forMode:(NSRunLoopMode)mode {
    let default_mode = ns_string::get_static_str(env, NSDefaultRunLoopMode);
    let common_modes = ns_string::get_static_str(env, NSRunLoopCommonModes);
    assert!(
        msg![env; mode isEqualToString:default_mode]
            || msg![env; mode isEqualToString:common_modes]
    );

    if env
        .objc
        .borrow::<NSRunLoopHostObject>(this)
        .ports
        .contains(&port)
    {
        return;
    }
    retain(env, port);
    env.objc
        .borrow_mut::<NSRunLoopHostObject>(this)
        .ports
        .push(port);
}

- (())removePort:(id)port
          forMode:(NSRunLoopMode)mode {
    let default_mode = ns_string::get_static_str(env, NSDefaultRunLoopMode);
    let common_modes = ns_string::get_static_str(env, NSRunLoopCommonModes);
    assert!(
        msg![env; mode isEqualToString:default_mode]
            || msg![env; mode isEqualToString:common_modes]
    );

    let removed = {
        let ports = &mut env.objc.borrow_mut::<NSRunLoopHostObject>(this).ports;
        if let Some(idx) = ports.iter().position(|&candidate| candidate == port) {
            ports.remove(idx);
            true
        } else {
            false
        }
    };
    if removed {
        release(env, port);
    }
}

- (())run {
    // Like Apple's, CFRunLoopStop doesn't end this, it just runs again.
    loop {
        run_run_loop(env, this, /* single_iteration: */ false, None);
    }
}

- (())runUntilDate:(id)date {
    let time_limit: NSTimeInterval = msg![env; date timeIntervalSince1970];
    run_run_loop(env, this, /* single_iteration: */ false, Some(time_limit));
}

- (bool)runMode:(NSRunLoopMode)mode beforeDate:(id)date {
    // Preserve the existing default fallback for private modes.
    let tracking = timer_mode(env, mode) == Some(TRACKING_TIMER);
    let time_limit = if date == nil {
        None
    } else {
        Some(msg![env; date timeIntervalSince1970])
    };
    run_with_timer_mode(env, this, true, time_limit, tracking);
    true
}

@end

};

/// For use by Audio Toolbox.
pub fn add_audio_unit(env: &mut Environment, run_loop: id, unit: AudioUnit) {
    env.objc
        .borrow_mut::<NSRunLoopHostObject>(run_loop)
        .audio_units
        .push(unit);
}

/// For use by Audio Toolbox.
pub fn remove_audio_unit(env: &mut Environment, run_loop: id, unit: AudioUnit) -> Result<(), ()> {
    let units = &mut env
        .objc
        .borrow_mut::<NSRunLoopHostObject>(run_loop)
        .audio_units;
    if let Some(unit_idx) = units.iter().position(|&item| item == unit) {
        units.remove(unit_idx);
        Ok(())
    } else {
        Err(())
    }
}

/// For use by Audio Toolbox.
/// TODO: Maybe replace this with a `CFRunLoopObserver` or some other generic
/// mechanism?
/// TODO: Handle run loop modes. Currently assumes the common modes.
pub fn add_audio_queue(env: &mut Environment, run_loop: id, queue: AudioQueueRef) {
    env.objc
        .borrow_mut::<NSRunLoopHostObject>(run_loop)
        .audio_queues
        .push(queue);
}

/// For use by Audio Toolbox.
pub fn remove_audio_queue(env: &mut Environment, run_loop: id, queue: AudioQueueRef) {
    let queues = &mut env
        .objc
        .borrow_mut::<NSRunLoopHostObject>(run_loop)
        .audio_queues;
    let queue_idx = queues.iter().position(|&item| item == queue).unwrap();
    queues.remove(queue_idx);
}

/// For use by NSTimer so it can remove itself once it's invalidated.
pub(crate) fn remove_timer(env: &mut Environment, run_loop: id, timer: id) {
    log_dbg!("Removing timer {:?} from run loop {:?}", timer, run_loop,);
    let timers = &mut env.objc.borrow_mut::<NSRunLoopHostObject>(run_loop).timers;
    let index = timers.iter().position(|entry| entry.timer == timer)
        .expect("Timer was not scheduled on this loop");
    timers.swap_remove(index);
    ns_timer::clear_run_loop(env, timer, run_loop);
    release(env, timer);
}

pub(crate) fn contains_timer(env: &mut Environment, run_loop: id, timer: id, mode: id) -> bool {
    let Some(bit) = timer_mode(env, mode) else { return false };
    env.objc.borrow::<NSRunLoopHostObject>(run_loop).timers.iter()
        .any(|entry| entry.timer == timer && entry.modes & bit != 0)
}

pub(crate) fn remove_timer_mode(env: &mut Environment, run_loop: id, timer: id, mode: id) {
    let Some(bit) = timer_mode(env, mode) else { return };
    let timers = &mut env.objc.borrow_mut::<NSRunLoopHostObject>(run_loop).timers;
    if let Some(entry) = timers.iter_mut().find(|entry| entry.timer == timer) {
        entry.modes &= !bit;
        if entry.modes == 0 {
            remove_timer(env, run_loop, timer);
        }
    }
}

/// Adds a selector to perform on the target run loop from
/// performSelector:withObject:onThread:(afterDelay:/waitUntilDone:). The delay
/// arg corrseponds to the afterDelay: arg and should_sync corresponds to
/// waitUntilDone: arg.
///
/// If should_sync is set to true, a semaphore that should
/// be waited on by the calling thread is returned. Otherwise, a null value is
/// returned.
pub(crate) fn add_perform_request(
    env: &mut Environment,
    run_loop: id,
    target: id,
    selector: SEL,
    argument: id,
    delay: Option<f64>,
    should_sync: bool,
) -> MutPtr<sem_t> {
    add_perform_request_with_order(
        env,
        run_loop,
        target,
        selector,
        argument,
        delay,
        should_sync,
        0,
    )
}

fn selector_deadline(now: Instant, delay: Option<f64>) -> Option<Instant> {
    let seconds = delay.unwrap_or(0.0);
    if seconds <= 0.0 { return Some(now); }
    now.checked_add(Duration::try_from_secs_f64(seconds).ok()?)
}

fn add_perform_request_with_order(
    env: &mut Environment,
    run_loop: id,
    target: id,
    selector: SEL,
    argument: id,
    delay: Option<f64>,
    should_sync: bool,
    order: NSUInteger,
) -> MutPtr<sem_t> {
    log_dbg!(
        "Adding object selector request {target:?} {:?} {argument:?} on run loop {run_loop:?}",
        selector.as_str(env.mem.as_mut())
    );
    let selector_name = selector.as_str(&env.mem).to_owned();
    #[cfg(windows)]
    if env.options.display_trace && crate::phase1::automated() && (selector_name.contains("login") || selector_name.contains("error:") || selector_name=="invoke") {
        log!("runloop28 scheduled {target:?} {selector_name} {argument:?} lr={:#x}",env.cpu.regs()[14]);
    }
    env.diagnostic_selector_event(
        "scheduled",
        run_loop,
        target,
        &selector_name,
        argument,
        delay,
    );
    let semaphore = if should_sync {
        host_create_semaphore(env, 0)
    } else {
        MutPtr::null()
    };
    // A synchronous sender stays inside dealloc until delivery or cancellation
    // signals its semaphore. Retaining it here would resurrect a dying object.
    // Delayed and asynchronous calls must still own their targets.
    let borrowed_finalizer = should_sync && delay.is_none()
        && env.objc.inside_final_release(target, env.current_thread);
    if !borrowed_finalizer {
        retain(env, target);
    }
    retain(env, argument);

    let NSRunLoopHostObject {
        selector_objects, ..
    } = &mut env.objc.borrow_mut::<NSRunLoopHostObject>(run_loop);
    let due_by = selector_deadline(Instant::now(), delay);
    let request = ObjectSelectorSource {
        target,
        borrowed_finalizer,
        selector,
        argument,
        due_by,
        order,
        semaphore,
    };
    let insertion = selector_objects
        .iter()
        .position(|candidate| candidate.order > order)
        .unwrap_or(selector_objects.len());
    selector_objects.insert(insertion, request);
    semaphore
}

/// Cancels a selector that was previously requested by [add_perform_request].
/// The argument arg is compared via isEqual, [as documented by Apple]
/// (<https://developer.apple.com/documentation/objectivec/nsobject/1410849-cancelpreviousperformrequestswit?language=objc>)
pub(crate) fn cancel_perform_requests(
    env: &mut Environment,
    run_loop: id,
    target: id,
    selector: SEL,
    argument: id,
) {
    log_dbg!(
        "Removing object selector request {target:?} {:?} {argument:?} on run loop {run_loop:?}",
        selector.as_str(env.mem.as_mut())
    );
    let mut new_selector_objects = VecDeque::new();
    let host_object = env.objc.borrow_mut::<NSRunLoopHostObject>(run_loop);
    let mut selector_objects = std::mem::take(&mut host_object.selector_objects);
    while let Some(obj) = selector_objects.pop_front() {
        if obj.target != target || obj.selector != selector {
            new_selector_objects.push_back(obj);
            continue;
        }
        let curr_arg = obj.argument;
        let arg_equal = if curr_arg.is_null() {
            argument.is_null()
        } else {
            msg![env; curr_arg isEqual:argument]
        };
        if arg_equal {
            let ObjectSelectorSource {
                target,
                borrowed_finalizer,
                argument,
                semaphore,
                ..
            } = obj;
            if !borrowed_finalizer { release(env, target); }
            release(env, argument);
            if !semaphore.is_null() {
                sem_post(env, semaphore);
            }
        } else {
            new_selector_objects.push_back(obj);
        }
    }
    env.objc
        .borrow_mut::<NSRunLoopHostObject>(run_loop)
        .selector_objects = new_selector_objects;
}

#[cfg(test)]
pub(crate) fn pending_perform_request_count(
    env: &Environment,
    run_loop: id,
    target: id,
    selector: SEL,
) -> usize {
    env.objc
        .borrow::<NSRunLoopHostObject>(run_loop)
        .selector_objects
        .iter()
        .filter(|request| request.target == target && request.selector == selector)
        .count()
}

/// Cancels every pending perform request for a target on this run loop. This
/// is the contract behind `-[NSRunLoop cancelPerformSelectorsWithTarget:]`.
/// Target matching is by object identity; retained targets and arguments are
/// released and synchronous waiters are signalled just like the selective
/// cancellation path.
pub(super) fn cancel_all_perform_requests_for_target(
    env: &mut Environment,
    run_loop: id,
    target: id,
) {
    let mut kept = VecDeque::new();
    let mut pending = std::mem::take(
        &mut env
            .objc
            .borrow_mut::<NSRunLoopHostObject>(run_loop)
            .selector_objects,
    );
    while let Some(request) = pending.pop_front() {
        if request.target != target {
            kept.push_back(request);
            continue;
        }
        if !request.borrowed_finalizer { release(env, request.target); }
        release(env, request.argument);
        if !request.semaphore.is_null() {
            sem_post(env, request.semaphore);
        }
    }
    env.objc
        .borrow_mut::<NSRunLoopHostObject>(run_loop)
        .selector_objects = kept;
}

/// For use by `CFRunLoopStop`.
pub fn stop_run_loop(env: &mut Environment, run_loop: id) {
    env.objc.borrow_mut::<NSRunLoopHostObject>(run_loop).stopped = true;
}

pub(crate) fn add_source(env: &mut Environment, run_loop: id, source: id) {
    let order = crate::frameworks::core_foundation::cf_run_loop::source_order(env, source);
    let current_sources = env
        .objc
        .borrow::<NSRunLoopHostObject>(run_loop)
        .sources
        .clone();
    if !current_sources.contains(&source) {
        let index = current_sources
            .iter()
            .position(|&candidate| {
                crate::frameworks::core_foundation::cf_run_loop::source_order(env, candidate)
                    > order
            })
            .unwrap_or(current_sources.len());
        retain(env, source);
        env.objc
            .borrow_mut::<NSRunLoopHostObject>(run_loop)
            .sources
            .insert(index, source);
    }
}

pub(crate) fn contains_source(env: &Environment, run_loop: id, source: id) -> bool {
    env.objc
        .borrow::<NSRunLoopHostObject>(run_loop)
        .sources
        .contains(&source)
}

pub(crate) fn remove_source(env: &mut Environment, run_loop: id, source: id) {
    let removed = {
        let sources = &mut env.objc.borrow_mut::<NSRunLoopHostObject>(run_loop).sources;
        sources
            .iter()
            .position(|&candidate| candidate == source)
            .map(|index| sources.remove(index))
    };
    if removed.is_some() {
        release(env, source);
    }
}

fn deliver_request(env: &mut Environment, run_loop: id, request: ObjectSelectorSource) {
    let ObjectSelectorSource {
        target,
        borrowed_finalizer,
        selector,
        argument,
        due_by: _,
        order: _,
        semaphore,
    } = request;
    log_dbg!("Running object selector request {target:?} {:?} {argument:?} on run loop {run_loop:?}", selector.as_str(env.mem.as_mut()));
    let selector_name = selector.as_str(&env.mem).to_owned();
    #[cfg(windows)]
    if env.options.display_trace && crate::phase1::automated() && (selector_name.contains("login") || selector_name.contains("error:") || selector_name=="invoke") {
        log!("runloop28 delivered {target:?} {selector_name} {argument:?} lr={:#x}",env.cpu.regs()[14]);
    }
    env.diagnostic_selector_event(
        "delivered",
        run_loop,
        target,
        &selector_name,
        argument,
        None,
    );

    if selector_name.ends_with(':') {
        if needs_empty_second_argument(&selector_name, argument) {
            if env.options.display_trace {
                log!("runloop empty second argument for {selector_name}");
            }
            () = msg_send_no_type_checking(env, (target, selector, argument, nil));
        } else {
            () = msg_send_no_type_checking(env, (target, selector, argument));
        }
    } else {
        // As on a device, a method without one ignores it.
        () = msg_send(env, (target, selector));
    }

    if !borrowed_finalizer { release(env, target); }
    release(env, argument);

    if !semaphore.is_null() {
        sem_post(env, semaphore);
    }
}

/// Run the run loop for just a single iteration. This is a special mode just
/// for the app picker, since we don't have `runMode:beforeDate:` yet.
/// (TODO: implement those to replace this.)
pub fn run_run_loop_single_iteration(env: &mut Environment, run_loop: id) {
    run_run_loop(env, run_loop, /* single_iteration: */ true, None)
}

pub fn run_run_loop(
    env: &mut Environment,
    run_loop: id,
    single_iteration: bool,
    unix_time_limit: Option<f64>,
) {
    run_with_timer_mode(env, run_loop, single_iteration, unix_time_limit, false)
}

// Only timer eligibility changes during an explicit tracking-mode run.
// UIKit does not yet initiate a nested tracking loop for a physical drag.
pub(crate) fn run_with_timer_mode(
    env: &mut Environment,
    run_loop: id,
    single_iteration: bool,
    unix_time_limit: Option<f64>,
    tracking: bool,
) {
    if single_iteration {
        log_dbg!(
            "Entering run loop {:?} (single iteration), limit {:?}",
            run_loop,
            unix_time_limit
        );
    } else {
        log_dbg!(
            "Entering run loop {:?} (indefinitely), limit {:?}",
            run_loop,
            unix_time_limit
        );
    }

    // Temporary vectors used to track things without needing a reference to the
    // environment or to lock the object. Re-used each iteration for efficiency.
    let mut timers_tmp = Vec::new();
    let mut audio_queues_tmp = Vec::new();
    let mut audio_units_tmp = Vec::new();
    let mut sources_tmp = Vec::new();

    fn limit_sleep_time(current: &mut Option<Instant>, new: Option<Instant>) {
        if let Some(new) = new {
            *current = Some(current.map_or(new, |i| i.min(new)));
        }
    }

    let is_main_run_loop = env.current_thread == 0;

    loop {
        if is_main_run_loop {
            if let Some(recorder) = &mut env.diagnostics {
                recorder.run_loops += 1;
                let state = env.objc.borrow::<NSRunLoopHostObject>(run_loop);
                recorder.sources = [
                    state.timers.len(),
                    state.selector_objects.len(),
                    state.audio_queues.len(),
                    state.audio_units.len(),
                ];
            }
        }
        let mut sleep_until = None;

        // Commit implicit CATransactions
        // From the CATransaction docs:
        //  "Implicit transactions are created automatically when the layer
        //  tree is modified by a thread without an active transaction and are
        //  committed automatically when the thread’s runloop next iterates."
        ca_transaction::ThreadLocalState::commit_implicit_transaction(env);

        // Like UIKit's main run loop, drain a pool each iteration, so objects
        // autoreleased by, for example, animation delegates, timers or movie
        // notifications don't pile up in the app's outermost pool.
        let pool: id = if is_main_run_loop {
            msg_class![env; NSAutoreleasePool new]
        } else {
            nil
        };

        // We want to process those only on the main run loop
        if is_main_run_loop {
            crate::frameworks::core_animation::ca_transaction::drain_completions(env);
            uikit::ui_view::complete_animations(env);
            crate::frameworks::game_kit::complete_pending(env);
            let next_due = uikit::handle_events(env);
            if env.return_to_app_picker && env.quit_deadline.is_some() {
                // Home finished its save callbacks. Yield to the existing
                // scheduler teardown before layout, timers or further guest
                // messages (even draining the pool could call guest code).
                env.sleep(Duration::ZERO);
                return;
            }
            limit_sleep_time(&mut sleep_until, next_due);

            uikit::ui_view::layout_if_needed(env);
            let next_due = core_animation::recomposite_if_necessary(env, false);
            limit_sleep_time(&mut sleep_until, next_due);
        }

        assert!(timers_tmp.is_empty());
        timers_tmp.extend(env.objc.borrow::<NSRunLoopHostObject>(run_loop).timers.iter()
            .filter(|entry| entry.active(tracking, is_main_run_loop))
            .map(|entry| entry.timer));
        // Retain the timers in case a timer cancels another timer
        // (which releases it)
        for timer in timers_tmp.iter() {
            retain(env, *timer);
        }

        for timer in timers_tmp.drain(..) {
            let next_due = ns_timer::handle_timer(env, timer);
            limit_sleep_time(&mut sleep_until, next_due);
            release(env, timer);
        }

        assert!(sources_tmp.is_empty());
        sources_tmp.extend_from_slice(&env.objc.borrow::<NSRunLoopHostObject>(run_loop).sources);
        for &source in &sources_tmp {
            retain(env, source);
        }
        for source in sources_tmp.drain(..) {
            crate::frameworks::core_foundation::cf_run_loop::handle_source(env, source);
            release(env, source);
        }

        // TODO: We currently don't properly handle if an audio queue or audio
        // unit gets deleted while inside another queue's handler. Fixing this
        // would be best done by implementing a more general run loop source
        // system that can handle invalidation.
        assert!(audio_queues_tmp.is_empty());
        audio_queues_tmp.extend_from_slice(
            &env.objc
                .borrow::<NSRunLoopHostObject>(run_loop)
                .audio_queues,
        );

        for audio_queue in audio_queues_tmp.drain(..) {
            handle_audio_queue(env, audio_queue);
        }

        // TODO: not clear if audio units should be processed in the run loop
        assert!(audio_units_tmp.is_empty());
        audio_units_tmp
            .extend_from_slice(&env.objc.borrow::<NSRunLoopHostObject>(run_loop).audio_units);

        for audio_unit in audio_units_tmp.drain(..) {
            render_audio_unit(env, audio_unit);
        }

        loop {
            let selector_objects = &mut env
                .objc
                .borrow_mut::<NSRunLoopHostObject>(run_loop)
                .selector_objects;
            let to_run = selector_objects
                .iter()
                .enumerate()
                .find(|(_, oss)| oss.due_by.is_some_and(|due_by| Instant::now() >= due_by))
                .map(|(index, _)| index);

            match to_run {
                Some(index) => {
                    // TODO: remove() is linear here
                    let request = selector_objects.remove(index).unwrap();
                    deliver_request(env, run_loop, request);
                }
                None => {
                    for oss in selector_objects {
                        limit_sleep_time(&mut sleep_until, oss.due_by);
                    }
                    break;
                }
            }
        }

        if is_main_run_loop {
            crate::libc::dispatch::run_due_blocks(env);
            media_player::handle_players(env);
            release(env, pool);
        }

        // Unfortunately, touchHLE has to poll for certain things repeatedly;
        // it can't just wait until the next event appears.
        //
        // For optimal responsiveness we could poll as often as possible, but
        // this results in 100% usage of a CPU core and excessive energy use.
        // On the other hand, for optimal energy use we could always sleep until
        // the next scheduled event (e.g. the next timer), but this would lead
        // to late handling of unscheduled events (e.g. a finger movement) and
        // events that are scheduled but we can't get the time for currently
        // (audio queue buffer exhaustion).
        //
        // The compromise used here is that we will wait for a 60th of a second,
        // or until the next scheduled event, whichever is sooner. iPhone OS
        // apps can't do more than 60fps so this should be fine.
        let limit = Duration::from_millis(1000 / 60);
        env.sleep(sleep_until.map_or(limit, |i| i.duration_since(Instant::now()).min(limit)));

        let stopped = &mut env.objc.borrow_mut::<NSRunLoopHostObject>(run_loop).stopped;
        if single_iteration || std::mem::take(stopped) {
            break;
        }

        if let Some(limit) = unix_time_limit {
            // We use Unix epoch as a convenience reference date.
            // (Apple's epoch is less convenient in Rust. And "pure"
            // Rust approach with Duration/Instant is just too troublesome
            // and not worthy to convert back and forth)
            if SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_secs_f64()
                >= limit
            {
                break;
            }
        }
    }
}

/// Helper method for `mainRunLoop` and `currentRunLoop` NSThread class methods
pub(super) fn run_loop_for_thread(env: &mut Environment, this: Class, thread_id: ThreadId) -> id {
    if env.threads[thread_id]
        .framework_state
        .foundation
        .ns_run_loop
        .run_loop
        == nil
    {
        let host_object = Box::new(NSRunLoopHostObject {
            audio_units: Vec::new(),
            audio_queues: Vec::new(),
            selector_objects: VecDeque::new(),
            timers: Vec::new(),
            ports: Vec::new(),
            sources: Vec::new(),
            stopped: false,
        });
        // TODO: is it OK to allocate static object for all threads,
        // not only main one?
        let new = env
            .objc
            .alloc_static_object(this, host_object, &mut env.mem);
        env.threads[thread_id]
            .framework_state
            .foundation
            .ns_run_loop
            .run_loop = new;
    }
    env.threads[thread_id]
        .framework_state
        .foundation
        .ns_run_loop
        .run_loop
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn synchronous_cleanup_borrows_only_the_finalizing_target() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let run_loop: id = msg_class![env; NSRunLoop currentRunLoop];
        let target: id = msg_class![env; NSObject new];
        let arg: id = msg_class![env; NSObject new];
        let sel = env.objc.register_host_selector("isEqual:".to_owned(), &mut env.mem);
        let thread = env.current_thread;
        assert!(env.objc.decrement_refcount(target, thread, 0, 0));
        env.objc.mark_dealloc_call(target, thread, true);
        let sem = add_perform_request(env, run_loop, target, sel, arg, None, true);
        assert_eq!(env.objc.get_refcount(arg).get(), 2);
        () = msg![env; run_loop cancelPerformSelectorsWithTarget:target];
        assert!(env.sem_decrement(sem, false));
        crate::libc::semaphore::host_destroy_semaphore(env, sem);
        assert!(env.objc.inside_final_release(target, thread));
        assert_eq!(env.objc.get_refcount(arg).get(), 1);
        let sem = add_perform_request(env, run_loop, target, sel, arg, None, true);
        let request = env.objc.borrow_mut::<NSRunLoopHostObject>(run_loop)
            .selector_objects.pop_front().unwrap();
        assert!(request.borrowed_finalizer);
        deliver_request(env, run_loop, request);
        assert!(env.sem_decrement(sem, false));
        crate::libc::semaphore::host_destroy_semaphore(env, sem);
        assert!(env.objc.inside_final_release(target, thread));
        assert_eq!(env.objc.get_refcount(arg).get(), 1);
        env.objc.mark_dealloc_call(target, thread, false);
        env.objc.dealloc_object(target, &mut env.mem);
        release(env, arg);
    }

    #[test]
    fn phase28_async_on_running_thread_uses_its_run_loop() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let stack = env.mem.alloc(0x1000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x1000;
        let run_loop: id = msg_class![env; NSRunLoop currentRunLoop];
        let thread: id = msg_class![env; NSThread currentThread];
        let target: id = msg_class![env; NSObject new];
        let selector = env.objc.register_host_selector("description".to_owned(), &mut env.mem);
        () = msg![env; target performSelector:selector onThread:thread withObject:nil waitUntilDone:false];
        let queued = &env.objc.borrow::<NSRunLoopHostObject>(run_loop).selector_objects;
        assert_eq!(queued.len(), 1);
        assert_eq!(queued[0].target, target);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = 0;
        env.mem.free(stack);
    }

    #[test]
    fn cancel_perform_selectors_with_target_removes_only_that_target() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let run_loop: id = msg_class![env; NSRunLoop currentRunLoop];
        let first: id = msg_class![env; NSObject new];
        let second: id = msg_class![env; NSObject new];
        let selector = env
            .objc
            .register_host_selector("description".to_owned(), &mut env.mem);
        add_perform_request(env, run_loop, first, selector, nil, Some(10.0), false);
        add_perform_request(env, run_loop, second, selector, nil, Some(10.0), false);
        () = msg![env; run_loop cancelPerformSelectorsWithTarget:first];
        let queued = &env
            .objc
            .borrow::<NSRunLoopHostObject>(run_loop)
            .selector_objects;
        assert_eq!(queued.len(), 1);
        assert_eq!(queued[0].target, second);
    }

    #[test]
    fn phase28_distant_selector_is_pending_and_cancellable() {
        let now = Instant::now();
        assert_eq!(selector_deadline(now, None), Some(now));
        assert_eq!(selector_deadline(now, Some(-1.0)), Some(now));
        assert_eq!(selector_deadline(now, Some(0.25)), Some(now + Duration::from_millis(250)));
        for huge in [f32::MAX as f64, f64::MAX, f64::INFINITY, f64::NAN] {
            assert_eq!(selector_deadline(now, Some(huge)), None);
        }
        let env = &mut Environment::new_fake_for_test_with_thread();
        let run_loop: id = msg_class![env; NSRunLoop currentRunLoop];
        let target: id = msg_class![env; NSObject new];
        let selector = env.objc.register_host_selector("description".to_owned(), &mut env.mem);
        add_perform_request(env, run_loop, target, selector, nil, Some(f32::MAX as f64), false);
        assert!(env.objc.borrow::<NSRunLoopHostObject>(run_loop).selector_objects[0].due_by.is_none());
        () = msg![env; run_loop cancelPerformSelectorsWithTarget:target];
        assert!(env.objc.borrow::<NSRunLoopHostObject>(run_loop).selector_objects.is_empty());
    }

    #[test]
    fn timer_membership_reports_the_scheduler_list() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let run_loop: id = msg_class![env; NSRunLoop currentRunLoop];
        let timer: id = msg_class![env; NSObject new];
        let mode = ns_string::get_static_str(env, NSDefaultRunLoopMode);
        assert!(!contains_timer(env, run_loop, timer, mode));
        env.objc.borrow_mut::<NSRunLoopHostObject>(run_loop).timers.push(
            TimerRegistration { timer, modes: DEFAULT_TIMER },
        );
        assert!(contains_timer(env, run_loop, timer, mode));
        env.objc.borrow_mut::<NSRunLoopHostObject>(run_loop).timers.clear();
        assert!(!contains_timer(env, run_loop, timer, mode));
        release(env, timer);
    }

    #[test]
    fn phase25_tracking_timer_membership_and_lifetime() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let stack = env.mem.alloc(0x10000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let run_loop: id = msg_class![env; NSRunLoop currentRunLoop];
        let target: id = msg_class![env; NSObject new];
        let sel = env.objc.register_host_selector("description".into(), &mut env.mem);
        let timer: id = msg_class![env; NSTimer timerWithTimeInterval:30.0f64 target:target
            selector:sel userInfo:nil repeats:true];
        let tracking = ns_string::get_static_str(env, uikit::ui_application::UITrackingRunLoopMode);
        let common = ns_string::get_static_str(env, NSRunLoopCommonModes);
        let default = ns_string::get_static_str(env, NSDefaultRunLoopMode);
        let initial = env.objc.get_refcount(timer).get();
        for mode in [common, tracking, tracking] {
            () = msg![env; run_loop addTimer:timer forMode:mode];
        }
        assert_eq!(env.objc.get_refcount(timer).get(), initial + 1);
        assert!(contains_timer(env, run_loop, timer, tracking));
        assert!(contains_timer(env, run_loop, timer, common));
        let entries = &env.objc.borrow::<NSRunLoopHostObject>(run_loop).timers;
        assert_eq!(entries.len(), 1);
        assert!(entries[0].active(false, true) && entries[0].active(true, true));
        remove_timer_mode(env, run_loop, timer, common);
        assert!(!contains_timer(env, run_loop, timer, common));
        assert!(contains_timer(env, run_loop, timer, tracking));
        let slot = &env.objc.borrow::<NSRunLoopHostObject>(run_loop).timers[0];
        assert!(!slot.active(false, true) && slot.active(true, true));
        remove_timer_mode(env, run_loop, timer, tracking);
        assert_eq!(env.objc.get_refcount(timer).get(), initial);
        () = msg![env; run_loop addTimer:timer forMode:default];
        () = msg![env; timer invalidate];
        assert!(!contains_timer(env, run_loop, timer, default));
        assert_eq!(env.objc.get_refcount(timer).get(), initial);
        release(env, target);
        () = msg![env; pool drain];
        env.mem.free(stack);
    }

    #[test]
    fn ordered_perform_requests_keep_lower_orders_first() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let stack = env.mem.alloc(0x1000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x1000;
        let run_loop: id = msg_class![env; NSRunLoop currentRunLoop];
        let target: id = msg_class![env; NSObject new];
        let selector = env
            .objc
            .register_host_selector("description".to_owned(), &mut env.mem);
        let default_mode = ns_string::get_static_str(env, NSDefaultRunLoopMode);
        let modes: id = msg_class![env; NSArray arrayWithObject:default_mode];
        () = msg![env; run_loop performSelector:selector target:target argument:nil order:20u32 modes:modes];
        () = msg![env; run_loop performSelector:selector target:target argument:nil order:5u32 modes:modes];
        let queued = &env
            .objc
            .borrow::<NSRunLoopHostObject>(run_loop)
            .selector_objects;
        assert_eq!(
            queued
                .iter()
                .map(|request| request.order)
                .collect::<Vec<_>>(),
            vec![5, 20]
        );
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = 0;
        env.mem.free(stack);
    }
}

/// The single-object scheduling API cannot supply a second argument.
/// Some legacy callers nevertheless enqueue a two-part selector with
/// no object. Never expose a stale object left in r3 by an earlier call.
/// Leave non-null arguments alone (they may carry non-object values).
fn needs_empty_second_argument(name: &str, argument: id) -> bool {
    argument == nil && name.ends_with(':') && name.matches(':').count() == 2
}

#[test]
fn phase28_deferred_pair_excludes_ordinary_requests() {
    assert!(needs_empty_second_argument("finished:error:", nil));
    assert!(!needs_empty_second_argument("finished:error:", id::from_bits(12)));
    for name in ["description", "setValue:", "a:b:c:", "a:b:c"] {
        assert!(!needs_empty_second_argument(name, nil));
    }
}
