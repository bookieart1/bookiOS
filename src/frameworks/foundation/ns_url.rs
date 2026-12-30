/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! `NSURL`.

use super::ns_string::{from_rust_string, get_static_str, to_rust_string};
use super::NSUInteger;
use crate::fs::{GuestPath, GuestPathBuf};
use crate::mem::MutPtr;
use crate::objc::{
    autorelease, id, msg, msg_class, nil, objc_classes, release, retain, ClassExports, HostObject,
    NSZonePtr,
};
use crate::Environment;
use std::borrow::Cow;

/// It seems like there's two kinds of NSURLs: ones for file paths, and others.
/// So far only the former is implemented (TODO).
enum NSURLHostObject {
    /// This is a file URL. The NSString is a system path (no `file:///`).
    ///
    /// This is a wrapper around NSString so that conversions between NSURL
    /// and NSString, which happen often, can be simple and efficient.
    FileURL {
        ns_string: id,
        // A URL string is distinct from the decoded file system path.
        spelling: id,
        directory: bool,
        // Relative file URL save the working directory at the time of creation
        // At the moment, used in the description selector.
        working_directory: GuestPathBuf,
    },
    /// Non-file URL.
    OtherURL { ns_string: id, spelling: id },
}
impl HostObject for NSURLHostObject {}

/// Borrowed for the lifetime of the URL. Retain the unresolved spelling
/// separately when the existing NSURL implementation resolves a base.
pub(crate) fn url_string(env: &mut Environment, url: id) -> id {
    if url == nil {
        return nil;
    }
    let (path, directory) = match *env.objc.borrow(url) {
        NSURLHostObject::OtherURL { ns_string, spelling } => {
            return if spelling == nil { ns_string } else { spelling };
        }
        NSURLHostObject::FileURL { ns_string, spelling, directory, .. } => {
            if spelling != nil {
                return spelling;
            }
            (ns_string, directory)
        }
    };
    // Only path-based constructors need serialization. Never reinterpret
    // literal percent signs in a file name as pre-existing escapes.
    let result = serialized_file_path(&to_rust_string(env, path), directory);
    let value = from_rust_string(env, result);
    let NSURLHostObject::FileURL { spelling, .. } = env.objc.borrow_mut(url) else {
        unreachable!()
    };
    *spelling = value;
    value
}

fn serialized_file_path(path: &str, directory: bool) -> String {
    use std::fmt::Write;
    let mut result = if path.starts_with('/') { "file://".to_owned() } else { String::new() };
    for byte in path.bytes() {
        if byte.is_ascii_alphanumeric() || b"/-._~!$&'()*+,=:@".contains(&byte) {
            result.push(char::from(byte));
        } else {
            write!(result, "%{byte:02X}").unwrap();
        }
    }
    if directory && !result.ends_with('/') {
        result.push('/');
    }
    result
}

pub const CLASSES: ClassExports = objc_classes! {

(env, this, _cmd);

@implementation NSURL: NSObject

+ (id)allocWithZone:(NSZonePtr)_zone {
    let host_object = NSURLHostObject::FileURL { ns_string: nil, spelling: nil, directory: false, working_directory: env.fs.working_directory().into() };
    env.objc.alloc_object(this, Box::new(host_object), &mut env.mem)
}

+ (id)URLWithString:(id)url { // NSString*
    let new: id = msg![env; this alloc];
    let new: id = msg![env; new initWithString:url];
    autorelease(env, new)
}

+ (id)URLWithString:(id)url // NSString*
      relativeToURL:(id)base_url { // NSURL*
    let new: id = msg![env; this alloc];
    let new: id = msg![env; new initWithString:url relativeToURL:base_url];
    autorelease(env, new)
}

+ (id)fileURLWithPath:(id)path { // NSString*
    let new: id = msg![env; this alloc];
    let new: id = msg![env; new initFileURLWithPath:path];
    autorelease(env, new)
}

+ (id)fileURLWithPath:(id)path // NSString*
          isDirectory:(bool)is_dir {
    let new: id = msg![env; this alloc];
    let new: id = msg![env; new initFileURLWithPath:path isDirectory:is_dir];
    autorelease(env, new)
}

- (())dealloc {
    let (value, spelling) = match *env.objc.borrow(this) {
        NSURLHostObject::FileURL { ns_string, spelling, .. }
        | NSURLHostObject::OtherURL { ns_string, spelling } => (ns_string, spelling),
    };
    release(env, value);
    if spelling != nil {
        release(env, spelling);
    }
    env.objc.dealloc_object(this, &mut env.mem)
}

// NSCopying implementation
- (id)copyWithZone:(NSZonePtr)_zone {
    retain(env, this)
}

- (id)initFileURLWithPath:(id)path { // NSString*
    // FIXME: this should guess whether the path is a directory
    msg![env; this initFileURLWithPath:path isDirectory:false]
}

- (id)initFileURLWithPath:(id)path // NSString*
              isDirectory:(bool)is_dir {
    // FIXME: this does not resolve relative paths to be absolute!
    // TODO: this does not strip the file:/// prefix!
    assert!(!to_rust_string(env, path).starts_with("file:"));
    let path = msg![env; path stringByExpandingTildeInPath];
    let path: id = msg![env; path copy];
    *env.objc.borrow_mut(this) = NSURLHostObject::FileURL { ns_string: path, spelling: nil, directory: is_dir, working_directory: env.fs.working_directory().into() };
    this
}

- (id)initWithString:(id)url { // NSString*
    if url == nil {
        return nil;
    }

    let url_string = to_rust_string(env, url);
    if let Some(path) = file_url_to_path(&url_string) {
        let ns_string = from_rust_string(env, path);
        let spelling: id = msg![env; url copy];
        *env.objc.borrow_mut(this) = NSURLHostObject::FileURL {
            ns_string,
            spelling,
            directory: false,
            working_directory: env.fs.working_directory().into(),
        };
        return this;
    }

    // FIXME: non-file URLs are otherwise stored without full parsing.
    let url: id = msg![env; url copy];
    *env.objc.borrow_mut(this) = NSURLHostObject::OtherURL { ns_string: url, spelling: nil };
    this
}

- (id)initWithScheme:(id)scheme // NSString*
                 host:(id)host // NSString*
                 path:(id)path { // NSString*
    if scheme == nil {
        release(env, this);
        return nil;
    }
    let scheme = to_rust_string(env, scheme).into_owned();
    let host = if host == nil {
        String::new()
    } else {
        to_rust_string(env, host).into_owned()
    };
    let path = if path == nil {
        String::new()
    } else {
        to_rust_string(env, path).into_owned()
    };
    let absolute = if host.is_empty() {
        format!("{scheme}:{path}")
    } else if path.is_empty() || path.starts_with('/') {
        format!("{scheme}://{host}{path}")
    } else {
        format!("{scheme}://{host}/{path}")
    };
    let absolute = from_rust_string(env, absolute);
    msg![env; this initWithString:absolute]
}

- (id)initWithString:(id)url // NSString*
       relativeToURL:(id)base_url { // NSURL*
    if url == nil || base_url == nil {
        return msg![env; this initWithString:url];
    }

    // TODO: Keep the relative part and the base separate, for -baseURL,
    // -relativeString and -description. This stores the resolved URL.
    let base_string: id = msg![env; base_url absoluteString];
    let base = to_rust_string(env, base_string).into_owned();
    let reference = to_rust_string(env, url);
    let resolved = resolve_url_reference(&base, &reference);
    let spelling: id = msg![env; url copy];
    let host_object = match file_url_to_path(&resolved) {
        Some(path) => {
            let ns_string = from_rust_string(env, path);
            NSURLHostObject::FileURL {
                ns_string,
                spelling,
                directory: false,
                working_directory: env.fs.working_directory().into(),
            }
        },
        _ => NSURLHostObject::OtherURL {
            ns_string: from_rust_string(env, resolved),
            spelling,
        },
    };
    *env.objc.borrow_mut(this) = host_object;
    this
}

- (bool)isFileURL {
    match env.objc.borrow(this) {
        NSURLHostObject::FileURL { .. } => true,
        NSURLHostObject::OtherURL { .. } => false,
    }
}

- (id)description {
    match env.objc.borrow(this) {
        NSURLHostObject::FileURL { ns_string, working_directory, .. } => {
            let working_directory = working_directory.as_str().to_string();
            let mut description = to_rust_string(env, *ns_string).to_string().clone();
            if !description.starts_with('/') {
                description = format!("{} -- file://localhost{}", description.trim_start_matches("./"), working_directory );
            }
            let desc = from_rust_string(env, description);
            autorelease(env, desc)
        },
        NSURLHostObject::OtherURL { ns_string, .. } => *ns_string,
    }
}

- (id)host {
    let url = match *env.objc.borrow(this) {
        NSURLHostObject::FileURL { .. } => return nil,
        NSURLHostObject::OtherURL { ns_string, .. } => to_rust_string(env, ns_string).into_owned(),
    };
    let Some(host) = url_host(&url) else {
        return nil;
    };
    let host = from_rust_string(env, host);
    autorelease(env, host)
}

- (id)port {
    let NSURLHostObject::OtherURL { ns_string, .. } = *env.objc.borrow(this) else {
        return nil;
    };
    let Some(port) = url_port(&to_rust_string(env, ns_string)) else { return nil; };
    msg_class![env; NSNumber numberWithUnsignedInt:port]
}

- (id)scheme {
    let url = match *env.objc.borrow(this) {
        NSURLHostObject::FileURL { .. } => return get_static_str(env, "file"),
        NSURLHostObject::OtherURL { ns_string, .. } => to_rust_string(env, ns_string).into_owned(),
    };
    let Some(scheme) = url_scheme(&url) else {
        return nil;
    };
    let scheme = from_rust_string(env, scheme);
    autorelease(env, scheme)
}

- (id)path {
    let url = match *env.objc.borrow(this) {
        NSURLHostObject::FileURL { ns_string, .. } => return ns_string,
        NSURLHostObject::OtherURL { ns_string, .. } => to_rust_string(env, ns_string).into_owned(),
    };
    let Some(path) = url_path(&url) else {
        return nil;
    };
    let path = from_rust_string(env, path);
    autorelease(env, path)
}

- (id)query {
    let url = match *env.objc.borrow(this) {
        NSURLHostObject::FileURL { .. } => return nil,
        NSURLHostObject::OtherURL { ns_string, .. } => to_rust_string(env, ns_string).into_owned(),
    };
    let Some(query) = url_query(&url) else {
        return nil;
    };
    let query = from_rust_string(env, query);
    autorelease(env, query)
}

- (id)absoluteString {
    match *env.objc.borrow(this) {
        NSURLHostObject::FileURL { ns_string, spelling, directory, .. } => {
            // A relative spelling belongs to CFURLGetString. Serialize the
            // resolved path for absoluteString without changing that spelling.
            if !to_rust_string(env, ns_string).starts_with('/') {
                let resolved: id = msg![env; this absoluteURL];
                return url_string(env, resolved);
            }
            if spelling == nil || to_rust_string(env, spelling).starts_with("file:") {
                return url_string(env, this);
            }
            let text = serialized_file_path(&to_rust_string(env, ns_string), directory);
            let result = from_rust_string(env, text);
            autorelease(env, result)
        },
        NSURLHostObject::OtherURL { ns_string, .. } => {
            // Non-file URLs include custom schemes, relative references and
            // occasionally an empty string. They are still valid NSURL
            // objects; `absoluteString` must return their stored spelling
            // rather than assuming every such URL is HTTP(S).
            ns_string
        },
    }
}

- (id)standardizedURL {
    let (value, file_info) = match *env.objc.borrow(this) {
        NSURLHostObject::OtherURL { ns_string, .. } => (ns_string, None),
        NSURLHostObject::FileURL { ns_string, directory, ref working_directory, .. } => {
            (ns_string, Some((working_directory.clone(), directory)))
        }
    };
    let file_info = file_info.map(|(base, directory)| {
        (base, directory, to_rust_string(env, value).starts_with('/'))
    });
    let value = match file_info.as_ref() {
        Some((_, _, true)) => msg![env; this absoluteString],
        Some(_) => url_string(env, this),
        None => value,
    };
    let Some(text) = standardized_url(&to_rust_string(env, value)) else {
        return nil;
    };
    if let Some((base, directory, absolute)) = file_info {
        let path = if absolute {
            file_url_to_path(&text)
        } else {
            percent_decode_utf8(&text)
        };
        let Some(path) = path else { return nil; };
        if absolute != path.starts_with('/') || path.as_bytes().contains(&0) {
            return nil;
        }
        let value = from_rust_string(env, path);
        let file: id = msg_class![env; NSURL fileURLWithPath:value isDirectory:directory];
        release(env, value);
        let original = from_rust_string(env, text);
        let NSURLHostObject::FileURL { working_directory, spelling, .. } =
            env.objc.borrow_mut(file) else { unreachable!() };
        *working_directory = base;
        *spelling = original;
        file
    } else {
        let string = from_rust_string(env, text);
        let url: id = msg_class![env; NSURL URLWithString:string];
        release(env, string);
        url
    }
}

- (id)absoluteURL {
    // File URLs capture their base when created. Never resolve against the host.
    let (base, path, directory) = match env.objc.borrow(this) {
        NSURLHostObject::OtherURL { .. } => return this,
        NSURLHostObject::FileURL { ns_string, working_directory, directory, .. } =>
            (working_directory.as_str().to_owned(), *ns_string, *directory),
    };
    let path = to_rust_string(env, path);
    if path.starts_with('/') {
        return this;
    }
    let resolved = format!("{}/{}", base.trim_end_matches('/'), path);
    let value = from_rust_string(env, resolved);
    let file: id = msg_class![env; NSURL fileURLWithPath:value isDirectory:directory];
    release(env, value);
    file
}

- (bool)getFileSystemRepresentation:(MutPtr<u8>)buffer
                          maxLength:(NSUInteger)buffer_size {
    let &NSURLHostObject::FileURL { ns_string, .. } = env.objc.borrow(this) else {
        unimplemented!(); // TODO
    };
    msg![env; ns_string getFileSystemRepresentation:buffer maxLength:buffer_size]
}

- (id)URLByAppendingPathComponent:(id)path_component // NSString *
                      isDirectory:(bool)is_directory {
    let stored_string = match *env.objc.borrow(this) {
        NSURLHostObject::FileURL { ns_string, .. } => {
            let mut path: id = msg![env; ns_string stringByAppendingPathComponent:path_component];
            if is_directory {
                path = msg![env; path stringByAppendingString:(get_static_str(env, "/"))];
            }
            return msg_class![env; NSURL fileURLWithPath:path];
        }
        NSURLHostObject::OtherURL { ns_string, .. } => ns_string,
    };

    let base = to_rust_string(env, stored_string).into_owned();
    let component = to_rust_string(env, path_component).into_owned();
    let (scheme, authority, path, query, fragment) = split_url(&base);
    let mut appended = String::new();
    if let Some(scheme) = scheme {
        appended.push_str(scheme);
        appended.push(':');
    }
    if let Some(authority) = authority {
        appended.push_str("//");
        appended.push_str(authority);
    }
    appended.push_str(path);
    if !appended.ends_with('/') {
        appended.push('/');
    }
    appended.push_str(component.trim_start_matches('/'));
    if is_directory && !appended.ends_with('/') {
        appended.push('/');
    }
    if let Some(query) = query {
        appended.push('?');
        appended.push_str(query);
    }
    if let Some(fragment) = fragment {
        appended.push('#');
        appended.push_str(fragment);
    }
    let appended = from_rust_string(env, appended);
    msg_class![env; NSURL URLWithString:appended]
}

- (id)URLByAppendingPathComponent:(id)path_component { // NSString *
    msg![env; this URLByAppendingPathComponent:path_component isDirectory:false]
}

- (id)URLByDeletingLastPathComponent {
    let &NSURLHostObject::FileURL { ns_string, .. } = env.objc.borrow(this) else {
        unimplemented!(); // TODO
    };
    let path: id = msg![env; ns_string stringByDeletingLastPathComponent];
    msg_class![env; NSURL fileURLWithPath:path]
}

// TODO: more constructors, more accessors

@end

};

fn file_url_to_path(url: &str) -> Option<String> {
    let mut path = url.strip_prefix("file:")?;
    if let Some(rest) = path.strip_prefix("//") {
        path = rest;
        if let Some(rest) = path.strip_prefix("localhost") {
            path = rest;
        }
    }
    if path.contains(['?', '#']) {
        return None;
    }

    let bytes = path.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let high = (bytes[i + 1] as char).to_digit(16);
            let low = (bytes[i + 2] as char).to_digit(16);
            if let (Some(high), Some(low)) = (high, low) {
                decoded.push(((high << 4) | low) as u8);
                i += 3;
                continue;
            }
        }
        decoded.push(bytes[i]);
        i += 1;
    }
    Some(String::from_utf8_lossy(&decoded).into_owned())
}

fn percent_decode_utf8(component: &str) -> Option<String> {
    let bytes = component.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let high = bytes
                .get(i + 1)
                .and_then(|byte| (*byte as char).to_digit(16))?;
            let low = bytes
                .get(i + 2)
                .and_then(|byte| (*byte as char).to_digit(16))?;
            decoded.push(((high << 4) | low) as u8);
            i += 3;
        } else {
            decoded.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(decoded).ok()
}

fn url_host(url: &str) -> Option<String> {
    let (_, authority, _, _, _) = split_url(url);
    let authority = authority?;
    let host_and_port = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host_and_port)| host_and_port);
    if host_and_port.is_empty() {
        return None;
    }

    let encoded_host = if let Some(rest) = host_and_port.strip_prefix('[') {
        let closing_bracket = rest.find(']')?;
        let suffix = &rest[closing_bracket + 1..];
        if !suffix.is_empty()
            && !suffix
                .strip_prefix(':')
                .is_some_and(|port| port.bytes().all(|byte| byte.is_ascii_digit()))
        {
            return None;
        }
        &host_and_port[..closing_bracket + 2]
    } else if let Some((host, port)) = host_and_port.rsplit_once(':') {
        if host.is_empty()
            || port.is_empty()
            || host.contains(':')
            || !port.bytes().all(|byte| byte.is_ascii_digit())
        {
            return None;
        }
        host
    } else {
        host_and_port
    };
    percent_decode_utf8(encoded_host)
}

fn url_port(url: &str) -> Option<u32> {
    // Validate the host using the same authority rules as -host. A scheme's
    // implicit default port is not part of the URL.
    url_host(url)?;
    let authority = split_url(url).1?.rsplit('@').next()?;
    let (_, port) = authority.rsplit_once(':')?;
    port.parse().ok()
}

fn url_scheme(url: &str) -> Option<String> {
    split_url(url).0.map(str::to_string)
}

fn url_path(url: &str) -> Option<String> {
    let (_, _, encoded_path, _, _) = split_url(url);
    let encoded_path = encoded_path
        .split_once(';')
        .map_or(encoded_path, |(path, _)| path);
    let mut path = percent_decode_utf8(encoded_path)?;
    if path.len() > 1 && path.ends_with('/') {
        path.pop();
    }
    Some(path)
}

fn url_query(url: &str) -> Option<String> {
    split_url(url).3.map(str::to_string)
}

/// Shortcut for host code, provides a view of a URL as a path.
/// TODO: Try to avoid allocating a new GuestPathBuf in more cases.
pub fn to_rust_path(env: &mut Environment, url: id) -> Cow<'static, GuestPath> {
    let path_string: id = msg![env; url path];

    match to_rust_string(env, path_string) {
        Cow::Borrowed(path) => Cow::Borrowed(path.as_ref()),
        Cow::Owned(path_buf) => Cow::Owned(path_buf.into()),
    }
}

/// Splits a URL into its scheme, authority, path, query and fragment, as in
/// RFC 3986 appendix B.
#[allow(clippy::type_complexity)]
fn split_url(url: &str) -> (Option<&str>, Option<&str>, &str, Option<&str>, Option<&str>) {
    let (rest, fragment) = match url.split_once('#') {
        Some((rest, fragment)) => (rest, Some(fragment)),
        None => (url, None),
    };
    let (rest, query) = match rest.split_once('?') {
        Some((rest, query)) => (rest, Some(query)),
        None => (rest, None),
    };
    let (scheme, rest) = match rest.find(':') {
        Some(i) if is_valid_url_scheme(&rest[..i]) => (Some(&rest[..i]), &rest[i + 1..]),
        _ => (None, rest),
    };
    let (authority, path) = match rest.strip_prefix("//") {
        Some(rest) => {
            let i = rest.find('/').unwrap_or(rest.len());
            (Some(&rest[..i]), &rest[i..])
        }
        None => (None, rest),
    };
    (scheme, authority, path, query, fragment)
}

fn is_valid_url_scheme(scheme: &str) -> bool {
    let mut bytes = scheme.bytes();
    bytes.next().is_some_and(|byte| byte.is_ascii_alphabetic())
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'-' | b'.'))
}

// NSURL.standardizedURL works on the escaped path only. Never interpret a
// percent-escaped dot, a query value or a fragment as a parent component.
fn standardized_url(input: &str) -> Option<String> {
    if input.bytes().any(|b| b.is_ascii_control() || b == b' ') {
        return None;
    }
    for (i, b) in input.bytes().enumerate() {
        if b == b'%' && !input.as_bytes().get(i+1..i+3)
            .is_some_and(|digits| digits.iter().all(u8::is_ascii_hexdigit)) {
            return None;
        }
    }
    let (scheme, authority, path, _, _) = split_url(input);
    if scheme.is_some() && authority.is_none() && !path.starts_with('/') {
        return None;
    }
    if scheme.is_none() && authority.is_none()
        && path.split('/').next().is_some_and(|part| part.contains(':')) {
        return None;
    }
    let end = input.find(['?', '#']).unwrap_or(input.len());
    let start = end - path.len();
    let clean = if path.starts_with('/') {
        remove_dot_segments(path)
    } else {
        // A relative URL has no root at which to discard leading parents.
        let mut parts = Vec::new();
        for part in path.split('/') {
            match part {
                "." => (),
                ".." if parts.last().is_some_and(|p| *p != "..") => { parts.pop(); }
                _ => parts.push(part),
            }
        }
        if path.ends_with("/.") || (path.ends_with("/..") && parts.last() != Some(&"..")) {
            parts.push("");
        }
        parts.join("/")
    };
    // Removing dot segments must never turn a relative path into a
    // scheme, an absolute path, or a new authority on reparse.
    let guard = if authority.is_none() && clean.starts_with("//") && path.starts_with('/') {
        "/."
    } else if !path.starts_with('/') && (clean.starts_with('/')
        || clean.split('/').next().is_some_and(|part| part.contains(':'))) {
        "./"
    } else { "" };
    Some(format!("{}{}{}{}", &input[..start], guard, clean, &input[end..]))
}

/// Removes `.` and `..` segments from a path (RFC 3986 section 5.2.4).
fn remove_dot_segments(path: &str) -> String {
    let segments: Vec<&str> = path.split('/').collect();
    let last = segments.len() - 1;
    let mut output: Vec<&str> = Vec::new();
    for (i, &segment) in segments.iter().enumerate() {
        if segment == "." || segment == ".." {
            // Never remove the empty segment before a leading slash.
            if segment == ".."
                && output
                    .last()
                    .is_some_and(|s| !s.is_empty() || output.len() > 1)
            {
                output.pop();
            }
            if i == last {
                output.push("");
            }
        } else {
            output.push(segment);
        }
    }
    output.join("/")
}

/// Byte-based Core Foundation URL creation also supports the legacy
/// web interpretation of a same-scheme reference and of a bare suffix.
/// Keep this distinct from the normal NSURL reference rules.
pub(crate) fn resolve_byte_reference(base: Option<&str>, reference: &str, compatibility: bool) -> String {
    let Some(base) = base else {
        if !compatibility || split_url(reference).0.is_none() {
            return reference.to_owned();
        }
        return resolve_url_reference("", reference);
    };
    if compatibility {
        if reference.starts_with(['?', '#', ';']) {
            return format!("{base}{reference}");
        }
        if let Some(scheme) = split_url(base).0 {
            if let Some(rest) = reference.strip_prefix(scheme).and_then(|s| s.strip_prefix(':')) {
                return resolve_url_reference(base, rest);
            }
        }
    }
    resolve_url_reference(base, reference)
}

/// Resolves a URL reference against a base URL (RFC 3986 section 5.2).
fn resolve_url_reference(base: &str, reference: &str) -> String {
    let (b_scheme, b_authority, b_path, b_query, _) = split_url(base);
    let (r_scheme, r_authority, r_path, r_query, fragment) = split_url(reference);
    let (scheme, authority, path, query);
    if r_scheme.is_some() {
        (scheme, authority) = (r_scheme, r_authority);
        (path, query) = (remove_dot_segments(r_path), r_query);
    } else if r_authority.is_some() {
        (scheme, authority) = (b_scheme, r_authority);
        (path, query) = (remove_dot_segments(r_path), r_query);
    } else if r_path.is_empty() {
        (scheme, authority) = (b_scheme, b_authority);
        (path, query) = (b_path.to_string(), r_query.or(b_query));
    } else if r_path.starts_with('/') {
        (scheme, authority) = (b_scheme, b_authority);
        (path, query) = (remove_dot_segments(r_path), r_query);
    } else {
        let merged = if b_authority.is_some() && b_path.is_empty() {
            format!("/{}", r_path)
        } else {
            let dir_end = b_path.rfind('/').map_or(0, |i| i + 1);
            format!("{}{}", &b_path[..dir_end], r_path)
        };
        (scheme, authority) = (b_scheme, b_authority);
        (path, query) = (remove_dot_segments(&merged), r_query);
    }

    let mut result = String::new();
    if let Some(scheme) = scheme {
        result.push_str(scheme);
        result.push(':');
    }
    if let Some(authority) = authority {
        result.push_str("//");
        result.push_str(authority);
    }
    result.push_str(&path);
    if let Some(query) = query {
        result.push('?');
        result.push_str(query);
    }
    if let Some(fragment) = fragment {
        result.push('#');
        result.push_str(fragment);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::{resolve_url_reference, url_host, url_path, url_port, url_query, url_scheme};
    use crate::frameworks::foundation::ns_string::{from_rust_string, to_rust_string};
    use crate::objc::{id, msg, msg_class};
    use crate::Environment;

    #[test]
    fn phase28_standardize_only_literal_url_path_segments() {
        for (input, output) in [
            ("https://h/a/../b/./c?src=../../#./", "https://h/b/c?src=../../#./"),
            ("http://h", "http://h"),
            ("file:///../a/./x/..", "file:///a/"),
            ("https://h/a//b/%2E%2E/", "https://h/a//b/%2E%2E/"),
            ("../dir/../x", "../x"),
            ("a/../new:part", "./new:part"),
            ("a/..//file", ".//file"),
            ("/.//other/path", "/.//other/path"),
            ("//host/./a#f", "//host/a#f"),
        ] {
            assert_eq!(super::standardized_url(input).as_deref(), Some(output));
        }
        for invalid in ["1bad:path", "mailto:test@example.org", "https://h/space here", "http://h/%3x"] {
            assert!(super::standardized_url(invalid).is_none());
        }
    }

    #[test]
    fn phase28_standardized_url_copies_and_preserves_file_identity() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let stack = env.mem.alloc(0x10000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        for (input, output, file) in [
            ("https://h/dir/../a?q=../", "https://h/a?q=../", false),
            ("file:///tmp/./some%20file", "file:///tmp/some%20file", true),
        ] {
            let source = from_rust_string(env, input.to_owned());
            let url: id = msg_class![env; NSURL URLWithString:source];
            super::release(env, source);
            let result: id = msg![env; url standardizedURL];
            assert_ne!(result, url);
            let is_file: bool = msg![env; result isFileURL];
            assert_eq!(is_file, file);
            let result_text = super::url_string(env, result);
            assert_eq!(to_rust_string(env, result_text), output);
            let original = super::url_string(env, url);
            assert_eq!(to_rust_string(env, original), input);
        }
        let relative = from_rust_string(env, "a/../x y".to_owned());
        let directory: id = msg_class![env; NSURL fileURLWithPath:relative isDirectory:true];
        super::release(env, relative);
        let super::NSURLHostObject::FileURL { working_directory, .. } =
            env.objc.borrow_mut(directory) else { panic!() };
        *working_directory = crate::fs::GuestPathBuf::from("/saved".to_string());
        let normalized: id = msg![env; directory standardizedURL];
        let spelling = super::url_string(env, normalized);
        assert_eq!(to_rust_string(env, spelling), "x%20y/");
        let super::NSURLHostObject::FileURL { working_directory, directory, .. } =
            env.objc.borrow(normalized) else { panic!() };
        assert!(*directory);
        assert_eq!(working_directory.as_str(), "/saved");
        let text: id = msg![env; normalized absoluteString];
        assert_eq!(to_rust_string(env, text), "file:///saved/x%20y/");
        let resolved: id = msg![env; normalized absoluteURL];
        let same: id = msg![env; resolved absoluteURL];
        assert_eq!(same, resolved);
        let spelling = super::url_string(env, resolved);
        assert_eq!(to_rust_string(env, spelling), "file:///saved/x%20y/");
        let original = super::url_string(env, normalized);
        assert_eq!(to_rust_string(env, original), "x%20y/");
        () = msg![env; pool drain];
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = 0;
        env.mem.free(stack);
    }

    #[test]
    fn development_255_scheme_host_path_initializer_constructs_absolute_url() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let stack = env.mem.alloc(0x1000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x1000;
        let scheme = from_rust_string(env, "https".to_owned());
        let host = from_rust_string(env, "example.com".to_owned());
        let path = from_rust_string(env, "/legacy/path".to_owned());
        let url: id = msg_class![env; NSURL alloc];
        let url: id = msg![env; url initWithScheme:scheme host:host path:path];
        let absolute: id = msg![env; url absoluteString];
        assert_eq!(to_rust_string(env, absolute), "https://example.com/legacy/path");
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = 0;
        env.mem.free(stack);
    }

    #[test]
    fn non_file_url_appends_a_path_component() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let base = from_rust_string(env, "https://example.com/base".to_owned());
        let component = from_rust_string(env, "child".to_owned());
        let url: id = msg_class![env; NSURL URLWithString:base];

        let appended: id = msg![env; url URLByAppendingPathComponent:component];
        let absolute: id = msg![env; appended absoluteString];

        assert_eq!(to_rust_string(env, absolute), "https://example.com/base/child");
    }

    #[test]
    fn phase28_file_address_preserves_local_path_and_original_reference() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let stack = env.mem.alloc(0x10000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let name = super::get_static_str(env, "/tmp/100% files");
        let base: id = msg_class![env; NSURL fileURLWithPath:name isDirectory:true];
        let suffix = super::get_static_str(env, "local%20data.csv");
        let child: id = msg_class![env; NSURL URLWithString:suffix relativeToURL:base];
        let path: id = msg![env; child path];
        let absolute: id = msg![env; child absoluteString];
        let spelling = super::url_string(env, child);
        assert_eq!(to_rust_string(env, path), "/tmp/100% files/local data.csv");
        assert_eq!(to_rust_string(env, absolute), "file:///tmp/100%25%20files/local%20data.csv");
        assert_eq!(to_rust_string(env, spelling), "local%20data.csv");
        let normalized: id = msg![env; child standardizedURL];
        let normalized_path: id = msg![env; normalized path];
        assert_eq!(to_rust_string(env, normalized_path), to_rust_string(env, path));
        let round_trip: id = msg_class![env; NSURL URLWithString:absolute];
        let decoded: id = msg![env; round_trip path];
        assert_eq!(to_rust_string(env, decoded), to_rust_string(env, path));
        () = msg![env; pool drain];
        env.mem.free(stack);
    }

    #[test]
    fn test_resolve_url_reference() {
        // The examples from RFC 3986 section 5.4.
        let base = "http://a/b/c/d;p?q";
        let examples = [
            ("g:h", "g:h"),
            ("g", "http://a/b/c/g"),
            ("./g", "http://a/b/c/g"),
            ("g/", "http://a/b/c/g/"),
            ("/g", "http://a/g"),
            ("//g", "http://g"),
            ("?y", "http://a/b/c/d;p?y"),
            ("g?y", "http://a/b/c/g?y"),
            ("#s", "http://a/b/c/d;p?q#s"),
            ("g#s", "http://a/b/c/g#s"),
            ("g?y#s", "http://a/b/c/g?y#s"),
            (";x", "http://a/b/c/;x"),
            ("g;x", "http://a/b/c/g;x"),
            ("g;x?y#s", "http://a/b/c/g;x?y#s"),
            ("", "http://a/b/c/d;p?q"),
            (".", "http://a/b/c/"),
            ("./", "http://a/b/c/"),
            ("..", "http://a/b/"),
            ("../", "http://a/b/"),
            ("../g", "http://a/b/g"),
            ("../..", "http://a/"),
            ("../../", "http://a/"),
            ("../../g", "http://a/g"),
            ("../../../g", "http://a/g"),
            ("../../../../g", "http://a/g"),
            ("/./g", "http://a/g"),
            ("/../g", "http://a/g"),
            ("g.", "http://a/b/c/g."),
            (".g", "http://a/b/c/.g"),
            ("g..", "http://a/b/c/g.."),
            ("..g", "http://a/b/c/..g"),
            ("./../g", "http://a/b/g"),
            ("./g/.", "http://a/b/c/g/"),
            ("g/./h", "http://a/b/c/g/h"),
            ("g/../h", "http://a/b/c/h"),
            ("g;x=1/./y", "http://a/b/c/g;x=1/y"),
            ("g;x=1/../y", "http://a/b/c/y"),
            ("g?y/./x", "http://a/b/c/g?y/./x"),
            ("g#s/../x", "http://a/b/c/g#s/../x"),
        ];
        for (reference, expected) in examples {
            assert_eq!(
                resolve_url_reference(base, reference),
                expected,
                "{reference}"
            );
        }
    }

    #[test]
    fn test_url_port() {
        assert_eq!(url_port("http://user:123@localhost:8080/a:42"), Some(8080));
        assert_eq!(url_port("https://[2001:db8::1]:443/"), Some(443));
        assert_eq!(url_port("https://[2001:db8::1]/"), None);
        assert_eq!(url_port("https://user:123@example.org/?p=:80"), None);
        assert_eq!(url_port("http://example.org:bad/"), None);
        assert_eq!(url_port("/relative:42"), None);
    }

    #[test]
    fn test_url_host() {
        assert_eq!(
            url_host("http://user:password@exa%6Dple.com:8080/index"),
            Some("example.com".to_string())
        );
        assert_eq!(
            url_host("https://[2001:db8::1]:443/"),
            Some("[2001:db8::1]".to_string())
        );
        assert_eq!(url_host("/relative/path"), None);
        assert_eq!(url_host("http:///missing-host"), None);
        assert_eq!(url_host("http://:80/empty-host"), None);
        assert_eq!(url_host("http://example.com:/empty-port"), None);
        assert_eq!(url_host("http://bad%xx.example/"), None);
    }

    #[test]
    fn test_url_path() {
        assert_eq!(
            url_path("https://example.com/a%20path/file?query=/ignored#fragment"),
            Some("/a path/file".to_string())
        );
        assert_eq!(url_path("https://example.com"), Some(String::new()));
        assert_eq!(
            url_path("custom:relative%20path"),
            Some("relative path".to_string())
        );
        assert_eq!(
            url_path("/already/a/path"),
            Some("/already/a/path".to_string())
        );
        assert_eq!(
            url_path("https://example.com/path/;parameter?query"),
            Some("/path".to_string())
        );
        assert_eq!(url_path("https://example.com/"), Some("/".to_string()));
        assert_eq!(url_path("https://example.com/bad%xxpath"), None);
    }

    #[test]
    fn test_url_scheme() {
        assert_eq!(url_scheme("https://example.com"), Some("https".to_string()));
        assert_eq!(
            url_scheme("custom+app-1.0:value"),
            Some("custom+app-1.0".to_string())
        );
        assert_eq!(url_scheme("relative/path"), None);
        assert_eq!(url_scheme("1invalid:value"), None);
        assert_eq!(url_scheme("invalid space:value"), None);
    }

    #[test]
    fn test_url_query() {
        assert_eq!(
            url_query("https://example.com/path?name=one%20two&empty=#fragment"),
            Some("name=one%20two&empty=".to_string())
        );
        assert_eq!(url_query("https://example.com/path?"), Some(String::new()));
        assert_eq!(url_query("https://example.com/path#fragment"), None);
    }
}
