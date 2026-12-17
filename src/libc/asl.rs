/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! Minimal Apple System Log (ASL) compatibility.
//!
//! ASL was primarily a logging facility. It was deprecated by Apple long ago,
//! but a number of older apps and bundled SDKs still initialise it during
//! startup. Keeping lightweight guest-side handles and accepting messages is
//! sufficient for those callers. Query terms are owned locally. Store searches and persistence are
//! not emulated.

use crate::abi::{DotDotDot, VaList};
use crate::dyld::{export_c_func, FunctionExports};
use crate::mem::{ConstPtr, MutPtr, Ptr, SafeRead};
use crate::Environment;

#[repr(C, packed)]
struct OpaqueAslObject {
    _filler: u8,
}
unsafe impl SafeRead for OpaqueAslObject {}

type AslObjectRef = MutPtr<OpaqueAslObject>;

fn new_object(env: &mut Environment) -> AslObjectRef {
    env.mem.alloc_and_write(OpaqueAslObject { _filler: 0 })
}

fn asl_open(
    env: &mut Environment,
    ident: ConstPtr<u8>,
    facility: ConstPtr<u8>,
    opts: u32,
) -> AslObjectRef {
    log_dbg!("asl_open({:?}, {:?}, {:#x})", ident, facility, opts);
    new_object(env)
}

fn asl_close(env: &mut Environment, client: AslObjectRef) {
    if !client.is_null() {
        env.mem.free(client.cast());
    }
}

#[derive(Default)]
pub(super) struct State {
    messages: std::collections::HashMap<u32, Message>,
}
struct Message {
    query: bool,
    terms: Vec<Term>,
}
struct Term {
    key: Vec<u8>,
    value: MutPtr<u8>,
    _op: u32,
}
impl Term {
    fn dispose(self, env: &mut Environment) {
        if !self.value.is_null() {
            env.mem.free(self.value.cast());
        }
    }
}
fn asl_new(env: &mut Environment, kind: u32) -> AslObjectRef {
    if kind > 1 {
        return Ptr::null();
    }
    let obj = new_object(env);
    env.libc_state.asl.messages.insert(
        obj.to_bits(),
        Message {
            query: kind == 1,
            terms: Vec::new(),
        },
    );
    obj
}

fn asl_free(env: &mut Environment, object: AslObjectRef) {
    if let Some(msg) = env.libc_state.asl.messages.remove(&object.to_bits()) {
        for term in msg.terms {
            term.dispose(env);
        }
        env.mem.free(object.cast());
    }
}

fn set_term(
    env: &mut Environment,
    object: AslObjectRef,
    key: ConstPtr<u8>,
    value: ConstPtr<u8>,
    op: Option<u32>,
) -> i32 {
    if key.is_null() {
        return -1;
    }
    let Some(msg) = env.libc_state.asl.messages.get(&object.to_bits()) else {
        return -1;
    };
    if op.is_some() && !msg.query {
        return -1;
    }
    let key = env.mem.cstr_at(key).to_vec();
    let value = if value.is_null() {
        Ptr::null()
    } else {
        let bytes = env.mem.cstr_at(value).to_vec();
        env.mem.alloc_and_write_cstr(&bytes)
    };
    let msg = env
        .libc_state
        .asl
        .messages
        .get_mut(&object.to_bits())
        .unwrap();
    let item = Term {
        key,
        value,
        _op: op.unwrap_or(0),
    };
    if !msg.query {
        if let Some(t) = msg.terms.iter_mut().find(|t| t.key == item.key) {
            let old = std::mem::replace(t, item);
            old.dispose(env);
            return 0;
        }
    }
    msg.terms.push(item);
    0
}
fn asl_set_query(
    env: &mut Environment,
    q: AslObjectRef,
    key: ConstPtr<u8>,
    value: ConstPtr<u8>,
    op: u32,
) -> i32 {
    set_term(env, q, key, value, Some(op))
}
fn asl_set(env: &mut Environment, q: AslObjectRef, key: ConstPtr<u8>, value: ConstPtr<u8>) -> i32 {
    set_term(env, q, key, value, None)
}
fn asl_unset(env: &mut Environment, q: AslObjectRef, key: ConstPtr<u8>) -> i32 {
    if key.is_null() {
        return -1;
    }
    let Some(msg) = env.libc_state.asl.messages.get_mut(&q.to_bits()) else {
        return -1;
    };
    let key = env.mem.cstr_at(key);
    let Some(i) = msg.terms.iter().position(|t| t.key == key) else {
        return -1;
    };
    let old = msg.terms.remove(i);
    old.dispose(env);
    0
}
fn asl_get(env: &mut Environment, q: AslObjectRef, key: ConstPtr<u8>) -> ConstPtr<u8> {
    if key.is_null() {
        return Ptr::null();
    }
    env.libc_state
        .asl
        .messages
        .get(&q.to_bits())
        .and_then(|m| m.terms.iter().find(|t| t.key == env.mem.cstr_at(key)))
        .map_or(Ptr::null(), |t| t.value.cast_const())
}

fn asl_send(_env: &mut Environment, _client: AslObjectRef, _message: AslObjectRef) -> i32 {
    0
}

fn asl_log(
    _env: &mut Environment,
    _client: AslObjectRef,
    _message: AslObjectRef,
    _level: i32,
    _format: ConstPtr<u8>,
    _args: DotDotDot,
) -> i32 {
    0
}

fn asl_vlog(
    _env: &mut Environment,
    _client: AslObjectRef,
    _message: AslObjectRef,
    _level: i32,
    _format: ConstPtr<u8>,
    _args: VaList,
) -> i32 {
    0
}

fn asl_set_filter(_env: &mut Environment, _client: AslObjectRef, filter: i32) -> i32 {
    filter
}

fn asl_add_log_file(_env: &mut Environment, _client: AslObjectRef, _fd: i32) -> i32 {
    0
}

fn asl_remove_log_file(_env: &mut Environment, _client: AslObjectRef, _fd: i32) -> i32 {
    0
}

fn asl_search(_env: &mut Environment, _client: AslObjectRef, _query: AslObjectRef) -> AslObjectRef {
    Ptr::null()
}

fn aslresponse_next(_env: &mut Environment, _response: AslObjectRef) -> AslObjectRef {
    Ptr::null()
}

fn aslresponse_free(_env: &mut Environment, _response: AslObjectRef) {}

pub const FUNCTIONS: FunctionExports = &[
    export_c_func!(asl_open(_, _, _)),
    export_c_func!(asl_close(_)),
    export_c_func!(asl_new(_)),
    export_c_func!(asl_free(_)),
    export_c_func!(asl_set_query(_, _, _, _)),
    export_c_func!(asl_set(_, _, _)),
    export_c_func!(asl_unset(_, _)),
    export_c_func!(asl_get(_, _)),
    export_c_func!(asl_send(_, _)),
    export_c_func!(asl_log(_, _, _, _, _)),
    export_c_func!(asl_vlog(_, _, _, _, _)),
    export_c_func!(asl_set_filter(_, _)),
    export_c_func!(asl_add_log_file(_, _)),
    export_c_func!(asl_remove_log_file(_, _)),
    export_c_func!(asl_search(_, _)),
    export_c_func!(aslresponse_next(_)),
    export_c_func!(aslresponse_free(_)),
];

#[test]
fn phase3_query_export_and_copied_value() {
    let mut e = Environment::new_fake_for_test_with_thread();
    let env = &mut e;
    let bind = crate::dyld::search_host_dylibs(|d| d.function_exports, "_asl_set_query");
    assert!(bind.is_some(), "missing ASL query setter");
    let key = env.mem.alloc_and_write_cstr(b"Sender");
    let value = env.mem.alloc_and_write_cstr(b"local");
    let q = asl_new(env, 1);
    assert_eq!(
        asl_set_query(env, q, key.cast_const(), value.cast_const(), 2),
        0
    );
    assert_eq!(
        asl_set_query(env, Ptr::null(), key.cast_const(), value.cast_const(), 2),
        -1
    );
    env.mem.free(value.cast());
    let owned = asl_get(env, q, key.cast_const());
    assert!(!owned.is_null());
    assert_eq!(env.mem.cstr_at(owned), b"local");
    assert_eq!(asl_unset(env, q, key.cast_const()), 0);
    assert!(asl_get(env, q, key.cast_const()).is_null());
    assert_eq!(asl_set_query(env, q, key.cast_const(), Ptr::null(), 7), 0);
    assert_eq!(env.libc_state.asl.messages[&q.to_bits()].terms[0]._op, 7);
    asl_free(env, q);
    assert!(env.libc_state.asl.messages.is_empty());
    env.mem.free(key.cast());
}
