/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! Handling of Objective-C objects.
//!
//! Note that classes and metaclasses are objects too!
//!
//! Resources:
//! - [Apple's documentation of `id`](https://developer.apple.com/documentation/objectivec/id)
//!   (which for some reason omits that `id` is a pointer type)
//!
//! To make things easier for the host code, our implementation will maintain
//! two linked representations of an object: an [objc_object] struct allocated
//! in guest memory, which needs to maintain the same ABI that Apple's runtime
//! does, and a [HostObject] trait object allocated in host memory, which can be
//! used for any data that only our host code needs to access. As a bonus we get
//! some resilience against guest memory corruption.
//!
//! See also: [crate::frameworks::foundation::ns_object].

use super::{Class, ClassHostObject};
use crate::mem::{guest_size_of, GuestUSize, Mem, MutPtr, Ptr, SafeRead};
use crate::{Environment, ThreadId};
use std::any::Any;
use std::num::NonZeroU32;

/// Memory layout of a minimal Objective-C object. See [id].
///
/// The name comes from `objc_object` in Apple's runtime.
#[repr(C, packed)]
pub struct objc_object {
    /// In life, sometimes we must ask ourselves... what is existence?
    /// What is the meaning in love and suffering? What is it that drives us to
    /// know? What is the joy in longing for absolutes in a universe abundant
    /// in beautiful subjectivity?
    ///
    /// The `isa` pointer cannot answer these questions.
    ///
    /// But it does tell you what class an object belongs to.
    pub(super) isa: Class,
}
unsafe impl SafeRead for objc_object {}

/// Generic pointer to an Objective-C object (including classes or metaclasses).
///
/// The name is standard Objective-C.
#[allow(non_camel_case_types)]
pub type id = MutPtr<objc_object>;

/// Null pointer for Objective-C objects.
///
/// The name is standard Objective-C.
#[allow(non_upper_case_globals)]
pub const nil: id = Ptr::null();

/// Struct used to track the host object and refcount of every object.
/// Maybe debugging info too eventually?
///
/// `static_lifetime` distinguishes immortal objects from dynamic objects whose
/// `refcount` is temporarily `None` while their `dealloc` chain is running.
pub(super) struct HostObjectEntry {
    host_object: Box<dyn AnyHostObject>,
    /// Static objects (classes and constant objects) are immortal. Keep this
    /// separate from `refcount`: a dynamic object's count is temporarily None
    /// after its final release while its `dealloc` chain is running.
    static_lifetime: bool,
    refcount: Option<NonZeroU32>,
    /// Where a dynamic object entered its deallocation chain. This is retained
    /// only until `dealloc` removes the object and is used to diagnose invalid
    /// cross-thread retains without weakening Objective-C lifetime rules.
    zero_refcount_origin: Option<ZeroRefcountOrigin>,
}

#[derive(Copy, Clone, Debug)]
struct ZeroRefcountOrigin {
    inside_dealloc: bool,
    returned: Option<(Class, Class, u32, u32)>,
    thread: ThreadId,
    pc: u32,
    lr: u32,
}

/// Type for host objects.
pub trait HostObject: Any + 'static {
    /// Upcast to the superclass's host object type, if any.
    ///
    /// In order to support inheritance, a class's host object may extend its
    /// superclass's host object. For the superclass to be able to access its
    /// data without being aware of the subclass, it needs to be able to upcast
    /// a host object.
    ///
    /// When trying to downcast from [AnyHostObject] to some type fails, you
    /// should upcast and try again, repeatedly if necessary. This ensures that
    /// if the object actually belongs to a subclass of the target type, the
    /// downcast will eventually succeed. If [None] is returned by this method,
    /// there are no more superclasses' host objects in the chain.
    fn as_superclass<'a>(&'a self) -> Option<&'a (dyn AnyHostObject + 'static)> {
        None
    }
    /// Same as [HostObject::as_superclass], but for a mutable reference.
    fn as_superclass_mut<'a>(&'a mut self) -> Option<&'a mut (dyn AnyHostObject + 'static)> {
        None
    }
}

/// Convenience macro for implementing [HostObject] where the host object type
/// extends some superclass's host object type. The superclass's host object
/// must be in a struct member named `superclass`.
///
/// Example usage, if `Bar` extends `Foo`:
///
/// ```ignore
/// struct BarHostObject {
///     superclass: FooHostObject,
///     some_extra_data: id,
/// }
/// impl_HostObject_with_superclass!(BarHostObject);
/// ```
///
/// If the superclass doesn't have a meaningful host object (e.g. `NSObject`
/// uses [TrivialHostObject]), `impl HostObject for FooHostObject {}` suffices.
#[macro_export]
macro_rules! impl_HostObject_with_superclass {
    ( $ty:ty ) => {
        impl $crate::objc::HostObject for $ty {
            fn as_superclass<'a>(
                &'a self,
            ) -> Option<&'a (dyn $crate::objc::AnyHostObject + 'static)> {
                Some(&self.superclass)
            }
            fn as_superclass_mut<'a>(
                &'a mut self,
            ) -> Option<&'a mut (dyn $crate::objc::AnyHostObject + 'static)> {
                Some(&mut self.superclass)
            }
        }
    };
}
pub use crate::impl_HostObject_with_superclass; // #[macro_export] is weird...

/// Trait wrapping [HostObject] with a blanket implementation to make
/// downcasting work. Don't implement it yourself.
///
/// This is a workaround for it not being possible to directly cast
/// `&'a dyn HostObject` to `&'a dyn Any`.
pub trait AnyHostObject: HostObject {
    fn as_any<'a>(&'a self) -> &'a (dyn Any + 'static);
    fn as_any_mut<'a>(&'a mut self) -> &'a mut (dyn Any + 'static);
    fn type_name(&self) -> &'static str;
}
impl<T: HostObject> AnyHostObject for T {
    fn as_any<'a>(&'a self) -> &'a (dyn Any + 'static) {
        self
    }
    fn as_any_mut<'a>(&'a mut self) -> &'a mut (dyn Any + 'static) {
        self
    }
    fn type_name(&self) -> &'static str {
        std::any::type_name::<T>()
    }
}

/// Empty host object used by `[NSObject alloc]`.
pub struct TrivialHostObject;
impl HostObject for TrivialHostObject {}

impl super::ObjC {
    /// Read the all-important `isa`.
    pub fn read_isa(object: id, mem: &Mem) -> Class {
        mem.read(object).isa
    }

    /// Read `isa` without panicking if the guest object's storage is invalid.
    /// This is for terminal diagnostics only; normal Objective-C dispatch must
    /// continue to reject invalid object pointers.
    pub fn try_read_isa(object: id, mem: &Mem) -> Option<Class> {
        let bytes = mem.get_bytes_fallible(object.cast().cast_const(), guest_size_of::<Class>())?;
        let bits = u32::from_le_bytes(bytes.try_into().ok()?);
        Some(Ptr::from_bits(bits))
    }

    fn alloc_object_inner(
        &mut self,
        isa: Class,
        instance_size: GuestUSize,
        host_object: Box<dyn AnyHostObject>,
        mem: &mut Mem,
        refcount: Option<NonZeroU32>,
    ) -> id {
        let guest_object = objc_object { isa };
        assert!(instance_size >= guest_size_of::<objc_object>());

        let ptr: MutPtr<objc_object> = mem.alloc(instance_size).cast();
        // Keep the strict failure, but do not overwrite the conflicting isa
        // before reporting it. The history does not control allocation policy.
        if self.objects.contains_key(&ptr) {
            if let Some(history) = &mut mem.object_history {
                history.event(ptr.to_bits(), "object-table-collision", 0, isa.to_bits());
                history.dump(ptr.to_bits());
            }
            panic!("Object allocation collision at {ptr:?}: address still registered, requested class {isa:?}");
        }
        mem.write(ptr, guest_object);
        if let Some(history) = &mut mem.object_history {
            history.allocated(ptr.to_bits(), isa.to_bits(), instance_size);
        }
        self.objects.insert(
            ptr,
            HostObjectEntry {
                host_object,
                static_lifetime: refcount.is_none(),
                refcount,
                zero_refcount_origin: None,
            },
        );
        ptr
    }

    /// Allocate a reference-counted (guest) object (like `[NSObject alloc]`)
    /// and associate it with its host object.
    ///
    /// `isa` must be a real class, as the instance size will be fetched from
    /// the class.
    pub fn alloc_object(
        &mut self,
        isa: Class,
        host_object: Box<dyn AnyHostObject>,
        mem: &mut Mem,
    ) -> id {
        let &ClassHostObject { instance_size, .. } = self.borrow(isa);
        self.alloc_object_inner(
            isa,
            instance_size,
            host_object,
            mem,
            Some(NonZeroU32::new(1).unwrap()),
        )
    }

    /// Allocate an object with the class's normal instance storage followed by
    /// the caller-requested indexed bytes used by `NSAllocateObject`.
    pub fn alloc_object_with_extra_bytes(
        &mut self,
        isa: Class,
        extra_bytes: GuestUSize,
        host_object: Box<dyn AnyHostObject>,
        mem: &mut Mem,
    ) -> id {
        let &ClassHostObject { instance_size, .. } = self.borrow(isa);
        let total_size = instance_size
            .checked_add(extra_bytes)
            .expect("NSAllocateObject allocation size overflow");
        self.alloc_object_inner(
            isa,
            total_size,
            host_object,
            mem,
            Some(NonZeroU32::new(1).unwrap()),
        )
    }

    /// Allocate a static-lifetime (guest) object (for example, a class) and
    /// associate it with its host object.
    ///
    /// It is assumed that the guest object's instance size is 4 (just an `isa`)
    /// like `NSObject`. This means you must not use this function to implement
    /// the `alloc` method of a class that could be the superclass of any class
    /// in the guest app!
    pub fn alloc_static_object(
        &mut self,
        isa: Class,
        host_object: Box<dyn AnyHostObject>,
        mem: &mut Mem,
    ) -> id {
        let size = guest_size_of::<objc_object>();
        self.alloc_object_inner(isa, size, host_object, mem, None)
    }

    // Some legacy class clusters construct an object in a calloc block,
    // write isa via the runtime offset and send init. Require intact allocation
    // provenance, an actual guest class with custom allocation and deallocation,
    // and no payload before adopting it. Do not repair arbitrary receivers.
    pub(super) fn register_direct_instance(&mut self, obj: id, cls: Class, mem: &mut Mem) -> bool {
        if self.objects.contains_key(&obj) {
            return false;
        }
        let Some(&size) = mem.direct_blocks.get(&obj.to_bits()) else { return false };
        if size < 4 || !mem.measured_classes.get(&size).is_some_and(|v| v.contains(&cls.to_bits()))
            || Self::try_read_isa(obj, mem) != Some(cls)
            || !mem.bytes_at(obj.cast(), size)[4..].iter().all(|&x| x == 0) {
            return false;
        }
        let Some(class) = self.get_host_object(cls)
            .and_then(|h| h.as_any().downcast_ref::<ClassHostObject>()) else { return false };
        let Some(meta) = self.get_host_object(Self::read_isa(cls, mem))
            .and_then(|h| h.as_any().downcast_ref::<ClassHostObject>()) else { return false };
        if class.is_metaclass || !meta.is_metaclass || class.instance_size != size
            || !self.lookup_selector("allocWithZone:").is_some_and(|sel| meta.guest_method_signatures.contains_key(&sel))
            || !self.lookup_selector("dealloc").is_some_and(|sel| class.guest_method_signatures.contains_key(&sel)) {
            return false;
        }
        mem.direct_blocks.remove(&obj.to_bits());
        if let Some(history) = &mut mem.object_history {
            history.allocated(obj.to_bits(), cls.to_bits(), size);
        }
        self.objects.insert(obj, HostObjectEntry {
            host_object: Box::new(TrivialHostObject),
            static_lifetime: false,
            refcount: NonZeroU32::new(1),
            zero_refcount_origin: None,
        });
        true
    }

    /// Associate a host object with an existing static-lifetime (guest) object
    /// (for example, a class).
    pub fn register_static_object(
        &mut self,
        guest_object: id,
        host_object: Box<dyn AnyHostObject>,
    ) {
        assert!(!self.objects.contains_key(&guest_object));
        self.objects.insert(
            guest_object,
            HostObjectEntry {
                host_object,
                static_lifetime: true,
                refcount: None,
                zero_refcount_origin: None,
            },
        );
    }

    /// Replace only the host-side implementation of an existing static
    /// object while preserving its guest address and `isa`. This is used by a
    /// narrowly scoped diagnostic intervention after dyld has already bound a
    /// class relocation to an unimplemented placeholder.
    pub(super) fn replace_static_object_host(
        &mut self,
        guest_object: id,
        host_object: Box<dyn AnyHostObject>,
    ) {
        let entry = self
            .objects
            .get_mut(&guest_object)
            .expect("static object replacement requires an existing object");
        assert!(entry.static_lifetime);
        assert!(entry.refcount.is_none());
        entry.host_object = host_object;
    }

    /// Get a reference to a host object, if the object exists.
    pub fn get_host_object(&self, object: id) -> Option<&dyn AnyHostObject> {
        self.objects.get(&object).map(|entry| &*entry.host_object)
    }

    /// Whether an object was registered with process/static lifetime. Retain,
    /// release and autorelease messages are no-ops for these objects on Apple
    /// runtimes (for example class objects and constant strings).
    pub fn has_static_lifetime(&self, object: id) -> bool {
        let Some(entry) = self.objects.get(&object) else {
            panic!("No entry found for object {object:?}, it may have already been deallocated");
        };
        entry.static_lifetime
    }

    /// Get a reference to a host object and downcast it. Panics if there is
    /// no such object, or if downcasting fails.
    pub fn borrow<T: AnyHostObject + 'static>(&self, object: id) -> &T {
        let Some(entry) = self.objects.get(&object) else {
            panic!(
                "No host object registered for {object:?} while borrowing {:?}",
                std::any::type_name::<T>(),
            );
        };
        let mut host_object: &(dyn AnyHostObject + 'static) = &*entry.host_object;
        loop {
            if let Some(res) = host_object.as_any().downcast_ref() {
                return res;
            } else if let Some(next) = host_object.as_superclass() {
                host_object = next;
            } else {
                panic!(
                    "Could not find host object with type {:?}, found {:?} for {object:?}",
                    std::any::type_name::<T>(),
                    host_object.type_name(),
                );
            }
        }
    }

    /// Get a reference to a host object and downcast it. Panics if there is
    /// no such object, or if downcasting fails.
    #[track_caller]
    pub fn borrow_mut<T: AnyHostObject + 'static>(&mut self, object: id) -> &mut T {
        // Rust's borrow checker struggles with loops like this which descend
        // through a data structure with a mutable borrow. The unsafe code is
        // used to bypass the borrow checker.
        type Aho = dyn AnyHostObject + 'static;
        let Some(entry) = self.objects.get_mut(&object) else {
            panic!(
                "No host object registered for {object:?} while mutably borrowing {:?}",
                std::any::type_name::<T>(),
            );
        };
        let mut host_object: &mut Aho = &mut *entry.host_object;
        loop {
            if let Some(res) = unsafe { &mut *(host_object as *mut Aho) }
                .as_any_mut()
                .downcast_mut()
            {
                return res;
            } else if let Some(next) = host_object.as_superclass_mut() {
                host_object = next;
            } else {
                let host_object: &Aho = &*self.objects.get(&object).unwrap().host_object;
                panic!(
                    "Could not find host object with type {:?}, found {:?} for {object:?}",
                    std::any::type_name::<T>(),
                    host_object.type_name(),
                );
            }
        }
    }

    pub(crate) fn mark_dealloc_call(&mut self, object: id, thread: ThreadId, active: bool) -> bool {
        // A normal super dealloc removes the entry before the call returns.
        // A replacement allocated at that address must not be touched.
        if let Some(origin) = self.objects.get_mut(&object)
            .and_then(|entry| entry.zero_refcount_origin.as_mut()) {
            if origin.thread == thread {
                let completed = origin.inside_dealloc && !active;
                origin.inside_dealloc = active;
                return completed;
            }
        }
        false
    }

    // objc4-532.2 _objc_rootRetainCount reports one while only the
    // deallocating bit is set. Restrict that observation to the finalizer
    // on its own thread. Actual ownership and lifetime checks never change.
    pub(crate) fn inside_final_release(&self, object: id, thread: ThreadId) -> bool {
        self.objects.get(&object).is_some_and(|entry| {
            !entry.static_lifetime && entry.refcount.is_none() &&
                entry.zero_refcount_origin.is_some_and(|o| o.inside_dealloc && o.thread == thread)
        })
    }

    /// Getting a refcount of an object.
    /// While Apple's docs advise to not relay on the returned value,
    /// some games (like "Cut the Rope") does call `retainCount`.
    pub fn get_refcount(&mut self, object: id) -> NonZeroU32 {
        let Some(entry) = self.objects.get_mut(&object) else {
            panic!("No entry found for object {object:?}, it may have already been deallocated");
        };
        assert!(
            !entry.static_lifetime,
            "Attempt to get refcount on static-lifetime object {object:?}!"
        );
        let Some(refcount) = entry.refcount.as_mut() else {
            panic!("Attempt to get refcount on zero-refcount object {object:?}!");
        };
        *refcount
    }

    /// Bounded diagnostics may inspect the current count without changing
    /// ownership. `None` covers nil, static, unknown and deallocating objects.
    pub fn refcount_for_diagnostics(&self, object: id) -> Option<u32> {
        self.objects.get(&object).and_then(|entry| {
            if entry.static_lifetime {
                None
            } else {
                entry.refcount.map(NonZeroU32::get)
            }
        })
    }

    // A paired guest allocator and finalizer can park a plain guest object
    // instead of releasing its storage. Never infer this from retain/release.
    // Revalidate both implementations and the entire member lifecycle at checkout.
    fn pool_methods(&self, object: id, cls: Class, mem: &Mem) -> Option<(Class, Class, u32, u32)> {
        let entry = self.objects.get(&object)?;
        if cls == nil || entry.static_lifetime || entry.refcount.is_some()
            || entry.zero_refcount_origin.is_none() || self.member_dtors.contains_key(&object)
            || !entry.host_object.as_any().is::<TrivialHostObject>()
            || Self::try_read_isa(object, mem) != Some(cls) {
            return None;
        }
        let alloc = self.lookup_selector("allocWithZone:")?;
        let finish = self.lookup_selector("dealloc")?;
        let ctor = self.lookup_selector(".cxx_construct");
        let dtor = self.lookup_selector(".cxx_destruct");
        let mut owner = cls;
        let mut pair = None;
        while owner != nil {
            let class = self.borrow::<ClassHostObject>(owner);
            if [ctor,dtor].into_iter().flatten().any(|key| class.methods.contains_key(&key)) {
                return None;
            }
            if pair.is_none() {
                let meta = self.borrow::<ClassHostObject>(Self::read_isa(owner, mem));
                if class.methods.contains_key(&finish) || meta.methods.contains_key(&alloc) {
                    let alloc_method = meta.methods.get(&alloc)?;
                    let finish_method = class.methods.get(&finish)?;
                    if alloc_method.types != "@12@0:4^{_NSZone=}8" || finish_method.types != "v8@0:4" {
                        return None;
                    }
                    let super::IMP::Guest(a) = &alloc_method.imp else { return None };
                    let super::IMP::Guest(d) = &finish_method.imp else { return None };
                    let a = a.addr_with_thumb_bit();
                    let d = d.addr_with_thumb_bit();
                    if a < 4096 || d < 4096 { return None; }
                    pair = Some((cls,owner,a,d));
                }
            }
            owner = class.superclass;
        }
        pair
    }

    pub(crate) fn note_returned_dealloc(&mut self, object: id, cls: Class, mem: &Mem) -> bool {
        let Some(pair) = self.pool_methods(object, cls, mem) else { return false };
        let entry = self.objects.get_mut(&object).unwrap();
        let origin = entry.zero_refcount_origin.as_mut().unwrap();
        if origin.inside_dealloc || origin.returned.is_some() { return false; }
        origin.returned = Some(pair);
        self.pooled_allocator = self.lookup_selector("allocWithZone:");
        true
    }

    pub(crate) fn pool_checkout(&mut self, object: id, cls: Class, mem: &mut Mem,
                                thread: ThreadId) -> bool {
        let Some(entry) = self.objects.get(&object) else { return false };
        let Some(origin) = entry.zero_refcount_origin else { return false };
        if origin.thread != thread || origin.returned.is_none()
            || origin.returned != self.pool_methods(object, cls, mem) {
            return false;
        }
        let entry = self.objects.get_mut(&object).unwrap();
        entry.zero_refcount_origin = None;
        entry.refcount = NonZeroU32::new(1);
        let size = self.borrow::<ClassHostObject>(cls).instance_size;
        if let Some(history) = &mut mem.object_history {
            history.allocated(object.to_bits(), cls.to_bits(), size);
        }
        true
    }

    /// Increase the refcount of a reference-counted object. Do not call this
    /// directly unless you're implementing `release` on `NSObject`. That method
    /// may be overridden.
    pub fn increment_refcount(&mut self, object: id, mem: &Mem, current_thread: ThreadId) {
        // Preserve enough identity in this diagnostic to find the real owner
        // of a use-during-dealloc bug from a physical-device log. The pointer
        // alone is not actionable and is routinely reused between launches.
        let class = Self::read_isa(object, mem);
        let class_name = self.get_class_name(class).to_owned();
        let Some(entry) = self.objects.get_mut(&object) else {
            panic!("No entry found for object {object:?}, it may have already been deallocated");
        };
        assert!(
            !entry.static_lifetime,
            "Attempt to increment refcount on static-lifetime object {object:?}!"
        );
        let Some(refcount) = entry.refcount.as_mut() else {
            let origin = entry
                .zero_refcount_origin
                .expect("Dynamic zero-refcount object is missing its deallocation origin");
            panic!(
                "Attempt to increment refcount on zero-refcount object {object:?} (class {class_name:?}, host type {}): first reached zero on thread {} at guest PC {:#x}, LR {:#x}; retain attempted on thread {}!",
                entry.host_object.type_name(),
                origin.thread,
                origin.pc,
                origin.lr,
                current_thread,
            );
        };
        *refcount = refcount.checked_add(1).unwrap();
    }

    /// Decrease the refcount of a reference-counted object. Do not call this
    /// directly unless you're implementing `release` on `NSObject`. That method
    /// may be overridden.
    ///
    /// If the return value is `true`, the object needs to be deallocated. Send
    /// it the `dealloc` message.
    #[must_use]
    pub fn decrement_refcount(
        &mut self,
        object: id,
        current_thread: ThreadId,
        pc: u32,
        lr: u32,
    ) -> bool {
        let Some(entry) = self.objects.get_mut(&object) else {
            panic!("No entry found for object {object:?}, it may have already been deallocated");
        };
        assert!(
            !entry.static_lifetime,
            "Attempt to decrement refcount on static-lifetime object {object:?}!"
        );
        let Some(refcount) = entry.refcount.as_mut() else {
            panic!("Attempt to decrement refcount on zero-refcount object {object:?}!");
        };
        if refcount.get() == 1 {
            entry.refcount = None;
            entry.zero_refcount_origin = Some(ZeroRefcountOrigin {
                inside_dealloc: false,
                returned: None,
                thread: current_thread,
                pc,
                lr,
            });
            true
        } else {
            *refcount = NonZeroU32::new(refcount.get() - 1).unwrap();
            false
        }
    }

    /// Deallocate an object. Do not call this directly unless you're
    /// implementing `dealloc` and are sure you don't need to do a super-call.
    pub fn dealloc_object(&mut self, object: id, mem: &mut Mem) {
        let HostObjectEntry {
            host_object,
            static_lifetime,
            refcount,
            zero_refcount_origin: _,
        } = self.objects.remove(&object).unwrap();

        assert!(
            !static_lifetime,
            "Attempt to deallocate static-lifetime object {object:?}!"
        );

        if let Some(refcount) = refcount {
            // This is a serious bug if it ever happens in host code.
            // Well-behaved apps should also never do this, but Crash Bandicoot
            // Nitro Kart 3D is not a well-behaved app.
            log!(
                "Warning: {:?} was deallocated with non-zero reference count: {:?}",
                object,
                refcount
            );
        }

        std::mem::drop(host_object);

        if let Some(history) = &mut mem.object_history {
            history.event(object.to_bits(), "host-object-removed", 0, 0);
        }
        mem.free(object.cast());
    }
}

// The caller supplies a layout-compatible class. Preserve the object's
// address, storage, ownership, and host payload when exchanging its isa.
pub(super) fn object_setClass(env: &mut Environment, obj: id, class: Class) -> Class {
    if obj == nil { return nil; }
    let old = object_getClass(env, obj);
    env.mem.write(obj, objc_object { isa: class });
    old
}

#[test]
fn exchange_class_preserves_object_and_returns_original() {
    let env = &mut Environment::new_fake_for_test_with_thread();
    let parent = env.objc.get_known_class("NSObject", &mut env.mem);
    let name = env.mem.alloc_and_write_cstr(b"TemporarySubclass").cast_const();
    let child = super::classes::objc_allocateClassPair(env, parent, name, 0);
    super::classes::objc_registerClassPair(env, child);
    let obj = env.objc.alloc_object(parent, Box::new(TrivialHostObject), &mut env.mem);
    assert_eq!(object_setClass(env, nil, child), nil);
    assert_eq!(object_setClass(env, obj, child), parent);
    assert_eq!(object_getClass(env, obj), child);
    assert_eq!(env.objc.refcount_for_diagnostics(obj), Some(1));
    assert_eq!(object_setClass(env, obj, parent), child);
    assert_eq!(object_getClass(env, obj), parent);
}

pub(super) fn object_getClass(env: &mut Environment, obj: id) -> Class {
    if obj == nil {
        nil
    } else {
        super::ObjC::read_isa(obj, &env.mem)
    }
}

#[test]
fn phase28_pool_needs_completed_custom_dealloc_and_same_class_allocator() {
    let env = &mut Environment::new_fake_for_test_with_thread();
    let cls = env.objc.get_known_class("UIResponder", &mut env.mem);
    let other = env.objc.get_known_class("NSObject", &mut env.mem);
    let meta = super::ObjC::read_isa(cls, &env.mem);
    let alloc = env.objc.register_host_selector("allocWithZone:".into(), &mut env.mem);
    let finish = env.objc.register_host_selector("dealloc".into(), &mut env.mem);
    let obj = env.objc.alloc_object(cls, Box::new(TrivialHostObject), &mut env.mem);
    let thread = env.current_thread;
    assert!(!env.objc.note_returned_dealloc(obj, cls, &env.mem));
    assert!(env.objc.decrement_refcount(obj, thread, 0, 0));
    assert!(!env.objc.note_returned_dealloc(obj, cls, &env.mem));
    let method = |address, types: &str| super::methods::Method {
        types: types.to_owned(),
        imp: super::IMP::Guest(crate::abi::GuestFunction::from_addr_with_thumb_bit(address)),
    };
    let zone = "@12@0:4^{_NSZone=}8";
    env.objc.borrow_mut::<ClassHostObject>(meta).methods.insert(alloc, method(0x5000,zone));
    assert!(!env.objc.note_returned_dealloc(obj, cls, &env.mem));
    env.objc.borrow_mut::<ClassHostObject>(cls).methods.insert(finish, method(0x6000,"@8@0:4"));
    assert!(!env.objc.note_returned_dealloc(obj, cls, &env.mem));
    env.objc.borrow_mut::<ClassHostObject>(cls).methods.insert(finish, method(0x6000,"v8@0:4"));
    assert!(!env.objc.pool_checkout(obj,cls,&mut env.mem,thread));
    assert!(!env.objc.mark_dealloc_call(obj,thread,true));
    assert!(!env.objc.note_returned_dealloc(obj, cls, &env.mem));
    assert!(!env.objc.mark_dealloc_call(obj,thread+1,false));
    assert!(env.objc.mark_dealloc_call(obj,thread,false));
    assert!(env.objc.note_returned_dealloc(obj, cls, &env.mem));
    assert!(!env.objc.note_returned_dealloc(obj, cls, &env.mem));
    assert!(!env.objc.pool_checkout(obj,other,&mut env.mem,thread));
    assert!(!env.objc.pool_checkout(obj,cls,&mut env.mem,thread + 1));
    assert!(!env.objc.pool_checkout(cls,meta,&mut env.mem,thread));
    env.objc.member_dtors.insert(obj,Vec::new());
    assert!(!env.objc.pool_checkout(obj,cls,&mut env.mem,thread));
    env.objc.member_dtors.remove(&obj);
    let ctor = env.objc.register_host_selector(".cxx_construct".into(), &mut env.mem);
    env.objc.borrow_mut::<ClassHostObject>(cls).methods.insert(ctor,method(0x7000,"@8@0:4"));
    assert!(!env.objc.pool_checkout(obj,cls,&mut env.mem,thread));
    env.objc.borrow_mut::<ClassHostObject>(cls).methods.remove(&ctor);
    env.objc.borrow_mut::<ClassHostObject>(meta).methods.insert(alloc,method(0x8000,zone));
    assert!(!env.objc.pool_checkout(obj,cls,&mut env.mem,thread));
    env.objc.borrow_mut::<ClassHostObject>(meta).methods.insert(alloc,method(0x5000,zone));
    assert!(!env.objc.mark_dealloc_call(obj,thread,false));
    assert_eq!(env.objc.refcount_for_diagnostics(obj), None);
    assert!(env.objc.pool_checkout(obj,cls,&mut env.mem,thread));
    assert_eq!(env.objc.get_refcount(obj).get(),1);
    assert!(!env.objc.pool_checkout(obj,cls,&mut env.mem,thread));
    assert!(env.objc.decrement_refcount(obj,thread,0,0));
    env.objc.dealloc_object(obj,&mut env.mem);
    assert!(!env.objc.pool_checkout(obj,cls,&mut env.mem,thread));
}

#[test]
fn phase28_retain_count_inside_dealloc_has_no_ownership_effect() {
    use crate::objc::msg;
    let env = &mut Environment::new_fake_for_test_with_thread();
    let cls = env.objc.get_known_class("NSObject", &mut env.mem);
    let obj = env.objc.alloc_object(cls, Box::new(TrivialHostObject), &mut env.mem);
    let thread = env.current_thread;
    assert!(env.objc.decrement_refcount(obj, thread, 0, 0));
    assert!(!env.objc.inside_final_release(obj, thread));
    env.objc.mark_dealloc_call(obj, thread, true);
    assert!(env.objc.inside_final_release(obj, thread));
    assert!(!env.objc.inside_final_release(obj, thread + 1));
    let observed: u32 = msg![env; obj retainCount];
    assert_eq!(observed, 1);
    assert_eq!(env.objc.refcount_for_diagnostics(obj), None);
    env.objc.mark_dealloc_call(obj, thread, false);
    assert!(!env.objc.inside_final_release(obj, thread));
    env.objc.dealloc_object(obj, &mut env.mem);
    env.objc.mark_dealloc_call(obj, thread, false);
    assert!(!env.objc.inside_final_release(obj, thread));
}
