/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! The CoreFoundation Network framework.

pub mod cf_host;
pub mod cf_http_message;

// Error handlers can inspect the domain even when the transport is offline.
const ERROR_CONSTANTS: crate::dyld::ConstantExports = &[
    ("_kCFErrorDomainCFNetwork", crate::dyld::HostConstant::NSString("kCFErrorDomainCFNetwork")),
];

#[test]
fn phase28_network_error_domain_is_exported_separately_from_url_errors() {
    assert!(DYLIB.constant_exports.iter().flat_map(|list| list.iter()).any(|(name, value)| {
        *name == "_kCFErrorDomainCFNetwork"
            && matches!(value, crate::dyld::HostConstant::NSString("kCFErrorDomainCFNetwork"))
    }));
}

pub const DYLIB: crate::dyld::HostDylib = crate::dyld::HostDylib {
    path: "/System/Library/Frameworks/CFNetwork.framework/CFNetwork",
    aliases: &[],
    class_exports: &[cf_host::CLASSES],
    constant_exports: &[cf_http_message::CONSTANTS, cf_host::PROXY_CONSTANTS, ERROR_CONSTANTS],
    function_exports: &[cf_host::FUNCTIONS, cf_http_message::FUNCTIONS],
};
