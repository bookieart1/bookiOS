/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! `NSBundle`.

use super::{ns_array, ns_data, ns_string, NSUInteger};
use crate::bundle::Bundle;
use crate::frameworks::core_foundation::cf_bundle::{
    CFBundleCopyBundleLocalizations, CFBundleCopyLocalizationsForPreferences,
    CFBundleCopyPreferredLocalizationsFromArray,
};
use crate::frameworks::foundation::ns_string::{from_rust_string, to_rust_string};
use crate::objc::{
    autorelease, id, msg, msg_class, nil, objc_classes, release, retain, Class, ClassExports,
    HostObject, NSZonePtr,
};
use crate::Environment;
use std::collections::{HashMap, HashSet};

use crate::fs::{FsNodeType, GuestPath, GuestPathBuf};
use crate::window::DeviceFamily;

// Should be ISO 639-1 (or ISO 639-2) compliant
// Legacy projects use language names while newer ones use language code lprojs
// TODO: complete this list or use some crate for mapping
pub const LANG_ID_TO_LANG_PROJ: &[(&str, &[&str])] = &[
    ("da", &["Danish.lproj", "da.lproj", "dan.lproj"]),
    ("nl", &["Dutch.lproj", "nl.lproj", "nld.lproj"]),
    ("en", &["English.lproj", "en.lproj", "eng.lproj"]),
    ("fi", &["Finnish.lproj", "fi.lproj", "fin.lproj"]),
    ("fr", &["French.lproj", "fr.lproj", "fra.lproj"]),
    ("de", &["German.lproj", "de.lproj", "deu.lproj"]),
    ("it", &["Italian.lproj", "it.lproj", "ita.lproj"]),
    ("ja", &["Japanese.lproj", "ja.lproj", "jpn.lproj"]),
    ("no", &["Norwegian.lproj", "no.lproj", "nor.lproj"]),
    ("es", &["Spanish.lproj", "es.lproj", "spa.lproj"]),
    ("sv", &["Swedish.lproj", "sv.lproj", "swe.lproj"]),
];

#[derive(Default)]
pub struct State {
    main_bundle: Option<id>,
    // Bounded ownership of immutable resource bundles within one guest session.
    recent: std::collections::VecDeque<(String, id)>,
}

pub struct NSBundleHostObject {
    // Each bundle owns its table cache, including misses. Snapshot the name by value.
    localization_tables: HashMap<String, id>,
    /// If this is [None], this is the main bundle's NSBundle instance and the
    /// [Bundle] is stored in [crate::Environment], not here.
    pub bundle: Option<Bundle>,
    /// NSString with bundle path.
    bundle_path: id,
    /// NSString with bundle identifier.
    bundle_identifier: id,
    /// NSURL with bundle path. [None] if not created yet.
    bundle_url: Option<id>,
    /// `NSDictionary*` for the `Info.plist` content. [None] if not created yet.
    info_dictionary: Option<id>,
    /// Bounded ownership evidence for convenience path accessors.
    diagnostic_path_returns: u8,
    /// Bounded summaries for complete resource searches which return nil.
    diagnostic_resource_misses: u8,
}
impl HostObject for NSBundleHostObject {}

fn record_bundle_path_return(
    env: &mut Environment,
    bundle: id,
    method: &'static str,
    path: id,
) -> id {
    let should_log = {
        let host = env.objc.borrow_mut::<NSBundleHostObject>(bundle);
        let should_log = host.diagnostic_path_returns < 12;
        if should_log {
            host.diagnostic_path_returns += 1;
        }
        should_log
    };
    if should_log {
        env.diagnostic_selector_event(
            "bundle-path-return",
            bundle,
            path,
            method,
            path,
            None,
        );
        log!(
            "NSBundle bounded path return: method={} bundle={:?} value={:?} path={:?}",
            method,
            bundle,
            path,
            if path == nil {
                "<nil>".into()
            } else {
                ns_string::to_rust_string(env, path)
            }
        );
    }
    path
}

fn diagnostic_resource_miss(
    env: &mut Environment,
    bundle: id,
    name: id,
    extension: id,
    directory: id,
) {
    let (bundle_path, should_log) = {
        let host = env.objc.borrow_mut::<NSBundleHostObject>(bundle);
        let should_log = host.diagnostic_resource_misses < 24;
        if should_log {
            host.diagnostic_resource_misses += 1;
        }
        (host.bundle_path, should_log)
    };
    if !should_log {
        return;
    }
    let describe = |env: &mut Environment, value: id| -> String {
        if value == nil {
            "<nil>".to_string()
        } else {
            ns_string::to_rust_string(env, value).into_owned()
        }
    };
    let name = describe(env, name);
    let extension = describe(env, extension);
    let directory = describe(env, directory);
    let bundle_path = describe(env, bundle_path);
    log!(
        "NSBundle bounded resource miss: bundle={:?} base={:?} name={:?} extension={:?} directory={:?}",
        bundle,
        bundle_path,
        name,
        extension,
        directory
    );
}

// Filesystem children live in a randomly seeded hash map. Keep bundle
// resource enumeration repeatable, including numbered multi-part resources.
// This is lexical ordering, not a guarantee of localized or numeric sorting.
fn order_bundle_paths(paths: &mut [String]) {
    paths.sort_unstable();
}

#[test]
fn phase28_bundle_paths_do_not_follow_hash_seed() {
    let parts = ["stage-0.plist", "stage-1.plist", "stage-2.plist", "stage-3.plist"];
    for shift in 0..parts.len() {
        let mut paths = parts.map(String::from);
        paths.rotate_left(shift);
        paths.reverse();
        order_bundle_paths(&mut paths);
        assert_eq!(paths, parts);
    }
}

fn paths_in_directory(env: &mut Environment, extension: id, directory: id) -> id {
    if directory == nil {
        return msg_class![env; NSArray array];
    }
    let dir_path = ns_string::to_rust_string(env, directory).into_owned();
    let target_ext = if extension == nil {
        None
    } else {
        let ext = ns_string::to_rust_string(env, extension)
            .trim_start_matches('.')
            .to_lowercase();
        (!ext.is_empty()).then_some(ext)
    };
    let mut found_paths = Vec::new();
    match env.fs.enumerate_with_types(GuestPath::new(&dir_path)) {
        Ok(entries) => {
            for (name, node_type) in entries {
                if !matches!(node_type, FsNodeType::File) {
                    continue;
                }
                let keep = target_ext
                    .as_ref()
                    .is_none_or(|ext| name.to_lowercase().ends_with(&format!(".{ext}")));
                if keep {
                    found_paths.push(format!("{dir_path}/{name}").replace("//", "/"));
                }
            }
        }
        Err(_) => {
            log!("Failed to read guest directory {:?}", dir_path);
        }
    }
    #[cfg(windows)]
    if env.options.display_trace {
        static REPORTS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        if REPORTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 10 {
            let names = found_paths.iter().take(120).filter_map(|s| s.rsplit('/').next()).collect::<Vec<_>>();
            log!("bundle28 ext={target_ext:?} count={} before={names:?}", found_paths.len());
        }
    }
    order_bundle_paths(&mut found_paths);
    let array: id = msg_class![env; NSMutableArray new];
    for path in found_paths {
        let path = ns_string::from_rust_string(env, path);
        let path = autorelease(env, path);
        let _: () = msg![env; array addObject:path];
    }
    autorelease(env, array)
}

pub const CLASSES: ClassExports = objc_classes! {

(env, this, _cmd);

@implementation NSBundle: NSObject

+ (id)pathsForResourcesOfType:(id)extension
                  inDirectory:(id)directory {
    paths_in_directory(env, extension, directory)
}

+ (id)allocWithZone:(NSZonePtr)_zone {
    let host_object = NSBundleHostObject {
        localization_tables: HashMap::new(),
        bundle: None,
        bundle_path: nil,
        bundle_identifier: nil,
        bundle_url: None,
        info_dictionary: None,
        diagnostic_path_returns: 0,
        diagnostic_resource_misses: 0,
    };
    env.objc.alloc_object(this, Box::new(host_object), &mut env.mem)
}

+ (id)mainBundle {
    if let Some(bundle) = env.framework_state.foundation.ns_bundle.main_bundle {
        bundle
    } else {
        let new = msg_class![env; _touchHLE_NSBundle_Static alloc];
        env.framework_state.foundation.ns_bundle.main_bundle = Some(new);
        new
   }
}

+ (id)allBundles {
    // Framework bundles are not modeled separately. The main application is
    // therefore the complete set of non-framework bundles currently loaded.
    let main_bundle: id = msg![env; this mainBundle];
    retain(env, main_bundle);
    let bundles = ns_array::from_vec(env, vec![main_bundle]);
    autorelease(env, bundles)
}

+ (id)bundleForClass:(Class)class {
    // Framework bundles are not modeled separately. Guest classes, which are
    // the normal callers of this legacy API, live in the application's bundle.
    // Native Foundation also falls back to the main bundle when there is no
    // associated framework bundle, including for a nil class argument.
    let _ = class;
    msg![env; this mainBundle]
}

+ (id)pathForResource:(id)name // NSString*
               ofType:(id)extension // NSString*
          inDirectory:(id)directory { // NSString*
    let main_bundle: id = msg![env; this mainBundle];
    msg![env; main_bundle pathForResource:name ofType:extension inDirectory:directory]
}

// Only the app's own bundle exists here, not the system frameworks' ones.
+ (id)bundleWithIdentifier:(id)identifier { // NSString*
    let main_bundle: id = msg![env; this mainBundle];
    let main_id: id = msg![env; main_bundle bundleIdentifier];
    if identifier != nil && msg![env; identifier isEqualToString:main_id] {
        return main_bundle;
    }
    log!(
        "Warning: [NSBundle bundleWithIdentifier:{:?}] returning nil, only the app's own bundle is available",
        if identifier == nil { "nil".into() } else { ns_string::to_rust_string(env, identifier) }
    );
    nil
}

+ (id)bundleWithPath:(id)path { // NSString*
    let bundle: id = msg![env; this alloc];
    let bundle: id = msg![env; bundle initWithPath:path];
    autorelease(env, bundle)
}

+ (id)preferredLocalizationsFromArray:(id)localizations_array { // NSArray<NSString *> *
    let preferredLocalizations = CFBundleCopyPreferredLocalizationsFromArray(env, localizations_array);
    autorelease(env, preferredLocalizations)
}

+ (id)preferredLocalizationsFromArray:(id)localizations_array // NSArray<NSString *> *
                      forPreferences:(id)preferences { // NSArray<NSString *> *
    let preferred_localizations = CFBundleCopyLocalizationsForPreferences(
        env,
        localizations_array,
        preferences,
    );
    autorelease(env, preferred_localizations)
}

- (Class)classNamed:(id)name {
    if name == nil || env.framework_state.foundation.ns_bundle.main_bundle != Some(this) {
        return nil;
    }
    // Global runtime lookup alone would also return framework classes.
    let requested = ns_string::to_rust_string(env, name);
    let Some(class) = env.objc.all_classes().find_map(|(key, value)|
        (key.as_str() == requested.as_ref()).then_some(*value)) else { return nil };
    let Some(list) = env.bins.first().and_then(|bin| bin.get_section("__objc_classlist"))
        else { return nil };
    let base: crate::mem::ConstPtr<Class> = crate::mem::Ptr::from_bits(list.addr);
    if (0..list.size / 4).any(|i| env.mem.read(base + i) == class) { class } else { nil }
}

- (id)initWithPath:(id)path { // NSString*
    if path == nil {
        release(env, this);
        return nil;
    }

    let main_bundle: id = msg_class![env; NSBundle mainBundle];
    let main_path: id = msg![env; main_bundle bundlePath];
    if msg![env; path isEqualToString:main_path] {
        release(env, this);
        return retain(env, main_bundle);
    }

    // Only plain NSBundle instances for existing packaged .bundle directories
    // share identity. Do not cache mutable document paths or failed lookups.
    let resource_key = if crate::objc::ObjC::read_isa(this, &env.mem)
        == env.objc.get_known_class("NSBundle", &mut env.mem)
    {
        let key = ns_string::to_rust_string(env, path).into_owned();
        let base = ns_string::to_rust_string(env, main_path).into_owned();
        let valid = key.strip_prefix(&format!("{base}/")).is_some_and(|relative| {
            relative.ends_with(".bundle")
                && relative.split('/').all(|part| !matches!(part, "" | "." | ".."))
        }) && env.fs.is_dir(GuestPath::new(&key));
        if valid {
            let found = env.framework_state.foundation.ns_bundle.recent.iter()
                .find_map(|(k,b)| if k == &key { Some(*b) } else { None });
            if let Some(existing) = found {
                retain(env, existing);
                release(env, this);
                return existing;
            }
        }
        valid.then_some(key)
    } else {None};

    let info_name = ns_string::get_static_str(env, "Info.plist");
    let info_path: id = msg![env; path stringByAppendingPathComponent:info_name];
    let mut info: id = msg_class![env; NSDictionary dictionaryWithContentsOfFile:info_path];
    if info == nil {
        let path_string = ns_string::to_rust_string(env, path);
        if !env.fs.is_dir(GuestPath::new(path_string.as_ref())) {
            log!(
                "Warning: [(NSBundle*) {:?} initWithPath:{:?}] path is not an accessible bundle directory",
                this,
                path_string,
            );
            release(env, this);
            return nil;
        }
        log!(
            "[(NSBundle*) {:?} initWithPath:{:?}] using an empty information dictionary",
            this,
            path_string,
        );
        info = msg_class![env; NSDictionary dictionary];
    }

    let identifier_key = ns_string::get_static_str(env, "CFBundleIdentifier");
    let identifier: id = msg![env; info objectForKey:identifier_key];
    retain(env, path);
    retain(env, identifier);
    retain(env, info);
    let (old_path, old_identifier, old_url, old_info, tables) = {
        let host = env.objc.borrow_mut::<NSBundleHostObject>(this);
        let old_path = std::mem::replace(&mut host.bundle_path, path);
        let old_identifier = std::mem::replace(&mut host.bundle_identifier, identifier);
        let old_url = host.bundle_url.take();
        let old_info = host.info_dictionary.replace(info);
        host.bundle = None;
        (old_path, old_identifier, old_url, old_info, std::mem::take(&mut host.localization_tables))
    };
    for dict in tables.into_values() { release(env, dict); }
    release(env, old_path);
    release(env, old_identifier);
    if let Some(old_url) = old_url {
        release(env, old_url);
    }
    if let Some(old_info) = old_info {
        release(env, old_info);
    }
    if let Some(key) = resource_key {
        retain(env,this);
        let recent = &mut env.framework_state.foundation.ns_bundle.recent;
        recent.push_back((key,this));
        if recent.len() > 12 {
            let (_,victim) = recent.pop_front().unwrap();
            release(env,victim);
        }
    }
    this
}

- (())dealloc {
    let tables = std::mem::take(&mut env.objc.borrow_mut::<NSBundleHostObject>(this).localization_tables);
    for dict in tables.into_values() { release(env, dict); }
    let &NSBundleHostObject {
        localization_tables: _,
        bundle: _,
        bundle_path,
        bundle_identifier,
        bundle_url,
        info_dictionary,
        diagnostic_path_returns: _,
        diagnostic_resource_misses: _,
    } = env.objc.borrow(this);
    release(env, bundle_path);
    release(env, bundle_identifier);
    if let Some(bundle_url) = bundle_url {
        release(env, bundle_url);
    }
    if let Some(info_dictionary) = info_dictionary {
        release(env, info_dictionary);
    }
    env.objc.dealloc_object(this, &mut env.mem)
}

- (id)bundlePath {
    let path = env.objc.borrow::<NSBundleHostObject>(this).bundle_path;
    record_bundle_path_return(env, this, "bundlePath", path)
}
- (id)bundleIdentifier {
    env.objc.borrow::<NSBundleHostObject>(this).bundle_identifier
}
- (id)bundleURL {
    if let Some(url) = env.objc.borrow::<NSBundleHostObject>(this).bundle_url {
        url
    } else {
        let bundle_path: id = msg![env; this bundlePath];
        let new: id = msg_class![env; NSURL alloc];
        let new: id = msg![env; new initFileURLWithPath:bundle_path isDirectory:true];
        env.objc.borrow_mut::<NSBundleHostObject>(this).bundle_url = Some(new);
        new
    }
}

- (id)loadNibNamed:(id)name // NSString*
             owner:(id)owner
           options:(id)options { // NSDictionary<UINibOptionsKey, id> *
    if options != nil {
        let options_count: NSUInteger = msg![env; options count];
        // TODO: support options
        assert_eq!(options_count, 0);
    }

    let nib : id = msg_class![env; UINib nibWithNibName:name bundle:this];
    let arr = msg![env; nib instantiateWithOwner:owner options:nil];

    // Need to filter out the File's Owner or any proxy objects
    let ui_proxy_class: Class = msg_class![env; UIProxyObject class];
    let res = msg_class![env; NSMutableArray new];
    let count: NSUInteger = msg![env; arr count];
    for i in 0..count {
        let curr_object: id = msg![env; arr objectAtIndex:i];
        if curr_object == owner || msg![env; curr_object isKindOfClass:ui_proxy_class] {
            continue;
        }
        () = msg![env; res addObject:curr_object];
    }
    let res_imm = msg![env; res copy];
    release(env, res);
    autorelease(env, res_imm)
}

- (id)resourcePath {
    let bundle_path: id = msg![env; this bundlePath];
    let bundle_path_string = ns_string::to_rust_string(env, bundle_path);
    let bundle_guest_path = GuestPath::new(bundle_path_string.as_ref());
    let contents_resources = bundle_guest_path.join("Contents").join("Resources");
    let root = bundle_resource_root_for_layout(
        bundle_guest_path,
        env.fs.is_dir(&contents_resources),
    );
    let path = if root.as_str() == bundle_guest_path.as_str() {
        bundle_path
    } else {
        let path = ns_string::from_rust_string(env, root.as_str().to_owned());
        autorelease(env, path)
    };
    record_bundle_path_return(env, this, "resourcePath", path)
}
- (id)resourceURL {
    // This seems to be the same as the bundle path. The iPhone OS bundle
    // structure is a lot flatter than the macOS one.
    msg![env; this bundleURL]
}

- (id)executablePath {
    let exec_path_str = env.bundle.executable_path().as_str().to_string();
    let exec_path = from_rust_string(env, exec_path_str);
    autorelease(env, exec_path)
}
- (id)executableURL {
    // TODO: cache result
    let exec_path: id = msg![env; this executablePath];
    msg_class![env; NSURL fileURLWithPath:exec_path]
}

- (id)pathForResource:(id)name // NSString*
               ofType:(id)extension // NSString*
          inDirectory:(id)directory { // NSString*
    if let Some(history) = &mut env.mem.object_history {
        history.watch_resource(name.to_bits());
    }
    let is_empty = |env: &mut Environment, s: id| {
        s == nil || ns_string::to_rust_string(env, s).is_empty()
    };
    // As in Core Foundation: no name means the first file of the type, and
    // no type means any type.
    if is_empty(env, name) {
        let paths: id = msg![env; this pathsForResourcesOfType:extension inDirectory:directory];
        let count: NSUInteger = msg![env; paths count];
        let mut first: Option<(String, id)> = None;
        for i in 0..count {
            let path: id = msg![env; paths objectAtIndex:i];
            let path_str = ns_string::to_rust_string(env, path).into_owned();
            if first.as_ref().is_none_or(|(f, _)| path_str < *f) {
                first = Some((path_str, path));
            }
        }
        return first.map_or(nil, |(_, path)| path);
    }

    // TODO: cache result of lookups

    // iOS prefers a resource specialized for the active device family (for
    // example MainWindow~iphone.nib) over the unsuffixed resource.  A number
    // of universal apps ship both phone and tablet archives under the same
    // logical resource name.
    let path = path_for_device_resource_helper(env, this, name, nil, directory, extension);
    if path != nil {
        return path
    }

    let path = path_for_resource_helper(env, this, name, nil, directory, extension);
    if path != nil {
        return path
    }

    // Try preferred languages in order of preference
    // TODO: Support both Region-specific and Language-specific
    // localized resources
    let langs: id = msg_class![env; NSLocale preferredLanguages];
    let lang_count: NSUInteger = msg![env; langs count];
    let mut unknown_codes = HashSet::new();
    let mut nested_languages = Vec::new();
    for i in 0..lang_count {
        let lang_code: id = msg![env; langs objectAtIndex:i];
        let lang_code = ns_string::to_rust_string(env, lang_code); // TODO: avoid copy
        if let Some(&(_, lprojs)) = LANG_ID_TO_LANG_PROJ.iter().find(|&&(code, _)| code == lang_code) {
            for lproj in lprojs {
                nested_languages.push(*lproj);
                let lproj: id = ns_string::get_static_str(env, lproj);
                let localized_path = path_for_device_resource_helper(env, this, name, lproj, directory, extension);
                if localized_path != nil {
                    return localized_path;
                }
                let localized_path = path_for_resource_helper(env, this, name, lproj, directory, extension);
                if localized_path != nil {
                    return localized_path;
                }
            }
        } else {
            unknown_codes.insert(lang_code);
        }
    }

    // As a last resort, fallback to English
    // TODO: fallback to a development language (CFBundleDevelopmentRegion from
    // Info.plist)
    if !unknown_codes.is_empty() {
        log!("TODO: language codes {:?} aren't mapped to a language name, falling back to English", unknown_codes);
    }

    for lproj in ["English.lproj", "en.lproj"] {
        if !nested_languages.contains(&lproj) {
            nested_languages.push(lproj);
        }
        let lproj: id = ns_string::get_static_str(env, lproj);
        let path = path_for_device_resource_helper(env, this, name, lproj, directory, extension);
        if path != nil {
            return path;
        }
        let path = path_for_resource_helper(env, this, name, lproj, directory, extension);
        if path != nil {
            return path;
        }
    }
    // Some older bundles localize inside a resource folder. Search this
    // layout only after every conventional candidate has missed.
    if directory != nil && nested_locale_directory(&ns_string::to_rust_string(env, directory)) {
        for lang in nested_languages {
            let component = ns_string::get_static_str(env, lang);
            let nested: id = msg![env; directory stringByAppendingPathComponent:component];
            let path = path_for_device_resource_helper(env, this, name, nil, nested, extension);
            if path != nil {
                return path;
            }
            let path = path_for_resource_helper(env, this, name, nil, nested, extension);
            if path != nil {
                return path;
            }
        }
    }
    diagnostic_resource_miss(env, this, name, extension, directory);
    nil
}
- (id)pathForResource:(id)name // NSString*
               ofType:(id)extension { // NSString*
    msg![env; this pathForResource:name ofType:extension inDirectory:nil]
}
- (id)pathForResource:(id)name // NSString*
               ofType:(id)extension // NSString*
          inDirectory:(id)directory // NSString*
      forLocalization:(id)localization { // NSString*
    // The historical contract searches nonlocalized resources first, then
    // only the explicitly requested localization. It does not run the normal
    // preferred-language fallback performed by the three-argument method.
    if name == nil || ns_string::to_rust_string(env, name).is_empty() {
        // This uncommon form means "the first resource of this type". Reuse
        // the deterministic global-resource behavior already implemented by
        // the three-argument method.
        return msg![env; this pathForResource:name ofType:extension inDirectory:directory];
    }

    let path = path_for_device_resource_helper(env, this, name, nil, directory, extension);
    if path != nil {
        return path;
    }
    let path = path_for_resource_helper(env, this, name, nil, directory, extension);
    if path != nil || localization == nil {
        return path;
    }

    let localization = ns_string::to_rust_string(env, localization).into_owned();
    if localization.is_empty() {
        return nil;
    }
    let lproj = if localization.ends_with(".lproj") {
        localization
    } else {
        format!("{localization}.lproj")
    };
    let lproj = ns_string::from_rust_string(env, lproj);
    let path = path_for_device_resource_helper(env, this, name, lproj, directory, extension);
    let path = if path == nil {
        path_for_resource_helper(env, this, name, lproj, directory, extension)
    } else {
        path
    };
    release(env, lproj);
    path
}
- (id)URLForResource:(id)name // NSString*
       withExtension:(id)extension // NSString *
        subdirectory:(id)subpath { // NSString *
    let path_string: id = msg![env; this pathForResource:name
                                                 ofType:extension
                                            inDirectory:subpath];
    if path_string == nil {
        return nil;
    }
    let path_url: id = msg_class![env; NSURL alloc];
    let path_url: id = msg![env; path_url initFileURLWithPath:path_string];
    autorelease(env, path_url)
}
- (id)URLForResource:(id)name // NSString*
       withExtension:(id)extension { // NSString *
    msg![env; this URLForResource:name withExtension:extension subdirectory:nil]
}

- (id)localizedStringForKey:(id)key
                      value:(id)value
                      table:(id)table_name {
    log_dbg!("localizedStringForKey key:'{}' value:'{}' table:'{}'",
            if key == nil { std::borrow::Cow::from("(null)") } else { ns_string::to_rust_string(env, key) },
            if value == nil { std::borrow::Cow::from("(null)") } else { ns_string::to_rust_string(env, value) },
            if table_name == nil { std::borrow::Cow::from("(null)") } else { ns_string::to_rust_string(env, table_name) }
    );
    let empty_str: id = ns_string::get_static_str(env, "");
    if key == nil {
        if value == nil {
            return empty_str;
        }
        return value;
    }
    let name = if table_name == nil || msg![env; table_name isEqualToString:empty_str] {
        ns_string::get_static_str(env, "Localizable")
    } else {
        table_name
    };
    let table_key = ns_string::to_rust_string(env, name).into_owned();
    let cached = env.objc.borrow::<NSBundleHostObject>(this)
        .localization_tables.get(&table_key).copied();
    let dict = if let Some(table_dict) = cached {
        table_dict
    } else {
        let extension = ns_string::get_static_str(env, "strings");
        let dict_url: id = msg![env; this URLForResource:name withExtension:extension];
        let dict = if dict_url == nil {
            log!("Warning: Unable to locate localization table named '{}', caching as nil", table_key);
            nil
        } else {
            let plist: id = msg_class![env; NSDictionary dictionaryWithContentsOfURL:dict_url];
            if plist != nil { plist } else { load_strings_as_standard_format(env, dict_url) }
        };
        // Resource loading can call back into guest code. Balance any replaced entry
        // after the mutable borrow has ended.
        retain(env, dict);
        let old = env.objc.borrow_mut::<NSBundleHostObject>(this)
            .localization_tables.insert(table_key, dict);
        if let Some(old) = old { release(env, old); }
        dict
    };
    let res: id = msg![env; dict objectForKey:key];
    if res == nil {
        if value == nil || msg![env; value isEqualToString:empty_str] {
            return key;
        }
        return value;
    }
    log_dbg!("localizedStringForKey res => {:?}", ns_string::to_rust_string(env, res));
    // A caller can release a non-main bundle before the autorelease pool drains.
    retain(env, res);
    autorelease(env, res)
}

- (id)infoDictionary {
    let &NSBundleHostObject {
        bundle_path,
        info_dictionary,
        ..
    } = env.objc.borrow(this);
    if let Some(dict) = info_dictionary {
        return dict;
    }

    let plist_path = ns_string::get_static_str(env, "Info.plist");
    let plist_path: id = msg![env; bundle_path stringByAppendingPathComponent:plist_path];
    let dict: id = msg_class![env; NSDictionary alloc];
    let dict: id = msg![env; dict initWithContentsOfFile:plist_path];
    env.objc.borrow_mut::<NSBundleHostObject>(this).info_dictionary = Some(dict);
    dict
}

- (id)objectForInfoDictionaryKey:(id)key {
    let info_dict = msg![env; this infoDictionary];
    // TODO: return the localized value of a key when one is available
    msg![env; info_dict objectForKey:key]
}

- (id)localizations {
    let localizations = CFBundleCopyBundleLocalizations(env, this);
    autorelease(env, localizations)
}

- (id)preferredLocalizations {
    let loc_array = CFBundleCopyBundleLocalizations(env, this);

    let preferred_localizations = CFBundleCopyPreferredLocalizationsFromArray(env, loc_array);
    autorelease(env, preferred_localizations)
}

// https://developer.apple.com/documentation/foundation/bundle/paths(forresourcesoftype:indirectory:)-swift.method?language=objc
- (id)pathsForResourcesOfType:(id)extension
                  inDirectory:(id)subpath {
    let resource_path: id = msg![env; this resourcePath];
    let mut dir_path = ns_string::to_rust_string(env, resource_path).into_owned();

    if subpath != nil {
        let sub = ns_string::to_rust_string(env, subpath);
        if !sub.is_empty() {
            dir_path.push('/');
            dir_path.push_str(&sub);
        }
    }

    let directory = ns_string::from_rust_string(env, dir_path);
    let result = paths_in_directory(env, extension, directory);
    release(env, directory);
    result
}

// TODO: constructors, more accessors

@end

// Private static implementation of NSBundle, used for the main bundle
// allocation. This is needed because some apps (e.g. Ovenbreak)
// attempts to release it.
@implementation _touchHLE_NSBundle_Static: NSBundle

+ (id)allocWithZone:(NSZonePtr)_zone {
    let bundle_path = env.bundle.bundle_path().as_str().to_string();
    let bundle_path = ns_string::fixed_sandbox_path(env, bundle_path);
    let bundle_identifier = env.bundle.bundle_identifier().to_string();
    let bundle_identifier = ns_string::from_rust_string(env, bundle_identifier);
    let host_object = NSBundleHostObject {
        localization_tables: HashMap::new(),
        bundle: None,
        bundle_path,
        bundle_identifier,
        bundle_url: None,
        info_dictionary: None,
        diagnostic_path_returns: 0,
        diagnostic_resource_misses: 0,
    };
    env.objc.alloc_object(
        this,
        Box::new(host_object),
        &mut env.mem
    )
}

- (id) retain { this }
- (()) release {}
- (id) autorelease { this }

@end

};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_bundles_contains_the_single_modeled_main_bundle() {
        let mut env = Environment::new_fake_for_test_with_thread();
        env.bundle.set_fake_identity_for_test();
        let env = &mut env;
        let main: id = msg_class![env; NSBundle mainBundle];
        let bundles: id = msg_class![env; NSBundle allBundles];
        let count: NSUInteger = msg![env; bundles count];
        let first: id = msg![env; bundles objectAtIndex:0u32];
        assert_eq!(count, 1);
        assert_eq!(first, main);
    }

    #[test]
    fn preferred_localizations_honor_explicit_preferences() {
        let mut env = Environment::new_fake_for_test_with_thread();
        env.bundle.set_fake_identity_for_test();
        let env = &mut env;
        let fr = ns_string::from_rust_string(env, "fr".to_owned());
        let en = ns_string::from_rust_string(env, "en".to_owned());
        let available = ns_array::from_vec(env, vec![fr, en]);
        let preferences = ns_array::from_vec(env, vec![en]);

        let result: id = msg_class![env; NSBundle
            preferredLocalizationsFromArray:available
            forPreferences:preferences];
        let count: NSUInteger = msg![env; result count];
        let first: id = msg![env; result objectAtIndex:0u32];

        assert_eq!(count, 1);
        assert!(msg![env; first isEqualToString:en]);
    }

    #[test]
    fn development_255_accessible_bundle_directory_does_not_require_info_plist() {
        let mut env = Environment::new_fake_for_test_with_thread();
        env.bundle.set_fake_identity_for_test();
        let env = &mut env;
        let path = ns_string::from_rust_string(env, "/".to_owned());
        let bundle: id = msg_class![env; NSBundle bundleWithPath:path];
        assert_ne!(bundle, nil);
        let info: id = msg![env; bundle infoDictionary];
        let count: NSUInteger = msg![env; info count];
        assert_eq!(count, 0);
    }

    #[test]
    fn packaged_bundle_identity_is_bounded_and_excludes_ordinary_directories() {
        let root = std::env::temp_dir().join(format!(
            "resource-bundles-{}-{}", std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        std::fs::create_dir(&root).unwrap();
        for i in 0..13 {
            std::fs::create_dir(root.join(format!("{i}.bundle"))).unwrap();
        }
        let env = &mut Environment::new_fake_for_test_with_thread();
        env.bundle.set_fake_identity_for_test();
        *env.fs = crate::fs::Fs::new_fake_fs_with_writable_host_root(&root);
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let path = ns_string::get_static_str(env, "/0.bundle");
        let first: id = msg_class![env; NSBundle bundleWithPath:path];
        assert_ne!(first, nil);
        let again: id = msg_class![env; NSBundle bundleWithPath:path];
        assert_eq!(first, again);
        let missing = ns_string::get_static_str(env, "/missing.bundle");
        let absent: id = msg_class![env; NSBundle bundleWithPath:missing];
        assert_eq!(absent, nil);
        let ordinary = ns_string::get_static_str(env, "/");
        let uncached: id = msg_class![env; NSBundle bundleWithPath:ordinary];
        assert_ne!(uncached, nil);
        () = msg![env; pool drain];
        assert_eq!(env.framework_state.foundation.ns_bundle.recent.len(), 1);
        assert!(env.objc.get_host_object(first).is_some());
        assert!(env.objc.get_host_object(uncached).is_none());
        let pool: id = msg_class![env; NSAutoreleasePool new];
        for i in 1..13 {
            let path = ns_string::from_rust_string(env, format!("/{i}.bundle"));
            let item: id = msg_class![env; NSBundle bundleWithPath:path];
            assert_ne!(item, nil);
            release(env, path);
        }
        assert_eq!(env.framework_state.foundation.ns_bundle.recent.len(), 12);
        assert!(env.objc.get_host_object(first).is_none());
        () = msg![env; pool drain];
        for i in 0..13 {
            std::fs::remove_dir(root.join(format!("{i}.bundle"))).unwrap();
        }
        std::fs::remove_dir(root).unwrap();
    }

    #[test]
    fn development_255_legacy_bundle_layout_uses_contents_resources() {
        let root = GuestPath::new("/Legacy.bundle");
        assert_eq!(
            bundle_resource_root_for_layout(root, true).as_str(),
            "/Legacy.bundle/Contents/Resources"
        );
        assert_eq!(
            bundle_resource_root_for_layout(root, false).as_str(),
            "/Legacy.bundle"
        );
    }
}

fn nested_locale_directory(directory: &str) -> bool {
    directory.split('/').all(|part| {
        !matches!(part, "" | "." | "..") && !part.to_ascii_lowercase().ends_with(".lproj")
    })
}

#[test]
fn nested_locale_respects_explicit_language_and_bundle_boundaries() {
    assert!(nested_locale_directory("res"));
    assert!(nested_locale_directory("data/menu"));
    for dir in ["", "/res", "res/../data", "res/efigsj.lproj", "EN.LPROJ/menu"] {
        assert!(!nested_locale_directory(dir));
    }
}

fn path_for_device_resource_helper(
    env: &mut Environment,
    bundle: id,
    name: id,
    lproj: id,
    directory: id,
    extension: id,
) -> id {
    let suffix = match env.options.device_family {
        Some(DeviceFamily::iPhone) => "~iphone",
        Some(DeviceFamily::iPad) => "~ipad",
        None => return nil,
    };
    let name_str = ns_string::to_rust_string(env, name).into_owned();

    // A caller that supplied an explicit device modifier must get exactly
    // that resource rather than a second modifier being appended.
    let stem = name_str.rsplit('/').next().unwrap_or(&name_str);
    let stem_without_extension = stem.rsplit_once('.').map_or(stem, |(stem, _)| stem);
    if stem_without_extension.ends_with("~iphone") || stem_without_extension.ends_with("~ipad") {
        return nil;
    }

    // When the type is part of the name, the modifier precedes its extension:
    // Foo.png becomes Foo~iphone.png. With a separate type it is simply
    // appended to the resource name.
    let specialized_name = if extension == nil {
        if let Some((base, ext)) = name_str.rsplit_once('.') {
            format!("{base}{suffix}.{ext}")
        } else {
            format!("{name_str}{suffix}")
        }
    } else {
        format!("{name_str}{suffix}")
    };
    let specialized_name = ns_string::from_rust_string(env, specialized_name);
    let path = path_for_resource_helper(env, bundle, specialized_name, lproj, directory, extension);
    if path != nil {
        log!(
            "Selected device-specific bundle resource {:?}",
            ns_string::to_rust_string(env, path)
        );
    }
    release(env, specialized_name);
    path
}

fn bundle_resource_root_for_layout(
    bundle_path: &GuestPath,
    has_contents_resources: bool,
) -> GuestPathBuf {
    if has_contents_resources {
        bundle_path.join("Contents").join("Resources")
    } else {
        bundle_path.to_owned()
    }
}

fn path_for_resource_helper(
    env: &mut Environment,
    bundle: id,
    name: id,
    lproj: id,
    directory: id,
    extension: id,
) -> id {
    let mut path: id = msg![env; bundle resourcePath];
    if lproj != nil {
        path = msg![env; path stringByAppendingPathComponent:lproj];
    }
    if directory != nil {
        path = msg![env; path stringByAppendingPathComponent:directory];
    }
    path = msg![env; path stringByAppendingPathComponent:name];
    if extension != nil {
        path = msg![env; path stringByAppendingPathExtension:extension];
    }
    let file_manager: id = msg_class![env; NSFileManager defaultManager];
    let file_exists: bool = msg![env; file_manager fileExistsAtPath:path];
    if file_exists {
        return path;
    }
    let attempted_path = ns_string::to_rust_string(env, path).into_owned();
    env.diagnostic_bundle_candidate_miss(&attempted_path);
    nil
}

/// Helper function which loads a `strings` file from an `dict_url` and parses
/// it as standard format - one or more key-value pairs along with optional
/// comments. Returned dictionary is autoreleased, so it's a responsibility of
/// the caller to retain it.
/// [String Resources reference](https://developer.apple.com/library/archive/documentation/Cocoa/Conceptual/LoadingResources/Strings/Strings.html#//apple_ref/doc/uid/10000051i-CH6)
fn load_strings_as_standard_format(env: &mut Environment, dict_url: id) -> id {
    let res: id = msg_class![env; NSMutableDictionary new];
    let data: id = msg_class![env; NSData dataWithContentsOfURL:dict_url];
    assert!(data != nil); // TODO
    let pairs = decode_strings_file(ns_data::to_rust_slice(env, data))
        .and_then(|text| parse_strings_file(&text));
    // Like on iOS, a file that can't be parsed gives an empty table, so
    // lookups return their key.
    let pairs = pairs.unwrap_or_else(|e| {
        let path: id = msg![env; dict_url path];
        log!("Warning: Can't parse {}: {}", to_rust_string(env, path), e);
        Vec::new()
    });
    for (key, val) in pairs {
        log_dbg!("Parsed strings: '{}' -> '{}'", key, val);
        let key = from_rust_string(env, key);
        let val = from_rust_string(env, val);
        () = msg![env; res setObject:val forKey:key];
        release(env, key);
        release(env, val);
    }

    let res_imm = msg![env; res copy];
    release(env, res);
    autorelease(env, res_imm)
}

fn decode_strings_file(bytes: &[u8]) -> Result<String, String> {
    let utf16 = |bytes: &[u8], from: fn([u8; 2]) -> u16| {
        let units: Vec<u16> = bytes.as_chunks::<2>().0.iter().map(|&c| from(c)).collect();
        String::from_utf16(&units).map_err(|_| "invalid UTF-16".to_string())
    };
    match bytes {
        [0xFE, 0xFF, rest @ ..] => utf16(rest, u16::from_be_bytes),
        [0xFF, 0xFE, rest @ ..] => utf16(rest, u16::from_le_bytes),
        [0xEF, 0xBB, 0xBF, rest @ ..] | rest => std::str::from_utf8(rest)
            .map(str::to_string)
            .map_err(|_| "invalid UTF-8".to_string()),
    }
}

/// Parses `"key" = "value";` pairs. Keys and values may be unquoted if they
/// only use letters, digits and `_$+/:.-`; `"key";` maps a key to itself.
fn parse_strings_file(text: &str) -> Result<Vec<(String, String)>, String> {
    let mut chars = text.chars().peekable();
    let mut pairs = Vec::new();
    loop {
        skip_whitespace_and_comments(&mut chars)?;
        if chars.peek().is_none() {
            return Ok(pairs);
        }
        let key = parse_string_token(&mut chars)?;
        skip_whitespace_and_comments(&mut chars)?;
        let val = match chars.next() {
            Some(';') => key.clone(),
            Some('=') => {
                skip_whitespace_and_comments(&mut chars)?;
                let val = parse_string_token(&mut chars)?;
                skip_whitespace_and_comments(&mut chars)?;
                if chars.next() != Some(';') {
                    return Err(format!("missing ';' after {key:?}"));
                }
                val
            }
            _ => return Err(format!("missing '=' after {key:?}")),
        };
        pairs.push((key, val));
    }
}

type Chars<'a> = std::iter::Peekable<std::str::Chars<'a>>;

fn skip_whitespace_and_comments(chars: &mut Chars) -> Result<(), String> {
    while let Some(&c) = chars.peek() {
        if c.is_whitespace() {
            chars.next();
            continue;
        }
        if c != '/' {
            break;
        }
        let mut lookahead = chars.clone();
        lookahead.next();
        match lookahead.next() {
            Some('/') => {
                for c in chars.by_ref() {
                    if c == '\n' || c == '\r' {
                        break;
                    }
                }
            }
            Some('*') => {
                chars.nth(1);
                let mut prev = '\0';
                loop {
                    match chars.next() {
                        Some('/') if prev == '*' => break,
                        Some(c) => prev = c,
                        None => return Err("unclosed comment".to_string()),
                    }
                }
            }
            // An unquoted string starting with '/'.
            _ => break,
        }
    }
    Ok(())
}

fn is_unquoted_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || "_$+/:.-".contains(c)
}

fn parse_string_token(chars: &mut Chars) -> Result<String, String> {
    let mut res = String::new();
    match chars.peek() {
        Some('"') => {
            chars.next();
        }
        Some(&c) if is_unquoted_char(c) => {
            while let Some(c) = chars.next_if(|&c| is_unquoted_char(c)) {
                res.push(c);
            }
            return Ok(res);
        }
        c => return Err(format!("unexpected {c:?} where a string should be")),
    }
    loop {
        let c = match chars.next() {
            Some('"') => return Ok(res),
            Some('\\') => match chars.next() {
                Some('a') => '\x07',
                Some('b') => '\x08',
                Some('f') => '\x0C',
                Some('n') => '\n',
                Some('r') => '\r',
                Some('t') => '\t',
                Some('v') => '\x0B',
                Some('U') | Some('u') => {
                    let mut unit = 0;
                    for _ in 0..4 {
                        let Some(d) = chars.next_if(char::is_ascii_hexdigit) else {
                            break;
                        };
                        unit = unit * 16 + d.to_digit(16).unwrap();
                    }
                    // Surrogate pairs come as two escapes.
                    if (0xD800..0xDC00).contains(&unit) {
                        let mut lookahead = chars.clone();
                        let mut low = 0;
                        if lookahead.next() == Some('\\')
                            && matches!(lookahead.next(), Some('U' | 'u'))
                        {
                            for _ in 0..4 {
                                let Some(d) = lookahead.next_if(char::is_ascii_hexdigit) else {
                                    break;
                                };
                                low = low * 16 + d.to_digit(16).unwrap();
                            }
                        }
                        if (0xDC00..0xE000).contains(&low) {
                            *chars = lookahead;
                            unit = 0x10000 + ((unit - 0xD800) << 10) + (low - 0xDC00);
                        }
                    }
                    char::from_u32(unit).unwrap_or('\u{FFFD}')
                }
                Some(d @ '0'..='7') => {
                    let mut code = d.to_digit(8).unwrap();
                    for _ in 0..2 {
                        let Some(d) = chars.next_if(|c| ('0'..='7').contains(c)) else {
                            break;
                        };
                        code = code * 8 + d.to_digit(8).unwrap();
                    }
                    char::from_u32(code).unwrap()
                }
                // Any other escaped character (", ', \\, newline) is itself.
                Some(c) => c,
                None => return Err("unclosed string".to_string()),
            },
            Some(c) => c,
            None => return Err("unclosed string".to_string()),
        };
        res.push(c);
    }
}
