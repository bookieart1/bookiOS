/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! Handling of Objective-C classes and metaclasses.
//!
//! Note that metaclasses are just a special case of classes.
//!
//! Resources:
//! - [[objc explain]: Classes and metaclasses](http://www.sealiesoftware.com/blog/archive/2009/04/14/objc_explain_Classes_and_metaclasses.html), especially [the PDF diagram](http://www.sealiesoftware.com/blog/class%20diagram.pdf)

use super::methods::{GuestIMP, Method};
use super::properties::IVar;
use super::{
    id, ivar_list_t, method_list_t, method_t, nil, objc_object, AnyHostObject, HostIMP, HostObject,
    ObjC, IMP, SEL,
};
use crate::libc::string::strdup;
use crate::mach_o::MachO;
use crate::mem::{guest_size_of, ConstPtr, ConstVoidPtr, GuestUSize, Mem, MutPtr, Ptr, SafeRead};
use crate::Environment;
use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet, VecDeque};

/// Generic pointer to an Objective-C class or metaclass.
///
/// The name is standard Objective-C.
///
/// Apple's runtime has a `objc_classes` definition similar to `objc_object`.
/// We could do the same thing here, but it doesn't seem worth it, as we can't
/// get the same unidirectional type safety.
pub type Class = id;

/// Our internal representation of a class, e.g. this is where `objc_msgSend`
/// will look up method implementations.
///
/// Note: `superclass` can be `nil`!
pub(super) struct ClassHostObject {
    pub(super) name: String,
    pub(super) is_metaclass: bool,
    pub(super) superclass: Class,
    pub(super) methods: HashMap<SEL, Method>,
    pub(super) guest_method_signatures: HashMap<SEL, ConstPtr<u8>>,
    pub(super) ivars: HashMap<String, IVar>,
    /// Guest `property_t` entries declared by this class and its categories.
    pub(super) properties: Vec<objc_property_t>,
    /// Protocol objects adopted directly by this class. Protocol inheritance
    /// and superclass adoption are evaluated when conformance is queried.
    pub(super) protocols: Vec<ConstVoidPtr>,
    /// Offset into the allocated memory for the object where the ivars of
    /// instances of this class or metaclass (respectively: normal objects or
    /// classes) should live. This is always >= the value in the superclass.
    pub(super) instance_start: GuestUSize,
    /// Size of the allocated memory for instances of this class or metaclass.
    /// This is always >= the value in the superclass.
    pub(super) instance_size: GuestUSize,
    /// Checks if +initialize has been called yet.
    pub(super) is_initialized: InitializationStatus,
    /// Historical Objective-C per-Class version metadata. This is exposed by
    /// NSObject's +version/+setVersion: and class_getVersion/class_setVersion.
    pub(super) version: i32,
}
impl HostObject for ClassHostObject {}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum InitializationStatus {
    NotInitialized,
    Initializing,
    Initialized,
}

/// Placeholder object for classes and metaclasses referenced by the app that
/// we don't have an implementation for.
///
/// This lets us delay errors about missing implementations until the first
/// time the app actually uses them (e.g. when a message is sent).
pub(super) struct UnimplementedClass {
    pub(super) name: String,
    pub(super) is_metaclass: bool,
}
impl HostObject for UnimplementedClass {}

/// Substitute object for classes and metaclasses from the guest app that we do
/// not want to support (see [substitute_classes]).
///
/// Messages sent to this class will behave as if messaging [nil].
pub(super) struct FakeClass {
    pub(super) name: String,
    pub(super) is_metaclass: bool,
}
impl HostObject for FakeClass {}

/// The layout of a class in an app binary.
///
/// The name, field names and field layout are based on what Ghidra outputs.
#[repr(C, packed)]
#[allow(dead_code)]
struct class_t {
    isa: Class, // note that this matches objc_object
    superclass: Class,
    _cache: ConstVoidPtr,
    _vtable: ConstVoidPtr,
    data: ConstPtr<class_rw_t>,
}
unsafe impl SafeRead for class_t {}

/// The layout of the main class data in an app binary.
///
/// The name, field names and field layout are based on what Ghidra's output.
#[repr(C, packed)]
#[allow(dead_code)]
struct class_rw_t {
    _flags: u32,
    instance_start: GuestUSize,
    instance_size: GuestUSize,
    _reserved: u32,
    name: ConstPtr<u8>,
    base_methods: ConstPtr<method_list_t>,
    base_protocols: ConstVoidPtr,
    ivars: ConstPtr<ivar_list_t>,
    _weak_ivar_layout: u32,
    base_properties: ConstPtr<property_list_t>,
}
unsafe impl SafeRead for class_rw_t {}

/// The layout of a category in an app binary.
///
/// The name, field names and field layout are based on what Ghidra outputs.
#[repr(C, packed)]
struct category_t {
    name: ConstPtr<u8>,
    class: Class,
    instance_methods: ConstPtr<method_list_t>,
    class_methods: ConstPtr<method_list_t>,
    protocols: ConstVoidPtr,
    property_list: ConstPtr<property_list_t>,
}
unsafe impl SafeRead for category_t {}

/// Prefix of the 32-bit Objective-C 2 runtime's `protocol_t`. Only the name
/// and inherited protocol list are required for conformance checks.
#[repr(C, packed)]
struct protocol_t {
    _isa: Class,
    mangled_name: ConstPtr<u8>,
    protocols: ConstVoidPtr,
}
unsafe impl SafeRead for protocol_t {}

fn read_protocol_list(list: ConstVoidPtr, mem: &Mem) -> Vec<ConstVoidPtr> {
    if list.is_null() {
        return Vec::new();
    }
    let words: ConstPtr<u32> = list.cast();
    let count = mem.read(words);
    assert!(
        count <= 1024,
        "Objective-C protocol list is implausibly large"
    );
    (0..count)
        .map(|index| Ptr::from_bits(mem.read(words + 1 + index)))
        .collect()
}

fn protocols_match(first: ConstVoidPtr, second: ConstVoidPtr, mem: &Mem) -> bool {
    if first == second {
        return true;
    }
    if first.is_null() || second.is_null() {
        return false;
    }
    let first: protocol_t = mem.read(first.cast());
    let second: protocol_t = mem.read(second.cast());
    mem.cstr_at(first.mangled_name) == mem.cstr_at(second.mangled_name)
}

fn protocol_conforms_recursive(
    protocol: ConstVoidPtr,
    target: ConstVoidPtr,
    mem: &Mem,
    visited: &mut HashSet<u32>,
) -> bool {
    if protocols_match(protocol, target, mem) {
        return true;
    }
    if protocol.is_null() || !visited.insert(protocol.to_bits()) {
        return false;
    }
    let protocol_data: protocol_t = mem.read(protocol.cast());
    read_protocol_list(protocol_data.protocols, mem)
        .into_iter()
        .any(|inherited| protocol_conforms_recursive(inherited, target, mem, visited))
}

#[repr(C, packed)]
pub struct objc_property {
    name: ConstPtr<u8>,
    attributes: ConstPtr<u8>,
}
unsafe impl SafeRead for objc_property {}

#[repr(C, packed)]
struct property_list_t {
    entsize: u32,
    count: u32,
    first: objc_property,
}
unsafe impl SafeRead for property_list_t {}

/// An opaque type that represents an Objective-C declared property.
#[allow(non_camel_case_types)]
type objc_property_t = MutPtr<objc_property>;

/// A template for a class defined with [objc_classes].
///
/// Host implementations of libraries can use these to expose classes to the
/// application. The runtime will create the actual class ([ClassHostObject]
/// etc) from the template on-demand. See also [ClassExports].
pub struct ClassTemplate {
    pub name: &'static str,
    pub superclass: Option<&'static str>,
    pub class_methods: &'static [(&'static str, &'static dyn HostIMP)],
    pub instance_methods: &'static [(&'static str, &'static dyn HostIMP)],
}

/// Type for lists of classes exported by host implementations of frameworks.
///
/// Each module that wants to expose functions to guest code should export a
/// constant using this type. See [objc_classes] for an example.
///
/// All the constants like this can then be collected into a
/// [crate::dyld::HostDylib].
///
/// The strings are the class names.
///
/// See also [crate::dyld::ConstantExports] and [crate::dyld::FunctionExports].
pub type ClassExports = &'static [(&'static str, ClassTemplate)];

const DIAGNOSTIC_UIDOCUMENT_TEMPLATE: ClassTemplate = ClassTemplate {
    name: "UIDocument",
    superclass: Some("NSObject"),
    class_methods: &[],
    instance_methods: &[],
};

#[doc(hidden)]
#[macro_export]
macro_rules! _objc_superclass {
    (: $name:ident) => {
        Some(stringify!($name))
    };
    () => {
        None
    };
}

#[doc(hidden)]
#[macro_export]
macro_rules! _objc_method {
    (
        $env:ident,
        $this:ident,
        $_cmd:ident,
        $cmd_name:ident,
        $retty:ty,
        $block:block
        $(, $ty:ty, $arg:ident)*
        $(, ...$va_arg:ident: $va_type:ty)?
    ) => {
        // The closure must be explicitly casted because a bare closure defaults
        // to a different type than a pure fn pointer, which is the type that
        // HostIMP and CallFromGuest are implemented on.
        &((|
            #[allow(unused_variables)]
            $env: &mut $crate::Environment,
            #[allow(unused_variables)]
            $this: $crate::objc::id,
            #[allow(unused_variables)]
            $_cmd: $crate::objc::SEL,
            $($arg: $ty,)*
            $(#[allow(unused_mut)] mut $va_arg: $va_type,)?
        | -> $retty {
            const _OBJC_CURRENT_SELECTOR: &str = stringify!($cmd_name);
            $block
        }) as fn(
            &mut $crate::Environment,
            $crate::objc::id,
            $crate::objc::SEL,
            $($ty,)*
            $($va_type,)?
        ) -> $retty)
    }
}

/// Macro for creating a list of [ClassTemplate]s (i.e. [ClassExports]).
/// It imitates the Objective-C class definition syntax.
///
/// ```ignore
/// pub const CLASSES: ClassExports = objc_classes! {
/// (env, this, _cmd); // Specify names of HostIMP implicit parameters.
///                    // The second one should be `self` to match Objective-C,
///                    // but that's reserved in Rust, hence `this`.
///
/// @implementation MyClass: NSObject
///
/// + (id)foo {
///     // ...
/// }
///
/// - (id)barWithQux:(u32)qux {
///     // ...
/// }
///
/// - (id)barWithVaArgs:(u32)qux, ...dots {
///     // ...
/// }
///
/// @end
/// };
/// ```
///
/// will desugar to approximately:
///
/// ```ignore
/// pub const CLASSES: ClassExports = &[
///     ("MyClass", ClassTemplate {
///         name: "MyClass",
///         superclass: Some("NSObject"),
///         class_methods: &[
///             ("foo", &(|env: &mut Environment, this: id, _cmd: SEL| -> id {
///                 // ...
///             } as fn(&mut Environment, id, SEL) -> id)),
///         ],
///         instance_methods: &[
///             ("barWithQux:", &(|
///                 env: &mut Environment,
///                 this: id,
///                 _cmd: SEL,
///                 qux: u32
///             | -> id {
///                 // ...
///             } as &fn(&mut Environment, id, SEL, u32) -> id)),
///             ("barWithVaArgs:", &(|
///                 env: &mut Environment,
///                 this: id,
///                 _cmd: SEL,
///                 qux: u32,
///                 va_args: DotDotDot
///             | -> id {
///                 // ...
///             } as &fn(&mut Environment, id, SEL, u32, DotDotDot) -> id)),
///         ],
///     })
/// ];
/// ```
///
/// Note that the instance methods must be preceded by the class methods.
#[macro_export] // documentation comment links are annoying without this
macro_rules! objc_classes {
    {
        // Rust's macro hygiene prevents the macro's own names for these
        // parameters being visible, so we have to get names supplied by the
        // macro user.
        ($env:ident, $this:ident, $_cmd:ident);
        $(
            @implementation $class_name:ident $(: $superclass_name:ident)?

            $( + ($cm_type:ty) $cm_name:ident $(:($cm_type1:ty) $cm_arg1:ident $($($cm_namen:ident)?:($cm_typen:ty) $cm_argn:ident)*)?
                              $(, ...$cm_va_arg:ident)?
                 $cm_block:block )*

            $( - ($im_type:ty) $im_name:ident $(:($im_type1:ty) $im_arg1:ident $($($im_namen:ident)?:($im_typen:ty) $im_argn:ident)*)?
                              $(, ...$im_va_arg:ident)?
                 $im_block:block )*

            @end
        )+
    } => {
        &[
            $({
                // This constant is for `msg_super!`, which needs to know which
                // class it is has been written within (not the same as the
                // runtime type of `this`, which could be a subclass). This is
                // a constant instead of a let binding because that escapes
                // Rust's macro hygiene.
                const _OBJC_CURRENT_CLASS: &str = stringify!($class_name);

                (_OBJC_CURRENT_CLASS, $crate::objc::ClassTemplate {
                    name: _OBJC_CURRENT_CLASS,
                    superclass: $crate::_objc_superclass!($(: $superclass_name)?),
                    class_methods: &[
                        $(
                            (
                                $crate::objc::selector!(
                                    $(($cm_type1);)?
                                    $cm_name
                                    $($(, $($cm_namen)?)*)?
                                ),
                                $crate::_objc_method!(
                                    $env,
                                    $this,
                                    $_cmd,
                                    $cm_name,
                                    $cm_type,
                                    { $cm_block }
                                    $(, $cm_type1, $cm_arg1 $(, $cm_typen, $cm_argn)*)?
                                    $(, ...$cm_va_arg: $crate::abi::DotDotDot)?
                                )
                            )
                        ),*
                    ],
                    instance_methods: &[
                        $(
                            (
                                $crate::objc::selector!(
                                    $(($im_type1);)?
                                    $im_name
                                    $($(, $($im_namen)?)*)?
                                ),
                                $crate::_objc_method!(
                                    $env,
                                    $this,
                                    $_cmd,
                                    $im_name,
                                    $im_type,
                                    { $im_block }
                                    $(, $im_type1, $im_arg1 $(, $im_typen, $im_argn)*)?
                                    $(, ...$im_va_arg: $crate::abi::DotDotDot)?
                                )
                            )
                        ),*
                    ],
                })
            }),+
        ]
    }
}
pub use crate::objc_classes; // #[macro_export] is weird...

impl ClassHostObject {
    fn from_template(
        template: &ClassTemplate,
        is_metaclass: bool,
        superclass: Class,
        objc: &ObjC,
    ) -> Self {
        // For our host implementations we store all data in host objects, so
        // there are no ivars and the size is always just the isa pointer.
        // This is true for both classes and normal objects.
        let size = guest_size_of::<objc_object>();
        ClassHostObject {
            name: template.name.to_string(),
            is_metaclass,
            superclass,
            methods: HashMap::from_iter(
                (if is_metaclass {
                    template.class_methods
                } else {
                    template.instance_methods
                })
                .iter()
                .map(|&(name, host_imp)| {
                    // The selector should already have been registered by
                    // [ObjC::register_host_selectors], so we can panic
                    // if it hasn't been.
                    (
                        objc.selectors[name],
                        Method {
                            types: host_imp.types_string(),
                            imp: IMP::Host(host_imp),
                        },
                    )
                }),
            ),
            guest_method_signatures: HashMap::default(),
            protocols: Vec::new(),
            // maybe this should be 0 for NSObject? does it matter?
            instance_start: size,
            instance_size: size,
            ivars: HashMap::default(),
            properties: Vec::new(),
            is_initialized: InitializationStatus::NotInitialized,
            version: 0,
        }
    }

    fn from_bin(class: Class, is_metaclass: bool, mem: &Mem, objc: &mut ObjC) -> Self {
        let class_t {
            superclass, data, ..
        } = mem.read(class.cast());
        let class_rw_t {
            instance_start,
            instance_size,
            name,
            base_methods,
            base_protocols,
            ivars,
            base_properties,
            ..
        } = mem.read(data);

        let name = mem.cstr_at_utf8(name).unwrap().to_string();

        let mut host_object = ClassHostObject {
            name,
            is_metaclass,
            superclass,
            methods: HashMap::new(),
            guest_method_signatures: HashMap::new(),
            protocols: read_protocol_list(base_protocols, mem),
            instance_start,
            instance_size,
            ivars: HashMap::new(),
            properties: read_property_list(base_properties, mem),
            is_initialized: InitializationStatus::NotInitialized,
            version: 0,
        };

        if !base_methods.is_null() {
            host_object.add_methods_from_bin(base_methods, mem, objc);
        }

        if !ivars.is_null() {
            host_object.add_ivars_from_bin(ivars, mem);
        }

        host_object
    }

    // See methods.rs for binary method parsing
}

fn read_property_list(list: ConstPtr<property_list_t>, mem: &Mem) -> Vec<objc_property_t> {
    if list.is_null() {
        return Vec::new();
    }
    let header: property_list_t = mem.read(list);
    assert!(
        header.count <= 4096,
        "Objective-C property list is implausibly large"
    );
    assert!(header.entsize as usize >= std::mem::size_of::<objc_property>());
    let first = list.to_bits() + 8;
    (0..header.count)
        .map(|index| Ptr::<objc_property, true>::from_bits(first + index * header.entsize))
        .collect()
}

/// Decide whether a certain class/metaclass pair from the guest app should use
/// fake class host objects and return the substitutions if so.
///
/// This function is called when registering classes from the guest app. It
/// detects certain problematic classes that are, for example, too complex for
/// touchHLE to currently support, but which can be easily replaced with simple
/// fakes.
fn substitute_classes(
    mem: &Mem,
    class: Class,
    metaclass: Class,
    allow_guest_openfeint: bool,
) -> Option<(Box<FakeClass>, Box<FakeClass>)> {
    let class_t { data, .. } = mem.read(class.cast());
    let class_rw_t { name, .. } = mem.read(data);
    let name = mem.cstr_at_utf8(name).unwrap();

    // Currently the only thing we try to substitute: classes that seem to be
    // from various third-party advertising or social network SDKs.
    // Naturally it makes a lot of use of UIKit and networking in ways we
    // don't support yet. This isn't "ad blocking" because ads no longer work
    // on real devices anyway :)
    if !should_substitute_class(name, allow_guest_openfeint) {
        return None;
    }

    {
        let class_t { data, .. } = mem.read(metaclass.cast());
        let class_rw_t {
            name: metaclass_name,
            ..
        } = mem.read(data);
        let metaclass_name = mem.cstr_at_utf8(metaclass_name).unwrap();
        assert!(name == metaclass_name);
    }

    log!(
        "Note: substituting fake class for {} to improve compatibility",
        name
    );

    let class_host_object = Box::new(FakeClass {
        name: name.to_string(),
        is_metaclass: false,
    });
    let metaclass_host_object = Box::new(FakeClass {
        name: name.to_string(),
        is_metaclass: true,
    });
    Some((class_host_object, metaclass_host_object))
}

// When OpenFeint is substituted, its global settings object is never
// initialized. The offline service can still ask for the local app version.
fn offline_version(version: &str) -> String {
    let mut parts = version.split('.').map(|part| {
        let digits = part.trim_start().bytes().take_while(u8::is_ascii_digit).count();
        part.trim_start()[..digits].parse::<i32>().unwrap_or(0)
    });
    format!("{:04}.{:02}.{:02}", parts.next().unwrap_or(0),
            parts.next().unwrap_or(0), parts.next().unwrap_or(0))
}

const LOCAL_VERSION: fn(&mut Environment, id, SEL) -> id = |env, _, _| {
    let version = offline_version(env.bundle.bundle_version_optional().unwrap_or(""));
    let value = crate::frameworks::foundation::ns_string::from_rust_string(env, version);
    super::autorelease(env, value)
};

fn should_substitute_class(name: &str, allow_guest_openfeint: bool) -> bool {
    name.starts_with("AdMob")
        || name.starts_with("GAD") // Google Mobile Ads
        || name.starts_with("AdWhirl")
        || name.starts_with("AltAds")
        || name.starts_with("FB") // Facebook
        || name.starts_with("Flurry")
        || name.starts_with("Mobclix")
        || (name.starts_with("OpenFeint") && !allow_guest_openfeint)
        // A prefix also catches unrelated game-owned statistics screens.
        || name == "FLStat"
        || name.starts_with("Tapjoy")
}

impl ObjC {
    /// Iterator over all known classes and their names.
    pub fn all_classes(&self) -> impl Iterator<Item = (&String, &Class)> {
        self.classes.iter()
    }

    fn get_class(&self, name: &str, is_metaclass: bool, mem: &Mem) -> Option<Class> {
        let class = self.classes.get(name).copied()?;
        Some(if is_metaclass {
            Self::read_isa(class, mem)
        } else {
            class
        })
    }

    fn find_template(name: &str) -> Option<&'static ClassTemplate> {
        crate::dyld::search_host_dylibs(|dylib| dylib.class_exports, name)
            .map(|&(_name, ref template)| template)
    }

    /// For use by [crate::dyld]: get the class or metaclass referenced by an
    /// external relocation in the app binary. If we don't have an
    /// implementation of the class, a placeholder is used.
    pub fn link_class(&mut self, name: &str, is_metaclass: bool, mem: &mut Mem) -> Class {
        self.link_class_inner(name, is_metaclass, mem, true)
    }

    /// For use by host functions: get a particular class. If we don't have an
    /// implementation of the class, panic.
    pub fn get_known_class(&mut self, name: &str, mem: &mut Mem) -> Class {
        self.link_class_inner(name, /* is_metaclass: */ false, mem, false)
    }

    /// Look up a class by name without inventing a placeholder or panicking
    /// when the runtime does not know it. Host-backed classes are linked
    /// lazily so this has the same observable behavior before and after their
    /// first use.
    pub fn lookup_class(&mut self, name: &str, mem: &mut Mem) -> Option<Class> {
        if let Some(class) = self.get_class(name, /* is_metaclass: */ false, mem) {
            return Some(class);
        }
        Self::find_template(name)
            .map(|_| self.link_class_inner(name, /* is_metaclass: */ false, mem, false))
    }

    /// Legacy diagnostic. Preserve UIKit's existing class identity when available.
    pub fn register_diagnostic_uidocument(&mut self, mem: &mut Mem) -> Class {
        if let Some(class) = self.get_class("UIDocument", false, mem) {
            if !self.is_unimplemented_class(class) {
                return class;
            }

            // dyld may already have bound a class relocation to the
            // placeholder.
            // Upgrade that exact class/metaclass pair in place so both direct
            // relocations and later name lookups observe the intervention.
            let metaclass = Self::read_isa(class, mem);
            let superclass = self.get_known_class("NSObject", mem);
            let superclass_meta = self.link_class("NSObject", true, mem);
            let class_host_object = Box::new(ClassHostObject::from_template(
                &DIAGNOSTIC_UIDOCUMENT_TEMPLATE,
                false,
                superclass,
                self,
            ));
            let metaclass_host_object = Box::new(ClassHostObject::from_template(
                &DIAGNOSTIC_UIDOCUMENT_TEMPLATE,
                true,
                superclass_meta,
                self,
            ));
            self.replace_static_object_host(class, class_host_object);
            self.replace_static_object_host(metaclass, metaclass_host_object);
            return class;
        }

        let superclass = self.get_known_class("NSObject", mem);
        let superclass_meta = self.link_class("NSObject", true, mem);
        let class_host_object = Box::new(ClassHostObject::from_template(
            &DIAGNOSTIC_UIDOCUMENT_TEMPLATE,
            false,
            superclass,
            self,
        ));
        let metaclass_host_object = Box::new(ClassHostObject::from_template(
            &DIAGNOSTIC_UIDOCUMENT_TEMPLATE,
            true,
            superclass_meta,
            self,
        ));
        let isa = self.link_class("NSObject", true, mem);
        let metaclass = self.alloc_static_object(isa, metaclass_host_object, mem);
        let class = self.alloc_static_object(metaclass, class_host_object, mem);
        self.classes.insert("UIDocument".to_string(), class);
        class
    }

    fn link_class_inner(
        &mut self,
        name: &str,
        is_metaclass: bool,
        mem: &mut Mem,
        use_placeholder: bool,
    ) -> Class {
        // The class and metaclass must be created together and tracked
        // together, so even though this function only returns one pointer, it
        // must create both. The function must not care whether the metaclass
        // is requested first, or if the class is requested first.

        if let Some(class) = self.get_class(name, is_metaclass, mem) {
            return class;
        };

        let class_host_object: Box<dyn AnyHostObject>;
        let metaclass_host_object: Box<dyn AnyHostObject>;
        if let Some(template) = Self::find_template(name) {
            // We have a template (host implementation) for this class, use it.

            if let Some(superclass_name) = template.superclass {
                // Make sure we actually have a template for the superclass
                // before we try to link it, else we might get an unimplemented
                // class back and have weird problems down the line
                assert!(Self::find_template(superclass_name).is_some());
            }

            class_host_object = Box::new(ClassHostObject::from_template(
                template,
                /* is_metaclass: */ false,
                /* superclass: */
                template
                    .superclass
                    .map(|name| {
                        self.link_class(name, /* is_metaclass: */ false, mem)
                    })
                    .unwrap_or(nil),
                self,
            ));
            metaclass_host_object = Box::new(ClassHostObject::from_template(
                template,
                /* is_metaclass: */ true,
                /* superclass: */
                template
                    .superclass
                    .map(|name| {
                        self.link_class(name, /* is_metaclass: */ true, mem)
                    })
                    .unwrap_or(nil),
                self,
            ));
        } else {
            if !use_placeholder {
                panic!("Missing implementation for class {name}!");
            }

            // We don't have a real implementation for this class, use a
            // placeholder.

            class_host_object = Box::new(UnimplementedClass {
                name: name.to_string(),
                is_metaclass: false,
            });
            metaclass_host_object = Box::new(UnimplementedClass {
                name: name.to_string(),
                is_metaclass: true,
            });
        }

        // NSObject's metaclass is special: it is its own metaclass, and it's
        // the superclass of all other metaclasses.
        // (FIXME: this actually should apply to any class hiearchy root.)
        // This creates a chicken-and-egg problem so it has a special path.
        let metaclass = if name == "NSObject" {
            let metaclass = mem.alloc_and_write(objc_object { isa: nil });
            mem.write(metaclass, objc_object { isa: metaclass });
            self.register_static_object(metaclass, metaclass_host_object);
            metaclass
        } else {
            let isa = self.link_class("NSObject", /* is_metaclass: */ true, mem);
            self.alloc_static_object(isa, metaclass_host_object, mem)
        };

        let class = self.alloc_static_object(metaclass, class_host_object, mem);

        if name == "NSObject" {
            // NSObject's metaclass has its class as the superclass.
            self.borrow_mut::<ClassHostObject>(metaclass).superclass = class;
        }

        self.classes.insert(name.to_string(), class);

        if is_metaclass {
            metaclass
        } else {
            class
        }
    }

    /// For use by [crate::dyld]: register all the classes from the application
    /// binary.
    pub fn register_bin_classes(
        &mut self,
        bin: &MachO,
        mem: &mut Mem,
        allow_guest_openfeint: bool,
    ) {
        #[cfg(windows)]
        self.rope_cache.fill(None);
        let Some(list) = bin.get_section("__objc_classlist") else {
            return;
        };

        assert!(list.size % 4 == 0);
        let base: ConstPtr<Class> = Ptr::from_bits(list.addr);
        for i in 0..(list.size / 4) {
            let class = mem.read(base + i);
            let metaclass = Self::read_isa(class, mem);

            let name = if let Some(fakes) =
                substitute_classes(mem, class, metaclass, allow_guest_openfeint)
            {
                let (class_host_object, metaclass_host_object) = fakes;

                assert!(class_host_object.name == metaclass_host_object.name);
                let name = class_host_object.name.clone();

                self.register_static_object(class, class_host_object);
                self.register_static_object(metaclass, metaclass_host_object);
                name
            } else {
                let class_host_object = Box::new(ClassHostObject::from_bin(
                    class, /* is_metaclass: */ false, mem, self,
                ));
                let metaclass_host_object = Box::new(ClassHostObject::from_bin(
                    metaclass, /* is_metaclass: */ true, mem, self,
                ));

                assert!(class_host_object.name == metaclass_host_object.name);
                let name = class_host_object.name.clone();

                self.register_static_object(class, class_host_object);
                self.register_static_object(metaclass, metaclass_host_object);
                name
            };

            self.classes.insert(name.to_string(), class);
        }

        // Only replace a declared object-returning class method. Leave
        // original SDK initialization and unrelated offline services alone.
        if let (Some(&sdk), Some(&service), Some(selector)) = (
            self.classes.get("OpenFeint"),
            self.classes.get("OFOfflineService"),
            self.lookup_selector("getFormattedAppVersion"),
        ) {
            if self.is_fake_class(sdk) && !self.is_fake_class(service) {
                let meta = Self::read_isa(service, mem);
                let methods = &mut self.borrow_mut::<ClassHostObject>(meta).methods;
                if let Some(method) = methods.get_mut(&selector) {
                    if method.types == "@8@0:4" {
                        method.imp = IMP::Host(&LOCAL_VERSION);
                    }
                }
            }
        }

        let mut queue = VecDeque::<Class>::new();
        let mut found_ns_object = false;
        // Second pass to build an inverted inheritance graph
        let mut inverted_inheritance = HashMap::<Class, Vec<Class>>::new();
        for (name, class) in self.classes.iter() {
            log_dbg!("class name {}", name);
            if name == "NSObject" {
                assert!(!found_ns_object);
                found_ns_object = true;
            }
            let class_host_object = self
                .get_host_object(*class)
                .unwrap()
                .as_any()
                .downcast_ref();
            let Some(ClassHostObject { superclass, .. }) = class_host_object else {
                // Skip FakeClass or UnimplementedClass
                continue;
            };

            if *superclass != nil {
                inverted_inheritance
                    .entry(*superclass)
                    .and_modify(|v| v.push(*class))
                    .or_insert(vec![*class]);
            } else {
                assert!(!queue.contains(class));
                queue.push_back(*class);
            }
        }
        // At least NSObject should be found as a root object
        assert!(found_ns_object);

        // Third pass to ensure no superclass has "grown into" any of its
        // subclasses.
        // (https://alwaysprocessing.blog/2023/03/12/objc-ivar-abi)

        // BFS starting from root(s) for ivar reconciliation
        //
        // It is required to be traversed in this order,
        // as one overgrown class potentially implies
        // reconciliation for _all of subclasses_
        while !queue.is_empty() {
            let next = queue.pop_front().unwrap();
            let (need, mut diff) = self.need_ivar_reconciliation(next);
            if need {
                let ClassHostObject {
                    name, superclass, ..
                } = self.borrow(next);
                log_dbg!(
                    "Class {} need ivar reconciliation with superclass {}!",
                    name,
                    &self.borrow::<ClassHostObject>(*superclass).name
                );

                let ClassHostObject {
                    ref mut instance_start,
                    ref mut instance_size,
                    ref mut ivars,
                    ..
                } = self.borrow_mut(next);

                if !ivars.is_empty() {
                    let mut max_alignment: u32 = 1;
                    for ivar in ivars.values() {
                        if ivar.offset.is_null() {
                            // anonymous bitfield
                            continue;
                        }
                        max_alignment = max_alignment.max(ivar.alignment);
                    }

                    let align_mask = max_alignment - 1;
                    diff = (diff + align_mask) & !align_mask;

                    shift_ivar_offset_words(ivars, diff, mem);
                }

                *instance_start += diff;
                *instance_size += diff;
            }
            if let Some(subclasses) = inverted_inheritance.get(&next) {
                queue.extend(subclasses);
            }
        }
    }

    fn need_ivar_reconciliation(&mut self, class: Class) -> (bool, u32) {
        let class_host_object = self.get_host_object(class).unwrap().as_any().downcast_ref();
        let Some(ClassHostObject {
            name,
            superclass,
            instance_start,
            instance_size,
            ..
        }) = class_host_object
        else {
            // The class might be a FakeClass or UnimplementedClass
            // In those cases we move on as they don't have ivars
            return (false, 0);
        };
        log_dbg!(
            "Checking need_ivar_reconciliation for {}, start {}, size {}",
            name,
            instance_start,
            instance_size
        );

        if *superclass == nil {
            return (false, 0);
        }

        let superclass_host_object = self
            .get_host_object(*superclass)
            .unwrap()
            .as_any()
            .downcast_ref();
        let Some(ClassHostObject {
            instance_size: superclass_instance_size,
            ..
        }) = superclass_host_object
        else {
            // Superclass could also be a FakeClass or UnimplementedClass
            return (false, 0);
        };

        let need = instance_start < superclass_instance_size;
        let diff = if need {
            superclass_instance_size - instance_start
        } else {
            0
        };
        (need, diff)
    }

    /// Dumps all classes available to the emulator in JSON to stdout.
    ///
    /// The JSON has the following form:
    /// ```json
    /// {
    ///     "object": "classes",
    ///     "classes": [
    ///         {
    ///             "name": ((name of class)),
    ///             "super": ((name of superclass, if available)),
    ///             "class_type": (("normal" | "unimplemented" | "fake"))
    ///         },
    ///         ...
    ///     ]
    /// }
    /// ```
    pub fn dump_classes(&self, file: &mut std::fs::File) -> Result<(), std::io::Error> {
        use std::io::Write;
        writeln!(file, "{{\n    \"object\": \"classes\",\n    \"classes\": [")?;
        for (i, (_, o)) in self.classes.iter().enumerate() {
            // Why doesn't json allow trailing commas...
            let comma = if i == self.classes.len() - 1 { "" } else { "," };

            let host_obj = self.get_host_object(*o).unwrap();

            if let Some(ClassHostObject {
                name,
                superclass: sup,
                ..
            }) = host_obj.as_any().downcast_ref()
            {
                if *sup == nil {
                    writeln!(
                        file,
                        "        {{ \"name\": \"{name}\", \"class_type\": \"normal\" }}{comma}"
                    )?;
                } else {
                    writeln!(
                        file,
                        "        {{ \"name\": \"{}\", \"super\": \"{}\", \"class_type\": \"normal\" }}{}",
                        name, self.get_class_name(*sup), comma
                    )?;
                }
            } else if let Some(UnimplementedClass { name, .. }) = host_obj.as_any().downcast_ref() {
                writeln!(
                    file,
                    "        {{ \"name\": \"{name}\", \"class_type\": \"unimplemented\" }}{comma}"
                )?;
            } else if let Some(FakeClass { name, .. }) = host_obj.as_any().downcast_ref() {
                writeln!(
                    file,
                    "        {{ \"name\": \"{name}\", \"class_type\": \"fake\" }}{comma}"
                )?;
            } else {
                panic!("Unrecognized class type!");
            }
        }
        writeln!(file, "    ]\n}}")
    }

    /// For use by [crate::dyld]: register all the categories from the
    /// application binary.
    pub fn register_bin_categories(&mut self, bin: &MachO, mem: &mut Mem) {
        #[cfg(windows)]
        self.rope_cache.fill(None);
        let Some(list) = bin.get_section("__objc_catlist") else {
            return;
        };

        assert!(list.size % 4 == 0);
        let base: ConstPtr<ConstPtr<category_t>> = Ptr::from_bits(list.addr);
        for i in 0..(list.size / 4) {
            let cat_ptr = mem.read(base + i);
            let data = mem.read(cat_ptr);

            let name = mem.cstr_at_utf8(data.name).unwrap();
            let class = data.class;
            let metaclass = Self::read_isa(class, mem);

            if !data.property_list.is_null() {
                let properties = read_property_list(data.property_list, mem);
                if let Some(host) = self
                    .get_host_object(class)
                    .and_then(|host| host.as_any().downcast_ref::<ClassHostObject>())
                {
                    let mut combined = host.properties.clone();
                    combined.extend(properties);
                    self.borrow_mut::<ClassHostObject>(class).properties = combined;
                }
            }

            if !data.protocols.is_null() {
                let protocols = read_protocol_list(data.protocols, mem);
                if let Some(host) = self
                    .get_host_object(class)
                    .and_then(|host| host.as_any().downcast_ref::<ClassHostObject>())
                {
                    let mut combined = host.protocols.clone();
                    for protocol in protocols {
                        if !combined.contains(&protocol) {
                            combined.push(protocol);
                        }
                    }
                    self.borrow_mut::<ClassHostObject>(class).protocols = combined;
                }
            }

            for (class, methods) in [
                (class, data.instance_methods),
                (metaclass, data.class_methods),
            ] {
                if methods.is_null() {
                    continue;
                }

                let any = self.get_host_object(class).unwrap().as_any();
                if any.is::<FakeClass>() || any.is::<UnimplementedClass>() {
                    continue;
                }

                // Horrible workaround to avoid double-borrowing self:
                // temporarily replace the class object.
                let mut host_obj = std::mem::replace(
                    self.borrow_mut::<ClassHostObject>(class),
                    ClassHostObject {
                        name: Default::default(),
                        is_metaclass: Default::default(),
                        superclass: nil,
                        methods: Default::default(),
                        guest_method_signatures: Default::default(),
                        properties: Default::default(),
                        protocols: Default::default(),
                        instance_start: Default::default(),
                        instance_size: Default::default(),
                        ivars: Default::default(),
                        is_initialized: InitializationStatus::NotInitialized,
                        version: 0,
                    },
                );
                log_dbg!(
                    "Adding {} methods from guest app category \"{}\" {:?} to {} \"{}\" {:?}",
                    if host_obj.is_metaclass {
                        "class"
                    } else {
                        "instance"
                    },
                    name,
                    cat_ptr,
                    if host_obj.is_metaclass {
                        "metaclass"
                    } else {
                        "class"
                    },
                    host_obj.name,
                    class,
                );
                host_obj.add_methods_from_bin(methods, mem, self);
                *self.borrow_mut::<ClassHostObject>(class) = host_obj;
            }
        }
    }

    pub fn class_is_subclass_of(&self, class: Class, superclass: Class) -> bool {
        if class == superclass {
            return true;
        }

        let mut class = class;
        loop {
            let &ClassHostObject {
                superclass: next, ..
            } = self.borrow(class);
            if next == nil {
                return false;
            } else if next == superclass {
                return true;
            } else {
                class = next;
            }
        }
    }

    pub fn class_conforms_to_protocol(
        &self,
        class: Class,
        protocol: ConstVoidPtr,
        mem: &Mem,
    ) -> bool {
        if class == nil || protocol.is_null() {
            return false;
        }
        let mut class = class;
        loop {
            let ClassHostObject {
                superclass,
                protocols,
                ..
            } = self.borrow(class);
            for &adopted in protocols {
                if protocol_conforms_recursive(adopted, protocol, mem, &mut HashSet::new()) {
                    return true;
                }
            }
            if *superclass == nil {
                return false;
            }
            class = *superclass;
        }
    }

    pub fn get_class_name(&self, class: Class) -> &str {
        self.try_get_class_name(class)
            .expect("Could not get class name!")
    }

    pub fn get_superclass(&self, class: Class) -> Class {
        let &ClassHostObject { superclass, .. } = self.borrow(class);
        superclass
    }

    pub fn try_get_class_name(&self, class: Class) -> Option<&str> {
        let host_object = self.get_host_object(class)?;
        if let Some(ClassHostObject { name, .. }) = host_object.as_any().downcast_ref() {
            Some(name)
        } else if let Some(UnimplementedClass { name, .. }) = host_object.as_any().downcast_ref() {
            Some(name)
        } else if let Some(FakeClass { name, .. }) = host_object.as_any().downcast_ref() {
            Some(name)
        } else {
            None
        }
    }

    pub fn is_unimplemented_class(&self, class: Class) -> bool {
        if class == nil {
            return false;
        }
        let host_object = self.get_host_object(class).unwrap();
        matches!(
            host_object.as_any().downcast_ref(),
            Some(UnimplementedClass { .. })
        )
    }

    pub fn is_fake_class(&self, class: Class) -> bool {
        if class == nil {
            return false;
        }
        let host_object = self.get_host_object(class).unwrap();
        matches!(host_object.as_any().downcast_ref(), Some(FakeClass { .. }))
    }

    #[allow(unused)]
    pub fn get_non_metaclass(&mut self, mem: &mut Mem, class: Class) -> Class {
        let ClassHostObject {
            name, is_metaclass, ..
        } = self.borrow(class);
        if !is_metaclass {
            return class;
        }
        if let Some(nonmeta) = self.metaclass_classes.get(&class) {
            return *nonmeta;
        }
        let nonmeta = self.get_known_class(&name.clone(), mem);
        self.metaclass_classes.insert(class, nonmeta);
        nonmeta
    }

    pub fn get_class_method(&self, class: Class, selector: SEL) -> &Method {
        let mut class = class;
        loop {
            let host_object = self.get_host_object(class).unwrap();
            if let Some(ClassHostObject {
                superclass,
                methods,
                ..
            }) = host_object.as_any().downcast_ref()
            {
                if let Some(method) = methods.get(&selector) {
                    return method;
                } else if *superclass == nil {
                    panic!();
                } else {
                    class = *superclass;
                }
            } else {
                panic!();
            }
        }
    }
}

fn shift_ivar_offset_words(ivars: &HashMap<String, IVar>, diff: GuestUSize, mem: &mut Mem) {
    for ivar in ivars.values() {
        if ivar.offset.is_null() {
            // anonymous bitfield
            continue;
        }
        // The non-fragile ABI publishes a stable pointer to a numeric offset
        // word. Reconciliation changes the word, never the pointer itself.
        let old_offset = mem.read(ivar.offset);
        mem.write(ivar.offset.cast_mut(), old_offset + diff);
    }
}

#[cfg(test)]
mod dev_244_tests {
    use super::*;

    #[test]
    fn openfeint_offline_version_uses_local_bundle_components() {
        assert_eq!(offline_version("1.6.1"), "0001.06.01");
        assert_eq!(offline_version("13"), "0013.00.00");
        assert_eq!(offline_version("2.101b.5.9"), "0002.101.05");
        assert_eq!(offline_version(""), "0000.00.00");
    }

    #[test]
    fn openfeint_substitution_can_be_bypassed_without_affecting_other_sdk_fakes() {
        assert!(should_substitute_class("OpenFeint", false));
        assert!(should_substitute_class("OpenFeintGameCenter", false));
        assert!(!should_substitute_class("OpenFeint", true));
        assert!(!should_substitute_class("OpenFeintGameCenter", true));

        assert!(should_substitute_class("AdMobView", true));
        assert!(should_substitute_class("FBSession", true));
        assert!(should_substitute_class("TapjoyConnect", true));
        assert!(!should_substitute_class("OFAchievementService", false));
        assert!(!should_substitute_class("OFSettings", true));
    }

    #[test]
    fn nonfragile_ivar_reconciliation_changes_the_offset_word_not_its_address() {
        let mut mem = Mem::new();
        // Address zero is the runtime's anonymous-bitfield sentinel.
        let _padding = mem.alloc(4);
        let offset = mem.alloc_and_write(20u32);
        let stable_address = offset.to_bits();
        let mut ivars = HashMap::new();
        ivars.insert(
            "value".to_owned(),
            IVar {
                type_: "i".to_owned(),
                offset: offset.cast_const(),
                alignment: 4,
                handle: Ptr::null(),
            },
        );

        shift_ivar_offset_words(&ivars, 12, &mut mem);

        assert_eq!(ivars["value"].offset.to_bits(), stable_address);
        assert_eq!(mem.read(offset.cast_const()), 32);
    }

    #[test]
    fn dev_245_class_get_instance_variable_searches_superclasses_and_handles_null() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let root = env.objc.get_known_class("NSObject", &mut env.mem);
        let child = env.objc.get_known_class("NSString", &mut env.mem);
        assert_eq!(env.objc.borrow::<ClassHostObject>(child).superclass, root);
        let raw_handle = env.mem.alloc_and_write(0_u32);
        let handle = raw_handle.cast_const().cast();
        env.objc.borrow_mut::<ClassHostObject>(root).ivars.insert(
            "_dev245Inherited".to_owned(),
            IVar {
                type_: "@".to_owned(),
                offset: Ptr::null(),
                alignment: 4,
                handle,
            },
        );
        let name = env.mem.alloc_and_write_cstr(b"_dev245Inherited");
        let missing = env.mem.alloc_and_write_cstr(b"_dev245Missing");
        assert_eq!(
            class_getInstanceVariable(&mut env, child, name.cast_const()),
            handle.cast()
        );
        assert!(class_getInstanceVariable(&mut env, child, missing.cast_const()).is_null());
        assert!(class_getInstanceVariable(&mut env, nil, name.cast_const()).is_null());
        assert!(class_getInstanceVariable(&mut env, child, Ptr::null()).is_null());
        env.objc
            .borrow_mut::<ClassHostObject>(root)
            .ivars
            .remove("_dev245Inherited");
        env.mem.free(missing.cast());
        env.mem.free(name.cast());
        env.mem.free(raw_handle.cast());
    }

    #[test]
    fn uidocument_diagnostic_preserves_the_existing_empty_uikit_class() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let original = env.objc.lookup_class("UIDocument", &mut env.mem).unwrap();
        let class = env.objc.register_diagnostic_uidocument(&mut env.mem);
        assert_eq!(class, original);
        assert_eq!(
            env.objc.lookup_class("UIDocument", &mut env.mem),
            Some(class)
        );
        let expected_superclass = env.objc.get_known_class("NSObject", &mut env.mem);
        let host = env.objc.borrow::<ClassHostObject>(class);
        assert_eq!(host.name, "UIDocument");
        assert_eq!(host.superclass, expected_superclass);
        assert!(host.methods.is_empty());
    }

    #[test]
    fn swordigo_uidocument_intervention_upgrades_an_existing_placeholder_in_place() {
        let mut env = Environment::new_fake_for_test_with_thread();
        // UIKit now exports UIDocument. Model an already bound legacy pair explicitly.
        let root = env.objc.link_class("NSObject", true, &mut env.mem);
        let missing = |is_metaclass| Box::new(UnimplementedClass {
            name: "UIDocument".into(),
            is_metaclass,
        });
        let metaclass = env.objc.alloc_static_object(root, missing(true), &mut env.mem);
        let placeholder = env.objc.alloc_static_object(metaclass, missing(false), &mut env.mem);
        env.objc.classes.insert("UIDocument".into(), placeholder);
        assert!(env.objc.is_unimplemented_class(placeholder));
        assert!(env.objc.is_unimplemented_class(metaclass));

        let upgraded = env.objc.register_diagnostic_uidocument(&mut env.mem);
        assert_eq!(upgraded, placeholder);
        assert!(!env.objc.is_unimplemented_class(upgraded));
        assert!(!env.objc.is_unimplemented_class(metaclass));
        let superclass = env.objc.borrow::<ClassHostObject>(upgraded).superclass;
        let expected_superclass = env.objc.get_known_class("NSObject", &mut env.mem);
        assert_eq!(superclass, expected_superclass);
    }
}

// Dynamic guest subclasses are invisible to lookup until registration.
// Support ordinary subclasses only; root classes and extra class storage
// require a different allocation layout.
pub(super) fn objc_allocateClassPair(env: &mut Environment, parent: Class, name: ConstPtr<u8>, extra: GuestUSize) -> Class {
    if parent == nil || name.is_null() || extra != 0 || env.objc.pending_classes.contains_key(&parent) {
        return nil;
    }
    let Ok(name) = env.mem.cstr_at_utf8(name) else { return nil; };
    let name = name.to_owned();
    if name.is_empty() || env.objc.classes.contains_key(&name)
        || env.objc.pending_classes.values().any(|n| n == &name) {
        return nil;
    }
    let base = env.objc.borrow::<ClassHostObject>(parent);
    if base.is_metaclass { return nil; }
    let size = base.instance_size;
    let meta_parent = ObjC::read_isa(parent, &env.mem);
    let root_meta = ObjC::read_isa(meta_parent, &env.mem);
    let blank = ClassTemplate { name: "", superclass: None, class_methods: &[], instance_methods: &[] };
    let mut meta = ClassHostObject::from_template(&blank, true, meta_parent, &env.objc);
    meta.name = name.clone();
    let meta = env.objc.alloc_static_object(root_meta, Box::new(meta), &mut env.mem);
    let mut host = ClassHostObject::from_template(&blank, false, parent, &env.objc);
    host.name = name.clone();
    host.instance_start = size;
    host.instance_size = size;
    let class = env.objc.alloc_static_object(meta, Box::new(host), &mut env.mem);
    env.objc.pending_classes.insert(class, name);
    class
}

pub(super) fn objc_registerClassPair(env: &mut Environment, class: Class) {
    if let Some(name) = env.objc.pending_classes.remove(&class) {
        env.objc.classes.entry(name).or_insert(class);
    }
}

pub(super) fn class_addIvar(
    env: &mut Environment, class: Class, name: ConstPtr<u8>, size: GuestUSize, alignment: u8, types: ConstPtr<u8>,
) -> bool {
    if !env.objc.pending_classes.contains_key(&class) || size == 0 || name.is_null()
        || types.is_null() || !class_getInstanceVariable(env, class, name).is_null() {
        return false;
    }
    let Some(align) = 1u32.checked_shl(alignment.into()) else { return false; };
    let name = env.mem.cstr_at_utf8(name).unwrap().to_owned();
    let types = env.mem.cstr_at_utf8(types).unwrap().to_owned();
    let host = env.objc.borrow_mut::<ClassHostObject>(class);
    let Some(offset) = host.instance_size.checked_next_multiple_of(align) else { return false; };
    let Some(end) = offset.checked_add(size) else { return false; };
    let ivar = IVar::dynamic(&mut env.mem, &name, types, offset, alignment.into(), size);
    host.ivars.insert(name, ivar);
    host.instance_size = end;
    true
}

#[test]
fn root_without_initialize_needs_no_dispatch() {
    let env = &mut Environment::new_fake_for_test_with_thread();
    let blank = ClassTemplate { name: "PlainRoot", superclass: None, class_methods: &[], instance_methods: &[] };
    let meta = ClassHostObject::from_template(&blank, true, nil, &env.objc);
    let meta = env.objc.alloc_static_object(nil, Box::new(meta), &mut env.mem);
    let root = ClassHostObject::from_template(&blank, false, nil, &env.objc);
    let root = env.objc.alloc_static_object(meta, Box::new(root), &mut env.mem);
    super::messages::maybe_initialize_class(env, root);
    assert!(env.objc.borrow::<ClassHostObject>(root).is_initialized == InitializationStatus::Initialized);
    assert!(!env.objc.initializer_threads.contains_key(&root));
}

#[test]
fn dynamic_class_pair_registration_and_fields() {
    let env = &mut Environment::new_fake_for_test_with_thread();
    let parent = env.objc.get_known_class("NSObject", &mut env.mem);
    let name = env.mem.alloc_and_write_cstr(b"DynamicRecord").cast_const();
    let key = env.mem.alloc_and_write_cstr(b"score").cast_const();
    let ty = env.mem.alloc_and_write_cstr(b"i").cast_const();
    let cls = objc_allocateClassPair(env, parent, name, 0);
    assert_ne!(cls, nil);
    assert!(!env.objc.classes.contains_key("DynamicRecord"));
    assert_eq!(objc_allocateClassPair(env, parent, name, 0), nil);
    assert!(class_addIvar(env, cls, key, 4, 3, ty));
    assert!(!class_addIvar(env, cls, key, 4, 3, ty));
    assert_eq!(class_getInstanceSize(env, cls), 12);
    objc_registerClassPair(env, cls);
    assert_eq!(objc_getClass(env, name), cls);
    assert!(!class_addIvar(env, cls, name, 4, 2, ty));
    let name2 = env.mem.alloc_and_write_cstr(b"DerivedRecord").cast_const();
    let child = objc_allocateClassPair(env, cls, name2, 0);
    assert!(!class_addIvar(env, child, key, 4, 2, ty));
    assert_eq!(class_getInstanceVariable(env, cls, key), class_getInstanceVariable(env, child, key));
}

pub(super) fn objc_getClass(env: &mut Environment, name: ConstPtr<u8>) -> id {
    if name.is_null() { return nil; }
    let Ok(name) = env.mem.cstr_at_utf8(name) else { return nil };
    let name = name.to_owned();
    env.objc.lookup_class(&name, &mut env.mem).unwrap_or(nil)
}

// There is no separate missing-class handler in the guest runtime.
#[allow(non_snake_case)]
pub(super) fn objc_lookUpClass(env: &mut Environment, name: ConstPtr<u8>) -> id {
    objc_getClass(env, name)
}

pub(super) fn objc_getMetaClass(env: &mut Environment, name: ConstPtr<u8>) -> Class {
    if name.is_null() {
        return nil;
    }
    let name = env.mem.cstr_at_utf8(name).unwrap().to_owned();
    let Some(class) = env.objc.lookup_class(&name, &mut env.mem) else {
        return nil;
    };
    ObjC::read_isa(class, &env.mem)
}

pub(super) fn class_getSuperclass(env: &mut Environment, cls: Class) -> Class {
    if cls == nil {
        nil
    } else {
        env.objc.borrow::<ClassHostObject>(cls).superclass
    }
}

pub(super) fn class_isMetaClass(env: &mut Environment, cls: Class) -> bool {
    if cls == nil {
        return false;
    }
    let host_object = env
        .objc
        .get_host_object(cls)
        .expect("class_isMetaClass called with an invalid Class");
    if let Some(class) = host_object.as_any().downcast_ref::<ClassHostObject>() {
        class.is_metaclass
    } else if let Some(class) = host_object.as_any().downcast_ref::<FakeClass>() {
        class.is_metaclass
    } else if let Some(class) = host_object.as_any().downcast_ref::<UnimplementedClass>() {
        class.is_metaclass
    } else {
        panic!("class_isMetaClass called with a non-Class object")
    }
}

pub(super) fn class_getInstanceSize(env: &mut Environment, cls: Class) -> GuestUSize {
    if cls == nil {
        return 0;
    }
    let size = env.objc.borrow::<ClassHostObject>(cls).instance_size;
    if env.options.direct_instances && size >= 4 {
        let classes = env.mem.measured_classes.entry(size).or_default();
        if !classes.contains(&cls.to_bits()) {
            classes.push(cls.to_bits());
        }
    }
    size
}

pub(super) fn class_getInstanceVariable(
    env: &mut Environment,
    mut cls: Class,
    name: ConstPtr<u8>,
) -> ConstVoidPtr {
    if cls == nil || name.is_null() {
        return ConstVoidPtr::null();
    }
    let name = env.mem.cstr_at_utf8(name).unwrap();
    while cls != nil {
        let class = env.objc.borrow::<ClassHostObject>(cls);
        if let Some(ivar) = class.ivars.get(name) {
            return ivar.handle.cast();
        }
        cls = class.superclass;
    }
    ConstVoidPtr::null()
}

pub(crate) fn class_getVersion(env: &mut Environment, cls: Class) -> i32 {
    if cls == nil {
        0
    } else {
        env.objc.borrow::<ClassHostObject>(cls).version
    }
}

pub(crate) fn class_setVersion(env: &mut Environment, cls: Class, version: i32) {
    if cls != nil {
        env.objc.borrow_mut::<ClassHostObject>(cls).version = version;
    }
}

pub(super) fn class_conformsToProtocol(
    env: &mut Environment,
    cls: Class,
    protocol: ConstVoidPtr,
) -> bool {
    env.objc.class_conforms_to_protocol(cls, protocol, &env.mem)
}

pub(super) fn protocol_conformsToProtocol(
    env: &mut Environment,
    protocol: ConstVoidPtr,
    other: ConstVoidPtr,
) -> bool {
    protocol_conforms_recursive(protocol, other, &env.mem, &mut HashSet::new())
}

pub(super) fn class_getProperty(
    env: &mut Environment,
    cls: Class,
    name: ConstPtr<u8>,
) -> objc_property_t {
    if cls == nil {
        return Ptr::null();
    }
    let c_name = env.mem.cstr_at_utf8(name).unwrap();
    let mut current = cls;
    while current != nil {
        let host = env.objc.borrow::<ClassHostObject>(current);
        for &property in &host.properties {
            let data: objc_property = env.mem.read(property);
            if env.mem.cstr_at_utf8(data.name).unwrap() == c_name {
                return property;
            }
        }
        current = host.superclass;
    }
    Ptr::null()
}

pub(super) fn class_copyPropertyList(
    env: &mut Environment,
    cls: Class,
    out_count: MutPtr<u32>,
) -> MutPtr<objc_property_t> {
    let properties = if cls == nil {
        Vec::new()
    } else {
        env.objc.borrow::<ClassHostObject>(cls).properties.clone()
    };
    if !out_count.is_null() {
        env.mem.write(out_count, properties.len() as u32);
    }
    if properties.is_empty() {
        return Ptr::null();
    }
    let list = env
        .mem
        .alloc(properties.len() as u32 * guest_size_of::<objc_property_t>())
        .cast::<objc_property_t>();
    for (index, property) in properties.into_iter().enumerate() {
        env.mem.write(list + index as u32, property);
    }
    list
}

pub(super) fn property_getName(env: &mut Environment, property: objc_property_t) -> ConstPtr<u8> {
    if property.is_null() {
        Ptr::null()
    } else {
        env.mem.read(property).name
    }
}

pub(super) fn property_getAttributes(
    env: &mut Environment,
    property: objc_property_t,
) -> ConstPtr<u8> {
    if property.is_null() {
        Ptr::null()
    } else {
        env.mem.read(property).attributes
    }
}

pub(super) fn class_replaceMethod(
    env: &mut Environment,
    cls: Class,
    name: SEL,
    imp: IMP,
    types: ConstPtr<u8>,
) -> IMP {
    // objc4-532.2 class_replaceMethod calls addMethod with types ?: "".
    // Only a local implementation is replaced. An inherited one is shadowed.
    if cls == nil {
        return IMP::guest_null();
    }
    if env.objc.borrow::<ClassHostObject>(cls).methods.contains_key(&name) {
        let IMP::Guest(new_imp) = imp else { unreachable!() };
        let handle = class_getInstanceMethod(env, cls, name);
        return IMP::Guest(method_setImplementation(env, handle, new_imp));
    }
    if types.is_null() {
        let empty = env.mem.alloc_and_write_cstr(b"");
        let added = class_addMethod(env, cls, name, imp, empty.cast_const());
        env.mem.free(empty.cast());
        assert!(added);
    } else {
        assert!(class_addMethod(env, cls, name, imp, types));
    }
    IMP::guest_null()
}

pub(super) fn class_addMethod(
    env: &mut Environment,
    cls: Class,
    name: SEL,
    imp: IMP,
    types: ConstPtr<u8>,
) -> bool {
    if cls == nil {
        return false;
    }

    let types_string = if types.is_null() {
        String::new()
    } else {
        env.mem.cstr_at_utf8(types).unwrap().to_owned()
    };
    let types_copy = if types.is_null() {
        Ptr::null()
    } else {
        strdup(env, types).cast_const()
    };

    let &mut ClassHostObject {
        ref mut methods,
        ref mut guest_method_signatures,
        ..
    } = env.objc.borrow_mut(cls);
    let Entry::Vacant(entry) = methods.entry(name) else {
        if !types_copy.is_null() {
            env.mem.free(types_copy.cast().cast_mut());
        }
        return false;
    };

    entry.insert(Method {
        types: types_string,
        imp,
    });
    guest_method_signatures.insert(name, types_copy);
    #[cfg(windows)]
    env.objc.rope_cache.fill(None);
    true
}

pub(super) fn class_getInstanceMethod(
    env: &mut Environment,
    cls: Class,
    name: SEL,
) -> MutPtr<method_t> {
    let requested_class = cls;
    let mut class = cls;
    let (imp, types, host_types) = loop {
        if class == nil {
            let selector = name.as_str(&env.mem).to_owned();
            env.diagnostic_runtime_method_miss(requested_class, &selector);
            return Ptr::null();
        }
        let host_object: &ClassHostObject = env.objc.borrow(class);
        match host_object.methods.get(&name) {
            Some(Method {
                imp: IMP::Guest(imp),
                ..
            }) => {
                let types = host_object.guest_method_signatures.get(&name);
                break (Some(*imp), types.copied().unwrap_or(Ptr::null()), None);
            }
            // Host methods can't be called directly by the app, but sending the
            // message has the same ABI and reaches them.
            Some(Method {
                types,
                imp: IMP::Host(_),
            }) => break (None, Ptr::null(), Some(types.clone())),
            None => class = host_object.superclass,
        }
    };
    let types = if let Some(host_types) = host_types {
        if let Some(&types) = env.objc.method_type_cstrings.get(&(class, name)) {
            types
        } else {
            let types = env
                .mem
                .alloc_and_write_cstr(host_types.as_bytes())
                .cast_const();
            env.objc.method_type_cstrings.insert((class, name), types);
            types
        }
    } else {
        types
    };
    let imp = match imp {
        Some(imp) => imp,
        // Expose a direct trampoline to the current host implementation. This
        // matters when an app saves the old IMP before swizzling the method:
        // an objc_msgSend trampoline would look the method up again and recurse
        // into the replacement instead of calling the original implementation.
        None => ObjC::class_get_method_guest_function(env, class, name),
    };
    let method = method_t {
        name: name.as_ptr(),
        types,
        imp,
    };
    // Same method, same pointer, but with the current implementation.
    if let Some(&ptr) = env.objc.method_handles.get(&(class, name)) {
        env.mem.write(ptr, method);
        return ptr;
    }
    let ptr = env.mem.alloc_and_write(method);
    env.objc.method_handles.insert((class, name), ptr);
    ptr
}

/// Returns the class method named by `name`, searching superclass metaclasses
/// just as the Objective-C runtime does. Class methods are ordinary instance
/// methods on the receiver's metaclass, so the existing canonical Method
/// handle machinery applies unchanged.
pub(super) fn class_getClassMethod(
    env: &mut Environment,
    cls: Class,
    name: SEL,
) -> MutPtr<method_t> {
    if cls == nil {
        return Ptr::null();
    }
    let metaclass = ObjC::read_isa(cls, &env.mem);
    class_getInstanceMethod(env, metaclass, name)
}

pub(super) fn method_getImplementation(
    env: &mut Environment,
    method: ConstPtr<method_t>,
) -> GuestIMP {
    if method.is_null() {
        return GuestIMP::from_addr_with_thumb_bit(0);
    }
    env.mem.read(method).imp
}

/// Replaces the implementation represented by a runtime `Method` handle and
/// returns the previous implementation. `class_getInstanceMethod` canonicalizes
/// handles, so updating both the handle and the owning class keeps subsequent
/// message dispatch and runtime inspection consistent.
pub(super) fn method_setImplementation(
    env: &mut Environment,
    method: MutPtr<method_t>,
    new_imp: GuestIMP,
) -> GuestIMP {
        #[cfg(windows)]
        env.objc.rope_cache.fill(None);
    if method.is_null() {
        return GuestIMP::from_addr_with_thumb_bit(0);
    }

    let owner = env
        .objc
        .method_handles
        .iter()
        .find_map(|(&(class, name), &handle)| (handle == method).then_some((class, name)))
        .unwrap_or_else(|| {
            panic!(
                "method_setImplementation called with unknown Method {:?}",
                method
            )
        });

    let old_imp = env.mem.read(method).imp;
    let (class, name) = owner;
    let class_host = env.objc.borrow_mut::<ClassHostObject>(class);
    let runtime_method = class_host
        .methods
        .get_mut(&name)
        .expect("canonical Method owner no longer has the method");
    runtime_method.imp = IMP::Guest(new_imp);

    // Future methodForSelector-style queries must see the replacement. A
    // previously returned trampoline remains valid and continues to represent
    // the old implementation, as Objective-C's IMP contract requires.
    env.objc.cached_guest_functions.remove(&(class, name));

    let mut handle = env.mem.read(method);
    handle.imp = new_imp;
    env.mem.write(method, handle);
    old_imp
}

/// Exchanges the implementations represented by two runtime `Method`
/// handles. Both handles remain canonical for their original class and
/// selector; only their implementations change, just as with two calls to
/// `method_setImplementation`.
pub(super) fn method_exchangeImplementations(
    env: &mut Environment,
    first: MutPtr<method_t>,
    second: MutPtr<method_t>,
) {
    assert!(
        !first.is_null(),
        "method_exchangeImplementations first Method is NULL"
    );
    assert!(
        !second.is_null(),
        "method_exchangeImplementations second Method is NULL"
    );
    if first == second {
        return;
    }

    let first_imp = method_getImplementation(env, first.cast_const());
    let second_imp = method_getImplementation(env, second.cast_const());
    method_setImplementation(env, first, second_imp);
    method_setImplementation(env, second, first_imp);
}

#[allow(non_snake_case)]
pub(super) fn method_getTypeEncoding(
    env: &mut Environment,
    method: ConstPtr<method_t>,
) -> ConstPtr<u8> {
    if method.is_null() {
        return Ptr::null();
    }
    env.mem.read(method).types
}

pub(super) fn class_getMethodImplementation(env: &mut Environment, cls: Class, name: SEL) -> IMP {
    if cls == nil {
        return IMP::guest_null();
    }
    let mut class = cls;
    loop {
        let &ClassHostObject {
            superclass: next,
            ref methods,
            ..
        } = env.objc.borrow(class);
        if methods.contains_key(&name) {
            let method = methods.get(&name).unwrap();
            assert!(matches!(method.imp, IMP::Guest(_))); // TODO
            return method.imp.clone();
        } else if next == nil {
            // TODO: currently this returns NULL for unimplemented host methods
            return IMP::guest_null();
        }
        class = next;
    }
}

#[test]
fn phase23_class_prefix_collisions() {
    assert!(should_substitute_class("FLStat", false));
    assert!(!should_substitute_class("FLStatisticsScene", false));
    assert!(!should_substitute_class("FLStatisticsSpriteBridge", true));
    assert!(should_substitute_class("FlurryAnalytics", false));
}

#[test]
fn phase26c_direct_instance_requires_class_allocation_and_clean_payload() {
    let env = &mut crate::Environment::new_fake_for_test_with_thread();
    let cls = env.objc.get_known_class("UIResponder", &mut env.mem);
    let meta = ObjC::read_isa(cls, &env.mem);
    let alloc = env.objc.register_host_selector("allocWithZone:".into(), &mut env.mem);
    let dealloc = env.objc.register_host_selector("dealloc".into(), &mut env.mem);
    env.objc.borrow_mut::<ClassHostObject>(cls).instance_size = 8;
    let obj: id = env.mem.calloc(8).cast();
    env.mem.write(obj.cast::<Class>(), cls);
    assert!(env.options.direct_instances);
    env.options.direct_instances = false;
    env.mem.direct_blocks.insert(obj.to_bits(), 8);
    assert_eq!(class_getInstanceSize(env, cls), 8);
    assert!(env.mem.measured_classes.is_empty());
    env.options.direct_instances = true;
    assert_eq!(class_getInstanceSize(env, cls), 8);
    assert!(!env.objc.register_direct_instance(obj, cls, &mut env.mem));
    env.objc.borrow_mut::<ClassHostObject>(meta).guest_method_signatures.insert(alloc, Ptr::null());
    env.objc.borrow_mut::<ClassHostObject>(cls).guest_method_signatures.insert(dealloc, Ptr::null());
    env.mem.write(obj.cast::<u32>() + 1, 17u32);
    assert!(!env.objc.register_direct_instance(obj, cls, &mut env.mem));
    env.mem.write(obj.cast::<u32>() + 1, 0u32);
    assert!(!env.objc.register_direct_instance(obj, meta, &mut env.mem));
    assert!(env.objc.register_direct_instance(obj, cls, &mut env.mem));
    assert!(!env.objc.register_direct_instance(obj, cls, &mut env.mem));
    assert_eq!(env.objc.get_refcount(obj).get(), 1);
    crate::objc::release(env, obj);
    assert!(env.objc.get_host_object(obj).is_none());
    let spare = env.mem.calloc(8);
    env.mem.direct_blocks.insert(spare.to_bits(), 8);
    env.mem.free(spare);
    assert!(!env.mem.direct_blocks.contains_key(&spare.to_bits()));
}

#[test]
fn phase28_replace_empty_signature_and_inherited_method() {
    let env = &mut crate::Environment::new_fake_for_test_with_thread();
    let parent = env.objc.get_known_class("NSObject", &mut env.mem);
    let child = env.objc.get_known_class("UIResponder", &mut env.mem);
    let sel = env.objc.register_host_selector("phase28Count".into(), &mut env.mem);
    let implementation = |addr| IMP::Guest(GuestIMP::from_addr_with_thumb_bit(addr));
    let addr = |imp| match imp {
        IMP::Guest(f) => f.addr_with_thumb_bit(),
        _ => unreachable!(),
    };
    let types = env.mem.alloc_and_write_cstr(b"I8@0:4").cast_const();
    assert_eq!(addr(class_replaceMethod(env, nil, sel, implementation(1), Ptr::null())), 0);
    assert_eq!(addr(class_replaceMethod(env, parent, sel, implementation(0x1001), types)), 0);
    let root = class_getInstanceMethod(env, parent, sel);
    assert_eq!(addr(class_replaceMethod(env, child, sel, implementation(0x2001), Ptr::null())), 0);
    let local = class_getInstanceMethod(env, child, sel);
    assert_ne!(root, local);
    assert_eq!(addr(class_replaceMethod(env, child, sel, implementation(0x3000), types)), 0x2001);
    assert_eq!(env.mem.read(local).imp.addr_with_thumb_bit(), 0x3000);
    assert_eq!(env.mem.cstr_at_utf8(env.mem.read(local).types).unwrap(), "");
    assert_eq!(addr(class_replaceMethod(env, parent, sel, implementation(0x4000), Ptr::null())), 0x1001);
    assert_eq!(env.mem.cstr_at_utf8(env.mem.read(root).types).unwrap(), "I8@0:4");
}
