/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! `stdio.h`

use super::posix_io::{
    self, off_t, O_APPEND, O_CREAT, O_EXCL, O_RDONLY, O_RDWR, O_TRUNC, O_WRONLY, STDERR_FILENO,
    STDIN_FILENO, STDOUT_FILENO,
};
use crate::dyld::{export_c_func, ConstantExports, FunctionExports, HostConstant};
use crate::fs::GuestPath;
use crate::libc::errno::{get_errno, set_errno, EBUSY, EEXIST, EINVAL};
use crate::libc::string::strlen;
use crate::mem::{ConstPtr, ConstVoidPtr, GuestUSize, Mem, MutPtr, MutVoidPtr, Ptr, SafeRead};
use crate::Environment;

use crate::environment::{ThreadBlock, ThreadId};
use crate::libc::mach::time::mach_absolute_time;
use std::collections::HashMap;
use std::io::Write;

// Standard C functions

pub mod printf;

const EOF: i32 = -1;

struct FILEHostObject {
    /// `ungetc()` implementation
    pushbacks: Vec<u8>,
    lock_count: u32,
    owning_thread: Option<ThreadId>,
}

#[allow(clippy::upper_case_acronyms)]
/// C `FILE` struct. This is an opaque type in C, so the definition here is our
/// own.
pub(crate) struct FILE {
    fd: posix_io::FileDescriptor,
}
unsafe impl SafeRead for FILE {}

#[derive(Default)]
pub struct State {
    // Guest apps have no terminal. Keep a real per-environment stream so
    // scanf and ___stdinp agree, including after a guest freopen.
    input: Option<MutPtr<FILE>>,
    input_eof: bool,
    input_closed: bool,
    file_streams: HashMap<MutPtr<FILE>, FILEHostObject>,
}
impl State {
    fn get_mut(env: &mut Environment) -> &mut Self {
        &mut env.libc_state.stdio
    }
    fn get_file_host_obj_mut(
        &mut self,
        mem: &mut Mem,
        file_ptr: MutPtr<FILE>,
    ) -> &mut FILEHostObject {
        let FILE { fd } = mem.read(file_ptr);
        if matches!(fd, STDIN_FILENO | STDOUT_FILENO | STDERR_FILENO)
            && !self.file_streams.contains_key(&file_ptr)
        {
            // Special case, need to do a lazy creation of host object
            self.file_streams.insert(
                file_ptr,
                FILEHostObject {
                    pushbacks: Vec::new(),
                    lock_count: 0,
                    owning_thread: None,
                },
            );
        }
        self.file_streams.get_mut(&file_ptr).unwrap()
    }
    pub(crate) fn try_acquire_file_object_lock(
        &mut self,
        mem: &mut Mem,
        file_ptr: MutPtr<FILE>,
        thread_id: ThreadId,
    ) -> bool {
        let FILEHostObject {
            lock_count,
            owning_thread,
            ..
        } = self.get_file_host_obj_mut(mem, file_ptr);
        if *lock_count == 0 {
            assert!(owning_thread.is_none());
            *lock_count = 1;
            *owning_thread = Some(thread_id);
            true
        } else {
            false
        }
    }
}

fn _touchHLE_check_file_object_lock(env: &mut Environment, file_ptr: MutPtr<FILE>) {
    let FILEHostObject {
        lock_count,
        owning_thread,
        ..
    } = env
        .libc_state
        .stdio
        .get_file_host_obj_mut(&mut env.mem, file_ptr);
    // Technically, stdio should use same locking mechanism as `flockfile`.
    // Practically, we don't need that as we are single host threaded.
    //
    // Still, an app can call a stdio function with currently
    // `flockfile`-locked FILE object from another thread.
    // TODO: handle indirect locking
    assert!(
        (owning_thread.is_none() && *lock_count == 0) || *owning_thread == Some(env.current_thread)
    );
}

#[allow(non_camel_case_types)]
type fpos_t = off_t;

fn fopen_flags(env: &Environment, mode: ConstPtr<u8>) -> i32 {
    // Some testing on macOS suggests Apple's implementation will just ignore
    // flags it doesn't know about, and unfortunately real-world apps seem to
    // rely on this, e.g. using "wt" to mean open for writing in text mode,
    // even though that's not a real flag. The one thing that is required is for
    // a known basic mode (r/w/a) to come first.

    let mode = env.mem.cstr_at(mode);
    let [basic_mode @ (b'r' | b'w' | b'a'), flags @ ..] = mode else {
        panic!(
            "Unexpected or missing fopen() mode first character: {:?}",
            mode.first()
        );
    };
    let mut plus = false;
    for &flag in flags {
        match flag {
            // binary flag does nothing on UNIX
            b'b' => (),
            b'+' => plus = true,
            other => {
                log!("Tolerating unrecognized fopen() mode flag: {:?}", other);
            }
        }
    }

    match (basic_mode, plus) {
        (b'r', false) => O_RDONLY,
        (b'r', true) => O_RDWR,
        (b'w', false) => O_WRONLY | O_CREAT | O_TRUNC,
        (b'w', true) => O_RDWR | O_CREAT | O_TRUNC,
        (b'a', false) => O_WRONLY | O_APPEND | O_CREAT,
        (b'a', true) => O_RDWR | O_APPEND | O_CREAT,
        _ => unreachable!(),
    }
}

fn standard_input(env: &mut Environment) -> MutPtr<FILE> {
    if env.libc_state.stdio.input_closed {
        return Ptr::null();
    }
    if let Some(stream) = env.libc_state.stdio.input {
        return stream;
    }
    let stream = env.mem.alloc_and_write(FILE { fd: STDIN_FILENO });
    env.libc_state.stdio.input = Some(stream);
    stream
}

fn fopen(env: &mut Environment, filename: ConstPtr<u8>, mode: ConstPtr<u8>) -> MutPtr<FILE> {
    let flags = fopen_flags(env, mode);

    match posix_io::open_direct(env, filename, flags) {
        -1 => Ptr::null(),
        fd => {
            let res = env.mem.alloc_and_write(FILE { fd });
            assert!(!State::get_mut(env).file_streams.contains_key(&res));
            State::get_mut(env).file_streams.insert(
                res,
                FILEHostObject {
                    pushbacks: Vec::new(),
                    lock_count: 0,
                    owning_thread: None,
                },
            );
            res
        }
    }
}

fn freopen(
    env: &mut Environment,
    filename: ConstPtr<u8>,
    mode: ConstPtr<u8>,
    file_ptr: MutPtr<FILE>,
) -> MutPtr<FILE> {
    if file_ptr.is_null() || filename.is_null() || mode.is_null() {
        set_errno(env, EINVAL);
        return Ptr::null();
    }

    _touchHLE_check_file_object_lock(env, file_ptr);
    let flags = fopen_flags(env, mode);
    let old_fd = env.mem.read(file_ptr).fd;

    // `freopen` closes the old stream even if opening the replacement fails.
    // Keep the caller-owned FILE allocation itself stable, as required by a
    // successful call, and leave it with an invalid descriptor on failure so a
    // later fclose can still release the stream object deterministically.
    let _ = posix_io::close(env, old_fd);
    let new_fd = posix_io::open_direct(env, filename, flags);
    env.mem.write(file_ptr, FILE { fd: new_fd });
    let host = env
        .libc_state
        .stdio
        .get_file_host_obj_mut(&mut env.mem, file_ptr);
    host.pushbacks.clear();

    if new_fd == -1 {
        Ptr::null()
    } else {
        file_ptr
    }
}

fn fread(
    env: &mut Environment,
    mut buffer: MutVoidPtr,
    item_size: GuestUSize,
    n_items: GuestUSize,
    file_ptr: MutPtr<FILE>,
) -> GuestUSize {
    // TODO: handle errno properly
    set_errno(env, 0);

    _touchHLE_check_file_object_lock(env, file_ptr);

    if item_size == 0 {
        return 0;
    }

    // Yes, the item_size/n_items split doesn't mean anything. The C standard
    // really does expect you to just multiply and divide like this, with no
    // attempt being made to ensure a whole number are read or written!
    let mut total_size = item_size.checked_mul(n_items).unwrap();
    // ungetc rewinds seekable descriptors. Advance for pushed bytes even
    // when they satisfy the entire request, as fgetc does.
    let fd = env.mem.read(file_ptr).fd;
    if fd != STDIN_FILENO && total_size != 0 {
        let count = env.libc_state.stdio.get_file_host_obj_mut(&mut env.mem, file_ptr)
            .pushbacks.len().min(total_size as usize);
        if count > 0 && posix_io::lseek(env, fd, count as _, SEEK_CUR) < 0 {
            return 0;
        }
    }
    let FILEHostObject {
        ref mut pushbacks, ..
    } = env
        .libc_state
        .stdio
        .get_file_host_obj_mut(&mut env.mem, file_ptr);
    let already_read = if !pushbacks.is_empty() {
        let to_copy = pushbacks.len().min(total_size as usize);
        let offset = pushbacks.len() - to_copy;

        _ = &pushbacks[offset..].reverse();
        let to_copy: GuestUSize = to_copy.try_into().unwrap();
        env.mem
            .bytes_at_mut(buffer.cast(), to_copy)
            .copy_from_slice(&pushbacks[offset..]);
        pushbacks.truncate(offset);

        if total_size == to_copy {
            return total_size / item_size;
        }
        total_size -= to_copy;
        let ptr: MutPtr<u8> = buffer.cast();
        buffer = (ptr + to_copy).cast();
        to_copy
    } else {
        0
    };
    let FILE { fd } = env.mem.read(file_ptr);
    if fd == STDIN_FILENO {
        if total_size != 0 {
            env.libc_state.stdio.input_eof = true;
        }
        return already_read / item_size;
    }
    match posix_io::read(env, fd, buffer, total_size) {
        // TODO: ferror() support.
        -1 => already_read / item_size,
        bytes_read => {
            let bytes_read: GuestUSize = bytes_read.try_into().unwrap();
            (bytes_read + already_read) / item_size
        }
    }
}

fn fgetc(env: &mut Environment, file_ptr: MutPtr<FILE>) -> i32 {
    // TODO: handle errno properly
    set_errno(env, 0);

    _touchHLE_check_file_object_lock(env, file_ptr);
    let FILE { fd } = env.mem.read(file_ptr);
    let FILEHostObject {
        ref mut pushbacks, ..
    } = env
        .libc_state
        .stdio
        .get_file_host_obj_mut(&mut env.mem, file_ptr);
    if fd == STDIN_FILENO {
        if let Some(c) = pushbacks.pop() {
            return i32::from(c);
        }
        env.libc_state.stdio.input_eof = true;
        return EOF;
    }
    if let Some(pushback) = pushbacks.pop() {
        let new_offset = posix_io::lseek(env, fd, 1, SEEK_CUR);
        assert!(new_offset > 0); // TODO: handle error
        return pushback.into();
    }

    let buffer = env.mem.alloc(1);
    let result = if posix_io::read(env, fd, buffer, 1) == 1 {
        i32::from(env.mem.read(buffer.cast::<u8>()))
    } else {
        EOF
    };
    env.mem.free(buffer);
    result
}

fn getc(env: &mut Environment, file_ptr: MutPtr<FILE>) -> i32 {
    // `getc` is essentially identical to the `fgetc`
    fgetc(env, file_ptr)
}

/// `Handle getc() when the buffer ran out`
/// Ref <https://github.com/openbsd/src/blob/3b5bd91ebfd321ca2ed72ebf0b0debf1f4192118/lib/libc/stdio/rget.c#L43>
fn __srget(env: &mut Environment, file_ptr: MutPtr<FILE>) -> i32 {
    // OpenBSD implementation refills the internal buffer, but we don't
    getc(env, file_ptr)
}

fn ungetc(env: &mut Environment, c: i32, file_ptr: MutPtr<FILE>) -> i32 {
    // ISO C requires ungetc(EOF, stream) to fail and leave the stream
    // unchanged. It is not a programming error and must not abort the host.
    if c == EOF {
        return EOF;
    }
    _touchHLE_check_file_object_lock(env, file_ptr);
    let FILE { fd } = env.mem.read(file_ptr);
    if fd == STDIN_FILENO {
        env.libc_state.stdio.get_file_host_obj_mut(&mut env.mem, file_ptr)
            .pushbacks.push(c as u8);
        env.libc_state.stdio.input_eof = false;
        return i32::from(c as u8);
    }
    let curr_offset = posix_io::lseek(env, fd, 0, SEEK_CUR);
    assert!(curr_offset > 0);
    // Note: successful seeking clears EOF indicator
    let new_offset = posix_io::lseek(env, fd, -1, SEEK_CUR);
    assert!(new_offset >= 0); // TODO: handle error
    let FILEHostObject {
        ref mut pushbacks, ..
    } = env
        .libc_state
        .stdio
        .get_file_host_obj_mut(&mut env.mem, file_ptr);
    pushbacks.push(c.try_into().unwrap());
    log_dbg!("ungetc pushbacks: {:?}", pushbacks);
    c
}

fn fgets(
    env: &mut Environment,
    str: MutPtr<u8>,
    size: GuestUSize,
    stream: MutPtr<FILE>,
) -> MutPtr<u8> {
    let mut read = 0;
    let mut tmp = str;
    if size == 0 || size > i32::MAX as u32 {
        return Ptr::null();
    }
    if size == 1 {
        env.mem.write(str, 0);
        return str;
    }
    while read < size - 1 && fread(env, tmp.cast(), 1, 1, stream) != 0 {
        tmp += 1;
        read += 1;
        if env.mem.read(tmp - 1) == b'\n' {
            break;
        }
    }

    if read == 0 {
        return Ptr::null();
    } else {
        env.mem.write(tmp, b'\0');
    }
    str
}

// As in mbstowcs, LC_CTYPE currently supports only the single-byte C
// locale. Count guest wide characters, never bytes of the output buffer.
fn fgetws(
    env: &mut Environment,
    dst: MutPtr<super::wchar::wchar_t>,
    size: i32,
    stream: MutPtr<FILE>,
) -> MutPtr<super::wchar::wchar_t> {
    if size <= 0 {
        set_errno(env, EINVAL);
        return Ptr::null();
    }
    let mut used = 0;
    while used < (size - 1) as GuestUSize {
        let c = fgetc(env, stream);
        if c == EOF {
            if used == 0 || get_errno(env) != 0 || feof(env, stream) == 0 {
                return Ptr::null();
            }
            break;
        }
        env.mem.write(dst + used, c);
        used += 1;
        if c == i32::from(b'\n') {
            break;
        }
    }
    env.mem.write(dst + used, 0);
    dst
}

fn fputs(env: &mut Environment, str: ConstPtr<u8>, stream: MutPtr<FILE>) -> i32 {
    // TODO: handle errno properly
    set_errno(env, 0);

    // TODO: this function doesn't set errno or return EOF yet
    let str_len = strlen(env, str);
    fwrite(env, str.cast(), str_len, 1, stream)
        .try_into()
        .unwrap()
}

fn fputc(env: &mut Environment, c: i32, stream: MutPtr<FILE>) -> i32 {
    // TODO: handle errno properly
    set_errno(env, 0);

    let ptr: MutPtr<u8> = env.mem.alloc_and_write(c.try_into().unwrap());
    let res = fwrite(env, ptr.cast_const().cast(), 1, 1, stream)
        .try_into()
        .unwrap();
    env.mem.free(ptr.cast());
    res
}

// From man page,
// `The putc() macro acts essentially identically to fputc(),
// but is a macro that expands in-line.`
fn putc(env: &mut Environment, c: i32, stream: MutPtr<FILE>) -> i32 {
    fputc(env, c, stream)
}

fn fwrite(
    env: &mut Environment,
    buffer: ConstVoidPtr,
    item_size: GuestUSize,
    n_items: GuestUSize,
    file_ptr: MutPtr<FILE>,
) -> GuestUSize {
    // TODO: handle errno properly
    set_errno(env, 0);

    if item_size == 0 || buffer.is_null() {
        return 0;
    }

    _touchHLE_check_file_object_lock(env, file_ptr);
    let FILE { fd } = env.mem.read(file_ptr);

    let total_size = item_size.checked_mul(n_items).unwrap();

    // TODO: Refactor, use traits instead of this hack
    match fd {
        STDOUT_FILENO => {
            let buffer_slice = env.mem.bytes_at(buffer.cast(), total_size);
            match std::io::stdout().write(buffer_slice) {
                Ok(bytes_written) => (bytes_written / (item_size as usize)) as GuestUSize,
                Err(_err) => 0,
            }
        }
        STDERR_FILENO => {
            let buffer_slice = env.mem.bytes_at(buffer.cast(), total_size);
            env.libc_state.posix_io.observe_guest_stderr(buffer_slice);
            match std::io::stderr().write(buffer_slice) {
                Ok(bytes_written) => (bytes_written / (item_size as usize)) as GuestUSize,
                Err(_err) => 0,
            }
        }
        _ => {
            // The comment about the item_size/n_items split in fread() applies
            // here too.
            match posix_io::write(env, fd, buffer, total_size) {
                // TODO: ferror() support.
                -1 => 0,
                bytes_written => {
                    let bytes_written: GuestUSize = bytes_written.try_into().unwrap();
                    bytes_written / item_size
                }
            }
        }
    }
}

const SEEK_SET: i32 = posix_io::SEEK_SET;
const SEEK_CUR: i32 = posix_io::SEEK_CUR;
const SEEK_END: i32 = posix_io::SEEK_END;
fn fseek(env: &mut Environment, file_ptr: MutPtr<FILE>, offset: i32, whence: i32) -> i32 {
    fseeko(env, file_ptr, offset.into(), whence)
}
fn fseeko(env: &mut Environment, file_ptr: MutPtr<FILE>, offset: off_t, whence: i32) -> i32 {
    // TODO: handle errno properly
    set_errno(env, 0);

    _touchHLE_check_file_object_lock(env, file_ptr);
    let FILE { fd } = env.mem.read(file_ptr);

    assert!([SEEK_SET, SEEK_CUR, SEEK_END].contains(&whence));
    match posix_io::lseek(env, fd, offset, whence) {
        -1 => -1,
        _cur_pos => {
            let FILEHostObject {
                ref mut pushbacks, ..
            } = env
                .libc_state
                .stdio
                .get_file_host_obj_mut(&mut env.mem, file_ptr);
            pushbacks.clear();
            0
        }
    }
}

fn ftell(env: &mut Environment, file_ptr: MutPtr<FILE>) -> i32 {
    // TODO: What's the correct behaviour if the position is beyond 2GiB?
    ftello(env, file_ptr).try_into().unwrap()
}
fn ftello(env: &mut Environment, file_ptr: MutPtr<FILE>) -> off_t {
    // TODO: handle errno properly
    set_errno(env, 0);

    _touchHLE_check_file_object_lock(env, file_ptr);
    let FILE { fd } = env.mem.read(file_ptr);
    posix_io::lseek(env, fd, 0, posix_io::SEEK_CUR)
}

fn rewind(env: &mut Environment, file_ptr: MutPtr<FILE>) {
    // TODO: handle errno properly
    set_errno(env, 0);

    // Note: this call will clean pushbacks as well
    fseek(env, file_ptr, 0, SEEK_SET);
}

fn fclose(env: &mut Environment, file_ptr: MutPtr<FILE>) -> i32 {
    // TODO: handle errno properly
    set_errno(env, 0);

    if file_ptr.is_null() {
        // According to the docs, this should segfault.
        // But as tested on iPhone Simulator, it doesn't
        log!("fclose(NULL) => EOF");
        return EOF;
    }

    _touchHLE_check_file_object_lock(env, file_ptr);

    // This is needed in order to force lazy instantiation
    // of stdin-like host object.
    // Why the app may need to close stdin?
    // The answer is left as an exercise for the reader.
    _ = env
        .libc_state
        .stdio
        .get_file_host_obj_mut(&mut env.mem, file_ptr);

    let FILE { fd } = env.mem.read(file_ptr);
    if matches!(fd, STDIN_FILENO | STDOUT_FILENO | STDERR_FILENO) {
        log!(
            "Warning! fclose({:?}) is called for standard descriptor {}.",
            file_ptr,
            fd
        );
    }
    assert!(State::get_mut(env).file_streams.remove(&file_ptr).is_some());

    if env.libc_state.stdio.input == Some(file_ptr) {
        env.libc_state.stdio.input = None;
        env.libc_state.stdio.input_closed = true;
    }
    env.mem.free(file_ptr.cast());

    match posix_io::close(env, fd) {
        0 => 0,
        -1 => EOF,
        _ => unreachable!(),
    }
}

fn ferror(env: &mut Environment, file_ptr: MutPtr<FILE>) -> i32 {
    // TODO: handle errno properly
    set_errno(env, 0);

    _touchHLE_check_file_object_lock(env, file_ptr);

    log!("TODO: ferror() support.");
    0
}

fn fsetpos(env: &mut Environment, file_ptr: MutPtr<FILE>, pos: ConstPtr<fpos_t>) -> i32 {
    // TODO: handle errno properly
    set_errno(env, 0);

    _touchHLE_check_file_object_lock(env, file_ptr);
    let FILE { fd } = env.mem.read(file_ptr);

    let res = posix_io::lseek(env, fd, env.mem.read(pos), SEEK_SET);
    if res == -1 {
        -1
    } else {
        let FILEHostObject {
            ref mut pushbacks, ..
        } = env
            .libc_state
            .stdio
            .get_file_host_obj_mut(&mut env.mem, file_ptr);
        pushbacks.clear();
        0
    }
}

fn fgetpos(env: &mut Environment, file_ptr: MutPtr<FILE>, pos: MutPtr<fpos_t>) -> i32 {
    // TODO: handle errno properly
    set_errno(env, 0);

    _touchHLE_check_file_object_lock(env, file_ptr);
    let FILE { fd } = env.mem.read(file_ptr);

    let res = posix_io::lseek(env, fd, 0, posix_io::SEEK_CUR);
    if res == -1 {
        return -1;
    }
    env.mem.write(pos, res);
    0
}

fn feof(env: &mut Environment, file_ptr: MutPtr<FILE>) -> i32 {
    // TODO: handle errno properly
    set_errno(env, 0);

    _touchHLE_check_file_object_lock(env, file_ptr);
    let FILE { fd } = env.mem.read(file_ptr);
    if fd == STDIN_FILENO {
        return i32::from(env.libc_state.stdio.input_eof);
    }
    posix_io::eof(env, fd)
}

fn clearerr(env: &mut Environment, file_ptr: MutPtr<FILE>) {
    // TODO: handle errno properly
    set_errno(env, 0);

    _touchHLE_check_file_object_lock(env, file_ptr);
    let FILE { fd } = env.mem.read(file_ptr);
    if fd == STDIN_FILENO {
        env.libc_state.stdio.input_eof = false;
        return;
    }
    posix_io::clearerr(env, fd)
}

fn fflush(env: &mut Environment, file_ptr: MutPtr<FILE>) -> i32 {
    // TODO: handle errno properly
    set_errno(env, 0);

    _touchHLE_check_file_object_lock(env, file_ptr);
    let FILE { fd } = env.mem.read(file_ptr);
    posix_io::fflush(env, fd)
}

fn puts(env: &mut Environment, s: ConstPtr<u8>) -> i32 {
    // TODO: handle errno properly
    set_errno(env, 0);

    let _ = std::io::stdout().write_all(env.mem.cstr_at(s));
    let _ = std::io::stdout().write_all(b"\n");
    // TODO: I/O error handling
    // TODO: is this the return value iPhone OS uses?
    0
}

fn putchar(env: &mut Environment, c: u8) -> i32 {
    // TODO: handle errno properly
    set_errno(env, 0);

    let _ = std::io::stdout().write(std::slice::from_ref(&c));
    0
}

fn remove(env: &mut Environment, path: ConstPtr<u8>) -> i32 {
    // TODO: handle errno properly
    set_errno(env, 0);

    if Ptr::is_null(path) {
        // TODO: set errno
        log!("remove({:?}) => -1, attempted to remove null", path);
        return -1;
    }

    match env
        .fs
        .remove(GuestPath::new(&env.mem.cstr_at_utf8(path).unwrap()))
    {
        Ok(()) => {
            log_dbg!("remove({:?}) => 0", path);
            0
        }
        Err(_) => {
            // TODO: set errno
            log!("Warning: remove({:?}) failed, returning -1", path);
            -1
        }
    }
}

fn setbuf(env: &mut Environment, file_ptr: MutPtr<FILE>, buf: ConstPtr<u8>) {
    // TODO: handle errno properly
    set_errno(env, 0);

    _touchHLE_check_file_object_lock(env, file_ptr);

    assert!(buf.is_null());
    log!(
        "Warning: ignoring a setbuf() for {:?} with NULL (unbuffered)",
        file_ptr
    );
}

const _IOFBF: i32 = 0;
const _IOLBF: i32 = 1;
const _IONBF: i32 = 2;

fn setvbuf(
    env: &mut Environment,
    file_ptr: MutPtr<FILE>,
    _buf: MutPtr<u8>,
    mode: i32,
    size: GuestUSize,
) -> i32 {
    _touchHLE_check_file_object_lock(env, file_ptr);
    if !matches!(mode, _IOFBF | _IOLBF | _IONBF) {
        set_errno(env, EINVAL);
        return -1;
    }

    // touchHLE's FILE implementation performs I/O directly and has no hidden
    // stdio buffer to configure. Accept the standard policy request so callers
    // observe the historical API contract without changing stream contents.
    set_errno(env, 0);
    log_dbg!(
        "setvbuf({:?}, mode {}, size {}) accepted by direct-I/O FILE model",
        file_ptr,
        mode,
        size
    );
    0
}

fn tmpfile(env: &mut Environment) -> MutPtr<FILE> {
    // TODO: use `/tmp` instead of app specific tmp location
    let tmp_dir = env.fs.home_directory().join("tmp");
    let time = mach_absolute_time(env);
    let file = tmp_dir.join(time.to_string());
    log_dbg!("tmpfile {:?}", file);
    let tmp_filename = env.mem.alloc_and_write_cstr(file.as_str().as_bytes());
    let res = match posix_io::open_direct(env, tmp_filename.cast_const(), O_RDWR | O_CREAT | O_EXCL)
    {
        -1 => {
            assert!(get_errno(env) != EEXIST); // TODO
            Ptr::null()
        }
        fd => {
            let res = env.mem.alloc_and_write(FILE { fd });
            assert!(!State::get_mut(env).file_streams.contains_key(&res));
            State::get_mut(env).file_streams.insert(
                res,
                FILEHostObject {
                    pushbacks: Vec::new(),
                    lock_count: 0,
                    owning_thread: None,
                },
            );
            res
        }
    };
    assert!(!res.is_null());
    // Unlinking the file immediately.
    env.fs.remove(&file).unwrap();
    env.mem.free(tmp_filename.cast());
    res
}

// POSIX-specific functions

fn fileno(env: &mut Environment, file_ptr: MutPtr<FILE>) -> posix_io::FileDescriptor {
    _touchHLE_check_file_object_lock(env, file_ptr);
    let FILE { fd } = env.mem.read(file_ptr);
    fd
}

fn flockfile(env: &mut Environment, file_ptr: MutPtr<FILE>) {
    let FILEHostObject {
        ref mut lock_count,
        ref mut owning_thread,
        ..
    } = env
        .libc_state
        .stdio
        .get_file_host_obj_mut(&mut env.mem, file_ptr);
    match owning_thread {
        Some(thread_id) if *thread_id != env.current_thread => {
            env.yield_thread(ThreadBlock::FileObjectLock(file_ptr));
        }
        _ => {
            *lock_count = lock_count.checked_add(1).unwrap();
            *owning_thread = Some(env.current_thread);
        }
    }
}

fn ftrylockfile(env: &mut Environment, file_ptr: MutPtr<FILE>) -> i32 {
    let FILEHostObject {
        ref mut lock_count,
        ref mut owning_thread,
        ..
    } = env
        .libc_state
        .stdio
        .get_file_host_obj_mut(&mut env.mem, file_ptr);
    match owning_thread {
        Some(thread_id) if *thread_id != env.current_thread => EBUSY,
        _ => {
            *lock_count = lock_count.checked_add(1).unwrap();
            *owning_thread = Some(env.current_thread);
            0
        }
    }
}

fn funlockfile(env: &mut Environment, file_ptr: MutPtr<FILE>) {
    let FILEHostObject {
        ref mut lock_count,
        ref mut owning_thread,
        ..
    } = env
        .libc_state
        .stdio
        .get_file_host_obj_mut(&mut env.mem, file_ptr);
    assert_eq!(*owning_thread, Some(env.current_thread));
    *lock_count = lock_count.checked_sub(1).unwrap();
    if *lock_count == 0 {
        *owning_thread = None;
    }
}

pub const CONSTANTS: ConstantExports = &[
    (
        "___stdinp",
        HostConstant::Custom(|env| -> ConstVoidPtr {
            let ptr = standard_input(env);
            // Note: Host object would be created lazily
            env.mem.alloc_and_write(ptr).cast().cast_const()
        }),
    ),
    (
        "___stdoutp",
        HostConstant::Custom(|env| -> ConstVoidPtr {
            let ptr = env.mem.alloc_and_write(FILE { fd: STDOUT_FILENO });
            // Note: Host object would be created lazily
            env.mem.alloc_and_write(ptr).cast().cast_const()
        }),
    ),
    (
        "___stderrp",
        HostConstant::Custom(|env| -> ConstVoidPtr {
            let ptr = env.mem.alloc_and_write(FILE { fd: STDERR_FILENO });
            // Note: Host object would be created lazily
            env.mem.alloc_and_write(ptr).cast().cast_const()
        }),
    ),
];

pub const FUNCTIONS: FunctionExports = &[
    // Standard C functions
    export_c_func!(fopen(_, _)),
    export_c_func!(freopen(_, _, _)),
    export_c_func!(fread(_, _, _, _)),
    export_c_func!(fgetc(_)),
    export_c_func!(getc(_)),
    export_c_func!(__srget(_)),
    export_c_func!(ungetc(_, _)),
    export_c_func!(fgets(_, _, _)),
    export_c_func!(fgetws(_, _, _)),
    export_c_func!(fputs(_, _)),
    export_c_func!(fputc(_, _)),
    export_c_func!(putc(_, _)),
    export_c_func!(fwrite(_, _, _, _)),
    export_c_func!(fseek(_, _, _)),
    export_c_func!(fseeko(_, _, _)),
    export_c_func!(ftell(_)),
    export_c_func!(ftello(_)),
    export_c_func!(rewind(_)),
    export_c_func!(fsetpos(_, _)),
    export_c_func!(fgetpos(_, _)),
    export_c_func!(feof(_)),
    export_c_func!(clearerr(_)),
    export_c_func!(fflush(_)),
    export_c_func!(fclose(_)),
    export_c_func!(ferror(_)),
    export_c_func!(puts(_)),
    export_c_func!(putchar(_)),
    export_c_func!(remove(_)),
    export_c_func!(setbuf(_, _)),
    export_c_func!(setvbuf(_, _, _, _)),
    export_c_func!(tmpfile()),
    // POSIX-specific functions
    export_c_func!(fileno(_)),
    export_c_func!(flockfile(_)),
    export_c_func!(ftrylockfile(_)),
    export_c_func!(funlockfile(_)),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn setvbuf_accepts_standard_modes_and_rejects_invalid_mode() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let stream = env.mem.alloc_and_write(FILE { fd: STDOUT_FILENO });
        let buffer: MutPtr<u8> = env.mem.alloc(32).cast();

        assert_eq!(setvbuf(&mut env, stream, buffer, _IOFBF, 32), 0);
        assert_eq!(setvbuf(&mut env, stream, Ptr::null(), _IOLBF, 0), 0);
        assert_eq!(setvbuf(&mut env, stream, Ptr::null(), _IONBF, 0), 0);
        assert_eq!(setvbuf(&mut env, stream, Ptr::null(), 99, 0), -1);
        assert_eq!(get_errno(&mut env), EINVAL);
    }

    #[test]
    fn line_read_reserves_terminator_and_advances_pushed_bytes() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let root = std::env::temp_dir().join(format!("touchhle-lines-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("line.txt"), b"abcd\nef").unwrap();
        *env.fs = crate::fs::Fs::new_fake_fs_with_writable_host_root(&root);
        let path = env.mem.alloc_and_write_cstr(b"/line.txt");
        let mode = env.mem.alloc_and_write_cstr(b"r");
        let file = fopen(&mut env, path.cast_const(), mode.cast_const());
        assert!(!file.is_null());
        let buf = env.mem.alloc_and_write_cstr(b"12345");
        assert_eq!(fgets(&mut env, buf, 1, file), buf);
        assert_eq!(env.mem.read(buf), 0);
        assert_eq!(fgetc(&mut env, file), 97);
        assert_eq!(ungetc(&mut env, 88, file), 88);
        assert_eq!(fgets(&mut env, buf, 4, file), buf);
        assert_eq!(env.mem.bytes_at(buf.cast_const().cast(), 5), b"Xbc\x005");
        assert_eq!(fgets(&mut env, buf, 4, file), buf);
        assert_eq!(env.mem.bytes_at(buf.cast_const().cast(), 3), b"d\n\x00");
        assert_eq!(fgetc(&mut env, file), 101);
        assert_eq!(fclose(&mut env, file), 0);
        std::fs::remove_file(root.join("line.txt")).unwrap();
        std::fs::remove_dir(root).unwrap();
    }

    #[test]
    fn ungetc_eof_fails_without_touching_the_stream() {
        let mut env = Environment::new_fake_for_test_with_thread();
        assert_eq!(ungetc(&mut env, EOF, Ptr::null()), EOF);
    }

    #[test]
    fn freopen_preserves_stream_identity_and_replaces_descriptor() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let host_root = std::env::temp_dir().join(format!(
            "touchhle-freopen-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&host_root);
        std::fs::create_dir(&host_root).unwrap();
        *env.fs = crate::fs::Fs::new_fake_fs_with_writable_host_root(&host_root);
        let first = env.mem.alloc_and_write_cstr(b"/freopen-first.txt");
        let second = env.mem.alloc_and_write_cstr(b"/freopen-second.txt");
        let mode = env.mem.alloc_and_write_cstr(b"w+");

        let stream = fopen(&mut env, first.cast_const(), mode.cast_const());
        assert!(!stream.is_null());
        let reopened = freopen(
            &mut env,
            second.cast_const(),
            mode.cast_const(),
            stream,
        );
        assert_eq!(reopened, stream);
        assert!(env.mem.read(stream).fd >= 0);
        assert_eq!(fclose(&mut env, stream), 0);
        assert!(host_root.join("freopen-second.txt").is_file());
        std::fs::remove_dir_all(host_root).unwrap();
    }
}
