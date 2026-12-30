/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! `UIWebView`.

use crate::frameworks::core_graphics::CGRect;
use crate::frameworks::foundation::ns_string::to_rust_string;
use crate::frameworks::foundation::NSUInteger;
use crate::frameworks::uikit::ui_view::UIViewHostObject;
use crate::msg;
use crate::objc::{id, msg_class, msg_super, nil, objc_classes, release, ClassExports};
use crate::Environment;
use std::borrow::Cow;

pub const CLASSES: ClassExports = objc_classes! {

(env, this, _cmd);

@implementation UIWebView: UIView

- (id)initWithFrame:(CGRect)frame {
    let this: id = msg_super![env; this initWithFrame:frame];
    add_scroll_view(env, this);
    this
}

// NSCoding implementation
- (id)initWithCoder:(id)coder {
    let this: id = msg_super![env; this initWithCoder:coder];
    add_scroll_view(env, this);
    this
}

// UIDataDetectorTypePhoneNumber is the default. Keep the complete
// guest mask per view. With no loaded document, no links are generated.
- (NSUInteger)dataDetectorTypes {
    env.objc.borrow::<UIViewHostObject>(this).web_view_detectors
}
- (())setDataDetectorTypes:(NSUInteger)types {
    env.objc.borrow_mut::<UIViewHostObject>(this).web_view_detectors = types;
}

- (())setScalesPageToFit:(bool)_scales {
    // TODO
}
- (())setDelegate:(id)delegate {
    // UIWebView's delegate property was assign (non-retaining) on old iOS.
    env.objc.borrow_mut::<UIViewHostObject>(this).ui_web_view_delegate = delegate;
}
- (id)delegate {
    env.objc.borrow::<UIViewHostObject>(this).ui_web_view_delegate
}
// Pages are never loaded (see loadRequest:), so nothing is ever loading.
- (bool)isLoading {
    false
}
- (())stopLoading {}

- (())loadRequest:(id)request { // NSURLRequest*
    #[cfg(windows)]
    if env.options.test_web_policy && crate::phase1::automated() && request != nil {
        let delegate: id = msg![env; this delegate];
        let selector = env.objc.register_host_selector(
            "webView:shouldStartLoadWithRequest:navigationType:".to_owned(), &mut env.mem);
        let consult: bool = msg![env; delegate respondsToSelector:selector];
        if consult {
            let proposal = proposed_request(env, request);
            // UIWebViewNavigationTypeOther, for programmatic loads. This
            // probe only consults policy. It cannot initiate a network load.
            let allow: bool = msg![env; delegate webView:this
                shouldStartLoadWithRequest:proposal navigationType:5i32];
            release(env, proposal);
            log!("policy28 navigation allowed={} (offline replay)", allow);
            if !allow { return; }
        }
    }
    let url_string = if request != nil {
        let url = msg![env; request URL];
        let url_desc = msg![env; url description];
        to_rust_string(env, url_desc)
    } else {
        Cow::default()
    };
    log!("TODO: [(UIWebView*) {:?} loadRequest:{:?} ({})]", this, request, url_string);
}

// Local HTML follows the same offline path as loadHTMLString:. Never
// synthesize a successful navigation for data we cannot render.
- (())loadData:(id)data MIMEType:(id)mime textEncodingName:(id)encoding baseURL:(id)base {
    use crate::frameworks::foundation::{ns_data, ns_string};
    if data == nil || mime == nil { return; }
    let is_html = to_rust_string(env, mime).eq_ignore_ascii_case("text/html");
    let utf8 = encoding == nil || matches!(
        to_rust_string(env, encoding).to_ascii_lowercase().as_str(), "utf8" | "utf-8"
    );
    if is_html && utf8 {
        if let Ok(text) = std::str::from_utf8(ns_data::to_rust_slice(env, data)) {
            let owned = text.to_owned();
            let html = ns_string::from_rust_string(env, owned);
            () = msg![env; this loadHTMLString:html baseURL:base];
            release(env, html);
            return;
        }
    }
    log!("UIWebView loadData: unsupported local content or encoding");
}

- (())loadHTMLString:(id)html baseURL:(id)base_url { // NSString*, NSURL*
    // UIWebView is intentionally still a no-renderer implementation: touchHLE
    // does not embed WebKit, so it cannot build a DOM, run JavaScript, or claim
    // that a frame finished loading. Exporting the real selector is still
    // important. Framework wrappers commonly obtain its method signature and
    // invoke it through NSInvocation before any rendering is relevant.
    let length: NSUInteger = if html == nil {
        0
    } else {
        msg![env; html length]
    };
    let base_url = if base_url == nil {
        Cow::default()
    } else {
        let description: id = msg![env; base_url description];
        to_rust_string(env, description)
    };
    log!(
        "TODO: [(UIWebView*) {:?} loadHTMLString:<{} UTF-16 units> baseURL:{}] (call accepted; no WebKit renderer)",
        this,
        length,
        base_url
    );
}

- (id)stringByEvaluatingJavaScriptFromString:(id)script { // NSString*
    let script = if script == nil {
        Cow::default()
    } else {
        to_rust_string(env, script)
    };
    // touchHLE does not currently embed a web engine, and loadRequest: does
    // not create a document. UIWebView returns nil when a script cannot be
    // evaluated, which is the truthful result for the current no-page model.
    log!(
        "TODO: [(UIWebView*) {:?} stringByEvaluatingJavaScriptFromString:{}] (no loaded document)",
        this,
        script
    );
    nil
}

@end

};

/// The page is shown in a scroll view, the web view's first subview.
/// Some games reach it through -subviews to hide its shadows.
fn add_scroll_view(env: &mut Environment, web_view: id) {
    let bounds: CGRect = msg![env; web_view bounds];
    let scroll_view: id = msg_class![env; UIScrollView alloc];
    let scroll_view: id = msg![env; scroll_view initWithFrame:bounds];
    () = msg![env; web_view addSubview:scroll_view];
    release(env, scroll_view);
}

#[cfg(windows)]
fn proposed_request(env: &mut Environment, request: id) -> id {
    use crate::frameworks::foundation::ns_string::get_static_str;
    let mutable: id = msg![env; request mutableCopy];
    let field = get_static_str(env, "User-Agent");
    let fields: id = msg![env; mutable allHTTPHeaderFields];
    let keys: id = msg![env; fields allKeys];
    let count: NSUInteger = msg![env; keys count];
    let present = (0..count).any(|index| {
        let key: id = msg![env; keys objectAtIndex:index];
        to_rust_string(env, key).eq_ignore_ascii_case("User-Agent")
    });
    if !present {
        let agent = get_static_str(env, "iDared/1.0 (offline)");
        () = msg![env; mutable setValue:agent forHTTPHeaderField:field];
    }
    let result: id = msg![env; mutable copy];
    release(env, mutable);
    result
}

#[cfg(all(test, windows))]
#[test]
fn phase28_policy_snapshot_preserves_request_and_explicit_user_agent() {
    use crate::frameworks::foundation::ns_string::get_static_str;
    let env = &mut Environment::new_fake_for_test_with_thread();
    let stack = env.mem.alloc(0x10000);
    env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
    let pool: id = msg_class![env; NSAutoreleasePool new];
    let address = get_static_str(env, "https://example.invalid/");
    let url: id = msg_class![env; NSURL URLWithString:address];
    let req: id = msg_class![env; NSMutableURLRequest requestWithURL:url];
    let field = get_static_str(env, "User-Agent");
    let a = proposed_request(env, req);
    let original: id = msg![env; req valueForHTTPHeaderField:field];
    let added: id = msg![env; a valueForHTTPHeaderField:field];
    assert_eq!(original, nil);
    assert_ne!(added, nil);
    let lower = get_static_str(env, "user-agent");
    let own = get_static_str(env, "existing");
    () = msg![env; req setValue:own forHTTPHeaderField:lower];
    let b = proposed_request(env, req);
    let fields: id = msg![env; b allHTTPHeaderFields];
    let count: NSUInteger = msg![env; fields count];
    assert_eq!(count, 1);
    let value: id = msg![env; b valueForHTTPHeaderField:lower];
    assert_eq!(to_rust_string(env, value), "existing");
    release(env, b);
    release(env, a);
    release(env, pool);
    env.cpu.regs_mut()[crate::cpu::Cpu::SP] = 0;
    env.mem.free(stack);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phase28_web_data_accepts_offline_html_without_claiming_navigation() {
        use crate::frameworks::foundation::ns_string::get_static_str;
        let env = &mut Environment::new_fake_for_test_with_thread();
        let stack = env.mem.alloc(0x10000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let view: id = msg_class![env; UIWebView alloc];
        let view: id = msg![env; view initWithFrame:(CGRect::default())];
        let data: id = msg_class![env; NSMutableData new];
        let mime = get_static_str(env, "text/html");
        let encoding = get_static_str(env, "UTF-8");
        () = msg![env; view loadData:data MIMEType:mime textEncodingName:encoding baseURL:nil];
        let loading: bool = msg![env; view isLoading];
        assert!(!loading);
        release(env, data);
        release(env, view);
        release(env, pool);
        env.mem.free(stack);
    }

    #[test]
    fn phase28_web_detector_mask_is_per_view_without_loading() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let stack = env.mem.alloc(0x10000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let a: id = msg_class![env; UIWebView alloc];
        let a: id = msg![env; a initWithFrame:(CGRect::default())];
        let b: id = msg_class![env; UIWebView alloc];
        let b: id = msg![env; b initWithFrame:(CGRect::default())];
        for value in [0, 2, NSUInteger::MAX, 1] {
            () = msg![env; a setDataDetectorTypes:value];
            let actual: NSUInteger = msg![env; a dataDetectorTypes];
            let other: NSUInteger = msg![env; b dataDetectorTypes];
            let loading: bool = msg![env; a isLoading];
            assert_eq!((actual, other, loading), (value, 1, false));
        }
        release(env, a);
        release(env, b);
        release(env, pool);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = 0;
        env.mem.free(stack);
    }

    #[test]
    fn load_html_string_is_an_exported_instance_method() {
        let mut env = Environment::new_fake_for_test();
        let env = &mut env;
        let class = env.objc.get_known_class("UIWebView", &mut env.mem);
        let selector = env
            .objc
            .register_host_selector("loadHTMLString:baseURL:".to_string(), &mut env.mem);

        assert!(env.objc.class_has_method(class, selector));
        assert_eq!(
            env.objc.class_get_method_types(class, selector),
            Some("v@:@@")
        );
    }
}
