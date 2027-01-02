/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! Objective-C runtime.
//!
//! Apple's [Programming with Objective-C](https://developer.apple.com/library/archive/documentation/Cocoa/Conceptual/ProgrammingWithObjectiveC/Introduction/Introduction.html)
//! is a useful introduction to the language from a user's perspective.
//! There are further resources in the child modules of this module, but they
//! are more implementation-specific.
//!
//! The strategy for this emulator will be to provide our own implementations of
//! an Objective-C runtime and libraries for it (Foundation etc). These
//! implementations will be "host code": Rust code forming part of the emulator,
//! not emulated code. The runtime will need to be able to handle classes that
//! originate from the guest app, classes defined by the host, and sometimes
//! classes that are both (considering Objective-C's support for inheritance,
//! categories and dynamic class editing).

use crate::abi::GuestFunction;
use crate::dyld::{export_c_func, ConstantExports, FunctionExports, HostConstant, HostDylib};
use crate::objc::messages::{maybe_initialize_class, ThreadInitializer};
use crate::MutexId;
use std::collections::HashMap;

mod classes;
mod messages;
mod methods;
mod objects;
mod properties;
mod selectors;
mod synchronization;

pub(crate) use classes::{class_getVersion, class_setVersion};
pub use classes::{objc_classes, Class, ClassExports, ClassTemplate};
pub use messages::{
    autorelease, msg, msg_class, msg_send, msg_send_no_initialize, msg_send_no_type_checking,
    msg_send_super2, msg_super, objc_super, release, retain,
};
pub use methods::{HostIMP, IMP};
pub use objects::{
    id, impl_HostObject_with_superclass, nil, AnyHostObject, HostObject, TrivialHostObject,
};
pub use properties::todo_objc_setter;
pub use selectors::{selector, SEL};

use crate::mem::{ConstPtr, ConstVoidPtr, GuestUSize, MutPtr, Ptr};
use crate::Environment;
use classes::{
    objc_allocateClassPair, objc_registerClassPair, class_addIvar,
    class_addMethod, class_conformsToProtocol, class_copyPropertyList, class_getClassMethod,
    class_getInstanceMethod, class_getInstanceSize, class_getInstanceVariable,
    class_getMethodImplementation, class_getProperty, class_getSuperclass, class_isMetaClass,
    class_replaceMethod, method_exchangeImplementations, method_getImplementation,
    method_getTypeEncoding, method_setImplementation, objc_getClass, objc_getMetaClass, objc_lookUpClass,
    property_getAttributes, property_getName, protocol_conformsToProtocol, ClassHostObject,
    FakeClass, UnimplementedClass,
};
pub(crate) use messages::objc_msgSend;
#[cfg(windows)]
pub(crate) use messages::body_accessor;
use messages::{
    objc_msgSendSuper2, objc_msgSendSuper2_stret, objc_msgSend_stret, MsgSendSignature,
    MsgSendSuperSignature,
};
use methods::{method_list_t, method_t};
use objects::{objc_object, object_getClass, object_setClass, HostObjectEntry};
use properties::{
    ivar_getOffset, ivar_getTypeEncoding, ivar_list_t, objc_copyStruct, objc_getProperty,
    objc_setProperty, object_getInstanceVariable, object_getIvar, object_setInstanceVariable, object_setIvar,
};
use selectors::{sel_getUid, sel_registerName};
use synchronization::{objc_sync_enter, objc_sync_exit};

/// Typedef for `NSZone *`. This is a [fossil type] found in the signature of
/// `allocWithZone:` and similar methods. Its value is always ignored.
///
/// [fossil type]: https://en.wiktionary.org/wiki/fossil_word
pub type NSZonePtr = crate::mem::MutVoidPtr;

pub const TYPE_ID: char = '@';
pub const TYPE_CLASS: char = '#';
pub const TYPE_SEL: char = ':';
pub const TYPE_CHAR: char = 'c';
pub const TYPE_UCHAR: char = 'C';
pub const TYPE_SHORT: char = 's';
pub const TYPE_USHORT: char = 'S';
pub const TYPE_INT: char = 'i';
pub const TYPE_UINT: char = 'I';
pub const TYPE_LONG: char = 'l';
pub const TYPE_ULONG: char = 'L';
pub const TYPE_LONGLONG: char = 'q';
pub const TYPE_ULONGLONG: char = 'Q';
pub const TYPE_FLOAT: char = 'f';
pub const TYPE_DOUBLE: char = 'd';
#[allow(unused)]
pub const TYPE_BITFIELD: char = 'b';
pub const TYPE_BOOL: char = 'B';
pub const TYPE_VOID: char = 'v';
pub const TYPE_UNDEF: char = '?';
#[allow(unused)]
pub const TYPE_PTR: char = '^';
#[allow(unused)]
pub const TYPE_CHAR_PTR: char = '*';
#[allow(unused)]
pub const TYPE_ARRAY_OPEN: char = '[';
#[allow(unused)]
pub const TYPE_ARRAY_CLOSE: char = ']';
#[allow(unused)]
pub const TYPE_UNION_OPEN: char = '(';
#[allow(unused)]
pub const TYPE_UNION_CLOSE: char = ')';
#[allow(unused)]
pub const TYPE_STRUCT_OPEN: char = '{';
#[allow(unused)]
pub const TYPE_STRUCT_CLOSE: char = '}';

#[allow(unused)]
pub const METHOD_ENCODING_CONST: char = 'r';
#[allow(unused)]
pub const METHOD_ENCODING_IN: char = 'n';
#[allow(unused)]
pub const METHOD_ENCODING_INOUT: char = 'N';
#[allow(unused)]
pub const METHOD_ENCODING_OUT: char = 'o';
#[allow(unused)]
pub const METHOD_ENCODING_BYCOPY: char = 'O';
#[allow(unused)]
pub const METHOD_ENCODING_BYREF: char = 'R';
#[allow(unused)]
pub const METHOD_ENCODING_ONEWAY: char = 'V';

fn destroy_members(env: &mut Environment, obj: id, dtors: Vec<(crate::abi::GuestFunction, SEL)>) {
    use crate::abi::CallFromHost;
    for (imp, sel) in dtors.into_iter().rev() {
        () = imp.call_from_host(env, (obj, sel));
    }
}

pub(crate) fn destroy_object_members(env: &mut Environment, obj: id) {
    if let Some(dtors) = env.objc.member_dtors.remove(&obj) {
        destroy_members(env, obj, dtors);
    }
}

// Clang generates separate, non-inherited methods for each class. Sending
// a normal message here would miss the base or run the same hook twice.
// See objc4 object_cxxConstructFromClass and object_cxxDestructFromClass.
pub(crate) fn construct_object_members(env: &mut Environment, obj: id, mut class: Class) -> id {
    use crate::abi::CallFromHost;
    let ctor = env.objc.lookup_selector(".cxx_construct");
    let dtor = env.objc.lookup_selector(".cxx_destruct");
    if ctor.is_none() && dtor.is_none() {
        return obj;
    }
    let mut hooks = Vec::new();
    while class != nil {
        let cls = env.objc.borrow::<ClassHostObject>(class);
        let find = |s: SEL| match &cls.methods.get(&s)?.imp {
            IMP::Guest(imp) => Some((*imp, s)),
            IMP::Host(_) => None,
        };
        let pair = (ctor.and_then(find), dtor.and_then(find));
        if pair.0.is_some() || pair.1.is_some() {
            hooks.push((class, pair));
        }
        class = cls.superclass;
    }
    let mut dtors = Vec::new();
    for (owner, (init, finish)) in hooks.into_iter().rev() {
        if let Some((imp, sel)) = init {
            if env.options.display_trace {
                log!("member-init {} {:?}", env.objc.get_class_name(owner), obj);
            }
            let result: id = imp.call_from_host(env, (obj, sel));
            if result == nil {
                destroy_members(env, obj, dtors);
                assert!(env.objc.decrement_refcount(obj, env.current_thread, 0, 0));
                objc_removeAssociatedObjects(env, obj);
                env.objc.dealloc_object(obj, &mut env.mem);
                return nil;
            }
            assert_eq!(result, obj, "unexpected C++ member constructor return");
        }
        if let Some(finish) = finish {
            dtors.push(finish);
        }
    }
    if !dtors.is_empty() {
        assert!(env.objc.member_dtors.insert(obj, dtors).is_none());
    }
    obj
}

/// Main type holding Objective-C runtime state.
pub struct ObjC {
    associations: HashMap<id, HashMap<u32, (id, u32)>>,
    // For participating NSObject, UIView, UIScrollView and UIViewController allocation paths.
    // Keep only those destructors whose class finished constructing.
    pooled_allocator: Option<SEL>,
    member_dtors: HashMap<id, Vec<(crate::abi::GuestFunction, SEL)>>,
    /// Known selectors (interned method name strings).
    selectors: HashMap<String, SEL>,

    /// Mapping of known (guest) object pointers to their host objects.
    ///
    /// If an object isn't in this map, we will consider it not to exist.
    objects: HashMap<id, HostObjectEntry>,

    /// Known classes.
    ///
    /// Look at the `isa` to get the metaclass for a class.
    classes: HashMap<String, Class>,
    pending_classes: HashMap<Class, String>,

    /// Mutexes used in @synchronized blocks (objc_sync_enter/exit).
    sync_mutexes: HashMap<id, MutexId>,

    /// Mutexes for running the +initialize function.
    initializer_threads: HashMap<id, ThreadInitializer>,

    /// What `class_getInstanceMethod` has returned, so a method always gets the
    /// same `Method`.
    method_handles: HashMap<(Class, SEL), MutPtr<method_t>>,

    /// Stable C strings used by the `types` field of host method handles.
    method_type_cstrings: HashMap<(Class, SEL), ConstPtr<u8>>,

    /// Cache mapping metaclasses to classes.
    metaclass_classes: HashMap<Class, Class>,

    /// Per-guest counts for stable fake-class method lookups. Repeating the
    /// same missing service method does not add diagnostic information, but
    /// each distinct class/selector pair must remain independently visible.
    #[cfg(windows)]
    rope_cache: [Option<messages::RopeEntry>; 128],
    fake_lookup_counts: HashMap<(Class, SEL), u64>,

    /// GuestFunctions for class+selector combos
    cached_guest_functions: HashMap<(Class, SEL), GuestFunction>,

    /// Stable C strings returned by object_getClassName().
    class_name_cstrings: HashMap<Class, ConstPtr<u8>>,

    /// Temporary storage for optional type information when sending a message.
    /// Type information isn't part of the `objc_msgSend` ABI, so an alternative
    /// channel is needed.
    message_type_info: Option<(std::any::TypeId, &'static str)>,

    /// Stable legacy Blocks ABI class markers exported by libobjc.
    block_markers: [Class; 3],
    byref_owners: HashMap<u32, u32>,
}

impl ObjC {
    pub fn new() -> ObjC {
        ObjC {
            associations: HashMap::new(),
            pooled_allocator: None,
            member_dtors: HashMap::new(),
            selectors: HashMap::new(),
            objects: HashMap::new(),
            classes: HashMap::new(),
            pending_classes: HashMap::new(),
            sync_mutexes: HashMap::new(),
            initializer_threads: HashMap::new(),
            method_handles: HashMap::new(),
            method_type_cstrings: HashMap::new(),
            metaclass_classes: HashMap::new(),
            #[cfg(windows)]
            rope_cache: [None; 128],
            fake_lookup_counts: HashMap::new(),
            cached_guest_functions: HashMap::new(),
            class_name_cstrings: HashMap::new(),
            message_type_info: None,
            block_markers: [nil; 3],
            byref_owners: HashMap::new(),
        }
    }

    pub(crate) fn set_block_marker(&mut self, index: usize, marker: Class) {
        self.block_markers[index] = marker;
    }

    pub(super) fn next_fake_lookup_occurrence(&mut self, class: Class, selector: SEL) -> u64 {
        let occurrence = self
            .fake_lookup_counts
            .entry((class, selector))
            .or_default();
        *occurrence = occurrence.saturating_add(1);
        *occurrence
    }

    pub(crate) fn is_block_marker(&self, class: Class) -> bool {
        self.block_markers.contains(&class)
    }

    pub(crate) fn block_marker(&self, index: usize) -> Class {
        self.block_markers[index]
    }

    #[cfg(test)]
    pub fn live_object_count(&self) -> usize {
        self.objects.len()
    }
}

pub const DYLIB: HostDylib = HostDylib {
    path: "/usr/lib/libobjc.A.dylib",
    aliases: &["/usr/lib/libobjc.dylib"],
    class_exports: &[],
    constant_exports: &[CONSTANTS],
    function_exports: &[FUNCTIONS],
};

const CONSTANTS: ConstantExports = &[
    // Compiled non-fragile ivar access loads *the address* of a 32-bit
    // offset, dereferences it, then adds that offset to the object.
    (
        "_OBJC_IVAR_$_NSObject.isa",
        HostConstant::Custom(|env| {
            let offset = std::mem::offset_of!(objc_object, isa) as u32;
            env.mem.alloc_and_write(offset).cast().cast_const()
        }),
    ),
    // We don't use these in our Objective-C runtime, but exporting useless
    // symbols for these silences the warning about the unhandled relocation,
    // and avoids a linker error for the integration tests.
    ("__objc_empty_vtable", HostConstant::NullPtr),
    ("__objc_empty_cache", HostConstant::NullPtr),
    // Blocks use these addresses as isa markers. The runtime implementation
    // does not need Objective-C class metadata for them, but they must be
    // stable, distinct, non-null addresses so legacy Blocks ABI checks work.
    (
        "__NSConcreteStackBlock",
        HostConstant::Custom(export_stack_block_marker),
    ),
    (
        "__NSConcreteGlobalBlock",
        HostConstant::Custom(export_global_block_marker),
    ),
    (
        "__NSConcreteMallocBlock",
        HostConstant::Custom(export_malloc_block_marker),
    ),
];

fn export_block_marker(env: &mut Environment, requested: usize) -> ConstVoidPtr {
    if env.objc.block_marker(0) == nil {
        for (index, name) in ["__NSStackBlock__", "__NSGlobalBlock__", "__NSMallocBlock__"]
            .into_iter().enumerate()
        {
            let marker = env.objc.get_known_class(name, &mut env.mem);
            env.objc.set_block_marker(index, marker);
        }
    }
    env.objc.block_marker(requested).cast().cast_const()
}

#[test]
fn phase28_block_classes_support_inherited_signature_lookup() {
    let env = &mut Environment::new_fake_for_test_with_thread();
    let pool: id = msg_class![env; NSAutoreleasePool new];
    let marker = export_block_marker(env, 1);
    let block: id = env.mem.alloc_and_write(marker).cast();
    let selector = env.objc.lookup_selector("self").unwrap();
    let sig: id = msg![env; block methodSignatureForSelector:selector];
    assert_ne!(sig, nil);
    let same: id = msg![env; block self];
    assert_eq!(same, block);
    env.mem.free(block.cast());
    release(env, pool);
}

fn export_stack_block_marker(env: &mut Environment) -> ConstVoidPtr {
    export_block_marker(env, 0)
}

fn export_global_block_marker(env: &mut Environment) -> ConstVoidPtr {
    export_block_marker(env, 1)
}

fn export_malloc_block_marker(env: &mut Environment) -> ConstVoidPtr {
    export_block_marker(env, 2)
}

// A __block variable lives in one forwarding cell shared by the original
// stack scope and every escaping copy. Legacy 32-bit layout: isa, forwarding,
// flags, size, optional keep/destroy helpers, then the captured payload.
const BYREF_HELPERS: u32 = 1 << 25;
const BYREF_HEAP: u32 = 1 << 24;

fn copy_byref(env: &mut Environment, object: ConstVoidPtr) -> ConstVoidPtr {
    use crate::abi::CallFromHost;
    let src = object.cast_mut().cast::<u32>();
    let current = env.mem.read(src + 1);
    if let Some(count) = env.objc.byref_owners.get_mut(&current) {
        *count = count.checked_add(1).unwrap();
        return ConstVoidPtr::from_bits(current);
    }
    assert_eq!(current, object.to_bits(), "invalid byref forwarding cell");
    let flags = env.mem.read(src + 2);
    let size = env.mem.read(src + 3);
    let helpers = flags & BYREF_HELPERS != 0;
    assert!(size >= if helpers { 24 } else { 16 });
    let bytes = env.mem.bytes_at(object.cast(), size).to_vec();
    let cell = env.mem.alloc(size).cast::<u32>();
    env.mem.bytes_at_mut(cell.cast(), size).copy_from_slice(&bytes);
    env.mem.write(cell + 1, cell.to_bits());
    env.mem.write(cell + 2, flags | BYREF_HEAP);
    env.mem.write(src + 1, cell.to_bits());
    env.objc.byref_owners.insert(cell.to_bits(), 2);
    if helpers {
        let keep = GuestFunction::from_addr_with_thumb_bit(env.mem.read(src + 4));
        () = keep.call_from_host(env, (cell.cast_void(), object));
    }
    cell.cast_const().cast()
}

fn dispose_byref(env: &mut Environment, object: ConstVoidPtr) {
    use crate::abi::CallFromHost;
    let current = env.mem.read(object.cast::<u32>() + 1);
    let Some(count) = env.objc.byref_owners.get_mut(&current) else {
        // A stack-only block never escaped.
        return;
    };
    *count -= 1;
    if *count != 0 { return; }
    env.objc.byref_owners.remove(&current);
    let cell = MutPtr::<u32>::from_bits(current);
    if env.mem.read(cell + 2) & BYREF_HELPERS != 0 {
        let destroy = GuestFunction::from_addr_with_thumb_bit(env.mem.read(cell + 5));
        () = destroy.call_from_host(env, (cell.cast_void(),));
    }
    env.mem.free(cell.cast_void());
}

#[test]
fn phase28_escaping_byref_shares_forwarding_and_outlives_stack() {
    let env = &mut Environment::new_fake_for_test();
    let stack = env.mem.alloc(20).cast::<u32>();
    for (i, word) in [0, stack.to_bits(), 0, 20, 17].into_iter().enumerate() {
        env.mem.write(stack + i as u32, word);
    }
    let src = stack.cast_const().cast();
    let first = copy_byref(env, src);
    assert_ne!(first, src);
    assert_eq!(env.mem.read(stack + 1), first.to_bits());
    assert_eq!(copy_byref(env, first), first);
    dispose_byref(env, src);
    env.mem.free(stack.cast_void());
    assert_eq!(env.mem.read(first.cast::<u32>() + 4), 17);
    dispose_byref(env, first);
    assert_eq!(env.objc.byref_owners[&first.to_bits()], 1);
    dispose_byref(env, first);
    assert!(env.objc.byref_owners.is_empty());
}

/// Block support is iOS 4+, but it seems like Block Runtime Helpers
/// could still be called on even if minimal iOS version is set to 3.x?
///
/// ref. <https://clang.llvm.org/docs/Block-ABI-Apple.html#runtime-helper-functions>
pub(crate) fn _Block_object_assign(
    env: &mut Environment,
    dest: MutPtr<ConstVoidPtr>,
    object: ConstVoidPtr,
    flags: i32,
) {
    if flags & 0xf == 8 && !object.is_null() {
        let cell = copy_byref(env, object);
        env.mem.write(dest, cell);
        return;
    }
    const BLOCK_FIELD_IS_OBJECT: i32 = 3;
    const BLOCK_FIELD_IS_BLOCK: i32 = 7;
    let kind = flags & 0xff;
    if kind == BLOCK_FIELD_IS_BLOCK && !object.is_null() {
        // Nested stack blocks must outlive their defining frame, including
        // captures retained by their own compiler-generated copy helpers.
        let source: id = object.cast_mut().cast();
        let owned: id = msg![env; source copy];
        env.mem.write(dest, owned.cast_const().cast());
        return;
    }
    if kind == BLOCK_FIELD_IS_OBJECT && !object.is_null() {
        retain(env, object.cast_mut().cast());
    }
    env.mem.write(dest, object);
    log_dbg!(
        "_Block_object_assign({:?}, {:?}, {:#x}) using minimal Blocks ABI support",
        dest,
        object,
        flags
    );
}

pub(crate) fn _Block_object_dispose(env: &mut Environment, object: ConstVoidPtr, flags: i32) {
    if flags & 0xf == 8 && !object.is_null() {
        dispose_byref(env, object);
        return;
    }
    const BLOCK_FIELD_IS_OBJECT: i32 = 3;
    let kind = flags & 0xff;
    const BLOCK_FIELD_IS_BLOCK: i32 = 7;
    if matches!(kind, BLOCK_FIELD_IS_OBJECT | BLOCK_FIELD_IS_BLOCK) && !object.is_null() {
        release(env, object.cast_mut().cast());
    }
    log_dbg!(
        "_Block_object_dispose({:?}, {:#x}) using minimal Blocks ABI support",
        object,
        flags
    );
}

fn class_getName(env: &mut Environment, class: Class) -> ConstPtr<u8> {
    if let Some(&name) = env.objc.class_name_cstrings.get(&class) {
        return name;
    }
    // Apple's runtime returns an empty string for Nil, rather than NULL.
    let class_name = if class == nil {
        String::new()
    } else {
        env.objc.get_class_name(class).to_owned()
    };
    let name = env
        .mem
        .alloc_and_write_cstr(class_name.as_bytes())
        .cast_const();
    env.objc.class_name_cstrings.insert(class, name);
    name
}

fn object_getClassName(env: &mut Environment, object: id) -> ConstPtr<u8> {
    let class = object_getClass(env, object);
    if class == nil {
        return Ptr::null();
    }
    class_getName(env, class)
}

/// Allocate an instance of `class` with optional indexed bytes.
///
/// This is the low-level Objective-C runtime counterpart of the allocation
/// path already used by `NSAllocateObject`. A direct runtime allocation must
/// still initialize the class before creating its first instance.
fn class_createInstance(env: &mut Environment, class: Class, extra_bytes: GuestUSize) -> id {
    if class == nil {
        return nil;
    }
    maybe_initialize_class(env, class);
    env.objc.alloc_object_with_extra_bytes(
        class,
        extra_bytes,
        Box::new(TrivialHostObject),
        &mut env.mem,
    )
}

// Association keys are pointer identities, never strings. Do not hold a
// table borrow across guest calls, including release of a displaced value.
fn objc_setAssociatedObject(env: &mut Environment, owner: id, key: ConstVoidPtr, value: id, policy: u32) {
    if owner == nil { return; }
    let key = key.to_bits();
    let old = if value == nil {
        let Some(entries) = env.objc.associations.get_mut(&owner) else { return };
        let old = entries.remove(&key);
        if entries.is_empty() {
            env.objc.associations.remove(&owner);
        }
        old
    } else {
        let held: id = match policy {
            0 => value,
            1 | 0x301 => retain(env, value),
            3 | 0x303 => msg![env; value copy],
            _ => panic!("unsupported association policy {policy:#x}"),
        };
        env.objc.associations.entry(owner).or_default().insert(key, (held, policy))
    };
    if let Some((previous, policy)) = old {
        if policy != 0 { release(env, previous); }
    }
}

fn objc_getAssociatedObject(env: &mut Environment, owner: id, key: ConstVoidPtr) -> id {
    let Some(&(value, policy)) = env.objc.associations.get(&owner)
        .and_then(|entries| entries.get(&key.to_bits())) else { return nil };
    if policy & 0x300 != 0 {
        let held = retain(env, value);
        autorelease(env, held)
    } else {
        value
    }
}

pub(crate) fn objc_removeAssociatedObjects(env: &mut Environment, owner: id) {
    if let Some(entries) = env.objc.associations.remove(&owner) {
        for (value, policy) in entries.into_values() {
            if policy != 0 { release(env, value); }
        }
    }
}

fn objc_autoreleasePoolPush(env: &mut Environment) -> id {
    msg_class![env; NSAutoreleasePool new]
}

fn objc_autoreleasePoolPop(env: &mut Environment, token: id) {
    assert_ne!(token, nil);
    () = msg![env; token drain];
}

fn objc_storeStrong(env: &mut Environment, location: MutPtr<id>, value: id) {
    assert!(!location.is_null());
    let value = retain(env, value);
    let old_value = env.mem.read(location);
    env.mem.write(location, value);
    release(env, old_value);
}

const FUNCTIONS: FunctionExports = &[
    export_c_func!(class_createInstance(_, _)),
    export_c_func!(class_copyPropertyList(_, _)),
    export_c_func!(class_getInstanceSize(_)),
    export_c_func!(class_getInstanceVariable(_, _)),
    export_c_func!(class_getSuperclass(_)),
    export_c_func!(class_getVersion(_)),
    export_c_func!(class_setVersion(_, _)),
    export_c_func!(class_isMetaClass(_)),
    export_c_func!(class_conformsToProtocol(_, _)),
    export_c_func!(protocol_conformsToProtocol(_, _)),
    export_c_func!(class_getProperty(_, _)),
    export_c_func!(property_getName(_)),
    export_c_func!(property_getAttributes(_)),
    export_c_func!(class_getInstanceMethod(_, _)),
    export_c_func!(class_getClassMethod(_, _)),
    export_c_func!(class_getName(_)),
    export_c_func!(class_addMethod(_, _, _, _)),
    export_c_func!(method_getImplementation(_)),
    export_c_func!(method_setImplementation(_, _)),
    export_c_func!(method_exchangeImplementations(_, _)),
    export_c_func!(method_getTypeEncoding(_)),
    export_c_func!(class_getMethodImplementation(_, _)),
    export_c_func!(class_replaceMethod(_, _, _, _)),
    export_c_func!(objc_msgSend(_, _)),
    export_c_func!(objc_msgSend_stret(_, _, _)),
    export_c_func!(objc_msgSendSuper2(_, _)),
    export_c_func!(objc_msgSendSuper2_stret(_, _, _)),
    export_c_func!(objc_allocateClassPair(_, _, _)),
    export_c_func!(objc_registerClassPair(_)),
    export_c_func!(class_addIvar(_, _, _, _, _)),
    export_c_func!(objc_getClass(_)),
    export_c_func!(objc_lookUpClass(_)),
    export_c_func!(objc_getMetaClass(_)),
    export_c_func!(objc_setAssociatedObject(_, _, _, _)),
    export_c_func!(objc_getAssociatedObject(_, _)),
    export_c_func!(objc_removeAssociatedObjects(_)),
    export_c_func!(objc_getProperty(_, _, _, _)),
    export_c_func!(objc_setProperty(_, _, _, _, _, _)),
    export_c_func!(objc_copyStruct(_, _, _, _, _)),
    export_c_func!(objc_sync_enter(_)),
    export_c_func!(objc_sync_exit(_)),
    export_c_func!(objc_autoreleasePoolPush()),
    export_c_func!(objc_autoreleasePoolPop(_)),
    export_c_func!(objc_storeStrong(_, _)),
    export_c_func!(object_getClass(_)),
    export_c_func!(object_setClass(_, _)),
    export_c_func!(object_getInstanceVariable(_, _, _)),
    export_c_func!(object_setInstanceVariable(_, _, _)),
    export_c_func!(object_getIvar(_, _)),
    export_c_func!(object_setIvar(_, _, _)),
    export_c_func!(ivar_getTypeEncoding(_)),
    export_c_func!(ivar_getOffset(_)),
    export_c_func!(object_getClassName(_)),
    export_c_func!(sel_getUid(_)),
    export_c_func!(sel_registerName(_)),
    export_c_func!(_Block_object_assign(_, _, _)),
    export_c_func!(_Block_object_dispose(_, _)),
];

#[cfg(test)]
mod dev_239_tests {
    use super::*;
    use crate::objc::classes::InitializationStatus;
    use crate::objc::release;

    #[test]
    fn phase28_associations_end_on_direct_host_teardown() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let owner: id = msg_class![env; NSMutableArray new];
        let value: id = msg_class![env; NSObject new];
        let key = ConstVoidPtr::from_bits(7);
        objc_setAssociatedObject(env, owner, key, value, 1);
        release(env, owner);
        assert_eq!(objc_getAssociatedObject(env, owner, key), nil);
        assert_eq!(env.objc.get_refcount(value).get(), 1);
        release(env, value);
    }

    #[test]
    fn phase28_association_identity_replacement_and_release() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let pool = objc_autoreleasePoolPush(env);
        let owner: id = msg_class![env; NSObject new];
        let value: id = msg_class![env; NSMutableArray new];
        let a = ConstVoidPtr::from_bits(0x1234);
        let b = ConstVoidPtr::from_bits(0x1235);
        objc_setAssociatedObject(env, owner, a, value, 0);
        assert_eq!(env.objc.get_refcount(value).get(), 1);
        assert_eq!(objc_getAssociatedObject(env, value, a), nil);
        objc_setAssociatedObject(env, owner, b, value, 3);
        let copy = objc_getAssociatedObject(env, owner, b);
        assert_ne!(copy, value);
        assert_ne!(copy, nil);
        objc_setAssociatedObject(env, owner, a, value, 1);
        objc_setAssociatedObject(env, owner, a, value, 1);
        assert_eq!(objc_getAssociatedObject(env, owner, a), value);
        assert_eq!(env.objc.get_refcount(value).get(), 2);
        objc_setAssociatedObject(env, owner, a, nil, 0);
        assert_eq!(env.objc.get_refcount(value).get(), 1);
        objc_removeAssociatedObjects(env, owner);
        assert_eq!(objc_getAssociatedObject(env, owner, b), nil);
        objc_setAssociatedObject(env, owner, a, value, 0x301);
        assert_eq!(objc_getAssociatedObject(env, owner, a), value);
        release(env, owner);
        assert!(!env.objc.associations.contains_key(&owner));
        objc_autoreleasePoolPop(env, pool);
        assert_eq!(env.objc.get_refcount(value).get(), 1);
        release(env, value);
    }

    #[test]
    fn development_255_arc_autorelease_pool_entry_points_are_exported() {
        assert!(
            FUNCTIONS
                .iter()
                .any(|(name, _)| *name == "_objc_autoreleasePoolPush")
        );
        assert!(
            FUNCTIONS
                .iter()
                .any(|(name, _)| *name == "_objc_autoreleasePoolPop")
        );
        assert!(
            FUNCTIONS
                .iter()
                .any(|(name, _)| *name == "_objc_storeStrong")
        );
    }

    #[test]
    fn development_255_arc_autorelease_pool_push_pop_drains_owned_objects() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let token = objc_autoreleasePoolPush(env);
        assert_ne!(token, nil);
        let after_push = env.objc.live_object_count();
        let object: id = msg_class![env; NSObject new];
        autorelease(env, object);
        assert_eq!(env.objc.live_object_count(), after_push + 1);

        objc_autoreleasePoolPop(env, token);
        assert_eq!(env.objc.live_object_count(), after_push - 1);
    }

    #[test]
    fn development_255_arc_store_strong_balances_old_and_new_ownership() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let old_value: id = msg_class![env; NSObject new];
        let new_value: id = msg_class![env; NSObject new];
        let location = env.mem.alloc(4).cast::<id>();
        env.mem.write(location, old_value);
        let before = env.objc.live_object_count();

        objc_storeStrong(env, location, new_value);
        assert_eq!(env.mem.read(location), new_value);
        assert_eq!(env.objc.get_refcount(new_value).get(), 2);
        assert_eq!(env.objc.live_object_count(), before - 1);

        objc_storeStrong(env, location, nil);
        assert_eq!(env.mem.read(location), nil);
        assert_eq!(env.objc.get_refcount(new_value).get(), 1);
        release(env, new_value);
        env.mem.free(location.cast());
    }

    #[test]
    fn ns_array_storage_declines_replaced_primitive_accessors() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        for cls in ["_touchHLE_NSArray", "_touchHLE_NSMutableArray"] {
            let class = env.objc.get_known_class(cls, &mut env.mem);
            let obj: id = msg![env; class alloc];
            assert!(has_plain_array_storage(env, obj));
            for name in ["count", "objectAtIndex:"] {
                let sel = env.objc.lookup_selector(name).unwrap();
                let method = &mut env.objc.borrow_mut::<ClassHostObject>(class).methods.get_mut(&sel).unwrap().imp;
                let saved = std::mem::replace(method, IMP::guest_null());
                assert!(!has_plain_array_storage(env, obj));
                env.objc.borrow_mut::<ClassHostObject>(class).methods.get_mut(&sel).unwrap().imp = saved;
                assert!(has_plain_array_storage(env, obj));
            }
            release(env, obj);
        }
    }

    #[test]
    fn dev_239_class_is_meta_class_distinguishes_class_objects_and_nil() {
        let mut env = Environment::new_fake_for_test();
        let class = env.objc.get_known_class("NSObject", &mut env.mem);
        let metaclass = object_getClass(&mut env, class);

        assert!(!class_isMetaClass(&mut env, nil));
        assert!(!class_isMetaClass(&mut env, class));
        assert!(class_isMetaClass(&mut env, metaclass));
    }

    #[test]
    fn dev_240_objc_get_meta_class_returns_registered_metaclass_or_nil() {
        let mut env = Environment::new_fake_for_test();
        let known = env.mem.alloc_and_write_cstr(b"NSObject").cast_const();
        let unknown = env
            .mem
            .alloc_and_write_cstr(b"DefinitelyUnknownClass")
            .cast_const();

        let metaclass = objc_getMetaClass(&mut env, known);
        assert!(class_isMetaClass(&mut env, metaclass));
        assert_eq!(objc_getMetaClass(&mut env, unknown), nil);
        assert_eq!(objc_getMetaClass(&mut env, Ptr::null()), nil);
    }

    #[test]
    fn class_create_instance_handles_nil_and_initializes_the_requested_class() {
        let mut env = Environment::new_fake_for_test_with_thread();
        assert_eq!(class_createInstance(&mut env, nil, 0), nil);

        let class = env.objc.get_known_class("NSObject", &mut env.mem);
        assert!(matches!(
            env.objc.borrow::<ClassHostObject>(class).is_initialized,
            InitializationStatus::NotInitialized
        ));

        let object = class_createInstance(&mut env, class, 0);
        assert_ne!(object, nil);
        assert_eq!(object_getClass(&mut env, object), class);
        assert!(matches!(
            env.objc.borrow::<ClassHostObject>(class).is_initialized,
            InitializationStatus::Initialized
        ));
        release(&mut env, object);
    }

    #[test]
    fn class_create_instance_allocates_zeroed_indexed_bytes() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let class = env.objc.get_known_class("NSObject", &mut env.mem);
        let instance_size = class_getInstanceSize(&mut env, class);
        let extra_bytes = 32;

        let object = class_createInstance(&mut env, class, extra_bytes);
        let indexed_bytes = env
            .mem
            .bytes_at(object.cast::<u8>() + instance_size, extra_bytes);
        assert_eq!(indexed_bytes, &[0; 32]);
        release(&mut env, object);
    }
}

// Private Foundation arrays can serve enumeration from their backing storage
// only when both primitive accessors are still local host implementations.
pub(crate) fn has_plain_array_storage(env: &Environment, object: id) -> bool {
    let class = ObjC::read_isa(object, &env.mem);
    let Some(info) = env.objc.get_host_object(class).and_then(|o| o.as_any().downcast_ref::<ClassHostObject>()) else { return false };
    if info.is_metaclass || !matches!(info.name.as_str(), "_touchHLE_NSArray" | "_touchHLE_NSMutableArray") {
        return false;
    }
    ["count", "objectAtIndex:"].into_iter().all(|name| {
        env.objc.lookup_selector(name).and_then(|sel| info.methods.get(&sel))
            .is_some_and(|m| matches!(m.imp, IMP::Host(_)))
    })
}

#[cfg(windows)]
pub(crate) use messages::dump_quit_calls;
