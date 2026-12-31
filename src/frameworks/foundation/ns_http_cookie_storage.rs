/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! `NSHTTPCookieStorage`.
//!
//! Guest-local session cookies. No host cookie store or network access.

use super::{ns_array, ns_string::{get_static_str, to_rust_string}, NSUInteger};
use crate::Environment;
use crate::dyld::{ConstantExports, HostConstant};
use crate::objc::{
    autorelease, id, msg, nil, objc_classes, release, retain, ClassExports, HostObject, NSZonePtr,
};

type NSHTTPCookieAcceptPolicy = NSUInteger;
const NSHTTPCookieAcceptPolicyOnlyFromMainDocumentDomain: NSHTTPCookieAcceptPolicy = 2;

pub const CONSTANTS: ConstantExports = &[
    ("_NSHTTPCookieName", HostConstant::NSString("Name")),
    ("_NSHTTPCookieValue", HostConstant::NSString("Value")),
    ("_NSHTTPCookiePath", HostConstant::NSString("Path")),
    ("_NSHTTPCookieDomain", HostConstant::NSString("Domain")),
    ("_NSHTTPCookieSecure", HostConstant::NSString("Secure")),
    (
        "_NSHTTPCookieManagerAcceptPolicyChangedNotification",
        HostConstant::NSString("NSHTTPCookieManagerAcceptPolicyChangedNotification"),
    ),
    (
        "_NSHTTPCookieManagerCookiesChangedNotification",
        HostConstant::NSString("NSHTTPCookieManagerCookiesChangedNotification"),
    ),
];

#[derive(Default)]
pub struct State {
    /// `NSHTTPCookieStorage*`
    shared_storage: Option<id>,
}

struct NSHTTPCookieStorageHostObject {
    /// Retained `NSHTTPCookie*` objects.
    cookies: Vec<id>,
    accept_policy: NSHTTPCookieAcceptPolicy,
}
impl HostObject for NSHTTPCookieStorageHostObject {}

struct Cookie {
    properties: id,
}
impl HostObject for Cookie {}

fn property(env: &mut Environment, properties: id, key: &'static str) -> id {
    let key = get_static_str(env, key);
    msg![env; properties objectForKey:key]
}

fn cookie_matches(domain: &str, path: &str, host: &str, request: &str) -> bool {
    let host = host.to_ascii_lowercase();
    let domain = domain.to_ascii_lowercase();
    let bare = domain.strip_prefix('.').unwrap_or(&domain);
    !bare.is_empty() && (host == bare || (domain.starts_with('.') && host.ends_with(&domain)))
        && (request == path || request.strip_prefix(path).is_some_and(|tail|
            path.ends_with('/') || tail.starts_with('/')))
}

#[test]
fn session_cookie_scope() {
    assert!(cookie_matches(".example.test", "/a", "x.EXAMPLE.test", "/a/b"));
    assert!(!cookie_matches(".example.test", "/a", "badexample.test", "/a"));
    assert!(!cookie_matches("example.test", "/a", "example.test", "/ab"));
    assert!(!cookie_matches("example.test", "/", "x.example.test", "/"));
}

pub const CLASSES: ClassExports = objc_classes! {

(env, this, _cmd);

@implementation NSHTTPCookie: NSObject

+ (id)allocWithZone:(NSZonePtr)_zone {
    env.objc.alloc_object(this, Box::new(Cookie { properties: nil }), &mut env.mem)
}

+ (id)cookieWithProperties:(id)props {
    let cookie: id = msg![env; this alloc];
    let result: id = msg![env; cookie initWithProperties:props];
    if result == nil { nil } else { autorelease(env, result) }
}

- (id)initWithProperties:(id)props {
    let string = env.objc.get_known_class("NSString", &mut env.mem);
    for key in ["Name", "Value", "Domain", "Path"] {
        let value = property(env, props, key);
        let valid: bool = msg![env; value isKindOfClass:string];
        if !valid || (key != "Value" && to_rust_string(env, value).is_empty()) {
            release(env, this);
            return nil;
        }
    }
    let properties: id = msg![env; props copy];
    env.objc.borrow_mut::<Cookie>(this).properties = properties;
    this
}

- (id)properties {
    env.objc.borrow::<Cookie>(this).properties
}

- (())dealloc {
    let properties = env.objc.borrow::<Cookie>(this).properties;
    if properties != nil { release(env, properties); }
    env.objc.dealloc_object(this, &mut env.mem)
}

- (id)name {
    let props = env.objc.borrow::<Cookie>(this).properties;
    property(env, props, "Name")
}

- (id)value {
    let props = env.objc.borrow::<Cookie>(this).properties;
    property(env, props, "Value")
}

- (id)path {
    let props = env.objc.borrow::<Cookie>(this).properties;
    property(env, props, "Path")
}

- (id)domain {
    let props = env.objc.borrow::<Cookie>(this).properties;
    property(env, props, "Domain")
}

- (bool)isSecure {
    let props = env.objc.borrow::<Cookie>(this).properties;
    let secure = property(env, props, "Secure");
    secure != nil && msg![env; secure boolValue]
}

- (bool)isSessionOnly { true }

@end

@implementation NSHTTPCookieStorage: NSObject

+ (id)allocWithZone:(NSZonePtr)_zone {
    let host_object = Box::new(NSHTTPCookieStorageHostObject {
        cookies: Vec::new(),
        accept_policy: NSHTTPCookieAcceptPolicyOnlyFromMainDocumentDomain,
    });
    env.objc.alloc_object(this, host_object, &mut env.mem)
}

+ (id)sharedHTTPCookieStorage {
    if let Some(storage) = env.framework_state.foundation.ns_http_cookie_storage.shared_storage {
        storage
    } else {
        let storage: id = msg![env; this new];
        env.framework_state.foundation.ns_http_cookie_storage.shared_storage = Some(storage);
        storage
    }
}

- (())dealloc {
    let host_object = env.objc.borrow_mut::<NSHTTPCookieStorageHostObject>(this);
    let cookies = std::mem::take(&mut host_object.cookies);
    for cookie in cookies {
        release(env, cookie);
    }
    env.objc.dealloc_object(this, &mut env.mem)
}

- (id)cookies {
    let cookies = env
        .objc
        .borrow::<NSHTTPCookieStorageHostObject>(this)
        .cookies
        .clone();
    for &cookie in &cookies {
        retain(env, cookie);
    }
    let array = ns_array::from_vec(env, cookies);
    autorelease(env, array)
}

- (id)cookiesForURL:(id)url {
    let mut matching = Vec::new();
    let cookies = env.objc.borrow::<NSHTTPCookieStorageHostObject>(this).cookies.clone();
    if !cookies.is_empty() && url != nil {
        let host: id = msg![env; url host];
        let scheme: id = msg![env; url scheme];
        let path: id = msg![env; url path];
        if host != nil && scheme != nil {
            let host = to_rust_string(env, host);
            let scheme = to_rust_string(env, scheme);
            let path = if path == nil { "/".into() } else { to_rust_string(env, path) };
            let request = if path.is_empty() { "/" } else { path.as_ref() };
            for cookie in cookies {
                let secure: bool = msg![env; cookie isSecure];
                if secure && !scheme.eq_ignore_ascii_case("https") { continue; }
                let domain: id = msg![env; cookie domain];
                let scope: id = msg![env; cookie path];
                if domain == nil || scope == nil { continue; }
                let domain = to_rust_string(env, domain);
                let scope = to_rust_string(env, scope);
                if cookie_matches(&domain, &scope, &host, request) {
                    retain(env, cookie);
                    matching.push(cookie);
                }
            }
        }
    }
    let array = ns_array::from_vec(env, matching);
    autorelease(env, array)
}

- (())setCookie:(id)cookie { // NSHTTPCookie*
    if cookie == nil {
        return;
    }
    let already_present = env
        .objc
        .borrow::<NSHTTPCookieStorageHostObject>(this)
        .cookies
        .contains(&cookie);
    if already_present {
        return;
    }
    retain(env, cookie);
    env.objc
        .borrow_mut::<NSHTTPCookieStorageHostObject>(this)
        .cookies
        .push(cookie);
}

- (())deleteCookie:(id)cookie { // NSHTTPCookie*
    let host_object = env.objc.borrow_mut::<NSHTTPCookieStorageHostObject>(this);
    let Some(index) = host_object.cookies.iter().position(|&candidate| candidate == cookie) else {
        return;
    };
    let removed = host_object.cookies.remove(index);
    release(env, removed);
}

- (())setCookies:(id)cookies // NSArray*
             forURL:(id)_url // NSURL*
     mainDocumentURL:(id)_main_document_url { // NSURL*
    if cookies == nil {
        return;
    }
    let count: NSUInteger = msg![env; cookies count];
    for index in 0..count {
        let cookie: id = msg![env; cookies objectAtIndex:index];
        let _: () = msg![env; this setCookie:cookie];
    }
}

- (NSHTTPCookieAcceptPolicy)cookieAcceptPolicy {
    env.objc
        .borrow::<NSHTTPCookieStorageHostObject>(this)
        .accept_policy
}

- (())setCookieAcceptPolicy:(NSHTTPCookieAcceptPolicy)policy {
    env.objc
        .borrow_mut::<NSHTTPCookieStorageHostObject>(this)
        .accept_policy = policy;
}

- (id)sortedCookiesUsingDescriptors:(id)descriptors { // NSArray<NSSortDescriptor*>*
    let cookies: id = msg![env; this cookies];
    msg![env; cookies sortedArrayUsingDescriptors:descriptors]
}

@end

};
