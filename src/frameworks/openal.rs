/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! OpenAL.
//!
//! This is a thin layer on top of OpenAL Soft, see [crate::audio::openal].
//!
//! Resources:
//! - [OpenAL 1.1 specification](https://www.openal.org/documentation/openal-1.1-specification.pdf)
//! - Apple's [Technical Note TN2199: OpenAL FAQ for iPhone OS](https://web.archive.org/web/20090826202158/http://developer.apple.com/iPhone/library/technotes/tn2008/tn2199.html) (also available [here](https://developer.apple.com/library/archive/technotes/tn2199/_index.html))

use crate::audio::openal as al;
use crate::audio::openal::al_types::*;
use crate::audio::openal::alc_types::*;
use crate::audio::openal::{
    OpenAL, OpenALContext, ALC_DEVICE_SPECIFIER, ALC_FREQUENCY, ALC_MONO_SOURCES, ALC_REFRESH,
    ALC_STEREO_SOURCES, ALC_SYNC, AL_EXTENSIONS, AL_RENDERER, AL_VENDOR, AL_VERSION,
};
use crate::dyld::{export_c_func, FunctionExports, HostDylib};
use crate::libc::string::strcmp;
use crate::mem::{ConstPtr, ConstVoidPtr, GuestUSize, MutPtr, MutVoidPtr, Ptr, SafeWrite};
use crate::Environment;
use std::collections::{HashMap, HashSet};
use std::ffi::{CStr, CString};

pub const DYLIB: HostDylib = HostDylib {
    path: "/System/Library/Frameworks/OpenAL.framework/OpenAL",
    aliases: &[],
    class_exports: &[],
    constant_exports: &[],
    function_exports: &[FUNCTIONS],
};

#[derive(Default)]
pub struct State {
    devices: HashMap<MutPtr<GuestALCdevice>, *mut ALCdevice>,
    contexts: HashMap<MutPtr<GuestALCcontext>, OpenALContext>,
    device_strings: HashMap<(bool, ALenum), ConstPtr<u8>>,
    strings_cache: HashMap<ALenum, ConstPtr<u8>>,
    current_ctx: MutPtr<GuestALCcontext>,
    warned_invalid_contexts: HashSet<MutPtr<GuestALCcontext>>,
    warned_invalid_devices: HashSet<MutPtr<GuestALCdevice>>,
    query_errors: HashMap<MutPtr<GuestALCdevice>, ALenum>,
    warned_null_device: bool,
    warned_mixer_rate: bool,
    warned_mixer_get_rate: bool,
    warned_missing_proc: bool,
    warned_invalid_host_devices: HashSet<*mut ALCdevice>,
    zombie_crisis_lifetime_diagnostic_events: u8,
}

fn log_zombie_crisis_lifetime(env: &mut Environment, event: &str, primary: u32, secondary: i32) {
    if env.bundle.bundle_identifier_optional() != Some("com.kongzhong.zombiec") {
        return;
    }
    let (sequence, current_context, context_count, device_count) = {
        let state = State::get(env);
        if state.zombie_crisis_lifetime_diagnostic_events >= 96 {
            return;
        }
        state.zombie_crisis_lifetime_diagnostic_events += 1;
        (
            state.zombie_crisis_lifetime_diagnostic_events,
            state.current_ctx,
            state.contexts.len(),
            state.devices.len(),
        )
    };
    log!(
        "Zombie Crisis 3D bounded OpenAL lifetime diagnostic: sequence={sequence} event={event} primary={primary:#x} secondary={secondary} current_context={current_context:?} contexts={context_count} devices={device_count}"
    );
}
impl State {
    fn get(env: &mut Environment) -> &mut Self {
        &mut env.framework_state.openal
    }

    fn try_make_current(env: &mut Environment) -> Option<OpenAL<'_>> {
        let state = &mut env.framework_state.openal;
        state
            .contexts
            .get_mut(&state.current_ctx)
            .map(|ctx| ctx.make_current(&mut env.openal_manager))
    }
}

/// Opaque type in guest memory standing in for [ALCdevice] in host memory.
struct GuestALCdevice {
    _filler: u8,
}
impl SafeWrite for GuestALCdevice {}
/// Opaque type in guest memory standing in for [ALCcontext] in host memory.
struct GuestALCcontext {
    _filler: u8,
}
impl SafeWrite for GuestALCcontext {}

macro_rules! try_get_context {
    ($env: ident, $name: ident) => {
        let state = &mut $env.framework_state.openal;
        let ctx_ptr = state.current_ctx;
        let Some($name) = state
            .contexts
            .get_mut(&ctx_ptr)
            .map(|ctx| ctx.make_current(&mut $env.openal_manager))
        else {
            let state = State::get($env);
            if state.warned_invalid_contexts.insert(ctx_ptr) {
                log!(
                    "Attempted to get context but currently active context {:?} is invalid, skipping!",
                    ctx_ptr
                );
            }
            // TODO: set error
            return;
        };
    };
    ($env: ident, $name: ident, $rval: expr) => {
        let state = &mut $env.framework_state.openal;
        let ctx_ptr = state.current_ctx;
        let Some($name) = state
            .contexts
            .get_mut(&ctx_ptr)
            .map(|ctx| ctx.make_current(&mut $env.openal_manager))
        else {
            let state = State::get($env);
            if state.warned_invalid_contexts.insert(ctx_ptr) {
                log!(
                    "Attempted to get context but currently active context {:?} is invalid, skipping!",
                    ctx_ptr
                );
            }
            // TODO: set error
            return $rval;
        };
    };
}

// === alc.h ===

fn alcOpenDevice(env: &mut Environment, devicename: ConstPtr<u8>) -> MutPtr<GuestALCdevice> {
    if !devicename.is_null() {
        // If device name name is not null, we check if it's the one which was
        // obtained from a call to alcGetString(NULL, ALC_DEVICE_SPECIFIER).
        // And if not, we return NULL.

        let d_name = alcGetString(env, Ptr::null(), ALC_DEVICE_SPECIFIER);
        if d_name.is_null() {
            return Ptr::null();
        }
        if strcmp(env, d_name, devicename) != 0 {
            log!(
                "Unsupported device name {:?}, supported is {:?}. Returning NULL",
                env.mem.cstr_at_utf8(devicename),
                env.mem.cstr_at_utf8(d_name)
            );
            return Ptr::null();
        }
    }

    let res = unsafe { al::alcOpenDevice(std::ptr::null()) };
    if res.is_null() {
        log_dbg!("alcOpenDevice(NULL) returned NULL");
        return Ptr::null();
    }

    let guest_res = env.mem.alloc_and_write(GuestALCdevice { _filler: 0 });
    let state = State::get(env);
    state.query_errors.remove(&guest_res);
    state.devices.insert(guest_res, res);
    state.warned_invalid_devices.remove(&guest_res);
    // Remove from host-side device warnings as host pointer is reused.
    state.warned_invalid_host_devices.remove(&res);
    log_dbg!("alcOpenDevice(NULL) => {:?} (host: {:?})", guest_res, res,);
    guest_res
}
fn alcCloseDevice(env: &mut Environment, device: MutPtr<GuestALCdevice>) -> bool {
    if device.is_null() {
        let state = State::get(env);
        if !state.warned_null_device {
            log!("alcCloseDevice() is called with NULL device, ignoring");
            state.warned_null_device = true;
        }
        return false;
    }
    let Some(host_device) = State::get(env).devices.remove(&device) else {
        if State::get(env).warned_invalid_devices.insert(device) {
            log!(
                "alcCloseDevice({:?}) called for unknown/already-closed device, ignoring",
                device
            );
        }
        return false;
    };
    State::get(env).query_errors.remove(&device);
    env.mem.free(device.cast());
    let res = unsafe { al::alcCloseDevice(host_device) };
    log_dbg!("alcCloseDevice({:?}) => {:?}", device, res,);
    res != al::ALC_FALSE
}

fn alcGetError(env: &mut Environment, device: MutPtr<GuestALCdevice>) -> i32 {
    if let Some(error) = State::get(env).query_errors.remove(&device) {
        return error;
    }
    if device.is_null() {
        return al::ALC_NO_ERROR;
    }
    let Some(&host_device) = State::get(env).devices.get(&device) else {
        if State::get(env).warned_invalid_devices.insert(device) {
            log!(
                "alcGetError({:?}): unknown guest device, returning ALC_INVALID_DEVICE",
                device
            );
        }
        return al::ALC_INVALID_DEVICE;
    };

    let res = unsafe { al::alcGetError(host_device) };
    log_dbg!("alcGetError({:?}) => {:#x}", host_device, res);
    res
}

fn alcGetString(
    env: &mut Environment,
    device: MutPtr<GuestALCdevice>,
    param: ALenum,
) -> ConstPtr<u8> {
    let state = State::get(env);
    let host = if device.is_null() {
        std::ptr::null_mut()
    } else if let Some(&host) = state.devices.get(&device) {
        host
    } else {
        // alcGetError already identifies unregistered handles.
        return Ptr::null();
    };
    // The mixer exposes a single device. Keep borrowed strings alive for
    // the session, including across repeated opens using a returned name.
    let list = device.is_null() && param == ALC_DEVICE_SPECIFIER;
    let key = (list, param);
    if let Some(&ptr) = state.device_strings.get(&key) {
        return ptr;
    }
    let bytes: &[u8] = match param {
        ALC_DEVICE_SPECIFIER | al::ALC_DEFAULT_DEVICE_SPECIFIER | al::ALC_EXTENSIONS => {
            let name = unsafe { al::alcGetString(host, param) };
            if name.is_null() {
                return Ptr::null();
            }
            let s = unsafe { CStr::from_ptr(name) };
            if list { s.to_bytes_with_nul() } else { s.to_bytes() }
        }
        al::ALC_INVALID_DEVICE => b"Invalid Device",
        al::ALC_INVALID_CONTEXT => b"Invalid Context",
        al::ALC_INVALID_ENUM => b"Invalid Enum",
        al::ALC_INVALID_VALUE => b"Invalid Value",
        al::ALC_OUT_OF_MEMORY => b"Out of Memory",
        _ => {
            state.query_errors.entry(device).or_insert(al::ALC_INVALID_ENUM);
            return Ptr::null();
        }
    };
    let ptr = env.mem.alloc_and_write_cstr(bytes).cast_const();
    State::get(env).device_strings.insert(key, ptr);
    ptr
}

const STANDARD_CONTEXT_ATTRIBUTES: [ALCint; 5] = [
    ALC_FREQUENCY,
    ALC_REFRESH,
    ALC_SYNC,
    ALC_MONO_SOURCES,
    ALC_STEREO_SOURCES,
];

fn alcCreateContext(
    env: &mut Environment,
    device: MutPtr<GuestALCdevice>,
    attr_list: ConstPtr<i32>,
) -> MutPtr<GuestALCcontext> {
    let attr_list_ptr: *const ALCint = if attr_list.is_null() {
        std::ptr::null()
    } else {
        let mut ptr: MutPtr<i32> = attr_list.cast_mut();
        // attribute list is NULL terminated
        while env.mem.read(ptr) != 0 {
            let attr = env.mem.read(ptr);
            log_dbg!(
                "alcCreateContext attribute {:#x} => {}",
                attr,
                env.mem.read(ptr + 1)
            );
            if !STANDARD_CONTEXT_ATTRIBUTES.contains(&attr) {
                // TODO: strip the attribute instead of passing through?
                log!(
                    "Warning: alcCreateContext requested non-standard attribute: {:#x} => {}",
                    attr,
                    env.mem.read(ptr + 1)
                );
            }
            ptr += 2;
        }

        let list_size = Ptr::to_bits(ptr) - Ptr::to_bits(attr_list);
        let attr_list_slice = env.mem.bytes_at(attr_list.cast(), list_size);
        attr_list_slice.as_ptr() as *const _
    };

    let state = State::get(env);
    let Some(&host_device) = state.devices.get(&device) else {
        if state.warned_invalid_devices.insert(device) {
            log!(
                "alcCreateContext({:?}, (...)): unknown guest device, returning NULL",
                device
            );
        }
        return Ptr::null();
    };

    let res = unsafe {
        OpenALContext::new_with_device_and_attrlist(
            env.openal_manager.as_mut(),
            host_device,
            attr_list_ptr,
        )
    };
    let Ok(ctx) = res else {
        log_dbg!("alcCreateContext({:?}, (...)) returned NULL", device);
        return Ptr::null();
    };

    let guest_res = env.mem.alloc_and_write(GuestALCcontext { _filler: 0 });

    log_dbg!(
        "alcCreateContext({:?}, NULL) => {:?} (host: {:?})",
        device,
        guest_res,
        ctx,
    );

    let state = State::get(env);
    state.contexts.insert(guest_res, ctx);
    state.warned_invalid_contexts.remove(&guest_res);
    log_zombie_crisis_lifetime(env, "create-context", guest_res.to_bits(), 0);
    guest_res
}

fn alcDestroyContext(env: &mut Environment, context: MutPtr<GuestALCcontext>) {
    if context.is_null() {
        log_dbg!("alcDestroyContext() is called with NULL context, ignoring");
        return;
    }

    let state = State::get(env);

    if state.current_ctx == context {
        state.current_ctx = Ptr::null();
    }

    let Some(_host_context) = state.contexts.remove(&context) else {
        // Don’t crash on shutdown / double-destroy.
        if state.warned_invalid_contexts.insert(context) {
            log!(
                "alcDestroyContext({:?}) called for unknown/already-destroyed context, ignoring",
                context
            );
        }

        return;
    };

    env.mem.free(context.cast());
    log_zombie_crisis_lifetime(env, "destroy-context", context.to_bits(), 0);
    log!("alcDestroyContext({:?})", context);
}

fn alcProcessContext(env: &mut Environment, context: MutPtr<GuestALCcontext>) {
    if context.is_null() {
        log_dbg!("alcProcessContext() is called with NULL context, ignoring");
        return;
    }
    let state = State::get(env);
    let Some(host_context) = state.contexts.get_mut(&context) else {
        if state.warned_invalid_contexts.insert(context) {
            log!(
                "alcProcessContext({:?}): unknown guest context, ignoring",
                context
            );
        }
        return;
    };
    host_context.ProcessContext()
}
fn alcSuspendContext(env: &mut Environment, context: MutPtr<GuestALCcontext>) {
    if context.is_null() {
        log_dbg!("alcSuspendContext() is called with NULL context, ignoring");
        return;
    }
    let state = State::get(env);
    let Some(host_context) = state.contexts.get_mut(&context) else {
        if state.warned_invalid_contexts.insert(context) {
            log!(
                "alcSuspendContext({:?}): unknown guest context, ignoring",
                context
            );
        }
        return;
    };
    host_context.SuspendContext()
}

fn alcMakeContextCurrent(env: &mut Environment, context: MutPtr<GuestALCcontext>) -> bool {
    let res = if context.is_null() || State::get(env).contexts.contains_key(&context) {
        State::get(env).current_ctx = context;
        true
    } else {
        false
    };
    log_zombie_crisis_lifetime(
        env,
        "make-context-current",
        context.to_bits(),
        i32::from(res),
    );
    log_dbg!("alcMakeContextCurrent({:?}) => {}", context, res);
    res
}

fn alcGetCurrentContext(env: &mut Environment) -> MutPtr<GuestALCcontext> {
    State::get(env).current_ctx
}

fn alcGetContextsDevice(
    env: &mut Environment,
    context: MutPtr<GuestALCcontext>,
) -> MutPtr<GuestALCdevice> {
    if context.is_null() {
        log_dbg!("alcGetContextsDevice() is called with NULL context, ignoring");
        return Ptr::null();
    }

    let state = State::get(env);

    let Some(host_context) = state.contexts.get(&context) else {
        if state.warned_invalid_contexts.insert(context) {
            log!(
                "alcGetContextsDevice(): unknown guest context {:?}, returning NULL",
                context
            );
        }
        return Ptr::null();
    };

    let host_device = host_context.GetContextsDevice();

    if host_device.is_null() {
        log_dbg!("alcGetContextsDevice(): host device is NULL, ignoring");
        return Ptr::null();
    }

    let Some((&guest_device, _)) = state
        .devices
        .iter()
        .find(|(_guest, &host)| host == host_device)
    else {
        if state.warned_invalid_host_devices.insert(host_device) {
            log!(
                "alcGetContextsDevice(): host device {:?} not found in mapping (shutdown race?), returning NULL",
                host_device
            );
        }
        return Ptr::null();
    };

    guest_device
}

fn alcGetProcAddress(
    env: &mut Environment,
    _device: ConstPtr<GuestALCdevice>,
    func_name: ConstPtr<u8>,
) -> MutVoidPtr {
    if func_name.is_null() {
        return Ptr::null();
    }
    let Ok(name) = env.mem.cstr_at_utf8(func_name) else {
        return Ptr::null();
    };
    if !name.starts_with("al") {
        return Ptr::null();
    }
    let symbol = format!("_{name}");
    match env.dyld.create_proc_address(&mut env.mem, &mut env.cpu, &symbol) {
        Ok(ptr) => Ptr::from_bits(ptr.addr_with_thumb_bit()),
        Err(()) => {
            // An unavailable extension is an optional lookup, not a required import.
            let state = State::get(env);
            if !state.warned_missing_proc {
                state.warned_missing_proc = true;
                log!("OpenAL procedure {symbol} unavailable, returning NULL.");
            }
            Ptr::null()
        }
    }
}

// TODO: more functions

// === al.h ===

fn alGetError(env: &mut Environment) -> i32 {
    // Super Monkey Ball and other apps try to use this function (rather than
    // alcGetError) to figure out whether opening the device succeeded. This
    // is not correct and seems to be a bug. Presumably iPhone OS doesn't mind
    // this, but OpenAL Soft returns an error in this case, and the game skips
    // the rest of its audio initialization.
    // Some other apps will try to call this on a context that is deleted
    // (typically from another thread), so we need to silently be ok with this.
    try_get_context!(env, context, al::AL_NO_ERROR);
    let res = unsafe { context.GetError() };
    #[cfg(windows)]
    if crate::phase1::probe("audioFlow") && res != 0 { log!("audioFlow error={res:#x}"); }
    log_dbg!("alGetError() => {:#x}", res);
    res
}

fn alDistanceModel(env: &mut Environment, value: ALenum) {
    try_get_context!(env, context);
    unsafe { context.DistanceModel(value) };
}

fn alGetEnumValue(env: &mut Environment, enumName: ConstPtr<u8>) -> ALenum {
    let s = env.mem.cstr_at_utf8(enumName).unwrap();
    let ss = CString::new(s).unwrap();

    let res = unsafe { OpenALContext::GetEnumValue(ss.as_ptr()) };
    log_dbg!("alGetEnumValue({:?}) => {:?}", s, res);
    res
}

fn alIsBuffer(env: &mut Environment, buffer: ALuint) -> ALboolean {
    try_get_context!(env, context, 0);
    unsafe { context.IsBuffer(buffer) }
}

fn alGetBufferi(env: &mut Environment, buffer: ALuint, param: ALenum, value: MutPtr<ALint>) {
    let value = env.mem.ptr_at(value, 1);
    try_get_context!(env, context);
    unsafe { context.GetBufferi(buffer, param, value) }
}

fn alIsSource(env: &mut Environment, source: ALuint) -> ALboolean {
    try_get_context!(env, context, 0);
    unsafe { context.IsSource(source) }
}

fn alIsExtensionPresent(env: &mut Environment, ext_name: ConstPtr<u8>) -> ALboolean {
    try_get_context!(env, context, 0);
    let s = env.mem.cstr_at_utf8(ext_name).unwrap();
    let ss = CString::new(s).unwrap();
    unsafe { context.IsExtensionPresent(ss.as_ptr()) }
}

fn alEnable(env: &mut Environment, capability: ALenum) {
    try_get_context!(env, context);
    unsafe { context.Enable(capability) };
}

fn alGetString(env: &mut Environment, param: ALenum) -> ConstPtr<u8> {
    let res = if let Some(&str) = env.framework_state.openal.strings_cache.get(&param) {
        str
    } else {
        // Those values are extracted from the iPhone 3GS, iOS 4.0.1
        // (same values were seen on the iPhone Simulator)
        let s: &[u8] = match param {
            AL_VENDOR => b"Apple Inc.",
            AL_VERSION => b"1.1",
            AL_RENDERER => b"Software",
            AL_EXTENSIONS => b"AL_EXT_OFFSET AL_EXT_LINEAR_DISTANCE AL_EXT_EXPONENT_DISTANCE AL_EXT_STATIC_BUFFER",
            _ => unreachable!()
        };
        let new_str = env.mem.alloc_and_write_cstr(s).cast_const();
        env.framework_state
            .openal
            .strings_cache
            .insert(param, new_str);
        new_str
    };
    log_dbg!(
        "alGetString({}) => '{:?}'",
        param,
        env.mem.cstr_at_utf8(res)
    );
    res
}

fn alListenerf(env: &mut Environment, param: ALenum, value: ALfloat) {
    try_get_context!(env, context);
    unsafe { context.Listenerf(param, value) };
}
fn alListenerfv(env: &mut Environment, param: ALenum, values: ConstPtr<ALfloat>) {
    // we assume that at least 1 parameter should be passed
    let values = env.mem.ptr_at(values, 1);
    try_get_context!(env, context);
    unsafe { context.Listenerfv(param, values) };
}
fn alListener3f(
    env: &mut Environment,

    param: ALenum,
    value1: ALfloat,
    value2: ALfloat,
    value3: ALfloat,
) {
    try_get_context!(env, context);
    unsafe { context.Listener3f(param, value1, value2, value3) };
}
fn alListeneri(env: &mut Environment, param: ALenum, value: ALint) {
    try_get_context!(env, context);
    unsafe { context.Listeneri(param, value) };
}
fn alListener3i(env: &mut Environment, param: ALenum, value1: ALint, value2: ALint, value3: ALint) {
    try_get_context!(env, context);
    unsafe { context.Listener3i(param, value1, value2, value3) };
}
fn alListeneriv(env: &mut Environment, param: ALenum, values: ConstPtr<ALint>) {
    let values = env.mem.ptr_at(values, 3); // upper bound
    try_get_context!(env, context);
    unsafe { context.Listeneriv(param, values) };
}

fn alGetListenerf(env: &mut Environment, param: ALenum, value: MutPtr<ALfloat>) {
    let value = env.mem.ptr_at_mut(value, 1);
    try_get_context!(env, context);
    unsafe { context.GetListenerf(param, value) };
}
fn alGetListener3f(
    env: &mut Environment,

    param: ALenum,
    value1: MutPtr<ALfloat>,
    value2: MutPtr<ALfloat>,
    value3: MutPtr<ALfloat>,
) {
    try_get_context!(env, context);
    let mut values = [0.0; 3];
    unsafe { context.GetListener3f(param, &mut values[0], &mut values[1], &mut values[2]) };
    env.mem.write(value1, values[0]);
    env.mem.write(value2, values[1]);
    env.mem.write(value3, values[2]);
}
fn alGetListenerfv(env: &mut Environment, param: ALenum, values: MutPtr<ALfloat>) {
    let values = env.mem.ptr_at_mut(values, 3); // upper bound
    try_get_context!(env, context);
    unsafe { context.GetListenerfv(param, values) };
}
fn alGetListeneri(env: &mut Environment, param: ALenum, value: MutPtr<ALint>) {
    let value = env.mem.ptr_at_mut(value, 1);
    try_get_context!(env, context);
    unsafe { context.GetListeneri(param, value) };
}
fn alGetListener3i(
    env: &mut Environment,

    param: ALenum,
    value1: MutPtr<ALint>,
    value2: MutPtr<ALint>,
    value3: MutPtr<ALint>,
) {
    let mut values = [0; 3];
    try_get_context!(env, context);
    unsafe { context.GetListener3i(param, &mut values[0], &mut values[1], &mut values[2]) };
    env.mem.write(value1, values[0]);
    env.mem.write(value2, values[1]);
    env.mem.write(value3, values[2]);
}
fn alGetListeneriv(env: &mut Environment, param: ALenum, values: MutPtr<ALint>) {
    let values = env.mem.ptr_at_mut(values, 3); // upper bound
    try_get_context!(env, context);
    unsafe { context.GetListeneriv(param, values) };
}

fn alGenSources(env: &mut Environment, n: ALsizei, sources: MutPtr<ALuint>) {
    let n_usize: GuestUSize = n.try_into().unwrap();
    let sources_ptr = sources;
    {
        let sources = env.mem.ptr_at_mut(sources_ptr, n_usize);
        try_get_context!(env, context);
        unsafe { context.GenSources(n, sources) };
    }
    let first = if n > 0 { env.mem.read(sources_ptr) } else { 0 };
    log_zombie_crisis_lifetime(env, "generate-sources", first, n);
}
fn alDeleteSources(env: &mut Environment, n: ALsizei, sources: ConstPtr<ALuint>) {
    let n_usize: GuestUSize = n.try_into().unwrap();
    let first = if n > 0 { env.mem.read(sources) } else { 0 };
    {
        let sources = env.mem.ptr_at(sources, n_usize);
        try_get_context!(env, context);
        unsafe { context.DeleteSources(n, sources) };
    }
    log_zombie_crisis_lifetime(env, "delete-sources", first, n);
}

fn alSourcef(env: &mut Environment, source: ALuint, param: ALenum, value: ALfloat) {
    #[cfg(any(windows, target_os = "ios"))]
    if param == crate::audio::openal::AL_GAIN { crate::audio::openal::meter::gain(value); }
    try_get_context!(env, context);
    unsafe { context.Sourcef(source, param, value) };
}
fn alSourcefv(env: &mut Environment, source: ALuint, param: ALenum, values: ConstPtr<ALfloat>) {
    // we assume that at least 1 parameter should be passed
    let values = env.mem.ptr_at(values, 1);
    try_get_context!(env, context);
    unsafe { context.Sourcefv(source, param, values) };
}
fn alSource3f(
    env: &mut Environment,
    source: ALuint,
    param: ALenum,
    value1: ALfloat,
    value2: ALfloat,
    value3: ALfloat,
) {
    try_get_context!(env, context);
    unsafe { context.Source3f(source, param, value1, value2, value3) };
}
fn alSourcei(env: &mut Environment, source: ALuint, param: ALenum, value: ALint) {
    try_get_context!(env, context);
    unsafe { context.Sourcei(source, param, value) };
}
fn alSource3i(
    env: &mut Environment,
    source: ALuint,
    param: ALenum,
    value1: ALint,
    value2: ALint,
    value3: ALint,
) {
    try_get_context!(env, context);
    unsafe { context.Source3i(source, param, value1, value2, value3) };
}
fn alSourceiv(env: &mut Environment, source: ALuint, param: ALenum, values: ConstPtr<ALint>) {
    let values = env.mem.ptr_at(values, 3); // upper bound
    try_get_context!(env, context);
    unsafe { context.Sourceiv(source, param, values) };
}

fn alGetSourcef(env: &mut Environment, source: ALuint, param: ALenum, value: MutPtr<ALfloat>) {
    let value = env.mem.ptr_at_mut(value, 1);
    try_get_context!(env, context);
    unsafe { context.GetSourcef(source, param, value) };
}
fn alGetSource3f(
    env: &mut Environment,
    source: ALuint,
    param: ALenum,
    value1: MutPtr<ALfloat>,
    value2: MutPtr<ALfloat>,
    value3: MutPtr<ALfloat>,
) {
    let mut values = [0.0; 3];
    try_get_context!(env, context);
    unsafe {
        context.GetSource3f(
            source,
            param,
            &mut values[0],
            &mut values[1],
            &mut values[2],
        )
    };
    env.mem.write(value1, values[0]);
    env.mem.write(value2, values[1]);
    env.mem.write(value3, values[2]);
}
fn alGetSourcefv(env: &mut Environment, source: ALuint, param: ALenum, values: MutPtr<ALfloat>) {
    let values = env.mem.ptr_at_mut(values, 3); // upper bound
    try_get_context!(env, context);
    unsafe { context.GetSourcefv(source, param, values) };
}
fn alGetSourcei(env: &mut Environment, source: ALuint, param: ALenum, value: MutPtr<ALint>) {
    let value = env.mem.ptr_at_mut(value, 1);
    try_get_context!(env, context);
    unsafe { context.GetSourcei(source, param, value) };
}
fn alGetSource3i(
    env: &mut Environment,
    source: ALuint,
    param: ALenum,
    value1: MutPtr<ALint>,
    value2: MutPtr<ALint>,
    value3: MutPtr<ALint>,
) {
    let mut values = [0; 3];
    try_get_context!(env, context);
    unsafe {
        context.GetSource3i(
            source,
            param,
            &mut values[0],
            &mut values[1],
            &mut values[2],
        )
    };
    env.mem.write(value1, values[0]);
    env.mem.write(value2, values[1]);
    env.mem.write(value3, values[2]);
}
fn alGetSourceiv(env: &mut Environment, source: ALuint, param: ALenum, values: MutPtr<ALint>) {
    let values = env.mem.ptr_at_mut(values, 3); // upper bound
    try_get_context!(env, context);
    unsafe { context.GetSourceiv(source, param, values) };
}

#[cfg(windows)]
fn trace_audio_event(event: &str, id: ALuint, count: ALsizei) {
    if crate::phase1::probe("audioFlow") {
        static CALLS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        if CALLS.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 240 {
            log!("audioFlow {event} id={id} count={count}");
        }
    }
}

fn alSourcePlay(env: &mut Environment, source: ALuint) {
    #[cfg(windows)]
    trace_audio_event("play", source, 1);
    #[cfg(any(windows, target_os = "ios"))]
    {
        use crate::audio::openal::meter::{record, Stage};
        record(Stage::Direct);
    }
    try_get_context!(env, context);
    unsafe { context.SourcePlay(source) };
    log_zombie_crisis_lifetime(env, "source-play", source, 0);
}
fn alSourcePause(env: &mut Environment, source: ALuint) {
    try_get_context!(env, context);
    unsafe { context.SourcePause(source) };
}
fn alSourceStop(env: &mut Environment, source: ALuint) {
    try_get_context!(env, context);
    unsafe { context.SourceStop(source) };
    log_zombie_crisis_lifetime(env, "source-stop", source, 0);
}
fn alSourceRewind(env: &mut Environment, source: ALuint) {
    try_get_context!(env, context);
    unsafe { context.SourceRewind(source) };
}

fn alSourcePlayv(env: &mut Environment, nsources: ALsizei, sources: ConstPtr<ALuint>) {
    #[cfg(any(windows, target_os = "ios"))]
    {
        use crate::audio::openal::meter::{record, Stage};
        record(Stage::Direct);
    }
    let nsources_usize: GuestUSize = nsources.try_into().unwrap();
    let sources = env.mem.ptr_at(sources, nsources_usize);
    try_get_context!(env, context);
    unsafe { context.SourcePlayv(nsources, sources) };
}
fn alSourcePausev(env: &mut Environment, nsources: ALsizei, sources: ConstPtr<ALuint>) {
    let nsources_usize: GuestUSize = nsources.try_into().unwrap();
    let sources = env.mem.ptr_at(sources, nsources_usize);
    try_get_context!(env, context);
    unsafe { context.SourcePausev(nsources, sources) };
}
fn alSourceStopv(env: &mut Environment, nsources: ALsizei, sources: ConstPtr<ALuint>) {
    let nsources_usize: GuestUSize = nsources.try_into().unwrap();
    let sources = env.mem.ptr_at(sources, nsources_usize);
    try_get_context!(env, context);
    unsafe { context.SourceStopv(nsources, sources) };
}
fn alSourceRewindv(env: &mut Environment, nsources: ALsizei, sources: ConstPtr<ALuint>) {
    let nsources_usize: GuestUSize = nsources.try_into().unwrap();
    let sources = env.mem.ptr_at(sources, nsources_usize);
    try_get_context!(env, context);
    unsafe { context.SourceRewindv(nsources, sources) };
}

fn alSourceQueueBuffers(
    env: &mut Environment,
    source: ALuint,
    nb: ALsizei,
    buffers: ConstPtr<ALuint>,
) {
    #[cfg(windows)]
    trace_audio_event("queue", source, nb);
    let nb_usize: GuestUSize = nb.try_into().unwrap();
    {
        let buffers = env.mem.ptr_at(buffers, nb_usize);
        try_get_context!(env, context);
        unsafe { context.SourceQueueBuffers(source, nb, buffers) }
    }
    log_zombie_crisis_lifetime(env, "source-queue-buffers", source, nb);
}
fn alSourceUnqueueBuffers(
    env: &mut Environment,
    source: ALuint,
    nb: ALsizei,
    buffers: MutPtr<ALuint>,
) {
    // Apple's sample code for a looping sound effect contains a function called
    // SoundEngineEffect::ClearSourceBuffers() that has the following pattern:
    //
    //    alGetSourcei(source, AL_BUFFERS_QUEUED, &n);
    //    alSourceUnqueueBuffers(source, n, &buffers);
    //
    // Unfortunately, this is incorrect code in some circumstances: unqueueing
    // buffers while they are playing is not permitted by the OpenAL spec! Maybe
    // it worked with Apple's OpenAL implementation for some reason, but OpenAL
    // Soft does not tolerate this, so many apps that used this sample code
    // (e.g. Super Monkey Ball) run into an unexpected OpenAL error.
    //
    // Limiting the number dequeued seems to be an effective workaround for the
    // apps that have been tested. That sample code isn't interested in actually
    // using the returned buffer IDs, so it's no problem that we write too few.
    try_get_context!(env, context);
    let buffers_processed = {
        let mut val = 0;
        unsafe { context.GetSourcei(source, al::AL_BUFFERS_PROCESSED, &mut val) };
        val
    };
    let nb = if buffers_processed < nb {
        log_dbg!("Applying workaround for Apple sample code bug: ignoring unqueueing of {}/{} processed buffers from source {}", nb, buffers_processed, source);
        buffers_processed
    } else {
        nb
    };

    let nb_usize: GuestUSize = nb.try_into().unwrap();
    let buffers = env.mem.ptr_at_mut(buffers, nb_usize);
    unsafe { context.SourceUnqueueBuffers(source, nb, buffers) }
}

fn alGenBuffers(env: &mut Environment, n: ALsizei, buffers: MutPtr<ALuint>) {
    let n_usize: GuestUSize = n.try_into().unwrap();
    let buffers_ptr = buffers;
    {
        let buffers = env.mem.ptr_at_mut(buffers_ptr, n_usize);
        try_get_context!(env, context);
        unsafe { context.GenBuffers(n, buffers) };
    }
    let first = if n > 0 { env.mem.read(buffers_ptr) } else { 0 };
    log_zombie_crisis_lifetime(env, "generate-buffers", first, n);
}
fn alDeleteBuffers(env: &mut Environment, n: ALsizei, buffers: ConstPtr<ALuint>) {
    let n_usize: GuestUSize = n.try_into().unwrap();
    let first = if n > 0 { env.mem.read(buffers) } else { 0 };
    let buffers = env.mem.ptr_at(buffers, n_usize);
    let ctx_ptr = State::get(env).current_ctx;
    let Some(context) = State::try_make_current(env) else {
        let state = State::get(env);
        if state.warned_invalid_contexts.insert(ctx_ptr) {
            log!(
                "Attempted alDeleteBuffers({}, {:?}) with inactive context {:?}, skipping!",
                n,
                buffers,
                ctx_ptr
            );
        }
        return;
    };
    unsafe { context.DeleteBuffers(n, buffers) };
    log_zombie_crisis_lifetime(env, "delete-buffers", first, n);
}

fn alBufferData(
    env: &mut Environment,
    buffer: ALuint,
    format: ALenum,
    data: ConstVoidPtr,
    size: ALsizei,
    samplerate: ALsizei,
) {
    let size_usize: GuestUSize = size.try_into().unwrap();
    let data_ptr: *const ALvoid = if data.is_null() {
        std::ptr::null()
    } else {
        let data_slice = env.mem.bytes_at(data.cast(), size_usize);
        data_slice.as_ptr() as *const _
    };
    try_get_context!(env, context);
    unsafe { context.BufferData(buffer, format, data_ptr, size, samplerate) };
    #[cfg(windows)]
    trace_audio_event("buffer", buffer, size);
}

/// This is an Apple extension that treats the data passed as a static buffer
/// rather than a temporary one, which means it never has to be copied.
/// OpenAL Soft doesn't support this, so we pass through to `alBufferData`
/// and hope the guest app doesn't rely on the static-ness (it shouldn't).
fn alBufferDataStatic(
    env: &mut Environment,
    buffer: ALuint,
    format: ALenum,
    data: ConstVoidPtr,
    size: ALsizei,
    samplerate: ALsizei,
) {
    alBufferData(env, buffer, format, data, size, samplerate);
}

// Apple-specific extension to OpenAL
fn alcMacOSXMixerOutputRate(env: &mut Environment, value: ALdouble) {
    let state = State::get(env);
    if !state.warned_mixer_rate {
        log!("App wants to set mixer output sample rate to {} Hz", value);
        state.warned_mixer_rate = true;
    }
}
fn alcMacOSXGetMixerOutputRate(env: &mut Environment) -> ALdouble {
    // Default was checked on iPhone 3GS, iOS 4.0.1
    let state = State::get(env);
    if !state.warned_mixer_get_rate {
        log!("App wants to get mixer output sample rate, returning default 0");
        state.warned_mixer_get_rate = true;
    }
    0.0
}

fn alDopplerFactor(env: &mut Environment, value: ALfloat) {
    try_get_context!(env, context);
    unsafe { context.DopplerFactor(value) };
}

fn alDopplerVelocity(env: &mut Environment, value: ALfloat) {
    // Apparently wolf3d sets doppler velocity to zero, but this results in
    // muting all of the audio with Open AL 1.1 soft implementation!
    // Check "A note for OpenAL library implementors regarding OpenAL 1.0" from
    // OpenAL 1.1 specs for more info
    let bundle_id = env.bundle.bundle_identifier();
    if bundle_id.starts_with("com.zodttd.wolf3d")
        || bundle_id.starts_with("com.idsoftware.wolf3d")
        || bundle_id.starts_with("nu.r3.wolf3d")
    {
        log_dbg!("Applying game-specific hack for Wolf3D-iOS: ignoring 0.0 doppler velocity.");
        assert_eq!(value, 0.0);
        return;
    }
    try_get_context!(env, context);
    unsafe { context.DopplerVelocity(value) };
}

fn alSpeedOfSound(env: &mut Environment, value: ALfloat) {
    try_get_context!(env, context);
    unsafe { context.SpeedOfSound(value) };
}

// TODO: more functions

// Note: For some reasons Wolf3d registers many OpenAl functions, but actually
// uses only few ones. To workaround this, we just provide stubs.

fn alcGetEnumValue(
    _env: &mut Environment,
    _device: MutPtr<GuestALCdevice>,
    _enumName: ConstPtr<u8>,
) -> ALenum {
    todo!();
}
fn alc_version_component(param: ALenum, size: ALCsizei) -> Result<ALCint, ALenum> {
    if size <= 0 {
        return Err(al::ALC_INVALID_VALUE);
    }
    match param {
        // ALC_MAJOR_VERSION and ALC_MINOR_VERSION for our OpenAL 1.1 interface.
        0x1000 | 0x1001 => Ok(1),
        _ => Err(al::ALC_INVALID_ENUM),
    }
}

#[test]
fn alc_version_queries_accept_scalar_and_oversized_buffers() {
    assert_eq!(alc_version_component(0x1001, 4), Ok(1));
    assert_eq!(alc_version_component(0x1000, 1), Ok(1));
    assert_eq!(alc_version_component(0x1001, 0), Err(al::ALC_INVALID_VALUE));
    assert_eq!(alc_version_component(-1, 4), Err(al::ALC_INVALID_ENUM));
}

fn alcGetIntegerv(
    env: &mut Environment,
    device: MutPtr<GuestALCdevice>,
    param: ALenum,
    size: ALCsizei,
    values: MutPtr<ALCint>,
) {
    let state = State::get(env);
    let error = if !device.is_null() && !state.devices.contains_key(&device) {
        al::ALC_INVALID_DEVICE
    } else if values.is_null() {
        al::ALC_INVALID_VALUE
    } else {
        match alc_version_component(param, size) {
            Ok(value) => return env.mem.write(values, value),
            Err(error) => error,
        }
    };
    state.query_errors.entry(device).or_insert(error);
}
fn alcIsExtensionPresent(
    _env: &mut Environment,
    _device: MutPtr<GuestALCdevice>,
    _extName: ConstPtr<u8>,
) -> ALCboolean {
    0
}
fn alGetBufferf(_env: &mut Environment, _buffer: ALuint, _param: ALenum, _value: MutPtr<ALfloat>) {
    todo!();
}
fn alDisable(_env: &mut Environment, _capability: ALenum) {
    todo!();
}
fn alGetBoolean(_env: &mut Environment, _param: ALenum) -> ALboolean {
    todo!();
}
fn alGetBooleanv(_env: &mut Environment, _param: ALenum, _values: MutPtr<ALboolean>) {
    todo!();
}
fn alGetDouble(_env: &mut Environment, _param: ALenum) -> ALdouble {
    todo!();
}
fn alGetDoublev(_env: &mut Environment, _param: ALenum, _values: MutPtr<ALdouble>) {
    todo!();
}
fn alGetFloat(_env: &mut Environment, _param: ALenum) -> ALfloat {
    todo!();
}
fn alGetFloatv(_env: &mut Environment, _param: ALenum, _values: MutPtr<ALfloat>) {
    todo!();
}
fn alGetInteger(_env: &mut Environment, _param: ALenum) -> ALint {
    todo!();
}
fn alGetIntegerv(_env: &mut Environment, _param: ALenum, _values: MutPtr<ALint>) {
    todo!();
}
fn alGetProcAddress(env: &mut Environment, funcName: ConstPtr<u8>) -> MutVoidPtr {
    alcGetProcAddress(env, Ptr::null(), funcName)
}
fn alIsEnabled(_env: &mut Environment, _capability: ALenum) -> ALboolean {
    todo!();
}

pub const FUNCTIONS: FunctionExports = &[
    export_c_func!(alcOpenDevice(_)),
    export_c_func!(alcCloseDevice(_)),
    export_c_func!(alcGetError(_)),
    export_c_func!(alcCreateContext(_, _)),
    export_c_func!(alcDestroyContext(_)),
    export_c_func!(alcProcessContext(_)),
    export_c_func!(alcSuspendContext(_)),
    export_c_func!(alcMakeContextCurrent(_)),
    export_c_func!(alcGetProcAddress(_, _)),
    export_c_func!(alGetError()),
    export_c_func!(alDistanceModel(_)),
    export_c_func!(alListenerf(_, _)),
    export_c_func!(alListener3f(_, _, _, _)),
    export_c_func!(alListenerfv(_, _)),
    export_c_func!(alListeneri(_, _)),
    export_c_func!(alListener3i(_, _, _, _)),
    export_c_func!(alListeneriv(_, _)),
    export_c_func!(alGetListenerf(_, _)),
    export_c_func!(alGetListener3f(_, _, _, _)),
    export_c_func!(alGetListenerfv(_, _)),
    export_c_func!(alGetListeneri(_, _)),
    export_c_func!(alGetListener3i(_, _, _, _)),
    export_c_func!(alGetListeneriv(_, _)),
    export_c_func!(alGenSources(_, _)),
    export_c_func!(alDeleteSources(_, _)),
    export_c_func!(alSourcef(_, _, _)),
    export_c_func!(alSource3f(_, _, _, _, _)),
    export_c_func!(alSourcefv(_, _, _)),
    export_c_func!(alSourcei(_, _, _)),
    export_c_func!(alSource3i(_, _, _, _, _)),
    export_c_func!(alSourceiv(_, _, _)),
    export_c_func!(alGetSourcef(_, _, _)),
    export_c_func!(alGetSource3f(_, _, _, _, _)),
    export_c_func!(alGetSourcefv(_, _, _)),
    export_c_func!(alGetSourcei(_, _, _)),
    export_c_func!(alGetSource3i(_, _, _, _, _)),
    export_c_func!(alGetSourceiv(_, _, _)),
    export_c_func!(alSourcePlay(_)),
    export_c_func!(alSourcePause(_)),
    export_c_func!(alSourceStop(_)),
    export_c_func!(alSourceRewind(_)),
    export_c_func!(alSourceQueueBuffers(_, _, _)),
    export_c_func!(alSourceUnqueueBuffers(_, _, _)),
    export_c_func!(alGenBuffers(_, _)),
    export_c_func!(alDeleteBuffers(_, _)),
    export_c_func!(alBufferData(_, _, _, _, _)),
    export_c_func!(alBufferDataStatic(_, _, _, _, _)),
    export_c_func!(alcMacOSXMixerOutputRate(_)),
    export_c_func!(alcMacOSXGetMixerOutputRate()),
    export_c_func!(alcGetContextsDevice(_)),
    export_c_func!(alcGetCurrentContext()),
    export_c_func!(alcGetEnumValue(_, _)),
    export_c_func!(alcGetIntegerv(_, _, _, _)),
    export_c_func!(alcGetString(_, _)),
    export_c_func!(alcIsExtensionPresent(_, _)),
    export_c_func!(alIsBuffer(_)),
    export_c_func!(alGetBufferf(_, _, _)),
    export_c_func!(alGetBufferi(_, _, _)),
    export_c_func!(alEnable(_)),
    export_c_func!(alDisable(_)),
    export_c_func!(alDopplerFactor(_)),
    export_c_func!(alDopplerVelocity(_)),
    export_c_func!(alGetBoolean(_)),
    export_c_func!(alGetBooleanv(_, _)),
    export_c_func!(alGetDouble(_)),
    export_c_func!(alGetDoublev(_, _)),
    export_c_func!(alGetFloat(_)),
    export_c_func!(alGetFloatv(_, _)),
    export_c_func!(alGetInteger(_)),
    export_c_func!(alGetIntegerv(_, _)),
    export_c_func!(alGetEnumValue(_)),
    export_c_func!(alGetProcAddress(_)),
    export_c_func!(alGetString(_)),
    export_c_func!(alIsExtensionPresent(_)),
    export_c_func!(alIsEnabled(_)),
    export_c_func!(alIsSource(_)),
    export_c_func!(alSourcePlayv(_, _)),
    export_c_func!(alSourcePausev(_, _)),
    export_c_func!(alSourceStopv(_, _)),
    export_c_func!(alSourceRewindv(_, _)),
    export_c_func!(alSpeedOfSound(_)),
];

#[test]
fn phase33_optional_audio_extension_lookup() {
    let env = &mut Environment::new_fake_for_test_with_thread();
    for name in ["alcMacOSXRenderingQuality", "alcMacOSMixerOutputRate", "alUnknown", "malloc"] {
        let ptr = env.mem.alloc_and_write_cstr(name.as_bytes());
        assert!(alcGetProcAddress(env, Ptr::null(), ptr.cast_const()).is_null());
        assert!(alGetProcAddress(env, ptr.cast_const()).is_null());
        env.mem.free(ptr.cast());
    }
    let valid = env.mem.alloc_and_write_cstr(b"alGetError");
    assert!(!alGetProcAddress(env, valid.cast_const()).is_null());
    env.mem.free(valid.cast());
}

#[test]
fn phase33_device_string_lifetime() {
    let env = &mut Environment::new_fake_for_test_with_thread();
    let list = alcGetString(env, Ptr::null(), ALC_DEVICE_SPECIFIER);
    let len = env.mem.cstr_at(list).len() as u32;
    assert!(len > 0);
    assert_eq!(env.mem.read(list + (len + 1)), 0);
    for _ in 0..2 {
        let dev = alcOpenDevice(env, list);
        assert!(!dev.is_null());
        let name = alcGetString(env, dev, ALC_DEVICE_SPECIFIER);
        assert_eq!(strcmp(env, name, list), 0);
        assert_eq!(name, alcGetString(env, dev, ALC_DEVICE_SPECIFIER));
        let extensions = alcGetString(env, dev, al::ALC_EXTENSIONS);
        assert!(env.mem.cstr_at(extensions).is_empty());
        assert!(alcGetString(env, dev, -1).is_null());
        assert_eq!(alcGetError(env, dev), al::ALC_INVALID_ENUM);
        assert_eq!(alcGetError(env, dev), al::ALC_NO_ERROR);
        assert!(alcCloseDevice(env, dev));
        assert!(alcGetString(env, dev, ALC_DEVICE_SPECIFIER).is_null());
        assert_eq!(alcGetError(env, dev), al::ALC_INVALID_DEVICE);
    }
}
