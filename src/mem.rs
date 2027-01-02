/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! Types related to the virtual memory of the emulated application, or the
//! "guest memory".
//!
//! The virtual address space is 32-bit, as is the pointer size.
//!
//! No attempt is made to do endianness conversion for reads and writes to
//! memory, because all supported emulated and host platforms are little-endian.
//!
//! Relevant Apple documentation:
//! * [Memory Usage Performance Guidelines](https://developer.apple.com/library/archive/documentation/Performance/Conceptual/ManagingMemory/ManagingMemory.html)

mod allocator;
mod host;

pub(crate) fn guest_memory_infrastructure_valid() -> bool {
    host::infrastructure_valid()
}

/// Complete the process-lifecycle boundary after a guest has been destroyed.
///
/// This must run only after [`Environment`](crate::Environment) field
/// destruction has released the guest mapping. Apple malloc intentionally
/// retains some freed pages for reuse, which is useful inside one application
/// but harmful between iDared guests: the next guest needs a new 4 GiB virtual
/// reservation. Return those allocator caches to iOS only after confirming
/// that no guest mapping is still live.
pub(crate) fn finish_guest_memory_lifecycle() {
    host::relieve_allocator_pressure_after_guest();
}
/// Each app attempt may leave by a normal return, a constructor error or
/// unwinding. Take the boundary outside catch_unwind, after field destruction.
/// A failed reservation must never be reported as a successful release.
#[cfg(target_os = "ios")]
pub(crate) fn picker_memory_snapshot() {
    echo_no_panic!("Guest lifecycle picker idle: live_mapping_count={} {}",
        host::live_mapping_count(), host::host_virtual_memory_state());
}

// Sample on both sides of the native picker with the same Rust catalog,
// JSON, and icon pointers still live. No guest VM should exist here.
#[cfg(target_os = "ios")]
pub(crate) fn picker_bridge_snapshot(scan_id: u64, phase: &str) {
    echo_no_panic!(
        "Guest lifecycle picker bridge: scan={} phase={} live_mapping_count={} {}",
        scan_id, phase, host::live_mapping_count(), host::host_virtual_memory_state()
    );
}

pub(crate) fn guest_attempt_start() -> u64 {
    host::next_generation()
}

pub(crate) fn finish_guest_attempt(start: u64) -> bool {
    if start == host::next_generation() || !host::infrastructure_valid()
        || host::live_mapping_count() != 0
    {
        return false;
    }
    echo_no_panic!("Guest lifecycle after drop: generation_start={} {}",
        start, host::host_virtual_memory_state());
    finish_guest_memory_lifecycle();
    true
}

#[cfg(test)]
#[test]
fn phase23_repeated_environments() {
    use crate::objc::{id, msg, msg_class, release};
    assert!(!finish_guest_attempt(guest_attempt_start()));
    for i in 0..32 {
        let start = guest_attempt_start();
        let res = std::panic::catch_unwind(|| {
            let mut env = crate::Environment::new_fake_for_test_with_thread();
            let env = &mut env;
            assert!(!finish_guest_attempt(start));
            let pool: id = msg_class![env; NSAutoreleasePool new];
            let arr: id = msg_class![env; NSMutableArray new];
            for j in 0..(32 + i % 4 * 256) {
                let n: id = msg_class![env; NSNumber numberWithInt:(j as i32)];
                () = msg![env; arr addObject:n];
            }
            release(env, arr);
            release(env, pool);
            if i % 4 == 3 { panic!("controlled guest unwind"); }
        });
        assert_eq!(res.is_err(), i % 4 == 3);
        assert_eq!(host::live_mapping_count(), 0);
        assert!(finish_guest_attempt(start));
        println!("phase23-memory cycle={} unwind={} {}", i, res.is_err(), host::host_virtual_memory_state());
    }
}

pub(crate) mod object_history;

pub use allocator::{HeapAllocator, VMAllocError};

use crate::libc::wchar::wchar_t;
use crate::mem::allocator::VMAllocator;

/// Equivalent of `usize` for guest memory.
pub type GuestUSize = u32;

/// Equivalent of `isize` for guest memory.
pub type GuestISize = i32;

/// [std::mem::size_of], but returning a [GuestUSize].
pub const fn guest_size_of<T: Sized>() -> GuestUSize {
    assert!(std::mem::size_of::<T>() <= u32::MAX as usize);
    std::mem::size_of::<T>() as u32
}

/// Internal type for representing an untyped virtual address.
type VAddr = GuestUSize;

const DIAGNOSTIC_GUEST_WRITES: usize = 128;

#[derive(Clone, Copy, Default)]
struct DiagnosticGuestWrite {
    elapsed_ms: u128,
    thread: usize,
    address: u32,
    size: u8,
    value: u64,
    raw_core_pc: u32,
    lr: u32,
}

/// Pointer type for guest memory, or the "guest pointer" type.
///
/// The `MUT` type parameter determines whether this is mutable or not.
/// Don't write it out explicitly, use [ConstPtr], [MutPtr], [ConstVoidPtr] or
/// [MutVoidPtr] instead instead.
///
/// The implemented methods try to mirror the Rust [pointer] type's methods,
/// where possible.
#[repr(transparent)]
pub struct Ptr<T, const MUT: bool>(VAddr, std::marker::PhantomData<T>);

// #[derive(...)] doesn't work for this type because it expects T to have the
// trait we want implemented
impl<T, const MUT: bool> Clone for Ptr<T, MUT> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<T, const MUT: bool> Copy for Ptr<T, MUT> {}
impl<T, const MUT: bool> PartialEq for Ptr<T, MUT> {
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}
impl<T, const MUT: bool> Eq for Ptr<T, MUT> {}
impl<T, const MUT: bool> std::hash::Hash for Ptr<T, MUT> {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.0.hash(state);
    }
}

/// Constant guest pointer type (like Rust's `*const T`).
pub type ConstPtr<T> = Ptr<T, false>;
/// Mutable guest pointer type (like Rust's `*mut T`).
pub type MutPtr<T> = Ptr<T, true>;
#[allow(dead_code)]
/// Constant guest pointer-to-void type (like C's `const void *`)
pub type ConstVoidPtr = ConstPtr<std::ffi::c_void>;
/// Mutable guest pointer-to-void type (like C's `void *`)
pub type MutVoidPtr = MutPtr<std::ffi::c_void>;

impl<T, const MUT: bool> Ptr<T, MUT> {
    pub const fn null() -> Self {
        Ptr(0, std::marker::PhantomData)
    }

    pub fn to_bits(self) -> VAddr {
        self.0
    }
    pub const fn from_bits(bits: VAddr) -> Self {
        Ptr(bits, std::marker::PhantomData)
    }

    pub fn cast<U>(self) -> Ptr<U, MUT> {
        Ptr::<U, MUT>::from_bits(self.to_bits())
    }

    pub fn cast_void(self) -> Ptr<std::ffi::c_void, MUT> {
        self.cast()
    }

    pub fn is_null(self) -> bool {
        self.to_bits() == 0
    }
}

impl<T> ConstPtr<T> {
    #[allow(dead_code)]
    pub fn cast_mut(self) -> MutPtr<T> {
        Ptr::from_bits(self.to_bits())
    }
}
impl<T> MutPtr<T> {
    pub fn cast_const(self) -> ConstPtr<T> {
        Ptr::from_bits(self.to_bits())
    }
}

impl<T, const MUT: bool> Default for Ptr<T, MUT> {
    fn default() -> Self {
        Self::null()
    }
}

impl<T, const MUT: bool> std::fmt::Debug for Ptr<T, MUT> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.is_null() {
            write!(f, "(null)")
        } else {
            write!(f, "{:#x}", self.to_bits())
        }
    }
}

// C-like pointer arithmetic
impl<T, const MUT: bool> std::ops::Add<GuestUSize> for Ptr<T, MUT> {
    type Output = Self;

    fn add(self, other: GuestUSize) -> Self {
        let size: GuestUSize = guest_size_of::<T>();
        assert_ne!(size, 0);
        Self::from_bits(
            self.to_bits()
                .checked_add(other.checked_mul(size).unwrap())
                .unwrap(),
        )
    }
}
impl<T, const MUT: bool> std::ops::AddAssign<GuestUSize> for Ptr<T, MUT> {
    fn add_assign(&mut self, rhs: GuestUSize) {
        *self = *self + rhs;
    }
}
impl<T, const MUT: bool> std::ops::Sub<GuestUSize> for Ptr<T, MUT> {
    type Output = Self;

    fn sub(self, other: GuestUSize) -> Self {
        let size: GuestUSize = guest_size_of::<T>();
        assert_ne!(size, 0);
        Self::from_bits(
            self.to_bits()
                .checked_sub(other.checked_mul(size).unwrap())
                .unwrap(),
        )
    }
}
impl<T, const MUT: bool> std::ops::SubAssign<GuestUSize> for Ptr<T, MUT> {
    fn sub_assign(&mut self, rhs: GuestUSize) {
        *self = *self - rhs;
    }
}

/// Marker trait for types that can be safely read from guest memory.
///
/// See also [SafeWrite] and [crate::abi].
///
/// # Safety
/// Reading from guest memory is essentially doing a [std::mem::transmute],
/// which is notoriously unsafe in Rust. Only types for which all possible bit
/// patterns are legal (e.g. integers) should have this trait.
pub unsafe trait SafeRead: Sized {}
// bool is one byte in size and has 0 as false, 1 as true in both Rust and ObjC
unsafe impl SafeRead for bool {}
unsafe impl SafeRead for i8 {}
unsafe impl SafeRead for u8 {}
unsafe impl SafeRead for i16 {}
unsafe impl SafeRead for u16 {}
unsafe impl SafeRead for i32 {}
unsafe impl SafeRead for u32 {}
unsafe impl SafeRead for i64 {}
unsafe impl SafeRead for u64 {}
unsafe impl SafeRead for f32 {}
unsafe impl SafeRead for f64 {}
unsafe impl<T, const MUT: bool> SafeRead for Ptr<T, MUT> {}

/// Marker trait for types that can be written to guest memory.
///
/// Unlike for [SafeRead], there is no (Rust) safety consideration here; it's
/// just a way to catch accidental use of types unintended for guest use.
/// This was added after discovering that `()` is "[Sized]" and therefore a
/// single stray semicolon can wreak havoc...
///
/// Especially for structs, be careful that the type matches the expected ABI.
/// At minimum you should have `#[repr(C, packed)]` and appropriate padding
/// members.
///
/// See also [SafeRead] and [crate::abi].
pub trait SafeWrite: Sized {}
impl<T: SafeRead> SafeWrite for T {}

type Bytes = [u8; 1 << 32];

/// Readable memory reserved after the guest's 4 GiB. The main thread's stack
/// is at the very top, so host OpenGL ES can read past it, e.g. a stale
/// vertex array pointing at an old stack frame. On a device that memory is
/// mapped and the values go unused, so here it reads as zeros.
const HOST_SLACK_SIZE: usize = 1024 * 1024;

pub const PAGE_SIZE: GuestUSize = 4096;
pub const PAGE_SIZE_ALIGN_MASK: GuestUSize = 0xfff;

/// The type that owns the guest memory and provides accessors for it.
pub struct Mem {
    /// This array is 4GiB in size so that it can cover the entire 32-bit
    /// virtual address space, but it should not use that much physical memory,
    /// assuming that the host OS backs it with lazily-allocated pages and we
    /// are careful to avoid accessing most of it.
    ///
    /// iPhone OS devices only had 128MiB or 256MiB of RAM total, with no swap
    /// space, so less than 6.25% of this array should be used, assuming no
    /// fragmentation.
    ///
    /// This is a raw pointer because inevitably we will have to hand out
    /// pointers to memory sometimes, and being able to hold a `&mut` on this
    /// array simultaneously seems like an undefined behavior trap. This also
    /// means that the underlying memory should never be moved, and therefore
    /// the array can't be growable.
    ///
    /// One advantage of `[u8; 1 << 32]` over `[u8]` is that it might help rustc
    /// optimize away bounds checks for `memory.bytes[ptr_32bit as usize]`.
    ///
    /// Note that the CPU backend accesses memory via this pointer directly
    /// rather than through [Mem::read]/[Mem::write]: always for instruction
    /// fetch, and, unless direct access is disabled, for data outside the
    /// null page.
    bytes: *mut Bytes,
    host_allocation: host::Allocation,

    /// The size of the __PAGE_ZERO segment, where pointer accesses are trapped
    /// to prevent null pointer derefrences.
    ///
    /// We don't have full memory protection, but we can check accesses in that
    /// range.
    null_segment_size: VAddr,

    heap_allocator: Option<HeapAllocator>,
    vm_allocator: VMAllocator,

    /// The flag to control if memory is zeroed out on free (`true`, default)
    /// or on alloc (`false`).
    ///
    /// A few games set this to `false` via a game-specific hack. See
    /// [crate::Environment] for more info.
    pub(super) zero_memory_on_free: bool,
    // Experimental direct construction. Only single-item guest calloc
    // blocks at previously measured sizes are eligible, until their free.
    pub(crate) measured_classes: std::collections::HashMap<u32, Vec<u32>>,
    pub(crate) direct_blocks: std::collections::HashMap<u32, u32>,
    /// Diagnostic copies only; never consulted to allow or reject memory
    /// access.
    pub(crate) object_history: Option<Box<object_history::ObjectHistory>>,
    pub(crate) cf_version_read_probe: Option<u32>,
    diagnostic_watch_addresses: [u32; 8],
    diagnostic_watch_count: usize,
    diagnostic_guest_writes: [DiagnosticGuestWrite; DIAGNOSTIC_GUEST_WRITES],
    diagnostic_guest_writes_written: usize,
    diagnostic_current_thread: usize,
    diagnostic_started: std::time::Instant,
}

impl Mem {
    /// [According to Apple](https://developer.apple.com/library/archive/documentation/Cocoa/Conceptual/Multithreading/CreatingThreads/CreatingThreads.html)
    /// among others, the iPhone OS main thread stack size is 1MiB.
    pub const MAIN_THREAD_STACK_SIZE: GuestUSize = 1024 * 1024;

    /// Address of the lowest byte (not the base) of the main thread's stack.
    ///
    /// We are arbitrarily putting the stack at the top of the virtual address
    /// space (see also: stack.rs), I have no idea if this matches iPhone OS.
    pub const MAIN_THREAD_STACK_LOW_END: VAddr = 0u32.wrapping_sub(Self::MAIN_THREAD_STACK_SIZE);

    /// iPhone OS secondary thread stack size.
    pub const SECONDARY_THREAD_DEFAULT_STACK_SIZE: GuestUSize = 512 * 1024;

    /// Create a fresh instance of guest memory.
    pub fn new() -> Mem {
        let size = std::mem::size_of::<Bytes>() + HOST_SLACK_SIZE;

        let host_allocation = crate::mem::host::Allocation::new(size).unwrap_or_else(|e| {
            panic!("Couldn't reserve 4 GiB of address space for the emulated device: {e}")
        });
        let ptr = host_allocation.address();

        assert_eq!(
            ptr as usize & PAGE_SIZE_ALIGN_MASK as usize,
            0,
            "Failed to align host memory with guest memory"
        );

        let bytes = ptr as *mut Bytes;

        let vm_allocator = VMAllocator::new(0, Self::MAIN_THREAD_STACK_LOW_END);

        Mem {
            bytes,
            host_allocation,
            null_segment_size: 0,
            vm_allocator,
            heap_allocator: None,
            measured_classes: Default::default(),
            direct_blocks: Default::default(),
            zero_memory_on_free: true,
            object_history: None,
            cf_version_read_probe: None,
            diagnostic_watch_addresses: [0; 8],
            diagnostic_watch_count: 0,
            diagnostic_guest_writes: [DiagnosticGuestWrite::default(); DIAGNOSTIC_GUEST_WRITES],
            diagnostic_guest_writes_written: 0,
            diagnostic_current_thread: 0,
            diagnostic_started: std::time::Instant::now(),
        }
    }

    pub fn configure_guest_write_watches(&mut self, addresses: &[u32]) {
        self.diagnostic_watch_count = addresses.len().min(self.diagnostic_watch_addresses.len());
        self.diagnostic_watch_addresses[..self.diagnostic_watch_count]
            .copy_from_slice(&addresses[..self.diagnostic_watch_count]);
    }

    pub fn set_diagnostic_current_thread(&mut self, thread: usize) {
        self.diagnostic_current_thread = thread;
    }

    pub fn note_diagnostic_guest_write(
        &mut self,
        address: u32,
        size: u8,
        value: u64,
        raw_core_pc: u32,
        lr: u32,
    ) {
        let end = u64::from(address) + u64::from(size);
        if !self.diagnostic_watch_addresses[..self.diagnostic_watch_count]
            .iter()
            .any(|&watched| u64::from(watched) >= u64::from(address) && u64::from(watched) < end)
        {
            return;
        }
        let event = DiagnosticGuestWrite {
            elapsed_ms: self.diagnostic_started.elapsed().as_millis(),
            thread: self.diagnostic_current_thread,
            address,
            size,
            value,
            raw_core_pc,
            lr,
        };
        self.diagnostic_guest_writes
            [self.diagnostic_guest_writes_written % DIAGNOSTIC_GUEST_WRITES] = event;
        self.diagnostic_guest_writes_written =
            self.diagnostic_guest_writes_written.saturating_add(1);
    }

    pub fn dump_diagnostic_guest_writes(&self) {
        if self.diagnostic_watch_count == 0 {
            return;
        }
        echo_no_panic!(
            "level3 watched guest writes: addresses={:08x?} newest={} total={} (raw-core-pc is the CPU core's store-time PC; direct guest data access is disabled for this diagnostic)",
            &self.diagnostic_watch_addresses[..self.diagnostic_watch_count],
            DIAGNOSTIC_GUEST_WRITES,
            self.diagnostic_guest_writes_written
        );
        let count = self
            .diagnostic_guest_writes_written
            .min(DIAGNOSTIC_GUEST_WRITES);
        let start = self.diagnostic_guest_writes_written.saturating_sub(count);
        for index in start..self.diagnostic_guest_writes_written {
            let event = self.diagnostic_guest_writes[index % DIAGNOSTIC_GUEST_WRITES];
            echo_no_panic!(
                "level3 guest-write #{} ms={} tid={} address={:#010x} size={} value={:#018x} raw-core-pc={:#010x} lr={:#010x}",
                index + 1,
                event.elapsed_ms,
                event.thread,
                event.address,
                event.size,
                event.value,
                event.raw_core_pc,
                event.lr
            );
        }
    }

    pub fn create_heap(&mut self, size: GuestUSize) -> HeapAllocator {
        HeapAllocator::new(&mut self.vm_allocator, size)
    }

    pub fn destroy_heap(&mut self, heap: HeapAllocator) {
        for chunk in heap.into_vm_chunks() {
            self.vm_free(Ptr::from_bits(chunk.base), chunk.size.get());
        }
    }

    /// Sets up the null segment of the given size. There's no reason to call
    /// this outside of binary loading, and it won't be respected even if you
    /// do. The size must not have been set already, and must be page aligned.
    pub fn set_null_segment_size(&mut self, new_null_segment_size: VAddr) {
        // TODO?: Maybe this should be replaced with a per-page rwx/callback
        //        setting? Currently we don't properly follow segment
        //        protections, which means that applications can write into
        //        segments they shouldn't be able to. Adding that would fix
        //        this, along with removing this special case.
        assert!(self.null_segment_size == 0);
        assert!(new_null_segment_size.is_multiple_of(PAGE_SIZE));
        self.vm_allocator
            .allocate(Some(0), new_null_segment_size)
            .unwrap();
        self.null_segment_size = new_null_segment_size;
    }

    pub fn null_segment_size(&self) -> VAddr {
        self.null_segment_size
    }

    /// Get a pointer to the full 4GiB of memory. This is only for use when
    /// setting up the CPU, never call this otherwise.
    ///
    /// Safety: You must ensure that this pointer does not outlive the instance
    /// of [Mem]. You must not use it while a `&mut` is held on some region of
    /// guest memory.
    pub unsafe fn direct_memory_access_ptr(&mut self) -> *mut std::ffi::c_void {
        self.bytes.cast()
    }

    fn bytes(&self) -> &Bytes {
        unsafe { &*self.bytes }
    }
    fn bytes_mut(&mut self) -> &mut Bytes {
        unsafe { &mut *self.bytes }
    }

    // the performance characteristics of this hasn't been profiled, but it
    // seems like a good idea to help the compiler optimise for the fast path
    #[cold]
    fn null_check_fail(at: VAddr, size: GuestUSize) {
        panic!("Attempted null-page access at {at:#x} ({size:#x} bytes)")
    }

    /// Special version of [Self::bytes_at] that returns [None] rather than
    /// panicking on failure. Intended for debuggers and terminal diagnostics,
    /// where a bad guest pointer must not obscure the original fault.
    pub fn get_bytes_fallible(&self, addr: ConstVoidPtr, count: GuestUSize) -> Option<&[u8]> {
        if addr.to_bits() < self.null_segment_size {
            return None;
        }
        self.bytes()
            .get(addr.to_bits() as usize..)?
            .get(..count as usize)
    }
    /// Special version of [Self::bytes_at_mut] that returns [None] rather than
    /// panicking on failure. Intended for debuggers and terminal diagnostics.
    pub fn get_bytes_fallible_mut(
        &mut self,
        addr: ConstVoidPtr,
        count: GuestUSize,
    ) -> Option<&mut [u8]> {
        if addr.to_bits() < self.null_segment_size {
            return None;
        }
        self.bytes_mut()
            .get_mut(addr.to_bits() as usize..)?
            .get_mut(..count as usize)
    }

    /// Get a slice for reading `count` bytes. This is the basic primitive for
    /// safe read-only memory access.
    ///
    /// This will panic when `ptr` is within the null page, even if `count` is
    /// 0. This may be inconvenient in some cases, but it makes the behavior
    /// when deriving a pointer from the slice consistent (though you should use
    /// [Self::ptr_at] for that).
    pub fn bytes_at<const MUT: bool>(&self, ptr: Ptr<u8, MUT>, count: GuestUSize) -> &[u8] {
        if ptr.to_bits() < self.null_segment_size {
            Self::null_check_fail(ptr.to_bits(), count)
        }
        &self.bytes()[ptr.to_bits() as usize..][..count as usize]
    }
    /// Get a slice for reading `count` bytes without a null-page check.
    ///
    /// This **doesn't** panic at access within the null page.
    ///
    /// You shall have a good reason to use it instead of [Self::bytes_at]
    pub fn unchecked_bytes_at<const MUT: bool>(
        &self,
        ptr: Ptr<u8, MUT>,
        count: GuestUSize,
    ) -> &[u8] {
        &self.bytes()[ptr.to_bits() as usize..][..count as usize]
    }
    /// Get a slice for reading or writing `count` bytes. This is the basic
    /// primitive for safe read-write memory access.
    ///
    /// This will panic when `ptr` is within the null page, even if `count` is
    /// 0. This may be inconvenient in some cases, but it makes the behavior
    /// when deriving a pointer from the slice consistent (though you should use
    /// [Self::ptr_at_mut] for that).
    pub fn bytes_at_mut(&mut self, ptr: MutPtr<u8>, count: GuestUSize) -> &mut [u8] {
        if ptr.to_bits() < self.null_segment_size {
            Self::null_check_fail(ptr.to_bits(), count)
        }
        &mut self.bytes_mut()[ptr.to_bits() as usize..][..count as usize]
    }

    /// Get a pointer for reading an array of `count` elements of type `T`.
    /// Only use this for interfacing with unsafe C-like APIs.
    ///
    /// The `count` argument is purely for bounds-checking and does not affect
    /// the result.
    ///
    /// No guarantee is made about the alignment of the resulting pointer!
    /// Pointers that are well-aligned for the guest are not necessarily
    /// well-aligned for the host. Rust strictly requires pointers to be
    /// well-aligned when dereferencing them, or when constructing references or
    /// slices from them, so **be very careful**.
    pub fn ptr_at<T, const MUT: bool>(&self, ptr: Ptr<T, MUT>, count: GuestUSize) -> *const T
    where
        T: SafeRead,
    {
        let size = count.checked_mul(guest_size_of::<T>()).unwrap();
        self.bytes_at(ptr.cast(), size).as_ptr().cast()
    }
    /// A variation of [Self::ptr_at] without a null-page check.
    ///
    /// This **doesn't** panic at access within the null page.
    ///
    /// You shall have a good reason to use it instead of [Self::ptr_at]
    pub fn unchecked_ptr_at<T, const MUT: bool>(
        &self,
        ptr: Ptr<T, MUT>,
        count: GuestUSize,
    ) -> *const T
    where
        T: SafeRead,
    {
        let size = count.checked_mul(guest_size_of::<T>()).unwrap();
        self.unchecked_bytes_at(ptr.cast(), size).as_ptr().cast()
    }
    /// Get a pointer for reading or writing to an array of `count` elements of
    /// type `T`. Only use this for interfacing with unsafe C-like APIs.
    ///
    /// The `count` argument is purely for bounds-checking and does not affect
    /// the result.
    ///
    /// No guarantee is made about the alignment of the resulting pointer!
    /// Pointers that are well-aligned for the guest are not necessarily
    /// well-aligned for the host. Rust strictly requires pointers to be
    /// well-aligned when dereferencing them, or when constructing references or
    /// slices from them, so **be very careful**.
    pub fn ptr_at_mut<T>(&mut self, ptr: MutPtr<T>, count: GuestUSize) -> *mut T
    where
        T: SafeRead + SafeWrite,
    {
        let size = count.checked_mul(guest_size_of::<T>()).unwrap();
        self.bytes_at_mut(ptr.cast(), size).as_mut_ptr().cast()
    }

    /// Transform a host pointer addressing a location in guest memory back into
    /// a guest pointer. This exists solely to deal with OpenGL `glGetPointerv`.
    /// You should never have another reason to use this.
    ///
    /// Panics if the host pointer is not addressing a location in guest memory.
    pub fn host_ptr_to_guest_ptr(&self, host_ptr: *const std::ffi::c_void) -> ConstVoidPtr {
        let host_ptr = host_ptr.cast::<u8>();
        let guest_mem_range = self.bytes().as_ptr_range();
        assert!(guest_mem_range.contains(&host_ptr));
        let guest_addr = host_ptr as usize - guest_mem_range.start as usize;
        Ptr::from_bits(u32::try_from(guest_addr).unwrap())
    }

    /// Read a value for memory. This is the preferred way to read memory in
    /// most cases.
    pub fn read<T, const MUT: bool>(&self, ptr: Ptr<T, MUT>) -> T
    where
        T: SafeRead,
    {
        // This is unsafe unless we are careful with which types SafeRead is
        // implemented for!
        // This would also be unsafe if the non-unaligned method was used.
        unsafe { self.ptr_at(ptr, 1).read_unaligned() }
    }
    /// Write a value to memory. This is the preferred way to write memory in
    /// most cases.
    pub fn write<T>(&mut self, ptr: MutPtr<T>, value: T)
    where
        T: SafeWrite,
    {
        let size = guest_size_of::<T>();
        assert!(size > 0);
        let slice = self.bytes_at_mut(ptr.cast(), size);
        let ptr: *mut T = slice.as_mut_ptr().cast();
        // It's unaligned because what is well-aligned for the guest is not
        // necessarily well-aligned for the host.
        // This would be unsafe if the non-unaligned method was used.
        unsafe { ptr.write_unaligned(value) }
    }

    /// C-style `memmove`.
    pub fn memmove(&mut self, dest: MutVoidPtr, src: ConstVoidPtr, size: GuestUSize) {
        let src = src.to_bits() as usize;
        let dest = dest.to_bits() as usize;
        let size = size as usize;
        self.bytes_mut()
            .copy_within(src..src.checked_add(size).unwrap(), dest)
    }

    /// Allocate `size` bytes in the default heap.
    pub fn alloc(&mut self, size: GuestUSize) -> MutVoidPtr {
        self.alloc_in_heap(None, size)
    }

    /// Allocate `size` bytes in `heap`.
    pub fn alloc_in_heap(
        &mut self,
        heap: Option<&mut HeapAllocator>,
        size: GuestUSize,
    ) -> MutVoidPtr {
        let (vm, heap) = self.allocators_mut(heap);
        let alloc = match heap.alloc(vm, size) {
            None => {
                panic!("Could not find large enough chunk to allocate {size:#x} bytes")
            }
            Some(alloc) => alloc,
        };
        let ptr = Ptr::from_bits(alloc.base);

        if let Some(history) = &mut self.object_history {
            history.heap_event(alloc.base, size, "heap-allocated");
            history.event(alloc.base, "heap-address-reused", 0, size);
        }

        // A recycled chunk can include a raw C allocation that was returned
        // without scrubbing. Clear all rounded capacity before exposing it,
        // including when the allocator has split or merged adjacent chunks.
        if alloc.size.get() <= HeapAllocator::HEAP_ALLOCATION_THRESHOLD
        {
            // malloc_size exposes the whole rounded allocation to the guest.
            self.bytes_at_mut(ptr.cast(), alloc.size.get()).fill(0);
        }
        log_dbg!("Allocated {:?} ({:#x} bytes)", ptr, size);
        ptr
    }

    /// Allocate `size` bytes using the virtual memory allocator.
    /// All allocations are page aligned, page sized and zeroed.
    pub fn vm_alloc(
        &mut self,
        address: Option<VAddr>,
        size: GuestUSize,
    ) -> Result<MutVoidPtr, VMAllocError> {
        let allocation = self.vm_allocator.allocate(address, size)?;

        let ptr = Ptr::from_bits(allocation.base);

        // VM allocations are always 0 initialized.
        // TODO: Can this be done with vm_advise/equivalents
        self.bytes_at_mut(ptr.cast(), allocation.size.get()).fill(0);

        Ok(ptr)
    }

    /// Allocate `size` bytes initialized to 0.
    pub fn calloc(&mut self, size: GuestUSize) -> MutVoidPtr {
        let ptr = self.alloc(size);
        self.bytes_at_mut(ptr.cast(), size).fill(0);
        ptr
    }

    pub fn valloc(&mut self, size: GuestUSize) -> MutVoidPtr {
        let (vm, heap) = self.allocators_mut(None);
        let alloc = match heap.valloc(vm, size) {
            None => {
                panic!("Could not find large enough chunk to vallocate {size:#x} bytes")
            }
            Some(alloc) => alloc,
        };
        assert!(alloc.base.is_multiple_of(PAGE_SIZE));
        let alloc_size = alloc.size.get();
        assert!(alloc_size.is_multiple_of(PAGE_SIZE));
        let ptr = Ptr::from_bits(alloc.base);
        self.bytes_at_mut(ptr.cast(), alloc_size).fill(0);
        log_dbg!(
            "Vallocated {:?} ({:#x} bytes requested, {:#x} bytes allocated)",
            ptr,
            size,
            alloc_size
        );
        ptr
    }

    /// Get size of allocation at `ptr` in the default heap.
    pub fn malloc_size(&mut self, ptr: ConstVoidPtr) -> GuestUSize {
        self.malloc_size_in_heap(None, ptr)
    }

    pub(crate) fn live_heap_size(&self, address: u32) -> Option<u32> {
        self.heap_allocator.as_ref()?.live_size(address)
    }

    /// Get size of allocation at `ptr` in `heap`.
    pub fn malloc_size_in_heap(
        &mut self,
        heap: Option<&mut HeapAllocator>,
        ptr: ConstVoidPtr,
    ) -> GuestUSize {
        let (_, heap) = self.allocators_mut(heap);
        heap.find_allocated_size(ptr.to_bits())
    }

    /// Resize allocation at `old_ptr` to `size` bytes in the default heap.
    pub fn realloc(&mut self, old_ptr: MutVoidPtr, size: GuestUSize) -> MutVoidPtr {
        self.realloc_in_heap(None, old_ptr, size)
    }

    /// Resize allocation at `old_ptr` to `size` bytes in `heap`.
    pub fn realloc_in_heap(
        &mut self,
        mut heap: Option<&mut HeapAllocator>,
        old_ptr: MutVoidPtr,
        size: GuestUSize,
    ) -> MutVoidPtr {
        if old_ptr.is_null() {
            return self.alloc_in_heap(heap, size);
        }
        // TODO: for a moment we always assume that we do not have enough size
        //       to realloc inplace
        let old_size = self.malloc_size_in_heap(heap.as_deref_mut(), old_ptr.cast_const());
        if !self.direct_blocks.is_empty() {
            self.direct_blocks.remove(&old_ptr.to_bits());
        }
        if old_size >= size {
            return old_ptr;
        }
        let new_ptr = self.alloc_in_heap(heap.as_deref_mut(), size);
        self.memmove(new_ptr, old_ptr.cast_const(), old_size);
        self.free_in_heap(heap, old_ptr);
        new_ptr
    }

    /// Free allocations made with non vm prefixed `alloc` methods on
    /// this type in the default heap.
    pub fn free(&mut self, ptr: MutVoidPtr) {
        self.free_in_heap(None, ptr);
    }

    /// Free an allocation made with one of the `alloc` methods in `heap`.
    pub fn free_in_heap(&mut self, heap: Option<&mut HeapAllocator>, ptr: MutVoidPtr) {
        self.release_chunk(heap, ptr, self.zero_memory_on_free);
    }

    /// Raw guest free has no promise of immediate scrubbing. Retire the
    /// allocation now but leave the bytes until reuse. Host objects and VM
    /// mappings still follow their existing teardown and clearing rules.
    pub(crate) fn free_guest_raw(&mut self, ptr: MutVoidPtr) {
        self.release_chunk(None, ptr, false);
    }

    fn release_chunk(&mut self, heap: Option<&mut HeapAllocator>, ptr: MutVoidPtr, scrub: bool) {
        let (vm, heap) = self.allocators_mut(heap);
        // valloc can return even a single page directly to the VM allocator.
        let clear = scrub || heap.is_external(ptr.to_bits());
        let size = heap.free(vm, ptr.to_bits());
        if !self.direct_blocks.is_empty() {
            self.direct_blocks.remove(&ptr.to_bits());
        }

        if let Some(history) = &mut self.object_history {
            history.heap_event(ptr.to_bits(), size, "heap-freed");
            history.event(ptr.to_bits(), "heap-free-completed", 0, size);
        }

        if clear {
            self.bytes_at_mut(ptr.cast(), size).fill(0);
        }

        log_dbg!("Freed {:?} ({:#x} bytes)", ptr, size);
    }

    /// Free an allocation made with `vm_alloc` or `reserve`. All allocations
    /// within the provided range are freed.
    pub fn vm_free(&mut self, ptr: MutVoidPtr, size: GuestUSize) {
        let freed = self.vm_allocator.deallocate(ptr.to_bits(), size);
        if !self.direct_blocks.is_empty() {
            self.direct_blocks.retain(|p, _| p.wrapping_sub(freed.base) >= freed.size.get());
        }
        if let Some(history) = &mut self.object_history {
            history.vm_freed(freed.base, freed.size.get());
        }
        // VM allocations are always 0 initialized.
        // TODO: Can this be done with vm_advise/equivalents
        self.bytes_at_mut(Ptr::from_bits(freed.base), freed.size.get())
            .fill(0);
    }

    /// Allocate memory large enough for a value of type `T` and write the value
    /// to it. Equivalent to [Self::alloc] + [Self::write].
    pub fn alloc_and_write<T>(&mut self, value: T) -> MutPtr<T>
    where
        T: SafeWrite,
    {
        let ptr = self.alloc(guest_size_of::<T>()).cast();
        self.write(ptr, value);
        ptr
    }

    /// Allocate and write a C string. This method will add a null terminator,
    /// so it is optimal if the input slice does not already contain one.
    pub fn alloc_and_write_cstr(&mut self, str_bytes: &[u8]) -> MutPtr<u8> {
        let len = str_bytes.len().try_into().unwrap();
        let ptr = self.alloc(len + 1).cast();
        self.bytes_at_mut(ptr, len).copy_from_slice(str_bytes);
        self.write(ptr + len, b'\0');
        ptr
    }

    /// Get a C string (null-terminated) as a slice. The null terminator is not
    /// included in the slice.
    pub fn cstr_at<const MUT: bool>(&self, ptr: Ptr<u8, MUT>) -> &[u8] {
        let mut len = 0;
        while self.read(ptr + len) != b'\0' {
            len += 1;
        }
        self.bytes_at(ptr, len)
    }

    /// Get a C string (null-terminated) as a string slice, if it is valid
    /// UTF-8, otherwise returning a byte slice. The null terminator is not
    /// included in the slice.
    pub fn cstr_at_utf8<const MUT: bool>(&self, ptr: Ptr<u8, MUT>) -> Result<&str, &[u8]> {
        let bytes = self.cstr_at(ptr);
        std::str::from_utf8(bytes).map_err(|_| bytes)
    }

    pub fn wcstr_at<const MUT: bool>(&self, ptr: Ptr<wchar_t, MUT>) -> String {
        let mut len = 0;
        while self.read(ptr + len) != wchar_t::default() {
            len += 1;
        }
        let iter = self
            .bytes_at(ptr.cast(), len * guest_size_of::<wchar_t>())
            .chunks(4)
            .map(|chunk| char::from_u32(u32::from_le_bytes(chunk.try_into().unwrap())).unwrap());
        String::from_iter(iter)
    }

    /// Permanently mark a region of address space as being unusable to the
    /// memory allocator.
    pub fn reserve(&mut self, base: VAddr, size: GuestUSize) {
        self.vm_allocator.allocate(Some(base), size).unwrap();
    }

    /// Returns a mutable references to the vm allocator and either the
    /// provided heap or the default heap if no heap is provided.
    fn allocators_mut<'a>(
        &'a mut self,
        heap: Option<&'a mut HeapAllocator>,
    ) -> (&'a mut VMAllocator, &'a mut HeapAllocator) {
        let vm = &mut self.vm_allocator;
        let heap = heap.unwrap_or_else(|| {
            self.heap_allocator
                .get_or_insert_with(|| HeapAllocator::new(vm, HeapAllocator::HEAP_CHUNK_SIZE))
        });

        (vm, heap)
    }
}

#[cfg(test)]
mod diagnostic_write_tests {
    use super::*;

    #[test]
    fn raw_guest_free_scrubs_even_small_vm_backed_pages() {
        let mut mem = Mem::new();
        let p = mem.valloc(1);
        mem.bytes_at_mut(p.cast(), PAGE_SIZE).fill(0xab);
        mem.free_guest_raw(p);
        assert!(mem.bytes_at_mut(p.cast(), PAGE_SIZE).iter().all(|&b| b == 0));
    }

    #[test]
    fn raw_guest_free_retires_node_and_scrubs_split_reuse() {
        let mut mem = Mem::new();
        let p = mem.alloc(61);
        let size = mem.malloc_size(p.cast_const());
        mem.bytes_at_mut(p.cast(), size).fill(0xab);
        mem.free_guest_raw(p);
        assert_eq!(mem.live_heap_size(p.to_bits()), None);
        assert_eq!(mem.bytes_at_mut(p.cast(), 4), &[0xab; 4]);
        let a = mem.alloc(13);
        let b = mem.alloc(31);
        assert_eq!(a, p);
        for q in [a, b] {
            let capacity = mem.malloc_size(q.cast_const());
            assert!(mem.bytes_at_mut(q.cast(), capacity).iter().all(|&v| v == 0));
            mem.free(q);
        }
    }

    #[test]
    fn phase28_heap_clear_timing_keeps_reused_capacity_clean() {
        for on_free in [true, false] {
            let mut mem = Mem::new();
            mem.zero_memory_on_free = on_free;
            let p = mem.alloc(13);
            let capacity = mem.malloc_size(p.cast_const());
            mem.bytes_at_mut(p.cast(), capacity).fill(0xab);
            mem.free(p);
            let expected = if on_free { 0 } else { 0xab };
            assert!(mem
                .bytes_at_mut(p.cast(), capacity)
                .iter()
                .all(|&v| v == expected));
            let q = mem.alloc(13);
            assert_eq!(p, q);
            assert!(mem.bytes_at_mut(q.cast(), capacity).iter().all(|&v| v == 0));
            mem.free(q);
        }
    }

    #[test]
    fn configured_guest_write_watch_is_overlap_aware_and_bounded() {
        let mut mem = Mem::new();
        mem.configure_guest_write_watches(&[0x334f8c]);
        mem.set_diagnostic_current_thread(7);
        mem.note_diagnostic_guest_write(0x334f88, 4, 1, 0x1000, 0x2001);
        assert_eq!(mem.diagnostic_guest_writes_written, 0);
        mem.note_diagnostic_guest_write(0x334f8a, 4, 0x1122, 0x1004, 0x2001);
        assert_eq!(mem.diagnostic_guest_writes_written, 1);
        let event = mem.diagnostic_guest_writes[0];
        assert_eq!(event.thread, 7);
        assert_eq!(event.address, 0x334f8a);
        assert_eq!(event.value, 0x1122);

        for value in 0..(DIAGNOSTIC_GUEST_WRITES + 3) {
            mem.note_diagnostic_guest_write(
                0x334f8c,
                4,
                value as u64,
                0x3000 + value as u32 * 4,
                0x4001,
            );
        }
        assert_eq!(
            mem.diagnostic_guest_writes_written,
            DIAGNOSTIC_GUEST_WRITES + 4
        );
    }
}

#[cfg(test)]
mod guest_mapping_lifecycle_tests {
    use super::*;

    #[test]
    fn development_256_repeated_guest_mappings_are_actually_released() {
        assert_eq!(host::live_mapping_count(), 0);
        for generation in 1..=40 {
            let mem = Mem::new();
            assert_eq!(
                host::live_mapping_count(),
                1,
                "generation {generation} must own exactly one guest mapping"
            );
            drop(mem);
            assert_eq!(
                host::live_mapping_count(),
                0,
                "generation {generation} must confirm its unmap before the next reservation"
            );
            finish_guest_memory_lifecycle();
        }
    }
}
