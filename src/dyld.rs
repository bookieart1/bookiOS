/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! Dynamic linker.
//!
//! iPhone OS's dynamic linker, `dyld`, is the namesake of this module.
//!
//! This is where the magic of "high-level emulation" can begin to happen.
//! The guest app will reference various functions, constants, classes etc from
//! iPhone OS's system frameworks and other dynamically-linked libraries, but
//! instead of actually loading and linking the original framework binaries,
//! this "dynamic linker" will generate appropriate stubs for calling into
//! touchHLE's own implementations of the frameworks, which are "host code"
//! (i.e. not themselves running under emulation).
//!
//! This also does normal dynamic linking for libgcc, libstdc++, etc.
//!
//! See [crate::mach_o] for resources.

mod dylib_list;

use crate::abi::{CallFromGuest, GuestFunction};
use crate::cpu::Cpu;
use crate::frameworks::foundation::ns_string;
use crate::mach_o::{MachO, SectionType};
use crate::mem::{ConstVoidPtr, GuestUSize, Mem, MutPtr, MutVoidPtr, Ptr};
use crate::objc::{nil, ClassExports, ObjC};
use crate::Environment;
use std::collections::HashMap;

pub use dylib_list::DYLIB_LIST;

/// Struct used to expose a host implementation of a dynamic library (usually a
/// framework) to the linker.
///
/// Each module that wants to expose a library to guest code should export a
/// constant using this type, which collects all the relevant [ClassExports],
/// [ConstantExports] and [FunctionExports] for the library. For example:
///
/// ```ignore
/// pub const DYLIB: HostDylib = HostDylib {
///     path: "/System/Library/Frameworks/FooBarKit.framework/FooBarKit",
///     aliases: &[],
///     class_exports: &[baz::CLASSES],
///     constant_exports: &[qux::CONSTANTS],
///     function_exports: &[qux::FUNCTIONS, baz::FUNCTIONS],
/// };
/// ```
///
/// The `path` should be the canonical notional filesystem path that the library
/// is referenced by on the real OS, for example `"/usr/lib/libobjc.A.dylib"`
/// or `"/System/Library/Frameworks/Foundation.framework/Foundation"`. For
/// libraries that have several symlinked paths, non-canonical alternate
/// paths can be listed under `aliases`, for example `"/usr/lib/libobjc.dylib"`.
pub struct HostDylib {
    pub path: &'static str,
    pub aliases: &'static [&'static str],
    pub class_exports: &'static [ClassExports],
    pub constant_exports: &'static [ConstantExports],
    pub function_exports: &'static [FunctionExports],
}

pub type HostFunction = &'static dyn CallFromGuest;

/// Type for lists of functions exported by host implementations of dynamic
/// libraries (usually frameworks).
///
/// Each module that wants to expose functions to guest code should export a
/// constant using this type, e.g.:
///
/// ```ignore
/// pub const FUNCTIONS: FunctionExports = &[
///    ("_NSFoo", &/* ... */),
///    ("_NSBar", &/* ... */),
///    /* ... */
/// ];
/// ```
///
/// All the constants like this can then be collected into a [HostDylib].
///
/// The strings are the mangled symbol names. For C functions, this is just the
/// name prefixed with an underscore.
///
/// For convenience, use [export_c_func]:
///
/// ```ignore
/// pub const FUNCTIONS: FunctionExports = &[
///     export_c_func!(NSFoo(_, _)),
///     export_c_func!(NSBar()),
/// ];
/// ```
///
/// See also [ConstantExports] and [ClassExports].
pub type FunctionExports = &'static [(&'static str, HostFunction)];

/// Macro for exporting a function with C-style name mangling. See
/// [FunctionExports].
///
/// ```ignore
/// export_c_func!(NSFoo(_, _))
/// ```
///
/// will desugar to:
///
/// ```ignore
/// ("_NSFoo", &(NSFoo as (&mut Environment, _, _) -> _))
/// ```
///
/// The function needs to be explicitly casted because a bare function reference
/// defaults to a different type than a pure fn pointer, which is the type that
/// [CallFromGuest] is implemented on. This macro will do the casting for you,
/// but you will need to supply an underscore for each parameter.
#[macro_export]
macro_rules! export_c_func {
    ($name:ident ($($_:ty),*)) => {
        (
            concat!("_", stringify!($name)),
            &($name as fn(&mut $crate::Environment, $($_),*) -> _)
        )
    };
}
pub use crate::export_c_func; // #[macro_export] is weird...

/// Other variant of [export_c_func] macro, allowing to define an alias
/// for the exporting function. This is useful then alias may contain
/// characters not normally allowed for Rust function's names. (e.g. `$`)
#[macro_export]
macro_rules! export_c_func_aliased {
    ($alias:literal, $name:ident ($($_:ty),*)) => {
        (
            concat!("_", $alias),
            &($name as fn(&mut $crate::Environment, $($_),*) -> _)
        )
    };
}
pub use crate::export_c_func_aliased; // #[macro_export] is weird...

/// Type for describing a constant (C `extern const` symbol) that will be
/// created by the linker if the guest app references it. See [ConstantExports].
pub enum HostConstant {
    NSString(&'static str),
    NullPtr,
    Custom(fn(&mut Environment) -> ConstVoidPtr),
}

/// Type for lists of constants exported by host implementations of  dynamic
/// libraries (usually frameworks).
///
/// Each module that wants to expose functions to guest code should export a
/// constant using this type, e.g.:
///
/// ```ignore
/// pub const CONSTANT: ConstantExports = &[
///    ("_kNSFooBar", HostConstant::NSString("NSFooBar")),
///    /* ... */
/// ];
/// ```
///
/// All the constants like this can then be collected into a [HostDylib].
///
/// The strings are the mangled symbol names. For C constants, this is just the
/// name prefixed with an underscore.
///
/// See also [FunctionExports], [ClassExports].
pub type ConstantExports = &'static [(&'static str, HostConstant)];

/// Search the list of [HostDylib]s for a class/constant/function by its symbol.
///
/// Example usage: `search_host_dylibs(|dylib| dylib.function_exports, "_foo")`
pub fn search_host_dylibs<T, F>(get_exports: F, symbol: &str) -> Option<&'static (&'static str, T)>
where
    F: Fn(&HostDylib) -> &'static [&'static [(&'static str, T)]],
{
    // TODO: In general, we should rarely if ever need to search the full set
    //       of dylibs for a symbol. Now that we know which symbols belong to
    //       which libraries, we should at least only search libraries that are
    //       referenced by the app and currently "loaded". We probably should
    //       also implement the Mach-O two-level symbol namespacing eventually.
    DYLIB_LIST
        .iter()
        .copied()
        .map(get_exports)
        .find_map(|lists| search_lists(lists, symbol))
}

/// Helper for working with [ClassExports]/[ConstantExports]/[FunctionExports].
fn search_lists<T>(
    lists: &'static [&'static [(&'static str, T)]],
    symbol: &str,
) -> Option<&'static (&'static str, T)> {
    lists
        .iter()
        .flat_map(|&n| n)
        .find(|&(sym, _)| *sym == symbol)
}

fn encode_a32_svc(imm: u32) -> u32 {
    assert!(imm & 0xff000000 == 0);
    imm | 0xef000000
}
fn encode_a32_ret() -> u32 {
    0xe12fff1e
}
fn encode_a32_trap() -> u32 {
    0xe7ffdefe
}

fn write_return_to_host_routine(mem: &mut Mem, svc: u32) -> GuestFunction {
    let routine = [
        encode_a32_svc(svc),
        // When a return-to-host occurs, it's the host's responsibility
        // to reset the PC to somewhere else. So something has gone
        // wrong if this is executed.
        encode_a32_trap(),
    ];
    let ptr: MutPtr<u32> = mem.alloc(4 * 2).cast();
    mem.write(ptr + 0, routine[0]);
    mem.write(ptr + 1, routine[1]);
    let ptr = GuestFunction::from_addr_with_thumb_bit(ptr.to_bits());
    assert!(!ptr.is_thumb());
    ptr
}
pub struct Dyld {
    pub(crate) test_es2: bool,
    pub(crate) weak_class_refs: bool,
    /// List of host functions that have been "linked" and had SVCs assigned.
    ///
    /// The `&'static str` part here is purely for debugging and could be
    /// removed in release builds if it's ever necessary.
    linked_host_functions: Vec<(&'static str, HostFunction)>,
    return_to_host_routine: Option<GuestFunction>,
    thread_exit_routine: Option<GuestFunction>,
    constants_to_link_later: Vec<(MutPtr<ConstVoidPtr>, &'static str, &'static HostConstant)>,
    string_symbols: HashMap<&'static str, ConstVoidPtr>,
    non_lazy_host_functions: HashMap<&'static str, GuestFunction>,
}

impl Dyld {
    // Lazy stubs, address-taken imports and runtime lookup must see the
    // same feature set. Preserve ordinary host exports first.
    fn host_function(&self, symbol: &str) -> Option<&'static (&'static str, HostFunction)> {
        search_host_dylibs(|dylib| dylib.function_exports, symbol).or_else(|| {
            if !self.test_es2 { return None; }
            crate::frameworks::opengles::PROBE.iter().find(|entry| entry.0 == symbol)
        })
    }

    /// We reserve this SVC ID for invoking the lazy linker.
    pub const SVC_LAZY_LINK: u32 = 0;
    /// We reserve this SVC ID for the exit routine for spawned threads.
    pub const SVC_THREAD_EXIT: u32 = 1;
    /// We reserve this SVC ID for the special return-to-host routine.
    pub const SVC_RETURN_TO_HOST: u32 = 2;
    /// The range of SVC IDs `SVC_LINKED_FUNCTIONS_BASE..` is used to reference
    /// [Self::linked_host_functions] entries.
    pub const SVC_LINKED_FUNCTIONS_BASE: u32 = Self::SVC_RETURN_TO_HOST + 1;
    /// We reserve this SVC ID for lazy linking and returning right after.
    /// It is also a mask for the linked functions to indicate that an
    /// additional return instruction needs to be manually executed after
    /// handling the SVC.
    pub const SVC_LAZY_LINK_RET_FLAG: u32 = 0x800000;

    const SYMBOL_STUB1_INSTRUCTIONS: [u32; 1] = [0xe59ff000]; // mask this with lowest 12 bits to restore instructions
    const SYMBOL_STUB_INSTRUCTIONS: [u32; 2] = [0xe59fc000, 0xe59cf000];
    const PIC_SYMBOL_STUB_INSTRUCTIONS: [u32; 3] = [0xe59fc004, 0xe08fc00c, 0xe59cf000];

    pub fn new() -> Dyld {
        Dyld {
            test_es2: false,
            weak_class_refs: false,
            linked_host_functions: Vec::new(),
            return_to_host_routine: None,
            thread_exit_routine: None,
            constants_to_link_later: Vec::new(),
            string_symbols: HashMap::new(),
            non_lazy_host_functions: HashMap::new(),
        }
    }

    pub fn return_to_host_routine(&self) -> GuestFunction {
        self.return_to_host_routine.unwrap()
    }

    pub fn thread_exit_routine(&self) -> GuestFunction {
        self.thread_exit_routine.unwrap()
    }

    /// Identify a linked host function while execution is paused immediately
    /// after its A32 SVC instruction. This is used only by bounded terminal
    /// diagnostics; it does not affect dispatch.
    pub fn host_function_symbol_at_pc(&self, mem: &Mem, pc: u32) -> Option<&'static str> {
        let svc_address = pc.checked_sub(4)?;
        let bytes = mem.get_bytes_fallible(ConstVoidPtr::from_bits(svc_address), 4)?;
        let instruction = u32::from_le_bytes(bytes.try_into().ok()?);
        if instruction & 0xff00_0000 != 0xef00_0000 {
            return None;
        }
        let svc = instruction & 0x00ff_ffff;
        let svc = svc & !Self::SVC_LAZY_LINK_RET_FLAG;
        let index = svc.checked_sub(Self::SVC_LINKED_FUNCTIONS_BASE)? as usize;
        self.linked_host_functions
            .get(index)
            .map(|&(symbol, _)| symbol)
    }

    #[cfg(windows)]
    pub(crate) fn linked_symbol(&self, svc: u32) -> Option<&'static str> {
        let id = (svc & !Self::SVC_LAZY_LINK_RET_FLAG).checked_sub(Self::SVC_LINKED_FUNCTIONS_BASE)?;
        self.linked_host_functions.get(id as usize).map(|entry| entry.0)
    }

    /// Whether an SVC value names a currently linked host function. Used only
    /// to emit failure context before the existing dispatch path rejects an
    /// invalid SVC.
    pub fn has_svc_handler(&self, svc: u32) -> bool {
        if matches!(
            svc,
            Self::SVC_LAZY_LINK
                | Self::SVC_LAZY_LINK_RET_FLAG
                | Self::SVC_THREAD_EXIT
                | Self::SVC_RETURN_TO_HOST
        ) {
            return true;
        }
        let svc = svc & !Self::SVC_LAZY_LINK_RET_FLAG;
        let Some(index) = svc.checked_sub(Self::SVC_LINKED_FUNCTIONS_BASE) else {
            return false;
        };
        (index as usize) < self.linked_host_functions.len()
    }

    /// Do linking-related tasks that need doing right after loading the
    /// binaries.
    pub fn do_initial_linking(
        &mut self,
        bins: &[MachO],
        mem: &mut Mem,
        objc: &mut ObjC,
        mut diagnostics: Option<&mut crate::diagnostics::Recorder>,
        allow_guest_openfeint: bool,
    ) -> Result<(), String> {
        assert!(self.return_to_host_routine.is_none());
        assert!(self.thread_exit_routine.is_none());
        self.return_to_host_routine =
            Some(write_return_to_host_routine(mem, Self::SVC_RETURN_TO_HOST));
        self.thread_exit_routine = Some(write_return_to_host_routine(mem, Self::SVC_THREAD_EXIT));

        // Currently assuming only the app binary contains Objective-C things.

        objc.register_bin_selectors(&bins[0], mem)?;
        objc.register_host_selectors(mem);

        for bin in bins {
            self.setup_lazy_linking(bin, mem);
            // Must happen before `register_bin_classes`, else superclass
            // pointers will be wrong.
            self.do_non_lazy_linking(bin, bins, mem, objc, diagnostics.as_deref_mut());
        }

        objc.register_bin_classes(&bins[0], mem, allow_guest_openfeint);
        objc.register_bin_categories(&bins[0], mem);

        ns_string::register_constant_strings(&bins[0], mem, objc);
        Ok(())
    }

    /// Dumps all lazy symbols (functions) referenced by the binary
    /// as JSON to stdout.
    ///
    /// The JSON has the following form:
    /// ```json
    /// {
    ///     "object": "lazy_symbols",
    ///     "symbols": [
    ///         {
    ///             "symbol": ((name of symbol)),
    ///             "linked_to": "host" | "dylib" | null,
    ///             "dylib": ((name of dylib)) | null,
    ///         },
    ///         ...
    ///     ]
    /// }
    /// ```
    pub fn dump_lazy_symbols(
        &mut self,
        bins: &[MachO],
        file: &mut std::fs::File,
    ) -> Result<(), std::io::Error> {
        use std::io::Write;
        // Guest binary is always bin 0.
        let stubs = bins[0].get_section(SectionType::SymbolStubs).unwrap();
        let info = stubs.dyld_indirect_symbol_info.as_ref().unwrap();
        writeln!(
            file,
            "{{\n    \"object\":\"lazy_symbols\",\n    \"symbols\": ["
        )?;

        'sym: for (i, symbol) in info.indirect_undef_symbols.iter().enumerate() {
            // Why doesn't json allow trailing commas...
            let comma = if i == info.indirect_undef_symbols.len() - 1 {
                ""
            } else {
                ","
            };
            let symbol = symbol.as_ref().unwrap();
            if let Some(&(_, _)) = self.host_function(symbol) {
                writeln!(
                    file,
                    "        {{ \"symbol\": \"{symbol}\", \"linked_to\": \"host\"}}{comma}"
                )?;
                continue;
            }
            for dylib in bins.iter() {
                if dylib.exported_symbols.contains_key(symbol) {
                    writeln!(
                        file,
                        "        {{ \"symbol\": \"{}\", \"linked_to\": \"dylib\", \"dylib\": \"{}\"}}{}",
                        symbol, dylib.name, comma
                    )?;
                    continue 'sym;
                }
            }
            writeln!(file, "        {{ \"symbol\": \"{symbol}\" }}{comma}")?;
        }
        writeln!(file, "    ]\n}}")
    }

    /// Dumps all non-objc symbols provided by touchHLE.
    ///
    /// The dump format is Objective-C code (with meaningless types) that can be
    /// compiled to generate stub libraries that can be linked against, with
    /// comments providing the paths each library would be installed to.
    /// This is used for building the integration tests.
    pub fn dump_host_symbols(file: &mut std::fs::File) -> Result<(), std::io::Error> {
        use std::io::Write;
        for dylib in DYLIB_LIST {
            writeln!(file, "// {}", dylib.path)?;
            for alias in dylib.aliases {
                writeln!(file, "// {alias}")?;
            }
            for (class_name, _) in dylib.class_exports.iter().copied().flatten() {
                writeln!(file, "@interface {class_name}")?;
                writeln!(file, "@end")?;
                writeln!(file, "@implementation {class_name}")?;
                writeln!(file, "@end")?;
            }
            for (constant_symbol, _) in dylib.constant_exports.iter().copied().flatten() {
                writeln!(file, "int {};", constant_symbol.strip_prefix("_").unwrap())?;
            }
            for (function_symbol, _) in dylib.function_exports.iter().copied().flatten() {
                writeln!(
                    file,
                    "void {}() {{}}",
                    function_symbol.strip_prefix("_").unwrap()
                )?;
            }
        }
        Ok(())
    }

    /// [Self::do_initial_linking] but for when this is the app picker's special
    /// environment with no binary (see [crate::Environment::new_without_app]).
    pub fn do_initial_linking_with_no_bins(&mut self, mem: &mut Mem, objc: &mut ObjC) {
        assert!(self.return_to_host_routine.is_none());
        assert!(self.thread_exit_routine.is_none());
        self.return_to_host_routine =
            Some(write_return_to_host_routine(mem, Self::SVC_RETURN_TO_HOST));
        self.thread_exit_routine = Some(write_return_to_host_routine(mem, Self::SVC_THREAD_EXIT));

        objc.register_host_selectors(mem);
    }

    /// Set up lazy-linking stubs for a loaded binary.
    ///
    /// Dynamic linking of functions on iPhone OS usually happens "lazily",
    /// which means that the linking is delayed until the function is first
    /// called. This is achieved by using stub functions. Instead of calling the
    /// external function directly, the app code will call a stub function, and
    /// that stub will either jump to the dynamic linker (which will link in the
    /// external function and then jump to it), or on subsequent calls, jump
    /// straight to the external function.
    ///
    /// These stubs already exist in the binary, but they need to be rewritten
    /// so that they will invoke our dynamic linker.
    fn setup_lazy_linking(&self, bin: &MachO, mem: &mut Mem) {
        let Some(stubs) = bin.get_section(SectionType::SymbolStubs) else {
            return;
        };

        let entry_size = stubs.dyld_indirect_symbol_info.as_ref().unwrap().entry_size;

        // two or three A32 instructions (PIC stub needs one more) followed by
        // the address or offset of the corresponding __la_symbol_ptr
        let expected_instructions = match entry_size {
            4 => &[],
            12 => Self::SYMBOL_STUB_INSTRUCTIONS.as_slice(),
            16 => Self::PIC_SYMBOL_STUB_INSTRUCTIONS.as_slice(),
            _ => unimplemented!(),
        };

        assert!(stubs.size % entry_size == 0);
        let stub_count = stubs.size / entry_size;
        for i in 0..stub_count {
            let ptr: MutPtr<u32> = Ptr::from_bits(stubs.addr + i * entry_size);

            for (j, &instr) in expected_instructions.iter().enumerate() {
                assert!(mem.read(ptr + j.try_into().unwrap()) == instr);
            }

            // For convenience, make the stub return once the SVC is done
            // (Otherwise we have to manually update the PC)
            if entry_size == 4 {
                mem.write(ptr + 0, encode_a32_svc(Self::SVC_LAZY_LINK_RET_FLAG));
            } else {
                mem.write(ptr + 0, encode_a32_svc(Self::SVC_LAZY_LINK));
                mem.write(ptr + 1, encode_a32_ret());
            }
            if entry_size == 16 {
                // This is preceded by a return instruction, so if we do execute
                // it, something has gone wrong.
                mem.write(ptr + 2, encode_a32_trap());
            }
            // Leave the __la_symbol_ptr intact in case we want to link it to
            // a real symbol later.
        }
    }

    /// Link non-lazy symbols for a loaded binary.
    ///
    /// These are usually constants, Objective-C classes, or vtable pointers.
    /// Since the linking must be done upfront, we can't in general delay errors
    /// about missing implementations until the point of use. For that reason,
    /// this will spit out a warning to stderr for everything missing, so that
    /// there's at least some indication about why the emulator might crash.
    ///
    /// `bin` is the binary to link non-lazy symbols for, `bins` is the set of
    /// binaries symbols may be looked up in.
    fn do_non_lazy_linking(
        &mut self,
        bin: &MachO,
        bins: &[MachO],
        mem: &mut Mem,
        objc: &mut ObjC,
        mut diagnostics: Option<&mut crate::diagnostics::Recorder>,
    ) {
        let mut unhandled_relocations: HashMap<&str, Vec<u32>> = HashMap::new();
        for &(ptr_ptr, ref name) in &bin.external_relocations {
            let ptr_ptr: MutPtr<ConstVoidPtr> = Ptr::from_bits(ptr_ptr);
            // There will be an existing value at the address, which is an
            // offset that should be applied to the external symbol's address.
            // It is often 0, but not always.
            let offset: u32 = mem.read(ptr_ptr).to_bits();
            let target: ConstVoidPtr = if let Some(name) = name.strip_prefix("_OBJC_CLASS_$_") {
                // Only an optional consumer reference can vanish. A reference
                // to a superclass or a required class remains strict.
                if self.weak_class_refs
                    && offset == 0
                    && bin.weak_imports.contains(&ptr_ptr.to_bits())
                    && bin.sections.iter().any(|s| s.name == "__objc_classrefs"
                        && ptr_ptr.to_bits().wrapping_sub(s.addr) < s.size)
                    && search_host_dylibs(|dylib| dylib.class_exports, name).is_none()
                    && !bins.iter().any(|b| b.exported_symbols.contains_key(&format!("_OBJC_CLASS_${name}")))
                    && objc.lookup_class(name, mem).is_none_or(|c| objc.is_unimplemented_class(c))
                {
                    log!("Missing weak class reference: {}", name);
                    mem.write(ptr_ptr, ConstVoidPtr::null());
                    continue;
                }
                objc.link_class(name, /* is_metaclass: */ false, mem)
                    .cast()
                    .cast_const()
            } else if let Some(name) = name.strip_prefix("_OBJC_METACLASS_$_") {
                objc.link_class(name, /* is_metaclass: */ true, mem)
                    .cast()
                    .cast_const()
            } else if name == "___CFConstantStringClassReference" {
                // See ns_string::register_constant_strings
                nil.cast().cast_const()
            } else if let Some(&external_addr) = bins
                .iter()
                .flat_map(|other_bin| other_bin.exported_symbols.get(name))
                .next()
            {
                // Often used for C++ RTTI
                Ptr::from_bits(external_addr)
            } else if let Some((symbol, _)) =
                self.host_function(name)
            {
                // We want the same symbol name to always point to the same
                // function.
                let trampoline_ptr = self
                    .create_proc_address_no_inval(mem, symbol)
                    .unwrap()
                    .to_ptr();
                log_dbg!(
                    "Linked external relocation to host function {} at {:?}",
                    symbol,
                    trampoline_ptr
                );
                trampoline_ptr
            } else if let Some(&(key, ref template)) =
                search_host_dylibs(|dylib| dylib.constant_exports, name)
            {
                // Block literals in __data can carry a direct bind on their
                // isa word. No non-lazy pointer slot represents this address.
                // Reuse the same stable markers as indirect references.
                if offset == 0
                    && matches!(
                        name.as_str(),
                        "__NSConcreteGlobalBlock"
                            | "__NSConcreteStackBlock"
                            | "__NSConcreteMallocBlock"
                    )
                {
                    self.constants_to_link_later.push((ptr_ptr, key, template));
                }
                // Other constants are handled through __nl_symbol_ptr.
                continue;
            } else {
                unhandled_relocations
                    .entry(name)
                    .or_default()
                    .push(ptr_ptr.to_bits());
                continue;
            };
            // wrapping_add() is used in case the offset is negative. I haven't
            // seen it happen, but it would make sense if that is allowed.
            mem.write(
                ptr_ptr,
                Ptr::from_bits(target.to_bits().wrapping_add(offset)),
            )
        }
        // Collecting unhandled relocations for the same symbol onto one line
        // makes the log output much less spammy.
        for (name, addrs) in unhandled_relocations {
            if let Some(recorder) = diagnostics.as_deref_mut() {
                recorder.note_unresolved_relocation(&bin.name, name, &addrs);
            }
            log!(
                "Warning: unhandled external relocation {:?} in {:?} at {}",
                name,
                bin.name,
                addrs
                    .into_iter()
                    .map(|addr| format!("{addr:#x}"))
                    .collect::<Vec<String>>()
                    .join(", "),
            );
        }

        let Some(ptrs) = bin.get_section(SectionType::NonLazySymbolPointers) else {
            return;
        };
        let info = ptrs.dyld_indirect_symbol_info.as_ref().unwrap();

        let entry_size = info.entry_size;
        assert!(entry_size == 4);
        assert!(ptrs.size % entry_size == 0);
        let ptr_count = ptrs.size / entry_size;
        'ptr_loop: for i in 0..ptr_count {
            let Some(symbol) = info.indirect_undef_symbols[i as usize].as_deref() else {
                continue;
            };

            let ptr_ptr: MutPtr<ConstVoidPtr> = Ptr::from_bits(ptrs.addr + i * entry_size);

            for other_bin in bins {
                if let Some(&addr) = other_bin.exported_symbols.get(symbol) {
                    mem.write(ptr_ptr, Ptr::from_bits(addr));
                    continue 'ptr_loop;
                }
            }

            if let Some((symbol, _)) = self.host_function(symbol) {
                // We want the same symbol name to always point to the same
                // function. It could point to a specific stub entry, but it's
                // easier to just create a new function and point all the stub
                // entries to it.
                let trampoline_ptr = self
                    .create_proc_address_no_inval(mem, symbol)
                    .unwrap()
                    .to_ptr();
                mem.write(ptr_ptr, trampoline_ptr);
                log_dbg!(
                    "Linked non-lazy host function {} at {:?}",
                    symbol,
                    trampoline_ptr
                );
                log_dbg!("{:?}", self.non_lazy_host_functions);
                continue;
            }
            if let Some(&(key, ref template)) = search_host_dylibs(|dylib| dylib.constant_exports, symbol)
            {
                // Delay linking of constant until we have a `&mut Environment`,
                // that makes it much easier to build NSString objects etc.
                self.constants_to_link_later.push((ptr_ptr, key, template));
                continue;
            }

            log!(
                "Warning: unhandled non-lazy symbol {:?} at {:?} in \"{}\"",
                symbol,
                ptr_ptr,
                bin.name
            );
        }

        // FIXME: check for internal relocations?
    }

    // The exported address points to a per-process slot holding the object.
    // Equal string values under different symbols must not alias the slot.
    fn string_slot(env: &mut Environment, key: &'static str, value: &'static str) -> ConstVoidPtr {
        if let Some(&ptr) = env.dyld.string_symbols.get(key) {
            return ptr;
        }
        let object = ns_string::get_static_str(env, value);
        let slot = env.mem.alloc_and_write(object).cast().cast_const();
        env.dyld.string_symbols.insert(key, slot);
        slot
    }

    pub(crate) fn lookup_string_export(
        env: &mut Environment,
        library: Option<&str>,
        symbol: &str,
    ) -> Option<ConstVoidPtr> {
        let entry = DYLIB_LIST.iter().filter(|d| {
            library.is_none_or(|path| d.path == path || d.aliases.contains(&path))
        }).find_map(|d| search_lists(d.constant_exports, symbol))?;
        match &entry.1 {
            HostConstant::NSString(value) => Some(Self::string_slot(env, entry.0, value)),
            _ => None,
        }
    }

    /// Do linking that can only be done once there is a full [Environment].
    /// Not to be confused with lazy linking.
    pub fn do_late_linking(env: &mut Environment) {
        // TODO: do symbols ever appear in __nl_symbol_ptr multiple times?

        let to_link = std::mem::take(&mut env.dyld.constants_to_link_later);
        for (symbol_ptr_ptr, key, template) in to_link {
            let symbol_ptr: ConstVoidPtr = match template {
                HostConstant::NSString(value) => Self::string_slot(env, key, value),
                HostConstant::NullPtr => {
                    let null_ptr: ConstVoidPtr = Ptr::null();
                    let null_ptr_ptr = env.mem.alloc_and_write(null_ptr);
                    null_ptr_ptr.cast().cast_const()
                }
                HostConstant::Custom(f) => f(env),
            };
            env.mem.write(symbol_ptr_ptr, symbol_ptr.cast());
        }
    }

    /// Return a host function that can be called to handle an SVC instruction
    /// encountered during CPU emulation. If `None` is returned, the execution
    /// needs to resume at `svc_pc`.
    pub fn get_svc_handler(
        &mut self,
        bins: &[MachO],
        mem: &mut Mem,
        cpu: &mut Cpu,
        svc_pc: u32,
        svc: u32,
    ) -> Option<HostFunction> {
        match svc {
            Self::SVC_LAZY_LINK | Self::SVC_LAZY_LINK_RET_FLAG => {
                self.do_lazy_link(bins, mem, cpu, svc_pc)
            }
            Self::SVC_THREAD_EXIT | Self::SVC_RETURN_TO_HOST => unreachable!(), // don't handle here
            Self::SVC_LINKED_FUNCTIONS_BASE.. => {
                let f = self.linked_host_functions.get(
                    ((svc & !Self::SVC_LAZY_LINK_RET_FLAG) - Self::SVC_LINKED_FUNCTIONS_BASE)
                        as usize,
                );
                let Some(&(symbol, f)) = f else {
                    panic!("Unexpected SVC #{svc} at {svc_pc:#x}");
                };
                log_dbg!("Call to host function, already linked: {}", symbol);
                Some(f)
            }
        }
    }

    fn do_lazy_link(
        &mut self,
        bins: &[MachO],
        mem: &mut Mem,
        cpu: &mut Cpu,
        svc_pc: u32,
    ) -> Option<HostFunction> {
        // Links by restoring the original stub function, then updating
        // __la_symbol_ptr to the appropriate function.
        fn link_by_restoring_stub(
            mem: &mut Mem,
            cpu: &mut Cpu,
            linked_function: u32,
            svc_pc: u32,
            entry_size: u32,
            pic_offset: u32,
        ) -> (MutPtr<u32>, MutPtr<u32>) {
            let original_instructions = match entry_size {
                4 => Dyld::SYMBOL_STUB1_INSTRUCTIONS.as_slice(),
                12 => Dyld::SYMBOL_STUB_INSTRUCTIONS.as_slice(),
                16 => Dyld::PIC_SYMBOL_STUB_INSTRUCTIONS.as_slice(),
                _ => unreachable!(),
            };
            let instruction_count: GuestUSize = original_instructions.len().try_into().unwrap();

            // Restore the original stub, which calls the __la_symbol_ptr
            let stub_function_ptr: MutPtr<u32> = Ptr::from_bits(svc_pc);
            if entry_size == 4 {
                mem.write(stub_function_ptr, original_instructions[0] | pic_offset)
            } else {
                for (i, &instr) in original_instructions.iter().enumerate() {
                    mem.write(stub_function_ptr + i.try_into().unwrap(), instr)
                }
            }

            cpu.invalidate_cache_range(stub_function_ptr.to_bits(), instruction_count * 4);

            // Update the __la_symbol_ptr
            let la_symbol_ptr: MutPtr<u32> = if entry_size == 12 {
                // Normal stub: absolute address
                let addr = mem.read(stub_function_ptr + instruction_count);
                Ptr::from_bits(addr)
            } else {
                // The PIC (position-independent code) stub uses a
                // PC-relative offset rather than an absolute address.
                if entry_size == 4 {
                    let offset = mem.read(stub_function_ptr) & 0xFFF;
                    Ptr::from_bits(stub_function_ptr.to_bits() + offset + 8)
                } else {
                    let offset = mem.read(stub_function_ptr + instruction_count);
                    Ptr::from_bits(stub_function_ptr.to_bits() + offset + 12)
                }
            };
            mem.write(la_symbol_ptr, linked_function);
            (stub_function_ptr, la_symbol_ptr)
        }

        let (stubs, pic_offset) = bins
            .iter()
            .find_map(|bin| {
                let stubs = bin.get_section(SectionType::SymbolStubs)?;
                if !(stubs.addr..(stubs.addr + stubs.size)).contains(&svc_pc) {
                    return None;
                }
                let pic_offset = bin
                    .get_section(SectionType::LazySymbolPointers)
                    .map_or(0, |lazy_ptrs| lazy_ptrs.addr - stubs.addr);
                Some((stubs, pic_offset))
            })
            .unwrap();

        let info = stubs.dyld_indirect_symbol_info.as_ref().unwrap();

        let offset = svc_pc - stubs.addr;
        assert!(offset.is_multiple_of(info.entry_size));
        let idx = (offset / info.entry_size) as usize;

        let symbol = info.indirect_undef_symbols[idx].as_deref().unwrap();

        if let Some(&addr) = self.non_lazy_host_functions.get(symbol) {
            // The host function was already linked non-lazily, point the
            // stub and __la_symbol_ptr to the function.
            let (stub_function_ptr, la_symbol_ptr) = link_by_restoring_stub(
                mem,
                cpu,
                addr.addr_with_thumb_bit(),
                svc_pc,
                info.entry_size,
                pic_offset,
            );
            log_dbg!(
                "Linked host function {} at {:?}/{:?} to existing stub ({:?}).",
                symbol,
                stub_function_ptr,
                la_symbol_ptr,
                addr,
            );
            // The stub jumps to the non-lazy function, which calls the
            // host function.
            return None;
        }

        let linked = self.host_function(symbol);
        if let Some(&(symbol, f)) = linked {
            // Allocate an SVC ID for this host function
            let idx: u32 = self.linked_host_functions.len().try_into().unwrap();
            let mut svc = idx + Self::SVC_LINKED_FUNCTIONS_BASE;
            // Indicate to the handler to return manually after call
            if info.entry_size == 4 {
                assert!(svc < Self::SVC_LAZY_LINK_RET_FLAG);
                svc |= Self::SVC_LAZY_LINK_RET_FLAG;
            }
            self.linked_host_functions.push((symbol, f));

            // Rewrite stub function to call this host function
            let stub_function_ptr: MutPtr<u32> = Ptr::from_bits(svc_pc);
            mem.write(stub_function_ptr, encode_a32_svc(svc));
            if info.entry_size != 4 {
                assert!(mem.read(stub_function_ptr + 1) == encode_a32_ret());
            }

            cpu.invalidate_cache_range(stub_function_ptr.to_bits(), 4);

            log_dbg!(
                "Linked {} at {:?} to host implementation",
                symbol,
                stub_function_ptr
            );

            // Return the host function so that we can call it now that we're
            // done.
            return Some(f);
        }

        for dylib in bins.iter() {
            if let Some(&addr) = dylib.exported_symbols.get(symbol) {
                let (stub_function_ptr, la_symbol_ptr) =
                    link_by_restoring_stub(mem, cpu, addr, svc_pc, info.entry_size, pic_offset);
                log_dbg!(
                    "Linked {} at {:?}/{:?} to {:#x} from {}",
                    symbol,
                    stub_function_ptr,
                    la_symbol_ptr,
                    addr,
                    dylib.name
                );
                // Tell the caller it needs to restart execution at svc_pc.
                return None;
            }
        }

        panic!("Call to unimplemented function {symbol}");
    }

    /// Creates a guest function that will call a host function with the name
    /// `symbol`. This can be used to implement "get proc address" functions.
    /// Note that no attempt is made to deduplicate or deallocate these, so
    /// excessive use would create a memory leak.
    ///
    /// The name must be the mangled symbol name. Returns [Err] if there's no
    /// such function.
    pub fn create_proc_address(
        &mut self,
        mem: &mut Mem,
        cpu: &mut Cpu,
        symbol: &str,
    ) -> Result<GuestFunction, ()> {
        let function_ptr = self.create_proc_address_no_inval(mem, symbol)?;

        // Just in case
        cpu.invalidate_cache_range(function_ptr.addr_without_thumb_bit(), 8);
        Ok(function_ptr)
    }

    /// Internal [Self::create_proc_address] that doesn't invalidate the cache.
    /// For use before a [Cpu] is available.
    fn create_proc_address_no_inval(
        &mut self,
        mem: &mut Mem,
        symbol: &str,
    ) -> Result<GuestFunction, ()> {
        let &(symbol, f) = self.host_function(symbol).ok_or(())?;
        if let Some(&cached_fn) = self.non_lazy_host_functions.get(symbol) {
            return Ok(cached_fn);
        }
        let function_ptr = self.create_guest_function(mem, symbol, f);
        self.non_lazy_host_functions.insert(symbol, function_ptr);
        Ok(function_ptr)
    }

    pub fn create_guest_function(
        &mut self,
        mem: &mut Mem,
        symbol: &'static str,
        f: HostFunction,
    ) -> GuestFunction {
        // Allocate an SVC ID for this host function
        let idx: u32 = self.linked_host_functions.len().try_into().unwrap();
        let svc = idx + Self::SVC_LINKED_FUNCTIONS_BASE;
        self.linked_host_functions.push((symbol, f));

        // Create guest function to call this host function
        let function_ptr = mem.alloc(8);
        let function_ptr: MutPtr<u32> = function_ptr.cast();
        mem.write(function_ptr + 0, encode_a32_svc(svc));
        mem.write(function_ptr + 1, encode_a32_ret());

        GuestFunction::from_addr_with_thumb_bit(function_ptr.to_bits())
    }

    /// Like [Self::create_proc_address], but takes an unmangled C name and
    /// returns a raw pointer to guest memory.
    pub fn create_function_address(
        &mut self,
        mem: &mut Mem,
        cpu: &mut Cpu,
        name: &str,
    ) -> Result<MutVoidPtr, ()> {
        let symbol = format!("_{name}");
        let address = self.create_proc_address(mem, cpu, &symbol)?;
        Ok(Ptr::from_bits(address.addr_with_thumb_bit()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Freeze the registered interfaces independently of the phone archive.
    #[test]
    fn development_windows_registered_interfaces() {
        use std::collections::BTreeSet;
        macro_rules! compare {
            ($field:ident, $file:literal) => {{
                let mut expected: BTreeSet<_> =
                    include_str!($file).split_ascii_whitespace().collect();
                if stringify!($field) == "class_exports" {
                    // Test-only probes are registered only under cfg(test).
                    expected.extend([
                        "DrainTestDelegate", "LaunchRotationProbe", "Phase28MoveView",
                        "PhaseEightReplacingController", "PhaseEightSource", "PhaseFiveProxy",
                        "PhaseFiveSink", "PhaseSevenFieldDelegate", "PhaseSevenNavigationProbe",
                        "RootAppearanceProbe",
                    ]);
                }
                let registered: BTreeSet<_> = DYLIB_LIST
                    .iter()
                    .flat_map(|d| d.$field.iter().copied().flatten())
                    .map(|entry| entry.0)
                    .collect();
                let missing: Vec<_> = expected.difference(&registered).collect();
                let added: Vec<_> = registered.difference(&expected).collect();
                assert!(
                    missing.is_empty() && added.is_empty(),
                    "missing {missing:?}, unreviewed {added:?}"
                );
            }};
        }
        compare!(class_exports, "dyld/reviewed-classes.txt");
        compare!(constant_exports, "dyld/reviewed-constants.txt");
        compare!(function_exports, "dyld/reviewed-functions.txt");
    }

    #[test]
    fn development_windows_method_ownership() {
        use std::collections::BTreeSet;
        let expected: BTreeSet<_> = include_str!("dyld/reviewed-methods.txt").lines().collect();
        let mut actual = BTreeSet::new();
        for (owner, template) in DYLIB_LIST
            .iter()
            .flat_map(|d| d.class_exports.iter().copied().flatten())
        {
            if let Some(parent) = template.superclass {
                actual.insert(format!("{owner} :{parent}"));
            }
            for (prefix, methods) in [
                ("+", template.class_methods),
                ("-", template.instance_methods),
            ] {
                for (name, _) in methods {
                    actual.insert(format!("{owner} {prefix}{name}"));
                }
            }
        }
        let registered = actual.iter().map(String::as_str).collect::<BTreeSet<_>>();
        let missing = expected.difference(&registered).collect::<Vec<_>>();
        let added = registered.difference(&expected).collect::<Vec<_>>();
        assert!(
            missing.is_empty() && added.is_empty(),
            "missing {missing:?}, unreviewed {added:?}"
        );
    }

    fn diagnostic_test_function(_env: &mut Environment) -> u32 {
        0
    }

    #[test]
    fn phase26c_weak_missing_class_is_nil_only_in_optional_reference_slots() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let addr = env.mem.calloc(16).to_bits();
        let unknown = "_OBJC_CLASS_$_UnavailableFixture";
        let bin = MachO {
            name: "weak".into(),
            dynamic_libraries: vec![],
            sections: vec![crate::mach_o::Section {
                name: "__objc_classrefs".into(),
                addr,
                size: 12,
                type_: SectionType::Normal,
                dyld_indirect_symbol_info: None,
            }],
            exported_symbols: HashMap::new(),
            weak_imports: [addr, addr+4, addr+12].into_iter().collect(),
            external_relocations: vec![(addr, unknown.into()), (addr+4, "_OBJC_CLASS_$_NSObject".into()),
                                       (addr+8, unknown.into()), (addr+12, unknown.into())],
            entry_point_pc: None,
            text_segment_base: None,
            last_segment_end: 0,
        };
        let mut options = crate::options::Options::default();
        assert!(options.weak_class_refs);
        env.dyld.weak_class_refs = options.weak_class_refs;
        assert!(options.parse_argument("--test-strict-class-refs").unwrap());
        assert!(!options.weak_class_refs);
        env.dyld.do_non_lazy_linking(&bin, &[], &mut env.mem, &mut env.objc, None);
        let word = |offset: u32| env.mem.read::<u32, true>(Ptr::from_bits(addr + offset));
        assert_eq!(word(0), 0);
        assert_ne!(word(4), 0);
        assert_ne!(word(8), 0);
        assert_eq!(word(8), word(12));
    }

    #[test]
    fn phase26c_nonlazy_isa_binds_a_readable_zero_offset_and_leaves_unknowns_alone() {
        use crate::mach_o::{DyldIndirectSymbolInfo, Section};
        let env = &mut Environment::new_fake_for_test_with_thread();
        let addr = env.mem.calloc(8).to_bits();
        let name = "_OBJC_IVAR_$_NSObject.isa";
        let bin = MachO {
            name: "ivar".into(),
            dynamic_libraries: vec![],
            sections: vec![Section {
                name: "__nl_symbol_ptr".into(),
                addr, size: 8, type_: SectionType::NonLazySymbolPointers,
                dyld_indirect_symbol_info: Some(DyldIndirectSymbolInfo {
                    entry_size: 4,
                    indirect_undef_symbols: vec![Some(name.into()), Some("_OBJC_IVAR_$_NSObject.unknown".into())],
                }),
            }],
            exported_symbols: HashMap::new(),
            weak_imports: Default::default(),
            external_relocations: vec![(addr, name.into())],
            entry_point_pc: None,
            text_segment_base: None,
            last_segment_end: 0,
        };
        env.dyld.do_non_lazy_linking(&bin, &[], &mut env.mem, &mut env.objc, None);
        Dyld::do_late_linking(env);
        let word: u32 = env.mem.read::<u32, true>(Ptr::from_bits(addr));
        assert_ne!(word, 0);
        let offset: u32 = env.mem.read::<u32, true>(Ptr::from_bits(word));
        assert_eq!(offset, 0);
        let other: u32 = env.mem.read::<u32, true>(Ptr::from_bits(addr + 4));
        assert_eq!(other, 0);
    }

    #[test]
    fn phase3_global_block_literal_is_linked_without_a_pointer_table() {
        use crate::objc::{id, msg};
        let mut e = Environment::new_fake_for_test_with_thread();
        let env = &mut e;
        let addr = env.mem.calloc(24).to_bits();
        let literal: id = Ptr::from_bits(addr);
        env.mem.write(Ptr::from_bits(addr + 4), 1u32 << 28);
        let bin = MachO {
            name: "global-block".into(),
            dynamic_libraries: vec![],
            sections: vec![],
            exported_symbols: HashMap::new(),
            weak_imports: Default::default(),
            external_relocations: vec![(addr, "__NSConcreteGlobalBlock".into())],
            entry_point_pc: None,
            text_segment_base: None,
            last_segment_end: 0,
        };
        env.dyld
            .do_non_lazy_linking(&bin, &[], &mut env.mem, &mut env.objc, None);
        Dyld::do_late_linking(env);
        let isa: id = env.mem.read(literal.cast::<id>());
        assert!(!isa.is_null());
        assert_eq!(isa, env.objc.block_marker(1));
        let stack = env.mem.alloc(0x1000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x1000;
        let copy: id = msg![env;literal copy];
        assert_eq!(copy, literal);
        () = msg![env;copy release];
        assert_eq!(
            env.mem.read::<u32, true>(Ptr::from_bits(addr + 4)),
            1u32 << 28
        );
    }

    #[test]
    fn identifies_linked_host_function_at_post_svc_pc() {
        let mut mem = Mem::new();
        let mut dyld = Dyld::new();
        let function = dyld.create_guest_function(
            &mut mem,
            "_diagnostic_test_function",
            &(diagnostic_test_function as fn(&mut Environment) -> u32),
        );

        assert_eq!(
            dyld.host_function_symbol_at_pc(&mem, function.addr_without_thumb_bit() + 4),
            Some("_diagnostic_test_function")
        );
        assert_eq!(
            dyld.host_function_symbol_at_pc(&mem, function.addr_without_thumb_bit() + 8),
            None
        );
    }
}
