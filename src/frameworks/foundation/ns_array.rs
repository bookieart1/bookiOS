/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! The `NSArray` class cluster, including `NSMutableArray`.

use super::ns_enumerator::{fast_enumeration_helper, NSFastEnumerationState};
use super::ns_property_list_serialization::{
    deserialize_plist_from_file, NSPropertyListBinaryFormat_v1_0,
};
use super::{
    _nib_archive_decoder, ns_keyed_unarchiver, ns_string, ns_url, NSComparisonResult, NSNotFound,
    NSRange, NSUInteger,
};
use crate::frameworks::core_foundation::cf_allocator::CFAllocatorRef;
use crate::abi::{CallFromHost, DotDotDot, GuestFunction};
use crate::frameworks::foundation::ns_keyed_archiver::{
    encode_object, get_value_to_encode_for_current_key,
};
use crate::fs::GuestPath;
use crate::libc::stdlib::qsort::qsort_generic;
use crate::mem::{ConstPtr, MutPtr, MutVoidPtr, Ptr, SafeRead};
use crate::objc::{
    autorelease, id, msg, msg_class, msg_send, nil, objc_classes, release, retain, Class,
    ClassExports, HostObject, NSZonePtr, TrivialHostObject, SEL,
};
use crate::Environment;

struct ObjectEnumeratorHostObject {
    /// the enumerated collection, NSArray *
    array: id,
    /// an iterator
    iterator: std::vec::IntoIter<id>,
}
impl HostObject for ObjectEnumeratorHostObject {}

// Use only for concrete arrays whose count and indexed lookup are still
// supplied by Foundation. Custom storage and replaced methods use messages.
fn storage_batch(env: &mut Environment, this: id, state: MutPtr<NSFastEnumerationState>,
                 stackbuf: MutPtr<id>, len: NSUInteger) -> Option<NSUInteger> {
    if !crate::objc::has_plain_array_storage(env, this) { return None; }
    Some(fast_enumeration_helper(env, this, |env, idx| {
        env.objc.borrow::<ArrayHostObject>(this).array.get(idx as usize).copied().unwrap_or(nil)
    }, state, stackbuf, len))
}

fn enumerate_objects_using<F>(env: &mut Environment, array: id, mut visit: F)
where
    F: FnMut(&mut Environment, id, NSUInteger) -> bool,
{
    let count: NSUInteger = msg![env; array count];
    for index in 0..count {
        let object: id = msg![env; array objectAtIndex:index];
        if visit(env, object, index) {
            break;
        }
    }
}

fn alloc_array_class_cluster_member(env: &mut Environment, class: Class, zone: NSZonePtr) -> id {
    if class == env.objc.get_known_class("NSArray", &mut env.mem) {
        msg_class![env; _touchHLE_NSArray allocWithZone:zone]
    } else {
        // Genuine NSArray subclasses provide their own primitive storage.
        // Preserve their class identity and guest ivars instead of replacing
        // them with touchHLE's private concrete class.
        env.objc
            .alloc_object(class, Box::new(TrivialHostObject), &mut env.mem)
    }
}

fn alloc_mutable_array_class_cluster_member(
    env: &mut Environment,
    class: Class,
    zone: NSZonePtr,
) -> id {
    if class == env.objc.get_known_class("NSMutableArray", &mut env.mem) {
        msg_class![env; _touchHLE_NSMutableArray allocWithZone:zone]
    } else {
        // As with immutable subclasses, the subclass owns its primitive
        // storage and must retain its exact Objective-C identity.
        env.objc
            .alloc_object(class, Box::new(TrivialHostObject), &mut env.mem)
    }
}

/// Belongs to _touchHLE_NSArray
#[derive(Debug, Default)]
pub(super) struct ArrayHostObject {
    pub(super) array: Vec<id>,
    cf_cleanup: Option<(CFAllocatorRef, GuestFunction)>,
    cf_retain: Option<(CFAllocatorRef, GuestFunction)>,
    cf_equal: Option<GuestFunction>,
    cf_source: Option<id>,
}
impl HostObject for ArrayHostObject {}

fn init_with_array_inner(env: &mut Environment, this: id, array: id, copy_items: bool) -> id {
    let mut objects = Vec::new();
    let enumerator: id = msg![env; array objectEnumerator];
    loop {
        let next: id = msg![env; enumerator nextObject];
        if next == nil {
            break;
        }
        let stored = if copy_items {
            let zone = NSZonePtr::null();
            msg![env; next copyWithZone:zone]
        } else {
            retain(env, next);
            next
        };
        objects.push(stored);
    }
    let old = std::mem::replace(
        &mut env.objc.borrow_mut::<ArrayHostObject>(this).array,
        objects,
    );
    for object in old {
        release(env, object);
    }
    this
}

/// The fixed header of a 32-bit Apple block literal. Captured variables, if
/// any, follow this header and are accessed by the block's invoke function.
#[repr(C)]
struct BlockLiteral {
    _isa: MutVoidPtr,
    _flags: i32,
    _reserved: i32,
    invoke: GuestFunction,
    _descriptor: MutVoidPtr,
}
unsafe impl SafeRead for BlockLiteral {}

pub const CLASSES: ClassExports = objc_classes! {

(env, this, _cmd);

// NSArray is an abstract class. A subclass must provide:
// - (NSUInteger)count;
// - (id)objectAtIndex:(NSUInteger)index;
// We can pick whichever subclass we want for the various alloc methods.
// For the time being, that will always be _touchHLE_NSArray.
@implementation NSArray: NSObject

+ (id)allocWithZone:(NSZonePtr)zone {
    alloc_array_class_cluster_member(env, this, zone)
}

+ (id)array {
    let array: id = msg![env; this new];
    autorelease(env, array)
}

+ (id)arrayWithArray:(id)other { // NSArray*
    let array: id = msg![env; this alloc];
    let array: id = msg![env; array initWithArray:other];
    autorelease(env, array)
}

// These probably comes from some category related to plists.
+ (id)arrayWithContentsOfFile:(id)path { // NSString*
    let array: id = msg![env; this alloc];
    let array: id = msg![env; array initWithContentsOfFile:path];
    autorelease(env, array)
}
+ (id)arrayWithContentsOfURL:(id)url { // NSURL*
    let array: id = msg![env; this alloc];
    let array: id = msg![env; array initWithContentsOfURL:url];
    autorelease(env, array)
}

+ (id)arrayWithObject:(id)object {
    assert_ne!(object, nil, "arrayWithObject: requires a non-nil object");
    retain(env, object);
    let objects = vec![object];
    let array = from_vec(env, objects);
    autorelease(env, array)
}
+ (id)arrayWithObjects:(id)first_obj, ...args {
    let objects = collect_nil_terminated_objects(env, first_obj, args);
    let array = from_vec(env, objects);
    autorelease(env, array)
}
+ (id)arrayWithObjects:(ConstPtr<id>)objects_ptr count:(NSUInteger)count {
    let array: id = msg![env; this alloc];
    let array: id = msg![env; array initWithObjects:objects_ptr count:count];
    autorelease(env, array)
}

- (id)filteredArrayUsingPredicate:(id)predicate { // NSPredicate*
    let count: NSUInteger = msg![env; this count];
    let mut objects = Vec::new();
    for index in 0..count {
        let object: id = msg![env; this objectAtIndex:index];
        let include: bool = msg![env; predicate evaluateWithObject:object];
        if include {
            retain(env, object);
            objects.push(object);
        }
    }
    let filtered = from_vec(env, objects);
    autorelease(env, filtered)
}

// These probably comes from some category related to plists.
- (id)initWithContentsOfFile:(id)path { // NSString*
    release(env, this);
    if path == nil {
        return nil;
    }
    let path = ns_string::to_rust_string(env, path);
    deserialize_plist_from_file(
        env,
        GuestPath::new(&path),
        /* array_expected: */ true,
    )
}
- (id)initWithContentsOfURL:(id)url { // NSURL*
    release(env, this);
    if url == nil {
        return nil;
    }
    let path = ns_url::to_rust_path(env, url);
    deserialize_plist_from_file(env, &path, /* array_expected: */ true)
}

- (bool)writeToURL:(id)url
        atomically:(bool)atomically {
    if url == nil {
        return false;
    }
    let is_file: bool = msg![env; url isFileURL];
    if !is_file {
        return false;
    }
    let path: id = msg![env; url path];
    if path == nil {
        return false;
    }
    msg![env; this writeToFile:path atomically:atomically]
}

- (bool)writeToFile:(id)path // NSString*
         atomically:(bool)atomically {
    let error_desc: MutPtr<id> = Ptr::null();
    let data: id = msg_class![env; NSPropertyListSerialization
            dataFromPropertyList:this
                          format:NSPropertyListBinaryFormat_v1_0
                errorDescription:error_desc];
    let res = msg![env; data writeToFile:path atomically:atomically];
    log_dbg!(
        "[(NSArray *){:?} writeToFile:{:?} atomically:{}] -> {}",
        this,
        ns_string::to_rust_string(env, path),
        atomically,
        res
    );
    res
}

// NSCopying implementation
- (id)copyWithZone:(NSZonePtr)_zone {
    retain(env, this)
}

- (NSUInteger)indexOfObjectIdenticalTo:(id)object {
    let count: NSUInteger = msg![env; this count];
    for index in 0..count {
        let item: id = msg![env; this objectAtIndex:index];
        if item == object { return index; }
    }
    NSNotFound as NSUInteger
}
- (NSUInteger)indexOfObjectIdenticalTo:(id)object inRange:(NSRange)range {
    let count: NSUInteger = msg![env; this count];
    for index in checked_slice(count, range) {
        let item: id = msg![env; this objectAtIndex:index];
        if item == object { return index; }
    }
    NSNotFound as NSUInteger
}

- (NSUInteger)indexOfObject:(id)object {
    let count: NSUInteger = msg![env; this count];
    for i in 0..count {
        let curr_object: id = msg![env; this objectAtIndex:i];
        let equal: bool = msg![env; object isEqual:curr_object];
        if equal {
            return i;
        }
    }
    NSNotFound as NSUInteger
}
- (id)pathsMatchingExtensions:(id)extensions {
    let mut paths = Vec::new();
    enumerate_objects_using(env, this, |env, path, _| {
        let suffix: id = msg![env; path pathExtension];
        let include: bool = msg![env; extensions containsObject:suffix];
        if include {
            paths.push(retain(env, path));
        }
        false
    });
    let result = from_vec(env, paths);
    autorelease(env, result)
}

- (bool)containsObject:(id)object {
    let idx: NSUInteger = msg![env; this indexOfObject:object];
    idx != NSNotFound as NSUInteger
}

- (id)arrayByAddingObject:(id)object {
    assert!(object != nil, "Cannot add nil to an NSArray");
    let count: NSUInteger = msg![env; this count];
    let mut objects = Vec::with_capacity(count as usize + 1);
    for index in 0..count {
        let member: id = msg![env; this objectAtIndex:index];
        objects.push(retain(env, member));
    }
    objects.push(retain(env, object));
    let combined = from_vec(env, objects);
    autorelease(env, combined)
}

- (id)arrayByAddingObjectsFromArray:(id)other { // NSArray *
    let own_count: NSUInteger = msg![env; this count];
    let other_count: NSUInteger = msg![env; other count];
    let mut objects = Vec::with_capacity((own_count + other_count) as usize);
    for index in 0..own_count {
        let object: id = msg![env; this objectAtIndex:index];
        objects.push(retain(env, object));
    }
    for index in 0..other_count {
        let object: id = msg![env; other objectAtIndex:index];
        objects.push(retain(env, object));
    }
    let combined = from_vec(env, objects);
    autorelease(env, combined)
}

- (id)firstObject {
    let size: NSUInteger = msg![env; this count];
    if size == 0 {
        return nil;
    }
    msg![env; this objectAtIndex:0u32]
}

- (id)lastObject {
    let size: NSUInteger = msg![env; this count];
    if size == 0 {
        return nil;
    }
    msg![env; this objectAtIndex:(size - 1)]
}

- (id)componentsJoinedByString:(id)str { // NSString *
    let res: id = msg_class![env; NSMutableString new];
    let count: NSUInteger = msg![env; this count];
    if count == 0 {
        autorelease(env, res);
        return res;
    }
    for i in 0..count {
        let curr_object: id = msg![env; this objectAtIndex:i];
        let curr_desc: id = msg![env; curr_object description];
        () = msg![env; res appendString:curr_desc];
        if i != count-1 {
            () = msg![env; res appendString:str];
        }
    }
    let res_imm = msg![env; res copy];
    release(env, res);
    autorelease(env, res_imm)
}

- (id)sortedArrayUsingFunction:(GuestFunction)comparator
                       context:(MutVoidPtr)context {
    let array = msg![env; this mutableCopy];
    () = msg![env; array sortUsingFunction:comparator context:context];
    let array_imm = msg![env; array copy];
    release(env, array);
    autorelease(env, array_imm)
}

- (id)sortedArrayUsingComparator:(MutPtr<BlockLiteral>)comparator {
    let array: id = msg![env; this mutableCopy];
    () = msg![env; array sortUsingComparator:comparator];
    let array_imm: id = msg![env; array copy];
    release(env, array);
    autorelease(env, array_imm)
}

- (())enumerateObjectsUsingBlock:(MutPtr<BlockLiteral>)block {
    assert!(!block.is_null(), "enumerateObjectsUsingBlock: requires a block");
    let invoke = env.mem.read(block).invoke;
    assert_ne!(invoke.addr_without_thumb_bit(), 0);
    let stop = env.mem.alloc_and_write(false);
    enumerate_objects_using(env, this, |env, object, index| {
        () = invoke.call_from_host(env, (block.cast_void(), object, index, stop));
        env.mem.read(stop)
    });
    env.mem.free(stop.cast());
}

- (())setValue:(id)value forKey:(id)key {
    // Retain the original positions, including duplicates, before calling
    // any setters. Do not retain a host borrow across a guest callback.
    let count: NSUInteger = msg![env; this count];
    let mut items = Vec::with_capacity(count as usize);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        for i in 0..count {
            let item: id = msg![env; this objectAtIndex:i];
            items.push(retain(env, item));
        }
        for &item in &items {
            () = msg![env; item setValue:value forKey:key];
        }
    }));
    for item in items {
        release(env, item);
    }
    if let Err(error) = result {
        std::panic::resume_unwind(error);
    }
}

- (())makeObjectsPerformSelector:(SEL)sel {
    let count: NSUInteger = msg![env; this count];
    env.diagnostic_array_event("perform-begin", this.to_bits(), 0, 0, count, count);

    // Foundation walks the receiver's original object set even when a callback
    // mutates the receiver. Retain each original position independently so
    // duplicate identities remain duplicate callbacks and removed objects stay
    // alive until their callback has completed.
    let mut objects = Vec::with_capacity(count as usize);
    let capture_result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        for idx in 0..count {
            let obj: id = msg![env; this objectAtIndex:idx];
            retain(env, obj);
            objects.push(obj);
        }
    }));
    if let Err(original_failure) = capture_result {
        // Attempt every cleanup without allowing a cleanup failure to replace
        // the failure that interrupted capture.
        for obj in objects.drain(..).rev() {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                release(env, obj)
            }));
        }
        std::panic::resume_unwind(original_failure);
    }

    let callback_result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        for (idx, &obj) in objects.iter().enumerate() {
            let before: NSUInteger = msg![env; this count];
            env.diagnostic_array_event(
                "perform-callback",
                this.to_bits(),
                idx as NSUInteger,
                obj.to_bits(),
                before,
                before,
            );
            let _: id = msg![env; obj performSelector:sel];
            let after: NSUInteger = msg![env; this count];
            env.diagnostic_array_event(
                "perform-return",
                this.to_bits(),
                idx as NSUInteger,
                obj.to_bits(),
                before,
                after,
            );
        }
    }));
    if let Err(original_failure) = callback_result {
        // A failing callback has no perform-return event, and resuming here
        // prevents a false perform-end event.
        for obj in objects.drain(..).rev() {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                release(env, obj)
            }));
        }
        std::panic::resume_unwind(original_failure);
    }

    // Attempt every balanced release. If a release itself fails, preserve the
    // first failure and resume it only after the remaining identities have had
    // their matching release attempted.
    let mut cleanup_failure = None;
    for obj in objects.drain(..).rev() {
        let release_result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            release(env, obj)
        }));
        if cleanup_failure.is_none() {
            cleanup_failure = release_result.err();
        }
    }
    if let Some(cleanup_failure) = cleanup_failure {
        std::panic::resume_unwind(cleanup_failure);
    }

    let after: NSUInteger = msg![env; this count];
    env.diagnostic_array_event("perform-end", this.to_bits(), count, 0, count, after);
}

- (())makeObjectsPerformSelector:(SEL)sel withObject:(id)object {
    let count: NSUInteger = msg![env; this count];
    env.diagnostic_array_event(
        "perform-object-begin",
        this.to_bits(),
        0,
        object.to_bits(),
        count,
        count,
    );
    for idx in 0..count {
        let obj: id = msg![env; this objectAtIndex:idx];
        let before: NSUInteger = msg![env; this count];
        env.diagnostic_array_event(
            "perform-object-callback",
            this.to_bits(),
            idx,
            obj.to_bits(),
            before,
            before,
        );
        let _: id = msg![env; obj performSelector:sel withObject:object];
        let after: NSUInteger = msg![env; this count];
        env.diagnostic_array_event(
            "perform-object-return",
            this.to_bits(),
            idx,
            obj.to_bits(),
            before,
            after,
        );
    }
    let after: NSUInteger = msg![env; this count];
    env.diagnostic_array_event(
        "perform-object-end",
        this.to_bits(),
        count,
        object.to_bits(),
        count,
        after,
    );
}

- (NSUInteger)hash {
    // TODO: define better hash
    msg![env; this count]
}
- (bool)isEqual:(id)other {
    if this == other {
        return true;
    }
    let class: Class = msg_class![env; NSArray class];
    if !msg![env; other isKindOfClass:class] {
        return false;
    }
    msg![env; this isEqualToArray:other]
}
- (bool)isEqualToArray:(id)other { // NSArray *
    if other == nil {
        return false;
    }
    let count: NSUInteger = msg![env; this count];
    let other_count: NSUInteger = msg![env; other count];
    if count != other_count {
        return false;
    }
    for i in 0..count {
        let curr_object: id = msg![env; this objectAtIndex:i];
        let curr_other_object: id = msg![env; other objectAtIndex:i];
        let equal: bool = msg![env; curr_object isEqual:curr_other_object];
        if !equal {
            return false;
        }
    }
    true
}

- (id)subarrayWithRange:(NSRange)range {
    array_slice(env, this, range, true)
}

// Convenience behavior belongs to the public abstract class so genuine
// NSArray and NSMutableArray subclasses inherit it. The implementation uses
// only the documented primitive and copying surface.
- (id)sortedArrayUsingSelector:(SEL)comparator {
    let new = msg![env; this mutableCopy];
    () = msg![env; new sortUsingSelector:comparator];
    autorelease(env, new)
}

- (id)sortedArrayUsingDescriptors:(id)descriptors { // NSArray<NSSortDescriptor*>*
    let new = msg![env; this mutableCopy];
    () = msg![env; new sortUsingDescriptors:descriptors];
    autorelease(env, new)
}

@end

// NSMutableArray is an abstract class. A subclass must provide everything
// NSArray provides, plus:
// - (void)insertObject:(id)object atIndex:(NSUInteger)index;
// - (void)removeObjectAtIndex:(NSUInteger)index;
// - (void)addObject:(id)object;
// - (void)removeLastObject
// - (void)replaceObjectAtIndex:(NSUInteger)index withObject:(id)object;
// Note that it inherits from NSArray, so we must ensure we override any default
// methods that would be inappropriate for mutability.
@implementation NSMutableArray: NSArray

+ (id)allocWithZone:(NSZonePtr)zone {
    alloc_mutable_array_class_cluster_member(env, this, zone)
}

+ (id)arrayWithCapacity:(NSUInteger)capacity {
    let new: id = msg![env; this alloc];
    let new: id = msg![env; new initWithCapacity:capacity];
    autorelease(env, new)
}

+ (id)arrayWithObject:(id)object {
    assert_ne!(object, nil, "arrayWithObject: requires a non-nil object");
    let array: id = msg![env; this arrayWithCapacity:1u32];
    () = msg![env; array addObject:object];
    array
}

+ (id)arrayWithArray:(id)array {
    let new: id = msg![env; this alloc];
    () = msg![env; new addObjectsFromArray:array];
    autorelease(env, new)
}

+ (id)arrayWithObjects:(id)firstObj, ...args {
    let objects = collect_nil_terminated_objects(env, firstObj, args);
    let array = mutable_from_vec(env, objects);
    autorelease(env, array)
}

- (())removeObject:(id)object inRange:(NSRange)range {
    let count: NSUInteger = msg![env; this count];
    let mut matches = Vec::new();
    for i in checked_slice(count, range) {
        let current: id = msg![env; this objectAtIndex:i];
        if current == object || msg![env; object isEqual:current] {
            matches.push(i);
        }
    }
    for i in matches.into_iter().rev() {
        () = msg![env; this removeObjectAtIndex:i];
    }
}
- (())removeObjectIdenticalTo:(id)object inRange:(NSRange)range {
    let count: NSUInteger = msg![env; this count];
    for i in checked_slice(count, range).rev() {
        let current: id = msg![env; this objectAtIndex:i];
        if current == object {
            () = msg![env; this removeObjectAtIndex:i];
        }
    }
}

- (())exchangeObjectAtIndex:(NSUInteger)first_index
          withObjectAtIndex:(NSUInteger)second_index {
    let count: NSUInteger = msg![env; this count];
    assert!(first_index < count && second_index < count, "exchangeObjectAtIndex: index out of bounds");
    if first_index == second_index {
        return;
    }
    let first: id = msg![env; this objectAtIndex:first_index];
    let second: id = msg![env; this objectAtIndex:second_index];
    retain(env, first);
    retain(env, second);
    () = msg![env; this replaceObjectAtIndex:first_index withObject:second];
    () = msg![env; this replaceObjectAtIndex:second_index withObject:first];
    release(env, second);
    release(env, first);
}

// These probably comes from some category related to plists.
- (id)initWithContentsOfFile:(id)path { // NSString*
    release(env, this);
    if path == nil {
        return nil;
    }
    let path = ns_string::to_rust_string(env, path);
    // Like mutable dictionary loads, reconstruct mutable containers while
    // preserving immutable leaves and normal shallow copy semantics.
    use super::ns_property_list_serialization as plist;
    plist::deserialize_plist_from_file_with_mutability(
        env, GuestPath::new(&path), true, plist::NSPropertyListMutableContainers,
    )
}
- (id)initWithContentsOfURL:(id)url { // NSURL*
    release(env, this);
    if url == nil {
        return nil;
    }
    let path = ns_url::to_rust_path(env, url);
    use super::ns_property_list_serialization as plist;
    plist::deserialize_plist_from_file_with_mutability(
        env, &path, true, plist::NSPropertyListMutableContainers,
    )
}

- (())replaceObjectsInRange:(NSRange)range withObjectsFromArray:(id)other {
    let count: NSUInteger = msg![env; this count];
    let target = checked_slice(count, range);
    let n: NSUInteger = msg![env; other count];
    (count - range.length).checked_add(n).expect("array size overflow");
    // The source can be the receiver or an element about to be removed.
    let mut items = Vec::new();
    for i in 0..n {
        let item: id = msg![env; other objectAtIndex:i];
        items.push(retain(env, item));
    }
    for i in target.rev() {
        () = msg![env; this removeObjectAtIndex:i];
    }
    for (index, item) in (range.location..).zip(items) {
        () = msg![env; this insertObject:item atIndex:index];
        release(env, item);
    }
}

- (())setArray:(id)other {
    if other == this {
        return;
    }
    // Snapshot the source before removing anything. The receiver may own
    // the source, and either side may be a guest subclass.
    let count: NSUInteger = msg![env; other count];
    let mut objects = Vec::new();
    for index in 0..count {
        let item: id = msg![env; other objectAtIndex:index];
        objects.push(retain(env, item));
    }
    () = msg![env; this removeAllObjects];
    for item in objects {
        () = msg![env; this addObject:item];
        release(env, item);
    }
}

- (())addObjectsFromArray:(id)other { // NSArray*
    let enumerator: id = msg![env; other objectEnumerator];
    loop {
        let next: id = msg![env; enumerator nextObject];
        if next == nil {
            break;
        }
        () = msg![env; this addObject:next];
    }
}

// NSCopying implementation
- (id)copyWithZone:(NSZonePtr)_zone {
    let other: id = msg_class![env; NSArray alloc];
    let other: id = msg![env; other initWithArray:this];
    other
}

@end

// Our private subclass that is the single implementation of NSArray for the
// time being.
@implementation _touchHLE_NSArray: NSArray

+ (id)allocWithZone:(NSZonePtr)_zone {
    let host_object = Box::new(ArrayHostObject {
        array: Vec::new(),
        cf_cleanup: None,
        cf_retain: None,
        cf_equal: None,
        cf_source: None,
    });
    env.objc.alloc_object(this, host_object, &mut env.mem)
}

// NSCoding implementation
- (id)initWithCoder:(id)coder {
    init_with_coder_inner(env, this, coder)
}
- (())encodeWithCoder:(id)coder {
    encode_with_coder_inner(env, this, coder)
}

- (id)initWithArray:(id)array { // NSArray*
    init_with_array_inner(env, this, array, false)
}
- (id)initWithArray:(id)array copyItems:(bool)copy_items {
    init_with_array_inner(env, this, array, copy_items)
}

- (id)initWithObjects:(id)first_obj, ...args {
    init_with_objects_inner(env, this, first_obj, args);
    this
}

- (id)initWithObjects:(ConstPtr<id>)objects_ptr count:(NSUInteger)count {
    let mut objects = Vec::new();
    for i in 0..count {
        let obj: id = env.mem.read(objects_ptr + i);
        retain(env, obj);
        objects.push(obj);
    }
    env.objc.borrow_mut::<ArrayHostObject>(this).array = objects;
    this
}

- (())dealloc {
    let host_object: &mut ArrayHostObject = env.objc.borrow_mut(this);
    let array = std::mem::take(&mut host_object.array);

    for object in array {
        release(env, object);
    }

    env.objc.dealloc_object(this, &mut env.mem)
}

// NSMutableCopying implementation
- (id)mutableCopyWithZone:(NSZonePtr)_zone {
    mutable_copy_inner(env, this)
}

- (id)objectEnumerator { // NSEnumerator*
    object_enumerator_inner(env, this)
}
- (id)reverseObjectEnumerator { // NSEnumerator*
    reverse_object_enumerator_inner(env, this)
}

// NSFastEnumeration implementation
- (NSUInteger)countByEnumeratingWithState:(MutPtr<NSFastEnumerationState>)state
                                  objects:(MutPtr<id>)stackbuf
                                    count:(NSUInteger)len {
    if let Some(n) = storage_batch(env, this, state, stackbuf, len) {
        return n;
    }
    let count: NSUInteger = msg![env; this count];
    fast_enumeration_helper(env, this, |env, idx| {
        if idx < count {
            msg![env; this objectAtIndex:idx]
        } else {
            nil
        }
    }, state, stackbuf, len)
}

// TODO: more init methods, etc

- (NSUInteger)count {
    env.objc.borrow::<ArrayHostObject>(this).array.len().try_into().unwrap()
}
- (id)objectAtIndex:(NSUInteger)index {
    // TODO: throw real exception rather than panic if out-of-bounds?
    let array = &env.objc.borrow::<ArrayHostObject>(this).array;
    if let Some(&object) = array.get(index as usize) { return object; }
    let count: NSUInteger = array.len().try_into().unwrap();
    if index >= count {
        env.diagnostic_array_event(
            "invalid-access",
            this.to_bits(),
            index,
            0,
            count,
            count,
        );
    }
    env.objc.borrow::<ArrayHostObject>(this).array[index as usize]
}

- (id)description {
    build_description(env, this)
}

@end

// Some legacy callers remove fields in place from a freshly split string.
// Keep this behavior local to the result. A copy must be an independent
// ordinary NSArray because the original can still lose elements.
@implementation _touchHLE_SplitFields: _touchHLE_NSArray

- (())removeObjectAtIndex:(NSUInteger)index {
    remove_retained_item(env, this, index)
}

- (id)copyWithZone:(NSZonePtr)_zone {
    let copy: id = msg_class![env; NSArray alloc];
    msg![env; copy initWithArray:this]
}
@end

// Special variant for use by CFArray with NULL callbacks: objects aren't
// necessarily Objective-C objects and won't be retained/released.
@implementation _touchHLE_NSArray_non_retaining: _touchHLE_NSArray

- (id)subarrayWithRange:(NSRange)range {
    let host = env.objc.borrow::<ArrayHostObject>(this);
    let (copy,cleanup,equal) = (host.cf_retain,host.cf_cleanup,host.cf_equal);
    let range = checked_slice(host.array.len().try_into().unwrap(),range);
    let mut items = host.array[range.start as usize..range.end as usize].to_vec();
    // A release-only table cannot independently own a second copy. Keep
    // the source alive for a nonempty slice rather than releasing twice.
    let borrow = copy.is_none() && (cleanup.is_some() || host.cf_source.is_some());
    let owner = (borrow && !items.is_empty()).then(|| retain(env,this));
    if let Some((allocator,callback)) = copy {
        for item in &mut items {
            *item = callback.call_from_host(env,(allocator,*item));
        }
    }
    let result = from_cf_values(env,items,copy,if borrow { None } else { cleanup },equal);
    env.objc.borrow_mut::<ArrayHostObject>(result).cf_source = owner;
    autorelease(env,result)
}

- (NSUInteger)indexOfObject:(id)object {
    let count: NSUInteger = msg![env; this count];
    let callback = env.objc.borrow::<ArrayHostObject>(this).cf_equal;
    for i in 0..count {
        let item: id = msg![env; this objectAtIndex:i];
        if item == object {
            return i;
        }
        if let Some(equal) = callback {
            let same: bool = equal.call_from_host(env,(item,object));
            if same { return i; }
        }
    }
    NSNotFound as NSUInteger
}

- (())dealloc {
    let state = env.objc.borrow_mut::<ArrayHostObject>(this);
    let owner = state.cf_source.take();
    if let Some((allocator, release)) = state.cf_cleanup.take() {
        for item in std::mem::take(&mut state.array) {
            () = release.call_from_host(env, (allocator, item));
        }
    }
    if let Some(source) = owner {
        release(env,source);
    }
    env.objc.dealloc_object(this, &mut env.mem)
}

@end

@implementation _touchHLE_NSArray_ObjectEnumerator: NSEnumerator

- (id)nextObject {
    let host_obj = env.objc.borrow_mut::<ObjectEnumeratorHostObject>(this);
    host_obj.iterator.next().unwrap_or(nil)
}

- (())dealloc {
    let host_obj = env.objc.borrow::<ObjectEnumeratorHostObject>(this);
    release(env, host_obj.array);
    env.objc.dealloc_object(this, &mut env.mem)
}

@end

// Our private subclass that is the single implementation of NSMutableArray for
// the time being.
@implementation _touchHLE_NSMutableArray: NSMutableArray

+ (id)allocWithZone:(NSZonePtr)_zone {
    let host_object = Box::new(ArrayHostObject {
        array: Vec::new(),
        cf_cleanup: None,
        cf_retain: None,
        cf_equal: None,
        cf_source: None,
    });
    env.objc.alloc_object(this, host_object, &mut env.mem)
}

- (id)initWithCapacity:(NSUInteger)capacity {
    env.objc.borrow_mut::<ArrayHostObject>(this).array.reserve(capacity as usize);
    this
}

- (id)initWithObjects:(id)first_obj, ...args {
    init_with_objects_inner(env, this, first_obj, args);
    this
}

- (id)initWithObjects:(ConstPtr<id>)objects_ptr count:(NSUInteger)count {
    let mut objects = Vec::new();
    for i in 0..count {
        let object: id = env.mem.read(objects_ptr + i);
        retain(env, object);
        objects.push(object);
    }
    env.objc.borrow_mut::<ArrayHostObject>(this).array = objects;
    this
}

- (id)initWithArray:(id)array { // NSArray*
    init_with_array_inner(env, this, array, false)
}
- (id)initWithArray:(id)array copyItems:(bool)copy_items {
    init_with_array_inner(env, this, array, copy_items)
}

// NSCoding implementation
- (id)initWithCoder:(id)coder {
    init_with_coder_inner(env, this, coder)
}
- (())encodeWithCoder:(id)coder {
    encode_with_coder_inner(env, this, coder)
}

// NSCopying implementation
- (id)copyWithZone:(NSZonePtr)_zone {
    let arr: id = msg_class![env; NSArray alloc];
    let array = env.objc.borrow::<ArrayHostObject>(this).array.clone();
    for &object in &array {
        retain(env, object);
    }
    env.objc.borrow_mut::<ArrayHostObject>(arr).array = array;
    arr
}

// NSMutableCopying implementation
- (id)mutableCopyWithZone:(NSZonePtr)_zone {
    mutable_copy_inner(env, this)
}

- (())dealloc {
    let host_object: &mut ArrayHostObject = env.objc.borrow_mut(this);
    let array = std::mem::take(&mut host_object.array);

    for object in array {
        release(env, object);
    }

    env.objc.dealloc_object(this, &mut env.mem)
}

- (id)objectEnumerator { // NSEnumerator*
    object_enumerator_inner(env, this)
}
- (id)reverseObjectEnumerator { // NSEnumerator*
    reverse_object_enumerator_inner(env, this)
}

- (())sortUsingFunction:(GuestFunction)comparator
                context:(MutVoidPtr)context {
    let host_object: &mut ArrayHostObject = env.objc.borrow_mut(this);
    let mut array = std::mem::take(&mut host_object.array);
    let len = array.len().try_into().unwrap();
    let mut user_data = (env, &mut array);
    qsort_generic(
        &mut user_data,
        len,
        &mut |(env, array), l, r| {
            let (l, r): (usize, usize) = (l.try_into().unwrap(), r.try_into().unwrap());
            comparator.call_from_host(env, (array[l], array[r], context))
        },
        &mut |(_, array), l, r| {
            let (l, r): (usize, usize) = (l.try_into().unwrap(), r.try_into().unwrap());
            array.swap(l, r);
        },
    );
    let (env, _) = user_data;
    env.objc.borrow_mut::<ArrayHostObject>(this).array = array;
}

- (())sortUsingComparator:(MutPtr<BlockLiteral>)comparator {
    assert!(!comparator.is_null());
    let invoke = env.mem.read(comparator).invoke;
    assert_ne!(invoke.addr_without_thumb_bit(), 0);

    let host_object: &mut ArrayHostObject = env.objc.borrow_mut(this);
    let mut array = std::mem::take(&mut host_object.array);
    let len = array.len().try_into().unwrap();
    let mut user_data = (env, &mut array);
    qsort_generic(
        &mut user_data,
        len,
        &mut |(env, array), l, r| {
            let (l, r): (usize, usize) = (l.try_into().unwrap(), r.try_into().unwrap());
            invoke.call_from_host(env, (comparator.cast_void(), array[l], array[r]))
        },
        &mut |(_, array), l, r| {
            let (l, r): (usize, usize) = (l.try_into().unwrap(), r.try_into().unwrap());
            array.swap(l, r);
        },
    );

    let (env, _) = user_data;
    env.objc.borrow_mut::<ArrayHostObject>(this).array = array;
}

- (())sortUsingSelector:(SEL)comparator {
    let host_object: &mut ArrayHostObject = env.objc.borrow_mut(this);
    let mut array = std::mem::take(&mut host_object.array);
    let len = array.len().try_into().unwrap();
    let mut user_data = (env, &mut array);
    qsort_generic(
        &mut user_data,
        len,
        &mut |(env, array), l, r| {
            let (l, r): (usize, usize) = (l.try_into().unwrap(), r.try_into().unwrap());
            let res: NSComparisonResult = msg_send(env, (array[l], comparator, array[r]));
            res
        },
        &mut |(_, array), l, r| {
            let (l, r): (usize, usize) = (l.try_into().unwrap(), r.try_into().unwrap());
            array.swap(l, r);
        },
    );

    let (env, _) = user_data;
    env.objc.borrow_mut::<ArrayHostObject>(this).array = array;
}

- (())sortUsingDescriptors:(id)descriptors { // NSArray<NSSortDescriptor*>*
    let descriptors = env.objc.borrow::<ArrayHostObject>(descriptors).array.clone();
    let host_object: &mut ArrayHostObject = env.objc.borrow_mut(this);
    let mut array = std::mem::take(&mut host_object.array);
    let len = array.len().try_into().unwrap();
    let mut user_data = (env, &mut array);
    qsort_generic(
        &mut user_data,
        len,
        &mut |(env, array), l, r| {
            let (l, r): (usize, usize) = (l.try_into().unwrap(), r.try_into().unwrap());
            for &descriptor in &descriptors {
                let res: NSComparisonResult =
                    msg![env; descriptor compareObject:(array[l]) toObject:(array[r])];
                if res != 0 {
                    return res;
                }
            }
            0
        },
        &mut |(_, array), l, r| {
            let (l, r): (usize, usize) = (l.try_into().unwrap(), r.try_into().unwrap());
            array.swap(l, r);
        },
    );

    let (env, _) = user_data;
    env.objc.borrow_mut::<ArrayHostObject>(this).array = array;
}

// NSFastEnumeration implementation
- (NSUInteger)countByEnumeratingWithState:(MutPtr<NSFastEnumerationState>)state
                                  objects:(MutPtr<id>)stackbuf
                                    count:(NSUInteger)len {
    // TODO: check that array wasn't mutated!
    if let Some(n) = storage_batch(env, this, state, stackbuf, len) {
        return n;
    }
    let count: NSUInteger = msg![env; this count];
    fast_enumeration_helper(env, this, |env, idx| {
        if idx < count {
            msg![env; this objectAtIndex:idx]
        } else {
            nil
        }
    }, state, stackbuf, len)
}

- (NSUInteger)count {
    env.objc.borrow::<ArrayHostObject>(this).array.len().try_into().unwrap()
}
- (id)objectAtIndex:(NSUInteger)index {
    // TODO: throw real exception rather than panic if out-of-bounds?
    let array = &env.objc.borrow::<ArrayHostObject>(this).array;
    if let Some(&object) = array.get(index as usize) { return object; }
    let count: NSUInteger = array.len().try_into().unwrap();
    if index >= count {
        env.diagnostic_array_event(
            "invalid-access",
            this.to_bits(),
            index,
            0,
            count,
            count,
        );
    }
    env.objc.borrow::<ArrayHostObject>(this).array[index as usize]
}

- (id)description {
    build_description(env, this)
}

// TODO: more mutation methods

- (())insertObject:(id)object
           atIndex:(NSUInteger)index {
    let before: NSUInteger = env.objc.borrow::<ArrayHostObject>(this).array.len().try_into().unwrap();
    retain(env, object);
    env.objc.borrow_mut::<ArrayHostObject>(this).array.insert(index as usize, object);
    env.diagnostic_array_event("insert", this.to_bits(), index, object.to_bits(), before, before + 1);
}

- (())addObject:(id)object {
    let before: NSUInteger = env.objc.borrow::<ArrayHostObject>(this).array.len().try_into().unwrap();
    retain(env, object);
    env.objc.borrow_mut::<ArrayHostObject>(this).array.push(object);
    env.diagnostic_array_event("add", this.to_bits(), before, object.to_bits(), before, before + 1);
}

- (())removeObject:(id)object {
    let mut to_remove = Vec::new();
    let count: NSUInteger = msg![env; this count];
    for i in 0..count {
        let curr_object: id = msg![env; this objectAtIndex:i];
        let equal: bool = msg![env; object isEqual:curr_object];
        if equal {
            to_remove.push(i);
        }
    }
    // TODO: runtime here is O(n^2), it could be O(n) instead
    // Preserve the original indexes while removing every equal object.
    for i in to_remove.into_iter().rev() {
        () = msg![env; this removeObjectAtIndex:i];
    }
}

- (())removeObjectIdenticalTo:(id)object {
    let mut to_remove = Vec::new();
    let count: NSUInteger = msg![env; this count];
    for i in 0..count {
        let current: id = msg![env; this objectAtIndex:i];
        if current == object {
            to_remove.push(i);
        }
    }
    for i in to_remove.into_iter().rev() {
        () = msg![env; this removeObjectAtIndex:i];
    }
}

- (())removeObjectAtIndex:(NSUInteger)index {
    remove_retained_item(env, this, index)
}

- (())removeObjectsInRange:(NSRange)range {
    let count: NSUInteger = msg![env; this count];
    let end = range
        .location
        .checked_add(range.length)
        .expect("removeObjectsInRange: range overflow");
    assert!(end <= count, "removeObjectsInRange: range out of bounds");

    // Validate the complete range before mutating. Descending removal keeps
    // every index meaningful and reuses the class cluster's ownership and
    // diagnostic behavior.
    for index in (range.location..end).rev() {
        () = msg![env; this removeObjectAtIndex:index];
    }
}

- (())replaceObjectAtIndex:(NSUInteger)index withObject:(id)obj {
    let count: NSUInteger = env.objc.borrow::<ArrayHostObject>(this).array.len().try_into().unwrap();
    retain(env, obj);
    let object = std::mem::replace(&mut env.objc.borrow_mut::<ArrayHostObject>(this).array[index as usize], obj);
    env.diagnostic_array_event("replace", this.to_bits(), index, obj.to_bits(), count, count);
    release(env, object);
}

- (())removeLastObject {
    // Apple's docs say this raises on an empty array, but it does nothing.
    let before: NSUInteger = env.objc.borrow::<ArrayHostObject>(this).array.len().try_into().unwrap();
    if let Some(object) = env.objc.borrow_mut::<ArrayHostObject>(this).array.pop() {
        env.diagnostic_array_event("remove-last", this.to_bits(), before - 1, object.to_bits(), before, before - 1);
        release(env, object)
    }
}

- (())removeAllObjects {
    let before: NSUInteger = env.objc.borrow::<ArrayHostObject>(this).array.len().try_into().unwrap();
    let host_object: &mut ArrayHostObject = env.objc.borrow_mut(this);
    let array = std::mem::take(&mut host_object.array);
    for object in array {
        release(env, object);
    }

    env.objc.borrow_mut::<ArrayHostObject>(this).array = Vec::new();
    env.diagnostic_array_event("remove-all", this.to_bits(), 0, 0, before, 0)
}

- (())removeObjectsInArray:(id)other { // NSArray*
    let other_count: NSUInteger = msg![env; other count];
    if other_count == 0 {
        return;
    }

    let host_object: &mut ArrayHostObject = env.objc.borrow_mut(this);
    let array = std::mem::take(&mut host_object.array);
    let before: NSUInteger = array.len().try_into().unwrap();

    // Since removing objects individually has to iterate the whole array
    // for each object (with [array removeObject:obj]), so this just saves some
    // runtime costs.
    let other_array_set: id = msg_class![env; NSSet alloc];
    let other_array_set: id = msg![env; other_array_set initWithArray:other];
    let mut new_array = Vec::with_capacity(array.len());
    for object in array {
        let contains: bool = msg![env; other_array_set containsObject:object];
        if contains {
            release(env, object);
        } else {
            new_array.push(object);
        }
    }

    let after: NSUInteger = new_array.len().try_into().unwrap();
    env.objc.borrow_mut::<ArrayHostObject>(this).array = new_array;
    env.diagnostic_array_event("remove-array", this.to_bits(), 0, other.to_bits(), before, after);
    release(env, other_array_set);
}

- (())removeObjectsAtIndexes:(id)indexes { // NSIndexSet*
    assert!(indexes != nil, "removeObjectsAtIndexes: requires a non-nil index set");

    // Validate the complete set before mutating so an invalid high index does
    // not leave the receiver partially changed. Removing in descending order
    // then preserves the meaning of every remaining original index.
    let last: NSUInteger = msg![env; indexes lastIndex];
    if last == NSNotFound as NSUInteger {
        return;
    }
    let count: NSUInteger = msg![env; this count];
    assert!(last < count, "removeObjectsAtIndexes: index out of range");

    let mut index = last;
    loop {
        () = msg![env; this removeObjectAtIndex:index];
        let previous: NSUInteger = msg![env; indexes indexLessThanIndex:index];
        if previous == NSNotFound as NSUInteger {
            break;
        }
        index = previous;
    }
}

@end

// Special variant for use by CFArray with NULL callbacks: objects aren't
// necessarily Objective-C objects and won't be retained/released.
@implementation _touchHLE_NSMutableArray_non_retaining: _touchHLE_NSMutableArray

- (id)subarrayWithRange:(NSRange)range {
    let host = env.objc.borrow::<ArrayHostObject>(this);
    let (copy, cleanup, equal) = (host.cf_retain, host.cf_cleanup, host.cf_equal);
    let indices = checked_slice(host.array.len().try_into().unwrap(), range);
    assert!(copy.is_some() || cleanup.is_none() || indices.is_empty(),
        "mutable release-only CFArray cannot transfer ownership to a slice");
    let mut items = host.array[indices.start as usize..indices.end as usize].to_vec();
    if let Some((allocator, callback)) = copy {
        for item in &mut items {
            *item = callback.call_from_host(env, (allocator, *item));
        }
    }
    let result = from_cf_values(env, items, copy, cleanup, equal);
    autorelease(env, result)
}

- (())dealloc {
    cf_clear(env, this);
    env.objc.dealloc_object(this, &mut env.mem)
}

- (())addObject:(id)object {
    let stored = cf_acquire(env, this, object);
    env.objc.borrow_mut::<ArrayHostObject>(this).array.push(stored);
}

- (())insertObject:(id)object atIndex:(NSUInteger)index {
    assert!(index as usize <= env.objc.borrow::<ArrayHostObject>(this).array.len());
    let stored = cf_acquire(env, this, object);
    env.objc.borrow_mut::<ArrayHostObject>(this).array.insert(index as usize, stored);
}

- (())removeObjectAtIndex:(NSUInteger)index {
    let old = env.objc.borrow_mut::<ArrayHostObject>(this).array.remove(index as usize);
    cf_dispose(env, this, old);
}

- (())replaceObjectAtIndex:(NSUInteger)index withObject:(id)obj {
    assert!((index as usize) < env.objc.borrow::<ArrayHostObject>(this).array.len());
    let stored = cf_acquire(env, this, obj);
    let old = std::mem::replace(&mut env.objc.borrow_mut::<ArrayHostObject>(this).array[index as usize], stored);
    cf_dispose(env, this, old);
}

- (())removeLastObject {
    let item = env.objc.borrow_mut::<ArrayHostObject>(this).array.pop();
    if let Some(item) = item { cf_dispose(env, this, item); }
}

- (())removeAllObjects {
    cf_clear(env, this)
}

- (())exchangeObjectAtIndex:(NSUInteger)first withObjectAtIndex:(NSUInteger)second {
    env.objc.borrow_mut::<ArrayHostObject>(this).array.swap(first as usize, second as usize);
}

- (NSUInteger)indexOfObject:(id)object {
    let count: NSUInteger = msg![env; this count];
    for i in 0..count {
        if cf_matches(env, this, i, object) { return i; }
    }
    NSNotFound as NSUInteger
}

- (())removeObject:(id)object {
    let count: NSUInteger = msg![env; this count];
    let indices: Vec<_> = (0..count).filter(|&i| cf_matches(env, this, i, object)).collect();
    for i in indices.into_iter().rev() {
        () = msg![env; this removeObjectAtIndex:i];
    }
}

@end

};

pub(crate) fn configure_cf_array(env: &mut Environment, array: id,
    copy: Option<(CFAllocatorRef, GuestFunction)>,
    cleanup: Option<(CFAllocatorRef, GuestFunction)>, equal: Option<GuestFunction>) {
    let host = env.objc.borrow_mut::<ArrayHostObject>(array);
    host.cf_retain = copy;
    host.cf_cleanup = cleanup;
    host.cf_equal = equal;
}

fn cf_matches(env: &mut Environment, array: id, i: NSUInteger, object: id) -> bool {
    let host = env.objc.borrow::<ArrayHostObject>(array);
    let item = host.array[i as usize];
    let equal = host.cf_equal;
    item == object || equal.is_some_and(|f| f.call_from_host(env, (item, object)))
}

fn cf_acquire(env: &mut Environment, array: id, item: id) -> id {
    let copy = env.objc.borrow::<ArrayHostObject>(array).cf_retain;
    match copy {
        Some((allocator, f)) => f.call_from_host(env, (allocator, item)),
        None => item,
    }
}

fn cf_dispose(env: &mut Environment, array: id, item: id) {
    let cleanup = env.objc.borrow::<ArrayHostObject>(array).cf_cleanup;
    if let Some((allocator, f)) = cleanup {
        () = f.call_from_host(env, (allocator, item));
    }
}

fn cf_clear(env: &mut Environment, array: id) {
    let items = std::mem::take(&mut env.objc.borrow_mut::<ArrayHostObject>(array).array);
    for item in items { cf_dispose(env, array, item); }
}

// Callback arrays can contain raw non-object pointers. In particular a
// release-only table transfers ownership without an implicit retain.
pub(crate) fn from_cf_values(env: &mut Environment, items: Vec<id>,
    copy: Option<(CFAllocatorRef, GuestFunction)>,
    cleanup: Option<(CFAllocatorRef, GuestFunction)>, equal: Option<GuestFunction>) -> id {
    let result: id = msg_class![env; _touchHLE_NSArray_non_retaining alloc];
    let host = env.objc.borrow_mut::<ArrayHostObject>(result);
    host.array = items;
    host.cf_cleanup = cleanup;
    host.cf_retain = copy;
    host.cf_equal = equal;
    result
}

fn checked_slice(count: NSUInteger, range: NSRange) -> std::ops::Range<NSUInteger> {
    let start = range.location;
    let end = start.checked_add(range.length).expect("subarrayWithRange: range overflow");
    assert!(end <= count, "subarrayWithRange: range out of bounds");
    start..end
}

fn array_slice(env: &mut Environment, array: id, range: NSRange, retaining: bool) -> id {
    let count: NSUInteger = msg![env; array count];
    let mut items = Vec::new();
    for index in checked_slice(count, range) {
        let object: id = msg![env; array objectAtIndex:index];
        items.push(if retaining { retain(env, object) } else { object });
    }
    let result = if retaining {
        from_vec(env, items)
    } else {
        let result: id = msg_class![env; _touchHLE_NSArray_non_retaining alloc];
        env.objc.borrow_mut::<ArrayHostObject>(result).array = items;
        result
    };
    autorelease(env, result)
}

/// Shortcut for host code, roughly equivalent to
/// `[[NSArray alloc] initWithObjects:count]` but without copying.
/// The elements should already be "retained by" the `Vec`.
pub fn from_vec(env: &mut Environment, objects: Vec<id>) -> id {
    let array: id = msg_class![env; NSArray alloc];
    env.objc.borrow_mut::<ArrayHostObject>(array).array = objects;
    array
}

/// Shortcut for host code, roughly equivalent to
/// `[[NSMutableArray alloc] initWithObjects:count]` but without copying.
/// The elements should already be "retained by" the `Vec`.
pub fn mutable_from_vec(env: &mut Environment, objects: Vec<id>) -> id {
    let array: id = msg_class![env; NSMutableArray alloc];
    env.objc.borrow_mut::<ArrayHostObject>(array).array = objects;
    array
}

/// A helper to build a description NSString
/// for a NSArray or a NSMutableArray.
fn build_description(env: &mut Environment, arr: id) -> id {
    // According to docs, this description should be formatted as property list.
    // But by the same docs, it's meant to be used for debugging purposes only.
    let desc: id = msg_class![env; NSMutableString new];
    let prefix: id = ns_string::from_rust_string(env, "(\n".to_string());
    () = msg![env; desc appendString:prefix];
    release(env, prefix);
    let values: Vec<id> = env.objc.borrow_mut::<ArrayHostObject>(arr).array.clone();
    for value in values {
        let value_desc: id = msg![env; value description];
        // TODO: respect nesting and padding
        let format = format!("\t{},\n", ns_string::to_rust_string(env, value_desc));
        let format = ns_string::from_rust_string(env, format);
        () = msg![env; desc appendString:format];
        release(env, format);
    }
    let suffix: id = ns_string::from_rust_string(env, ")".to_string());
    () = msg![env; desc appendString:suffix];
    release(env, suffix);
    let desc_imm = msg![env; desc copy];
    release(env, desc);
    autorelease(env, desc_imm)
}

/// A shared objectEnumerator helper method.
fn object_enumerator_inner(env: &mut Environment, arr: id) -> id {
    let array_host_object: &mut ArrayHostObject = env.objc.borrow_mut(arr);
    let vec = array_host_object.array.to_vec();
    object_enumerator_inner_helper(env, arr, vec)
}

/// A shared reverseObjectEnumerator helper method.
fn reverse_object_enumerator_inner(env: &mut Environment, arr: id) -> id {
    let array_host_object: &mut ArrayHostObject = env.objc.borrow_mut(arr);
    // TODO: avoid copying?
    let vec = array_host_object
        .array
        .iter()
        .rev()
        .cloned()
        .collect::<Vec<_>>();
    object_enumerator_inner_helper(env, arr, vec)
}

fn object_enumerator_inner_helper(env: &mut Environment, arr: id, vec: Vec<id>) -> id {
    let host_object = Box::new(ObjectEnumeratorHostObject {
        array: arr,
        iterator: vec.into_iter(),
    });
    retain(env, arr);
    let class = env
        .objc
        .get_known_class("_touchHLE_NSArray_ObjectEnumerator", &mut env.mem);
    let enumerator = env.objc.alloc_object(class, host_object, &mut env.mem);
    autorelease(env, enumerator)
}

fn remove_retained_item(env: &mut Environment, this: id, index: NSUInteger) {
    let before: NSUInteger = env.objc.borrow::<ArrayHostObject>(this).array.len().try_into().unwrap();
    let object = env.objc.borrow_mut::<ArrayHostObject>(this).array.remove(index as usize);
    env.diagnostic_array_event("remove", this.to_bits(), index, object.to_bits(), before, before - 1);
    release(env, object)
}

pub(super) fn split_fields(env: &mut Environment, objects: Vec<id>) -> id {
    let array: id = msg_class![env; _touchHLE_SplitFields alloc];
    env.objc.borrow_mut::<ArrayHostObject>(array).array = objects;
    array
}

fn mutable_copy_inner(env: &mut Environment, arr: id) -> id {
    let mut_arr: id = msg_class![env; NSMutableArray alloc];
    let array = env.objc.borrow::<ArrayHostObject>(arr).array.clone();
    for &object in &array {
        retain(env, object);
    }
    env.objc.borrow_mut::<ArrayHostObject>(mut_arr).array = array;
    mut_arr
}

fn init_with_coder_inner(env: &mut Environment, arr: id, coder: id) -> id {
    let class: Class = msg![env; coder class];
    let keyed_unarch_class: Class = msg_class![env; NSKeyedUnarchiver class];
    let nib_archive_class: Class = msg_class![env; _touchHLE_NIBArchiveDecoder class];
    // It seems that every NSArray item in an NSKeyedArchiver plist looks like:
    // {
    //   "$class" => (uid of NSArray class goes here),
    //   "NS.objects" => [
    //     // objects here
    //   ]
    // }
    // Presumably we need to call a `decodeFooBarForKey:` method on the NSCoder
    // here, passing in an NSString for "NS.objects". There is no method for
    // arrays though (maybe it's `decodeObjectForKey:`), and in any case
    // allocating an NSString here would be inconvenient, so let's just take a
    // shortcut.
    let objects = if env.objc.class_is_subclass_of(class, keyed_unarch_class) {
        ns_keyed_unarchiver::decode_current_array(env, coder)
    } else if env.objc.class_is_subclass_of(class, nib_archive_class) {
        _nib_archive_decoder::decode_current_array(env, coder)
    } else {
        unimplemented!()
    };

    let host_object: &mut ArrayHostObject = env.objc.borrow_mut(arr);
    assert!(host_object.array.is_empty());
    host_object.array = objects; // objects are already retained
    arr
}

fn encode_with_coder_inner(env: &mut Environment, arr: id, coder: id) {
    let host_obj: ArrayHostObject = std::mem::take(env.objc.borrow_mut(arr));
    let mut encoded_vals = vec![];
    for v in &host_obj.array {
        // TODO: support other type of coders, not only NSKeyedArchiver
        let vv = encode_object(env, coder, *v);
        encoded_vals.push(plist::Value::Uid(vv));
    }
    *env.objc.borrow_mut(arr) = host_obj;

    let scope = get_value_to_encode_for_current_key(env, coder);
    scope.insert("NS.objects".to_string(), plist::Value::Array(encoded_vals));
}

/// Helper for initWithObjects.
fn init_with_objects_inner(env: &mut Environment, arr: id, first_obj: id, args: DotDotDot) {
    let objects = collect_nil_terminated_objects(env, first_obj, args);
    env.objc.borrow_mut::<ArrayHostObject>(arr).array = objects;
}

fn collect_nil_terminated_objects(
    env: &mut Environment,
    first_obj: id,
    args: DotDotDot,
) -> Vec<id> {
    if first_obj.is_null() {
        return Vec::new();
    }
    retain(env, first_obj);
    let mut objects = vec![first_obj];
    let mut varargs = args.start();
    loop {
        let next_arg: id = varargs.next(env);
        if next_arg.is_null() {
            break;
        }
        retain(env, next_arg);
        objects.push(next_arg);
    }
    objects
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(windows)]
    fn phase28_array_url_writer_round_trip_and_replace() {
        let host = std::env::temp_dir().join(format!(
            "phase28-url-{}-{}", std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        std::fs::create_dir(&host).unwrap();
        let env = &mut Environment::new_fake_for_test_with_thread();
        *env.fs = crate::fs::Fs::new_fake_fs_with_writable_host_root(&host);
        let stack = env.mem.alloc(0x10000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let path = ns_string::get_static_str(env, "/level list.plist");
        let url: id = msg_class![env; NSURL fileURLWithPath:path];
        let value = ns_string::get_static_str(env, "first");
        let fixed: id = msg_class![env; NSArray arrayWithObject:value];
        let editable: id = msg_class![env; NSMutableArray arrayWithObject:value];
        () = msg![env; editable addObject:value];
        for (array, atomic, expected) in [(fixed, false, 1u32), (editable, true, 2u32)] {
            let saved: bool = msg![env; array writeToURL:url atomically:atomic];
            assert!(saved);
            let loaded: id = msg_class![env; NSArray arrayWithContentsOfURL:url];
            let count: u32 = msg![env; loaded count];
            assert_eq!(count, expected);
            let first: id = msg![env; loaded objectAtIndex:0u32];
            assert_eq!(ns_string::to_rust_string(env, first), "first");
        }
        () = msg![env; pool drain];
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = 0;
        env.mem.free(stack);
        std::fs::remove_file(host.join("level list.plist")).unwrap();
        std::fs::remove_dir(host).unwrap();
    }

    #[test]
    fn phase28_array_url_writer_rejects_nil_and_remote_for_both_classes() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let text = ns_string::get_static_str(env, "https://example.invalid/levels.plist");
        let url: id = msg_class![env; NSURL URLWithString:text];
        assert_ne!(url, nil);
        let fixed: id = msg_class![env; NSArray array];
        let editable: id = msg_class![env; NSMutableArray array];
        for array in [fixed, editable] {
            assert_ne!(array, nil);
            for destination in [nil, url] {
                for atomic in [true, false] {
                    let ok: bool = msg![env; array writeToURL:destination atomically:atomic];
                    assert!(!ok);
                }
            }
        }
        () = msg![env; pool drain];
    }

    #[test]
    fn phase28_collection_kvc_dispatches_to_members_and_preserves_lifetime() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let first: id = msg_class![env; NSMutableDictionary new];
        let last: id = msg_class![env; NSMutableDictionary new];
        let key = ns_string::get_static_str(env, "name");
        let value = ns_string::get_static_str(env, "label");
        let set: id = msg_class![env; NSMutableSet new];
        () = msg![env; set addObject:first];
        () = msg![env; set setValue:value forKey:key];
        let actual: id = msg![env; first objectForKey:key];
        assert_eq!(actual, value);
        let items = vec![retain(env, first), retain(env,last), retain(env,first)];
        let array = mutable_from_vec(env, items);
        () = msg![env; array setValue:value forKey:key];
        let actual: id = msg![env; last objectForKey:key];
        assert_eq!(actual, value);
        () = msg![env; array setValue:nil forKey:key];
        for obj in [first,last] {
            let actual: id = msg![env; obj objectForKey:key];
            assert_eq!(actual,nil);
        }
        release(env,set);
        release(env,array);
        release(env,pool);
        for object in [first,last] {
            assert_eq!(env.objc.get_refcount(object).get(),1);
            release(env,object);
        }
    }

    #[test]
    fn phase28_array_range_replace_can_grow_from_self_and_shrink() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let stack = env.mem.alloc(0x1000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x1000;
        let a: id = msg_class![env; NSObject new];
        let b: id = msg_class![env; NSObject new];
        let items = vec![retain(env, a), retain(env, b)];
        let dest = mutable_from_vec(env, items);
        let r = NSRange { location: 1, length: 1 };
        () = msg![env; dest replaceObjectsInRange:r withObjectsFromArray:dest];
        for (i, object) in [a, a, b].into_iter().enumerate() {
            let actual: id = msg![env; dest objectAtIndex:(i as NSUInteger)];
            assert_eq!(actual, object);
        }
        let empty = from_vec(env, vec![]);
        let r = NSRange { location: 0, length: 2 };
        () = msg![env; dest replaceObjectsInRange:r withObjectsFromArray:empty];
        let count: NSUInteger = msg![env; dest count];
        assert_eq!(count, 1);
        assert_eq!(env.objc.get_refcount(a).get(), 1);
        assert_eq!(env.objc.get_refcount(b).get(), 2);
        for item in [dest, empty, a, b] { release(env, item); }
    }

    #[test]
    fn phase28_set_array_snapshots_owned_source_and_preserves_order() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let a: id = msg_class![env; NSObject new];
        let b: id = msg_class![env; NSObject new];
        let items = vec![retain(env, b), retain(env, a), retain(env, b)];
        let source = from_vec(env, items);
        let items = vec![source, retain(env, a)];
        let dest = mutable_from_vec(env, items);
        () = msg![env; dest setArray:source];
        () = msg![env; dest setArray:dest];
        let count: NSUInteger = msg![env; dest count];
        assert_eq!(count, 3);
        for (index, expected) in [b, a, b].into_iter().enumerate() {
            let index = index as u32;
            let item: id = msg![env; dest objectAtIndex:index];
            assert_eq!(item, expected);
        }
        assert_eq!(env.objc.get_refcount(b).get(), 3);
        assert_eq!(env.objc.get_refcount(a).get(), 2);
        let empty = from_vec(env, vec![]);
        () = msg![env; dest setArray:empty];
        let count: NSUInteger = msg![env; dest count];
        assert_eq!(count, 0);
        assert_eq!(env.objc.get_refcount(b).get(), 1);
        assert_eq!(env.objc.get_refcount(a).get(), 1);
        for item in [dest, empty, a, b] {
            release(env, item);
        }
    }

    #[test]
    fn phase28_paths_matching_extensions_preserves_input_order_and_ownership() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let paths: Vec<_> = ["folder.ext/a.lvl", "test.lvl.bak", "stage.2.lvl", "noextension", "a.dat"]
            .into_iter().map(|s| ns_string::from_rust_string(env, s.into())).collect();
        let expected = [paths[0], paths[2], paths[4], paths[0]];
        let mut files = paths;
        files.push(retain(env, expected[0]));
        let source = mutable_from_vec(env, files);
        let extensions = ["dat","lvl","lvl"].into_iter()
            .map(|s| ns_string::from_rust_string(env, s.into())).collect();
        let types = from_vec(env, extensions);
        let result: id = msg![env; source pathsMatchingExtensions:types];
        let empty: id = msg_class![env; NSArray array];
        let none: id = msg![env; source pathsMatchingExtensions:empty];
        let count: NSUInteger = msg![env; none count];
        assert_eq!(count, 0);
        retain(env, result);
        release(env, source);
        release(env, types);
        () = msg![env; pool drain];
        let count: NSUInteger = msg![env; result count];
        assert_eq!(count, 4);
        for (index, item) in expected.into_iter().enumerate() {
            let index = index as u32;
            let path: id = msg![env; result objectAtIndex:index];
            assert_eq!(path, item);
        }
        assert_eq!(env.objc.get_refcount(expected[0]).get(), 2);
        release(env, result);
    }

    #[test]
    fn phase28_array_storage_batch_keeps_order_and_cursor() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let a: id = msg_class![env; NSObject new];
        let b: id = msg_class![env; NSObject new];
        assert!(!crate::objc::has_plain_array_storage(env, a));
        for mutable in [false,true] {
            let items = [a,b,a].into_iter().map(|o| retain(env,o)).collect();
            let array = if mutable { mutable_from_vec(env,items) } else { from_vec(env,items) };
            let state = env.mem.alloc(32).cast::<NSFastEnumerationState>();
            env.mem.bytes_at_mut(state.cast(), 32).fill(0);
            let buf = env.mem.alloc(8).cast::<id>();
            assert_eq!(storage_batch(env,array,state,buf,0),Some(0));
            assert_eq!(storage_batch(env,array,state,buf,2),Some(2));
            assert_eq!((env.mem.read(buf),env.mem.read(buf+1)),(a,b));
            assert_eq!(storage_batch(env,array,state,buf,2),Some(1));
            assert_eq!(env.mem.read(buf),a);
            assert_eq!(storage_batch(env,array,state,buf,2),Some(0));
            let result = env.mem.read(state);
            let (idx, ptr, mutation) = (result.state, result.items_ptr, result.mutations_ptr);
            assert_eq!((idx, ptr, mutation),(3,buf,array.cast()));
            env.mem.free(state.cast());
            env.mem.free(buf.cast());
            release(env,array);
        }
        release(env,a);
        release(env,b);
    }

    #[test]
    fn phase18_mutable_slice_snapshot_and_ownership() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let a: id = msg_class![env; NSObject new];
        let b: id = msg_class![env; NSObject new];
        let owned = [a, b, a, b, b].into_iter().map(|o| retain(env, o)).collect();
        let source = mutable_from_vec(env, owned);
        let range = NSRange { location: 0, length: 4 };
        let result: id = msg![env; source subarrayWithRange:range];
        let end = NSRange { location: 5, length: 0 };
        let empty: id = msg![env; source subarrayWithRange:end];
        let count: NSUInteger = msg![env; empty count];
        assert_eq!(count, 0);
        () = msg![env; source removeAllObjects];
        release(env, source);
        let count: NSUInteger = msg![env; result count];
        assert_eq!(count, 4);
        for (index, expected) in [a, b, a, b].into_iter().enumerate() {
            let i = index as u32;
            let found: id = msg![env; result objectAtIndex:i];
            assert_eq!(found, expected);
        }
        assert_eq!(env.objc.get_refcount(a).get(), 3);
        assert_eq!(env.objc.get_refcount(b).get(), 3);
        let middle = NSRange { location: 1, length: 2 };
        let second: id = msg![env; result subarrayWithRange:middle];
        let first: id = msg![env; second objectAtIndex:0u32];
        assert_eq!(first, b);
        release(env, pool);
        for o in [a, b] {
            assert_eq!(env.objc.get_refcount(o).get(), 1);
            release(env, o);
        }
    }

    #[test]
    fn phase18_slice_range_and_raw_pointers() {
        for (location, length) in [(6, 0), (5, 1), (1, u32::MAX), (u32::MAX, 2)] {
            assert!(std::panic::catch_unwind(|| checked_slice(5, NSRange { location, length })).is_err());
        }
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let src: id = msg_class![env; _touchHLE_NSMutableArray_non_retaining new];
        let raw: id = env.mem.alloc(4).cast();
        () = msg![env; src addObject:raw];
        let r = NSRange { location: 0, length: 1 };
        let slice: id = msg![env; src subarrayWithRange:r];
        release(env, src);
        let copy: id = msg![env; slice subarrayWithRange:r];
        let object: id = msg![env; copy objectAtIndex:0u32];
        assert_eq!(object, raw);
        let selector = env.objc.register_host_selector("addObject:".to_owned(), &mut env.mem);
        let writable: bool = msg![env; copy respondsToSelector:selector];
        assert!(!writable);
        release(env, pool);
        env.mem.free(raw.cast());
    }

    #[test]
    fn development_256_mutable_array_inherits_sorted_array_using_descriptors() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let array: id = msg_class![env; NSMutableArray array];
        let descriptors: id = msg_class![env; NSArray array];
        let selector = env
            .objc
            .lookup_selector("sortedArrayUsingDescriptors:")
            .unwrap();
        let responds: bool = msg![env; array respondsToSelector:selector];
        assert!(responds);
        let sorted: id = msg![env; array sortedArrayUsingDescriptors:descriptors];
        let count: NSUInteger = msg![env; sorted count];
        assert_eq!(count, 0);
        release(env, pool);
    }
    use crate::cpu::Cpu;
    use crate::frameworks::foundation::ns_string::to_rust_string;
    use crate::mem::ConstVoidPtr;

    #[test]
    fn development_255_init_with_objects_stops_when_first_object_is_nil() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let array: id = msg_class![env; NSArray alloc];

        // A nil first object terminates the Objective-C varargs list. The next
        // register is deliberately not an object and must never be inspected.
        env.cpu.regs_mut()[3] = 0x0003_0144;
        let stack_pointer = ConstVoidPtr::from_bits(env.cpu.regs()[Cpu::SP]);
        let args = DotDotDot::for_test(3, stack_pointer);
        init_with_objects_inner(env, array, nil, args);

        let count: NSUInteger = msg![env; array count];
        assert_eq!(count, 0);
        release(env, array);
    }

    #[test]
    fn development_255_array_subclass_allocation_preserves_requested_identity() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let subclass = env
            .objc
            .get_known_class("_touchHLE_NSArray_non_retaining", &mut env.mem);
        let object = alloc_array_class_cluster_member(env, subclass, MutVoidPtr::null());
        let actual_class: Class = msg![env; object class];
        assert_eq!(actual_class, subclass);
        assert!(env
            .objc
            .get_host_object(object)
            .unwrap()
            .as_any()
            .is::<TrivialHostObject>());
        env.objc.dealloc_object(object, &mut env.mem);
    }

    #[test]
    fn development_255_mutable_array_subclass_allocation_preserves_requested_identity() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let subclass = env
            .objc
            .get_known_class("_touchHLE_NSMutableArray_non_retaining", &mut env.mem);
        let object = alloc_mutable_array_class_cluster_member(env, subclass, MutVoidPtr::null());
        let actual_class: Class = msg![env; object class];
        assert_eq!(actual_class, subclass);
        assert!(env
            .objc
            .get_host_object(object)
            .unwrap()
            .as_any()
            .is::<TrivialHostObject>());
        env.objc.dealloc_object(object, &mut env.mem);
    }

    #[test]
    fn development_255_mutable_array_inherits_sorted_array_selector() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let selector = env
            .objc
            .register_host_selector("sortedArrayUsingSelector:".to_owned(), &mut env.mem);
        let mutable_class = env.objc.get_known_class("NSMutableArray", &mut env.mem);
        assert!(env.objc.class_has_method(mutable_class, selector));
    }

    #[test]
    fn development_255_mutable_array_exchange_contract() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let first = ns_string::from_rust_string(env, "first".to_owned());
        let second = ns_string::from_rust_string(env, "second".to_owned());
        let array: id = msg_class![env; NSMutableArray arrayWithObject:first];
        () = msg![env; array addObject:second];
        () = msg![env; array exchangeObjectAtIndex:0u32 withObjectAtIndex:1u32];
        let zero: id = msg![env; array objectAtIndex:0u32];
        let one: id = msg![env; array objectAtIndex:1u32];
        assert_eq!(zero, second);
        assert_eq!(one, first);
    }

    #[test]
    fn development_255_array_block_enumeration_selector_is_exposed() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let selector = env
            .objc
            .register_host_selector("enumerateObjectsUsingBlock:".to_owned(), &mut env.mem);
        let class = env.objc.get_known_class("NSArray", &mut env.mem);
        assert!(env.objc.class_has_method(class, selector));
    }

    #[test]
    fn development_255_array_block_enumeration_preserves_order_and_stop() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let first = ns_string::from_rust_string(&mut env, "first".to_owned());
        let second = ns_string::from_rust_string(&mut env, "second".to_owned());
        let third = ns_string::from_rust_string(&mut env, "third".to_owned());
        let array = from_vec(&mut env, vec![first, second, third]);
        let mut visited = Vec::new();

        enumerate_objects_using(&mut env, array, |_env, object, index| {
            visited.push((object, index));
            index == 1
        });

        assert_eq!(visited, vec![(first, 0), (second, 1)]);
    }

    fn panic_text(payload: &(dyn std::any::Any + Send)) -> &str {
        payload
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| payload.downcast_ref::<&str>().copied())
            .unwrap_or("<non-string panic>")
    }

    #[test]
    fn trenches_selector_snapshot_handles_empty_singleton_and_nonmutating_arrays() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let empty = mutable_from_vec(env, vec![]);
        let object: id = msg_class![env; NSObject new];
        let immutable_owned = retain(env, object);
        let immutable = from_vec(env, vec![immutable_owned]);
        let mutable_owned = retain(env, object);
        let mutable = mutable_from_vec(env, vec![mutable_owned]);
        let retain_selector = env
            .objc
            .register_host_selector("retain".to_owned(), &mut env.mem);

        () = msg![env; empty makeObjectsPerformSelector:retain_selector];
        let baseline = env.objc.get_refcount(object).get();
        () = msg![env; immutable makeObjectsPerformSelector:retain_selector];
        () = msg![env; mutable makeObjectsPerformSelector:retain_selector];
        assert_eq!(env.objc.get_refcount(object).get(), baseline + 2);

        // Balance the two retains performed by the callback selector.
        release(env, object);
        release(env, object);
        release(env, mutable);
        release(env, immutable);
        release(env, empty);
        release(env, object);
    }

    #[test]
    fn trenches_selector_snapshot_preserves_duplicate_positions_and_removed_targets() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let array: id = msg_class![env; NSMutableArray new];
        for _ in 0..4 {
            () = msg![env; array addObject:array];
        }
        assert_eq!(env.objc.get_refcount(array).get(), 5);
        let remove_last_selector = env
            .objc
            .register_host_selector("removeLastObject".to_owned(), &mut env.mem);

        () = msg![env; array makeObjectsPerformSelector:remove_last_selector];

        let count: NSUInteger = msg![env; array count];
        assert_eq!(count, 0);
        assert_eq!(env.objc.get_refcount(array).get(), 1);
        release(env, array);
    }

    #[test]
    fn trenches_selector_snapshot_balances_remove_later_ownership() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let objects: Vec<id> = (0..3).map(|_| msg_class![env; NSObject new]).collect();
        let first_owned = retain(env, objects[0]);
        let first = mutable_from_vec(env, vec![first_owned]);
        let third_owned = retain(env, objects[1]);
        let third = mutable_from_vec(env, vec![third_owned]);
        let fourth_owned = retain(env, objects[2]);
        let fourth = mutable_from_vec(env, vec![fourth_owned]);
        let receiver = mutable_from_vec(env, vec![]);
        () = msg![env; receiver addObject:first];
        () = msg![env; receiver addObject:receiver];
        () = msg![env; receiver addObject:third];
        () = msg![env; receiver addObject:fourth];
        let remove_last_selector = env
            .objc
            .register_host_selector("removeLastObject".to_owned(), &mut env.mem);

        // The second original callback is the receiver itself, so it removes
        // the fourth callback target before that target's turn.
        () = msg![env; receiver makeObjectsPerformSelector:remove_last_selector];

        let count: NSUInteger = msg![env; receiver count];
        assert_eq!(count, 3);
        let first_after: id = msg![env; receiver objectAtIndex:0u32];
        let second_after: id = msg![env; receiver objectAtIndex:1u32];
        let third_after: id = msg![env; receiver objectAtIndex:2u32];
        assert_eq!(
            (first_after, second_after, third_after),
            (first, receiver, third)
        );
        for &object in &objects {
            assert_eq!(env.objc.get_refcount(object).get(), 1);
        }
        assert_eq!(env.objc.get_refcount(fourth).get(), 1);

        () = msg![env; receiver removeAllObjects];
        assert_eq!(env.objc.get_refcount(receiver).get(), 1);
        assert_eq!(env.objc.get_refcount(first).get(), 1);
        assert_eq!(env.objc.get_refcount(third).get(), 1);
        release(env, receiver);
        release(env, fourth);
        release(env, third);
        release(env, first);
        for object in objects {
            release(env, object);
        }
    }

    #[test]
    fn trenches_selector_snapshot_cleans_partial_capture_and_preserves_failure() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let object: id = msg_class![env; NSObject new];
        let baseline = env.objc.get_refcount(object).get();
        let invalid = id::from_bits(0xdead_bee0);
        let object_owned = retain(env, object);
        let array = from_vec(env, vec![object_owned, invalid]);
        let retain_selector = env
            .objc
            .register_host_selector("retain".to_owned(), &mut env.mem);

        let failure = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            () = msg![env; array makeObjectsPerformSelector:retain_selector];
        }))
        .expect_err("invalid second identity must interrupt capture");

        assert_ne!(panic_text(failure.as_ref()), "<non-string panic>");
        assert_eq!(env.objc.get_refcount(object).get(), baseline + 1);
        // The deliberately invalid array cannot be safely deallocated; the
        // fake test environment is discarded after verifying capture cleanup.
        release(env, object);
    }

    #[test]
    fn trenches_selector_snapshot_cleans_callback_unwind_and_preserves_failure() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let first: id = msg_class![env; NSArray new];
        let second: id = msg_class![env; NSObject new];
        let first_owned = retain(env, first);
        let second_owned = retain(env, second);
        let array = from_vec(env, vec![first_owned, second_owned]);
        let first_baseline = env.objc.get_refcount(first).get();
        let second_baseline = env.objc.get_refcount(second).get();
        let count_selector = env
            .objc
            .register_host_selector("count".to_owned(), &mut env.mem);

        let failure = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            () = msg![env; array makeObjectsPerformSelector:count_selector];
        }))
        .expect_err("NSObject must preserve its missing-selector failure");

        assert!(panic_text(failure.as_ref()).contains("does not respond to selector \"count\""));
        assert_eq!(env.objc.get_refcount(first).get(), first_baseline);
        assert_eq!(env.objc.get_refcount(second).get(), second_baseline);
        release(env, array);
        release(env, first);
        release(env, second);
    }

    #[test]
    fn trenches_selector_snapshot_leaves_with_object_and_strict_bounds_unchanged() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let first: id = msg_class![env; NSObject new];
        let second: id = msg_class![env; NSObject new];
        let first_owned = retain(env, first);
        let second_owned = retain(env, second);
        let array = from_vec(env, vec![first_owned, second_owned]);
        let is_equal_selector = env
            .objc
            .register_host_selector("isEqual:".to_owned(), &mut env.mem);

        () = msg![env; array makeObjectsPerformSelector:is_equal_selector withObject:first];

        let failure = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _: id = msg![env; array objectAtIndex:2u32];
        }));
        assert!(
            failure.is_err(),
            "out-of-range access must remain a failure"
        );
        release(env, array);
        release(env, first);
        release(env, second);
    }

    #[test]
    fn singleton_factories_preserve_mutability_and_element_ownership() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let first: id = msg_class![env; NSObject new];
        let second: id = msg_class![env; NSObject new];
        let mutable: id = msg_class![env; NSMutableArray arrayWithObject:first];
        let immutable: id = msg_class![env; NSArray arrayWithObject:first];
        let mutable_class: Class = msg_class![env; NSMutableArray class];
        let is_mutable: bool = msg![env; mutable isKindOfClass:mutable_class];
        let is_immutable_mutable: bool = msg![env; immutable isKindOfClass:mutable_class];
        assert!(is_mutable);
        assert!(!is_immutable_mutable);
        // The GDataXML children path appends a second node to a singleton.
        () = msg![env; mutable addObject:second];
        let count: NSUInteger = msg![env; mutable count];
        assert_eq!(count, 2);
        let count: NSUInteger = msg![env; immutable count];
        assert_eq!(count, 1);
        let actual: id = msg![env; mutable objectAtIndex:0u32];
        assert_eq!(actual, first);
        let actual: id = msg![env; mutable objectAtIndex:1u32];
        assert_eq!(actual, second);
        assert_eq!(env.objc.get_refcount(first).get(), 3);
        assert_eq!(env.objc.get_refcount(second).get(), 2);
        retain(env, mutable);
        release(env, pool);
        assert_eq!(env.objc.get_refcount(first).get(), 2);
        () = msg![env; mutable removeAllObjects];
        assert_eq!(env.objc.get_refcount(first).get(), 1);
        assert_eq!(env.objc.get_refcount(second).get(), 1);
        release(env, mutable);
        release(env, first);
        release(env, second);
    }

    #[test]
    fn dev_245_init_with_array_copy_items_copies_each_element() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let original: id = msg_class![env; NSMutableString new];
        let a = ns_string::get_static_str(env, "a");
        let b = ns_string::get_static_str(env, "b");
        () = msg![env; original appendString:a];
        let source: id = msg_class![env; NSArray arrayWithObject:original];
        let copy: id = msg_class![env; NSMutableArray alloc];
        let copy: id = msg![env; copy initWithArray:source copyItems:true];
        let element: id = msg![env; copy objectAtIndex:0u32];
        assert_ne!(element, original);
        assert_eq!(to_rust_string(env, element), "a");
        () = msg![env; original appendString:b];
        assert_eq!(to_rust_string(env, original), "ab");
        assert_eq!(to_rust_string(env, element), "a");
        release(env, copy);
        release(env, original);
        release(env, pool);
    }

    #[test]
    fn mutable_array_accepts_pointer_count_initializer() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let first: id = msg_class![env; NSObject new];
        let second: id = msg_class![env; NSObject new];
        let objects: crate::mem::MutPtr<id> = env.mem.alloc(8).cast();
        env.mem.write(objects, first);
        env.mem.write(objects + 1, second);
        let object_list = objects.cast_const();
        let array: id = msg_class![env; NSMutableArray alloc];
        let array: id = msg![env; array initWithObjects:object_list count:2u32];
        let count: NSUInteger = msg![env; array count];
        assert_eq!(count, 2);
        let actual: id = msg![env; array objectAtIndex:1u32];
        assert_eq!(actual, second);
        release(env, array);
        release(env, second);
        release(env, first);
        env.mem.free(objects.cast());
    }

    #[test]
    fn phase25_adding_one_object_returns_an_independent_immutable_array() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let first: id = msg_class![env; NSObject new];
        let second: id = msg_class![env; NSObject new];
        let source = mutable_from_vec(env, vec![]);
        let single: id = msg![env; source arrayByAddingObject:first];
        let count: NSUInteger = msg![env; source count];
        assert_eq!(count, 0);
        let value: id = msg![env; single objectAtIndex:0u32];
        assert_eq!(value, first);
        () = msg![env; source addObject:first];
        () = msg![env; source addObject:second];
        let result: id = msg![env; source arrayByAddingObject:first];
        let count: NSUInteger = msg![env; source count];
        assert_eq!(count, 2);
        release(env, source);
        let count: NSUInteger = msg![env; result count];
        assert_eq!(count, 3);
        let mutable_class: id = msg_class![env; NSMutableArray class];
        let mutable: bool = msg![env; result isKindOfClass:mutable_class];
        assert!(!mutable);
        for (index, expected) in [first, second, first].into_iter().enumerate() {
            let index = index as NSUInteger;
            let value: id = msg![env; result objectAtIndex:index];
            assert_eq!(value, expected);
        }
        assert_eq!(env.objc.get_refcount(first).get(), 4);
        assert_eq!(env.objc.get_refcount(second).get(), 2);
        release(env, pool);
        assert_eq!(env.objc.get_refcount(first).get(), 1);
        assert_eq!(env.objc.get_refcount(second).get(), 1);
        release(env, first);
        release(env, second);
    }

    #[test]
    fn dev_243_array_by_adding_objects_preserves_order_ownership_and_inputs() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let first: id = msg_class![env; NSObject new];
        let second: id = msg_class![env; NSObject new];
        let left: id = msg_class![env; NSArray arrayWithObject:first];
        let right: id = msg_class![env; NSArray arrayWithObject:second];

        let combined: id = msg![env; left arrayByAddingObjectsFromArray:right];
        let combined_count: NSUInteger = msg![env; combined count];
        let left_count: NSUInteger = msg![env; left count];
        let right_count: NSUInteger = msg![env; right count];
        let combined_first: id = msg![env; combined objectAtIndex:0u32];
        let combined_second: id = msg![env; combined objectAtIndex:1u32];
        assert_eq!(combined_count, 2);
        assert_eq!(left_count, 1);
        assert_eq!(right_count, 1);
        assert_eq!(combined_first, first);
        assert_eq!(combined_second, second);
        assert_eq!(env.objc.get_refcount(first).get(), 3);
        assert_eq!(env.objc.get_refcount(second).get(), 3);

        release(env, pool);
        assert_eq!(env.objc.get_refcount(first).get(), 1);
        assert_eq!(env.objc.get_refcount(second).get(), 1);
        release(env, first);
        release(env, second);
    }

    #[test]
    fn remove_objects_at_indexes_uses_original_indexes_and_ownership() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let objects: Vec<id> = (0..6).map(|_| msg_class![env; NSObject new]).collect();
        let owned_objects = objects.iter().map(|&object| retain(env, object)).collect();
        let array = mutable_from_vec(env, owned_objects);
        let indexes: id = msg_class![env; NSMutableIndexSet indexSet];
        () = msg![env; indexes addIndex:1u32];
        () = msg![env; indexes addIndex:3u32];
        () = msg![env; indexes addIndex:4u32];

        () = msg![env; array removeObjectsAtIndexes:indexes];
        let count: NSUInteger = msg![env; array count];
        assert_eq!(count, 3);
        let first: id = msg![env; array objectAtIndex:0u32];
        let second: id = msg![env; array objectAtIndex:1u32];
        let third: id = msg![env; array objectAtIndex:2u32];
        assert_eq!(first, objects[0]);
        assert_eq!(second, objects[2]);
        assert_eq!(third, objects[5]);
        for (index, &object) in objects.iter().enumerate() {
            let expected = if [1, 3, 4].contains(&index) { 1 } else { 2 };
            assert_eq!(env.objc.get_refcount(object).get(), expected);
        }

        release(env, array);
        for object in objects {
            release(env, object);
        }
        release(env, pool);
    }

    #[test]
    fn phase33_array_removal_is_range_limited() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let stack = env.mem.alloc(0x1000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x1000;
        let object: id = msg_class![env; NSObject new];
        let other: id = msg_class![env; NSObject new];
        let owned = [object, object, other, object, object].into_iter()
            .map(|x| retain(env,x)).collect();
        let array = mutable_from_vec(env,owned);
        let range = NSRange { location: 1, length: 3 };
        () = msg![env; array removeObject:object inRange:range];
        let count: NSUInteger = msg![env; array count];
        assert_eq!(count,3);
        let middle: id = msg![env; array objectAtIndex:1u32];
        assert_eq!(middle,other);
        let first = NSRange { location: 0, length: 1 };
        () = msg![env; array removeObjectIdenticalTo:object inRange:first];
        assert_eq!(env.objc.get_refcount(object).get(),2);
        for x in [array,object,other] { release(env,x); }
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = 0;
        env.mem.free(stack);
    }

    #[test]
    fn remove_object_removes_all_equal_entries_without_index_drift() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let object: id = msg_class![env; NSObject new];
        let owned = vec![
            retain(env, object),
            retain(env, object),
            retain(env, object),
        ];
        let array = mutable_from_vec(env, owned);

        () = msg![env; array removeObject:object];

        let count: NSUInteger = msg![env; array count];
        assert_eq!(count, 0);
        assert_eq!(env.objc.get_refcount(object).get(), 1);
        release(env, array);
        release(env, object);
    }

    #[test]
    fn phase23_identical_index_uses_address_and_original_range() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let stack = env.mem.alloc(0x10000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let a: id = msg_class![env; NSNumber numberWithInt:1000i32];
        let b: id = msg_class![env; NSNumber numberWithInt:1000i32];
        assert_ne!(a, b);
        let equal: bool = msg![env; a isEqual:b];
        assert!(equal);
        let owned = vec![retain(env,a),retain(env,b),retain(env,a)];
        let array = from_vec(env, owned);
        let index: NSUInteger = msg![env; array indexOfObjectIdenticalTo:b];
        assert_eq!(index, 1);
        for (location, length, expected) in [(0,3,0),(1,2,2),(1,1,NSNotFound as NSUInteger),(3,0,NSNotFound as NSUInteger)] {
            let range = NSRange { location, length };
            let found: NSUInteger = msg![env; array indexOfObjectIdenticalTo:a inRange:range];
            assert_eq!(found, expected);
        }
        release(env,array);
        release(env,pool);
    }

    #[test]
    fn dev_244_remove_object_identical_uses_identity_not_equality() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let first: id = msg_class![env; NSNumber numberWithInt:1000i32];
        let second: id = msg_class![env; NSNumber numberWithInt:1000i32];
        assert_ne!(first, second);
        let equal: bool = msg![env; first isEqual:second];
        assert!(equal);
        let owned = vec![retain(env, first), retain(env, second), retain(env, first)];
        let array = mutable_from_vec(env, owned);

        () = msg![env; array removeObjectIdenticalTo:first];

        let count: NSUInteger = msg![env; array count];
        let remaining: id = msg![env; array objectAtIndex:0u32];
        assert_eq!(count, 1);
        assert_eq!(remaining, second);
        release(env, array);
        release(env, pool);
    }

    #[test]
    fn dev_246_remove_objects_in_range_preserves_order_and_ownership() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let objects: Vec<id> = (0..5).map(|_| msg_class![env; NSObject new]).collect();
        let owned_objects = objects.iter().map(|&object| retain(env, object)).collect();
        let array = mutable_from_vec(env, owned_objects);

        let range = NSRange {
            location: 1,
            length: 3,
        };
        () = msg![env; array removeObjectsInRange:range];

        let count: NSUInteger = msg![env; array count];
        let first: id = msg![env; array objectAtIndex:0u32];
        let second: id = msg![env; array objectAtIndex:1u32];
        assert_eq!(count, 2);
        assert_eq!(first, objects[0]);
        assert_eq!(second, objects[4]);
        for (index, &object) in objects.iter().enumerate() {
            let expected = if (1..4).contains(&index) { 1 } else { 2 };
            assert_eq!(env.objc.get_refcount(object).get(), expected);
        }

        release(env, array);
        for object in objects {
            release(env, object);
        }
    }

    #[test]
    #[should_panic(expected = "arrayWithObject: requires a non-nil object")]
    fn immutable_singleton_rejects_nil() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let _: id = msg_class![env; NSArray arrayWithObject:nil];
    }

    #[test]
    #[should_panic(expected = "arrayWithObject: requires a non-nil object")]
    fn mutable_singleton_rejects_nil() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let _: id = msg_class![env; NSMutableArray arrayWithObject:nil];
    }
}
