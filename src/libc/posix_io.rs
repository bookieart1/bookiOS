/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! POSIX I/O functions (`fcntl.h`, parts of `unistd.h`, etc)

pub mod stat;
pub mod statvfs;

use self::stat::mode_t;
use crate::abi::DotDotDot;
use crate::dyld::{export_c_func, FunctionExports};
use crate::fs::{FsError, GuestFile, GuestOpenOptions, GuestPath};
use crate::libc::errno::{
    set_errno, EACCES, EBADF, EEXIST, EFAULT, EINTR, EINVAL, EIO, EISDIR, ENOENT, ENOTDIR,
    EOVERFLOW, ESPIPE,
};
use crate::libc::sys::socket::close_socket;
use crate::libc::unistd::pid_t;
use crate::mem::{
    ConstPtr, ConstVoidPtr, GuestISize, GuestUSize, MutPtr, MutVoidPtr, Ptr, SafeRead,
};
use crate::Environment;
use std::io::{Read, Seek, SeekFrom, Write};

pub struct State {
    /// File descriptors _other than stdin, stdout, and stderr_
    files: Vec<Option<PosixFileHostObject>>,
    exception_prefix: Vec<u8>,
    reported_exception: bool,
    file_creation_mask: mode_t,
    // Completed requests live until aio_return consumes their result.
    completed_reads: std::collections::HashMap<u32, (i32, GuestISize)>,
}
impl Default for State {
    fn default() -> Self {
        Self {
            files: Vec::new(),
            exception_prefix: Vec::new(),
            reported_exception: false,
            file_creation_mask: 0o022,
            completed_reads: Default::default(),
        }
    }
}
// Guest stderr is separate from Log.txt. Only emit fixed labels, never
// exception messages, paths or stack text. Handle fragmented writes.
fn exception_label(prefix: &mut Vec<u8>, bytes: &[u8]) -> Option<&'static str> {
    const HEADER: &[u8] = b"Unhandled Exception:";
    const TYPES: &[&str] = &[
        "System.NullReferenceException",
        "System.IndexOutOfRangeException",
        "System.ArgumentException",
        "System.ArgumentNullException",
        "System.InvalidOperationException",
        "System.IO.FileNotFoundException",
        "System.IO.IOException",
        "System.OutOfMemoryException",
        "System.DllNotFoundException",
        "System.EntryPointNotFoundException",
        "System.TypeInitializationException",
        "System.NotSupportedException",
    ];
    for &byte in bytes {
        if prefix.len() < HEADER.len() {
            if byte == HEADER[prefix.len()] {
                prefix.push(byte);
            } else {
                prefix.clear();
                if byte == HEADER[0] {
                    prefix.push(byte);
                }
            }
        } else if prefix.len() == HEADER.len() && byte.is_ascii_whitespace() {
            continue;
        } else if byte == b':' || byte.is_ascii_whitespace() || prefix.len() >= 96 {
            let name = &prefix[HEADER.len()..];
            let label = TYPES.iter().copied().find(|t| t.as_bytes() == name);
            prefix.clear();
            return Some(label.unwrap_or("other"));
        } else {
            prefix.push(byte);
        }
    }
    None
}

#[test]
fn fragmented_guest_exception_diagnostic() {
    let data = b"noiseUUnhandled Exception:\r\nSystem.NullReferenceException: private";
    for i in 0..=data.len() {
        let mut prefix = Vec::new();
        let label = exception_label(&mut prefix, &data[..i])
            .or_else(|| exception_label(&mut prefix, &data[i..]));
        assert_eq!(label, Some("System.NullReferenceException"));
    }
    let mut prefix = Vec::new();
    assert_eq!(
        exception_label(&mut prefix, b"Handled Exception: message"),
        None
    );
    assert_eq!(
        exception_label(&mut prefix, b"Unhandled Exception: secret: details"),
        Some("other")
    );
    assert_eq!(exception_label(&mut prefix, b"Unhandled Exception:"), None);
    assert_eq!(exception_label(&mut prefix, &[b'x'; 1024]), Some("other"));
    assert!(prefix.is_empty());
}

impl State {
    pub(super) fn observe_guest_stderr(&mut self, bytes: &[u8]) {
        if !self.reported_exception {
            if let Some(label) = exception_label(&mut self.exception_prefix, bytes) {
                self.reported_exception = true;
                log!("Guest reported unhandled exception type={}", label);
            }
        }
    }

    fn file_for_fd(&mut self, fd: FileDescriptor) -> Option<&mut PosixFileHostObject> {
        self.files
            .get_mut(fd_to_file_idx(fd))
            .and_then(|file_or_none| file_or_none.as_mut())
    }

    pub(crate) fn is_fd_open(&mut self, fd: FileDescriptor) -> bool {
        fd >= NORMAL_FILENO_BASE && self.file_for_fd(fd).is_some()
    }
}

struct PosixFileHostObject {
    directory_path: Option<String>,
    file: GuestFile,
    needs_flush: bool,
    reached_eof: bool,
    /// File descriptor flags (`F_GETFD`/`F_SETFD`).
    flags: i32,
    /// File status flags (`F_GETFL`/`F_SETFL`): the access mode, and
    /// [O_APPEND] and [O_NONBLOCK].
    status_flags: i32,
}

// TODO: stdin/stdout/stderr handling somehow
fn file_idx_to_fd(idx: usize) -> FileDescriptor {
    FileDescriptor::try_from(idx)
        .unwrap()
        .checked_add(NORMAL_FILENO_BASE)
        .unwrap()
}
fn fd_to_file_idx(fd: FileDescriptor) -> usize {
    fd.checked_sub(NORMAL_FILENO_BASE).unwrap() as usize
}

/// File descriptor type. This alias is for readability, POSIX just uses `int`.
pub type FileDescriptor = i32;
pub const STDIN_FILENO: FileDescriptor = 0;
pub const STDOUT_FILENO: FileDescriptor = 1;
pub const STDERR_FILENO: FileDescriptor = 2;
const NORMAL_FILENO_BASE: FileDescriptor = STDERR_FILENO + 1;

/// Flags bitfield for `open`. This alias is for readability, POSIX just uses
/// `int`.
pub type OpenFlag = i32;
pub const O_RDONLY: OpenFlag = 0x0;
pub const O_WRONLY: OpenFlag = 0x1;
pub const O_RDWR: OpenFlag = 0x2;
pub const O_ACCMODE: OpenFlag = O_RDWR | O_WRONLY | O_RDONLY;

pub const O_NONBLOCK: OpenFlag = 0x4;
pub const O_APPEND: OpenFlag = 0x8;
pub const O_SHLOCK: OpenFlag = 0x10;
pub const O_NOFOLLOW: OpenFlag = 0x100;
pub const O_CREAT: OpenFlag = 0x200;
pub const O_TRUNC: OpenFlag = 0x400;
pub const O_EXCL: OpenFlag = 0x800;

/// File control command flags.
/// This alias is for readability, POSIX just uses `int`.
pub type FileControlCommand = i32;
const F_GETFD: FileControlCommand = 1;
const F_SETFD: FileControlCommand = 2;
const F_GETFL: FileControlCommand = 3;
const F_SETFL: FileControlCommand = 4;
const F_GETLK: FileControlCommand = 7;
const F_SETLK: FileControlCommand = 8;
const F_RDADVISE: FileControlCommand = 44;
const F_NOCACHE: FileControlCommand = 48;

/// File Descriptor flags.
/// This alias is for readability, POSIX just uses `int`.
pub type FDFlag = i32;
pub const FD_CLOEXEC: FDFlag = 1;

/// Record Locking flags.
/// This alias is for readability, POSIX just uses `short`
pub type RecordLockingFlag = i16;
pub const F_RDLCK: RecordLockingFlag = 1;
pub const F_UNLCK: RecordLockingFlag = 2;
pub const F_WRLCK: RecordLockingFlag = 3;

#[repr(C, packed)]
#[derive(Debug)]
#[allow(non_camel_case_types)]
struct flock {
    start: off_t,
    len: off_t,
    pid: pid_t,
    lock_type: i16,
    whence: i16,
}
unsafe impl SafeRead for flock {}

pub type FLockFlag = i32;
pub const LOCK_SH: FLockFlag = 1;
#[allow(dead_code)]
pub const LOCK_EX: FLockFlag = 2;
#[allow(dead_code)]
pub const LOCK_NB: FLockFlag = 4;
#[allow(dead_code)]
pub const LOCK_UN: FLockFlag = 8;

fn open(env: &mut Environment, path: ConstPtr<u8>, flags: i32, _args: DotDotDot) -> FileDescriptor {
    // TODO: handle errno properly
    set_errno(env, 0);

    // TODO: parse variadic arguments and pass them on (file creation mode)
    self::open_direct(env, path, flags)
}

fn creat(env: &mut Environment, path: ConstPtr<u8>, _mode: mode_t) -> FileDescriptor {
    // File permission bits are not modeled by the virtual filesystem yet,
    // matching open(). The required create/truncate/write semantics are.
    open_direct(env, path, O_WRONLY | O_CREAT | O_TRUNC)
}

/// Special extension for host code: [open] without the [DotDotDot].
pub fn open_direct(env: &mut Environment, path: ConstPtr<u8>, flags: i32) -> FileDescriptor {
    // TODO: support more flags, this list is not complete
    assert!(
        flags
            & !(O_ACCMODE
                | O_NONBLOCK
                | O_APPEND
                | O_SHLOCK
                | O_NOFOLLOW
                | O_CREAT
                | O_TRUNC
                | O_EXCL)
            == 0
    );

    if path.is_null() {
        log_dbg!("open({:?}, {:#x}) => -1", path, flags);
        set_errno(env, EFAULT);
        return -1;
    }

    // TODO: respect the mode (in the variadic arguments) when creating a file
    // Note: NONBLOCK flag is ignored, assumption is all file I/O is fast
    let mut needs_flush = false;
    let mut options = GuestOpenOptions::new();
    match flags & O_ACCMODE {
        O_RDONLY => {
            options.read();
        }
        O_WRONLY => {
            options.write();
            needs_flush = true;
        }
        O_RDWR => {
            options.read().write();
            needs_flush = true;
        }
        _ => panic!(),
    };
    if (flags & O_APPEND) != 0 {
        options.append();
    }
    if (flags & O_CREAT) != 0 {
        options.create();
    }
    if (flags & O_TRUNC) != 0 {
        options.truncate();
    }
    if (flags & O_EXCL) != 0 {
        options.exclusive();
    }

    let path_string = match env.mem.cstr_at_utf8(path) {
        Ok(path_str) => path_str.to_owned(),
        Err(err) => {
            log!(
                "open() error, unable to treat {:?} as utf8 str: {:?}",
                path,
                err
            );
            // TODO: set errno
            return -1;
        }
    };
    if matches!(path_string.as_str(), "/dev/random" | "/dev/urandom") {
        if flags & O_ACCMODE != O_RDONLY || flags & (O_APPEND | O_CREAT | O_TRUNC | O_EXCL) != 0 {
            log!(
                "Warning: entropy device {:?} is read-only; rejecting open flags {:#x}",
                path_string,
                flags
            );
            set_errno(env, EACCES);
            return -1;
        }
        let host_object = PosixFileHostObject {
            file: GuestFile::RandomDevice,
            directory_path: None,
            needs_flush: false,
            reached_eof: false,
            flags: 0,
            status_flags: flags & (O_ACCMODE | O_NONBLOCK),
        };
        let fd = find_or_create_fd(env, host_object);
        log!(
            "Opened read-only entropy device {:?} as fd {}",
            path_string,
            fd
        );
        return fd;
    }
    // TODO: symlinks don't exist in the FS yet, so we can't "not follow" them.
    #[cfg(windows)]
    if env.options.display_trace && crate::phase1::automated() {
        static SAMPLES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        if SAMPLES.fetch_add(1,std::sync::atomic::Ordering::Relaxed) < 180 {
            log!("fs38 open {path_string:?}");
        }
    }
    if flags & O_NOFOLLOW != 0 {
        log!("Ignoring O_NOFOLLOW when opening {:?}", path_string);
    }
    let res = match env
        .fs
        .open_with_options(GuestPath::new(&path_string), options)
    {
        Ok(file) => {
            let host_object = PosixFileHostObject {
                directory_path: matches!(file, GuestFile::Directory).then(|| {
                    let parts = crate::fs::resolve_path(
                        GuestPath::new(&path_string), Some(env.fs.working_directory()),
                    );
                    format!("/{}", parts.join("/"))
                }),
                file,
                needs_flush,
                reached_eof: false,
                flags: 0,
                status_flags: flags & (O_ACCMODE | O_APPEND | O_NONBLOCK),
            };

            find_or_create_fd(env, host_object)
        }
        Err(error) => {
            log!("Warning: open({path:?} {path_string:?}, {flags:#x}) failed with: {error:?}, returning -1");
            let errno = match error {
                FsError::AccessDenied => EACCES,
                FsError::AlreadyExist => EEXIST,
                FsError::DoesNotExist => ENOENT,
                FsError::InvalidParentDir => ENOTDIR,
                FsError::IsDirectory => EISDIR,
                FsError::NonexistentParentDir => ENOENT,
                FsError::ReadonlyParentDir => EACCES,
                FsError::IoError(_) => EIO,
                _ => unimplemented!(),
            };
            set_errno(env, errno);
            -1
        }
    };
    if res != -1 && (flags & O_SHLOCK) != 0 {
        // TODO: Handle possible errors
        flock(env, res, LOCK_SH);
    }
    log_dbg!(
        "open({:?} {:?}, {:#x}) => {:?}",
        path,
        path_string,
        flags,
        res
    );
    res
}

pub fn read(
    env: &mut Environment,
    fd: FileDescriptor,
    buffer: MutVoidPtr,
    size: GuestUSize,
) -> GuestISize {
    // TODO: handle errno properly
    set_errno(env, 0);

    if buffer.is_null() {
        // TODO: set errno to EFAULT
        return -1;
    }

    let Some(file) = env.libc_state.posix_io.file_for_fd(fd) else {
        log!(
            "Warning: read({:?}, {:?}, {:#x}) called with unknown fd, returning -1",
            fd,
            buffer,
            size,
        );
        // TODO: set errno
        return -1;
    };

    let buffer_slice = env.mem.bytes_at_mut(buffer.cast(), size);
    match file.file.read(buffer_slice) {
        Ok(bytes_read) => {
            if bytes_read == 0 && size != 0 {
                // need to set EOF
                file.reached_eof = true;
            }
            if bytes_read < buffer_slice.len() {
                log!(
                    "Warning: read({:?}, {:?}, {:#x}) read only {:#x} bytes",
                    fd,
                    buffer,
                    size,
                    bytes_read,
                );
            } else {
                log_dbg!(
                    "read({:?}, {:?}, {:#x}) => {:#x}",
                    fd,
                    buffer,
                    size,
                    bytes_read,
                );
            }
            bytes_read.try_into().unwrap()
        }
        Err(e) => {
            let res = match e.kind() {
                std::io::ErrorKind::IsADirectory => {
                    set_errno(env, EISDIR);
                    // the returned value was validated on iOS
                    0
                }
                _ => {
                    // TODO: set errno
                    -1
                }
            };
            log!(
                "Warning: read({:?}, {:?}, {:#x}) encountered error {:?}, returning {}",
                fd,
                buffer,
                size,
                e,
                res,
            );
            res
        }
    }
}

/// Darwin ARM32 aiocb, 4-byte alignment. Support polled regular file reads
/// by completing them inline, without retaining the guest buffer or spawning
/// a host thread. Signal and thread notifications require separate delivery.
fn aio_read(env: &mut Environment, cb: ConstVoidPtr) -> i32 {
    let fail = |env: &mut Environment, code| {
        set_errno(env, code);
        -1
    };
    let Some(bytes) = env.mem.get_bytes_fallible(cb, 28) else {
        return fail(env, EFAULT);
    };
    let field = |i: usize| u32::from_le_bytes(bytes[i..i+4].try_into().unwrap());
    let fd = field(0) as i32;
    let offset = i64::from_le_bytes(bytes[4..12].try_into().unwrap());
    let buffer = MutVoidPtr::from_bits(field(12));
    let count = field(16);
    if field(24) != 0 || offset < 0 || count > i32::MAX as u32 {
        return fail(env, EINVAL);
    }
    let key = cb.to_bits();
    let state = &mut env.libc_state.posix_io;
    if state.completed_reads.contains_key(&key) {
        return fail(env, EINVAL);
    }
    if state.completed_reads.len() >= 1024 {
        return fail(env, super::errno::EAGAIN);
    }
    if fd < NORMAL_FILENO_BASE {
        return fail(env, EBADF);
    }
    let Some(file) = state.file_for_fd(fd) else {
        return fail(env, EBADF);
    };
    if file.status_flags & O_ACCMODE == O_WRONLY {
        return fail(env, EBADF);
    }
    if !file.file.is_seekable() {
        return fail(env, ESPIPE);
    }
    let eof = file.reached_eof;
    if count != 0 && env.mem.get_bytes_fallible(buffer.cast_const(), count).is_none() {
        return fail(env, EFAULT);
    }
    let old_errno = super::errno::get_errno(env);
    let result = if count == 0 { 0 } else { pread(env, fd, buffer, count, offset) };
    let code = if result < 0 { super::errno::get_errno(env) } else { 0 };
    set_errno(env, old_errno);
    let state = &mut env.libc_state.posix_io;
    state.file_for_fd(fd).unwrap().reached_eof = eof;
    state.completed_reads.insert(key, (code, result));
    0
}

fn aio_error(env: &mut Environment, cb: ConstVoidPtr) -> i32 {
    env.libc_state.posix_io.completed_reads.get(&cb.to_bits()).map_or(EINVAL, |r| r.0)
}

fn aio_return(env: &mut Environment, cb: ConstVoidPtr) -> GuestISize {
    match env.libc_state.posix_io.completed_reads.remove(&cb.to_bits()) {
        Some((0, count)) => count,
        error => {
            set_errno(env, error.map_or(EINVAL, |r| r.0));
            -1
        }
    }
}

pub fn pread(
    env: &mut Environment,
    fd: FileDescriptor,
    buffer: MutVoidPtr,
    size: GuestUSize,
    offset: off_t,
) -> GuestISize {
    // Rust doesn't provide a way of reading at a specific offset on windows
    // without affecting the underlying files cursor. Rather than bringing in a
    // library that does this or dealing with the unsafe windows API directly
    // (ReadFile + Overlapped), we can emulate the behavior with a set of seek
    // and read calls.

    // Errno is set by downstream lseek and read calls
    let original_position = lseek(env, fd, 0, SEEK_CUR);
    if original_position == -1 {
        return -1;
    }

    if lseek(env, fd, offset, SEEK_SET) == -1 {
        return -1;
    }

    let bytes_read = read(env, fd, buffer, size);

    assert!(lseek(env, fd, original_position, SEEK_SET) != -1);

    bytes_read
}

/// Helper for C `feof()`.
pub(super) fn eof(env: &mut Environment, fd: FileDescriptor) -> i32 {
    let file = env.libc_state.posix_io.file_for_fd(fd).unwrap();
    if file.reached_eof {
        1
    } else {
        0
    }
}

/// Helper for C `clearerr()`.
pub(super) fn clearerr(env: &mut Environment, fd: FileDescriptor) {
    // TODO: handle errno properly
    set_errno(env, 0);

    let file = env.libc_state.posix_io.file_for_fd(fd).unwrap();
    file.reached_eof = false;
}

/// Helper for C `fflush()`.
pub(super) fn fflush(env: &mut Environment, fd: FileDescriptor) -> i32 {
    // TODO: handle errno properly
    set_errno(env, 0);

    let Some(file) = env.libc_state.posix_io.file_for_fd(fd) else {
        // TODO: set errno to EBADF
        return -1;
    };
    match file.file.flush() {
        Ok(_) => 0,
        Err(_) => -1,
    }
}

pub fn write(
    env: &mut Environment,
    fd: FileDescriptor,
    buffer: ConstVoidPtr,
    size: GuestUSize,
) -> GuestISize {
    // TODO: handle errno properly
    set_errno(env, 0);

    if matches!(fd, STDOUT_FILENO | STDERR_FILENO) {
        if buffer.is_null() {
            assert_eq!(size, 0);
            return 0;
        }

        let buffer_slice = env.mem.bytes_at(buffer.cast(), size);
        let result = if fd == STDOUT_FILENO {
            std::io::stdout().write(buffer_slice)
        } else {
            env.libc_state.posix_io.observe_guest_stderr(buffer_slice);
            std::io::stderr().write(buffer_slice)
        };
        return match result {
            Ok(bytes_written) => bytes_written.try_into().unwrap(),
            Err(_) => {
                set_errno(env, EIO);
                -1
            }
        };
    }

    let Some(file) = env.libc_state.posix_io.file_for_fd(fd) else {
        log!(
            "Warning: write({:?}, {:?}, {:#x}) called with unknown fd, returning -1",
            fd,
            buffer,
            size,
        );
        set_errno(env, EBADF);
        return -1;
    };

    if buffer.is_null() {
        assert_eq!(size, 0);
        return 0;
    }

    let buffer_slice = env.mem.bytes_at(buffer.cast(), size);
    match file.file.write(buffer_slice) {
        Ok(bytes_written) => {
            if bytes_written < buffer_slice.len() {
                log!(
                    "Warning: write({:?}, {:?}, {:#x}) wrote only {:#x} bytes",
                    fd,
                    buffer,
                    size,
                    bytes_written,
                );
            } else {
                log_dbg!(
                    "write({:?}, {:?}, {:#x}) => {:#x}",
                    fd,
                    buffer,
                    size,
                    bytes_written,
                );
            }
            bytes_written.try_into().unwrap()
        }
        Err(e) => {
            // TODO: set errno
            log!(
                "Warning: write({:?}, {:?}, {:#x}) encountered error {:?}, returning -1",
                fd,
                buffer,
                size,
                e,
            );
            -1
        }
    }
}

pub fn pwrite(
    env: &mut Environment,
    fd: FileDescriptor,
    buffer: ConstVoidPtr,
    size: GuestUSize,
    offset: off_t,
) -> GuestISize {
    // Rust doesn't provide a way of writing at a specific offset on windows
    // without affecting the underlying files cursor. Rather than bringing in a
    // library that does this or dealing with the unsafe windows API directly
    // (WriteFile + Overlapped), we can emulate the behavior with a set of seek
    // and write calls.

    // Errno is set by downstream lseek and write calls
    let original_position = lseek(env, fd, 0, SEEK_CUR);
    if original_position == -1 {
        return -1;
    }

    if lseek(env, fd, offset, SEEK_SET) == -1 {
        return -1;
    }

    let bytes_written = write(env, fd, buffer, size);

    assert!(lseek(env, fd, original_position, SEEK_SET) != -1);

    bytes_written
}

#[allow(non_camel_case_types)]
pub type off_t = i64;
pub const SEEK_SET: i32 = 0;
pub const SEEK_CUR: i32 = 1;
pub const SEEK_END: i32 = 2;
pub fn lseek(env: &mut Environment, fd: FileDescriptor, offset: off_t, whence: i32) -> off_t {
    let Some(file) = env.libc_state.posix_io.file_for_fd(fd) else {
        log!("lseek({:?}, {:#x}, {}) => {}", fd, offset, whence, -1);
        set_errno(env, EBADF);
        return -1;
    };

    if !file.file.is_seekable() {
        log!(
            "Warning: lseek({:?}, {:#x}, {}) => -1. Called with unseekable fd.",
            fd,
            offset,
            whence
        );
        set_errno(env, ESPIPE);
        return -1;
    }

    let start_position = match whence {
        SEEK_SET => 0,
        SEEK_CUR => match file.file.stream_position() {
            Ok(pos) => pos,
            Err(seek_error) => {
                match seek_error.kind() {
                    std::io::ErrorKind::IsADirectory => set_errno(env, EISDIR),
                    _ => unimplemented!("Unexpected seek error {:?}", seek_error),
                }
                return -1;
            }
        },
        SEEK_END => match file.file.stream_len() {
            Ok(len) => len,
            Err(seek_error) => {
                match seek_error.kind() {
                    std::io::ErrorKind::IsADirectory => set_errno(env, EISDIR),
                    _ => unimplemented!("Unexpected seek error {:?}", seek_error),
                }
                return -1;
            }
        },
        _ => {
            log!(
                "Warning: lseek({:?}, {:#x}, {}) => -1. Called with invalid \"whence\".",
                fd,
                offset,
                whence
            );
            set_errno(env, EINVAL);
            return -1;
        }
    };

    let seek_position = match start_position.checked_add_signed(offset) {
        Some(position) => position,
        None => {
            let (error_msg, errno) = if offset >= 0 {
                ("Seek position does not fit in off_t.", EOVERFLOW)
            } else {
                ("Negative seek position.", EINVAL)
            };
            log!(
                "Warning: lseek({:?}, {:#x}, {}) => -1. {}",
                fd,
                offset,
                whence,
                error_msg
            );
            set_errno(env, errno);
            return -1;
        }
    };

    if seek_position > off_t::MAX as u64 {
        log!(
            "Warning: lseek({:?}, {:#x}, {}) => -1. Seek position does not fit in off_t.",
            fd,
            offset,
            whence
        );
        set_errno(env, EOVERFLOW);
        return -1;
    }

    let res = match file.file.seek(SeekFrom::Start(seek_position)) {
        Ok(new_offset) => {
            // TODO: this side-effect should be tightened to `fseek`
            // "A successful call to the fseek() function clears
            // the end-of-file indicator for the stream..."
            file.reached_eof = false;

            new_offset.try_into().unwrap()
        }
        Err(seek_error) => {
            match seek_error.kind() {
                std::io::ErrorKind::InvalidInput => set_errno(env, EINVAL),
                std::io::ErrorKind::IsADirectory => set_errno(env, EISDIR),
                _ => unimplemented!("Unexpected seek error {:?}", seek_error),
            }
            log!(
                "Warning: lseek({:?}, {:#x}, {}) failed with error: {:?}, returning -1",
                fd,
                offset,
                whence,
                seek_error
            );
            return -1;
        }
    };
    log_dbg!("lseek({:?}, {:#x}, {}) => {}", fd, offset, whence, res);
    res
}

pub fn close(env: &mut Environment, fd: FileDescriptor) -> i32 {
    // TODO: handle errno properly
    set_errno(env, 0);

    if matches!(fd, STDIN_FILENO | STDOUT_FILENO | STDERR_FILENO) {
        log_dbg!("close({:?}) => 0", fd);
        return 0;
    }

    if fd < 0
        || env
            .libc_state
            .posix_io
            .files
            .get(fd_to_file_idx(fd))
            .is_none()
    {
        set_errno(env, EBADF);
        log!("Warning: close({:?}) failed, returning -1", fd);
        return -1;
    }

    let result = match env.libc_state.posix_io.files[fd_to_file_idx(fd)].take() {
        Some(file) => {
            // The actual closing of the file happens implicitly when `file`
            // falls out of scope. The return value is about whether actions
            // performed before closing succeed or not.
            match file.file {
                // Closing directories requires no other actions
                GuestFile::Directory => 0,
                // Socket is a special case
                GuestFile::Socket => {
                    close_socket(env, fd);
                    0
                }
                // Files must be synced if they require flushing
                _ => {
                    if !file.needs_flush {
                        0
                    } else {
                        match file.file.sync_all() {
                            Ok(()) => 0,
                            Err(_) => {
                                // TODO: set errno
                                -1
                            }
                        }
                    }
                }
            }
        }
        None => {
            set_errno(env, EBADF);
            -1
        }
    };

    if result == 0 {
        log_dbg!("close({:?}) => 0", fd);
    } else {
        log!("Warning: close({:?}) failed, returning -1", fd);
    }
    result
}

fn rename(env: &mut Environment, old: ConstPtr<u8>, new: ConstPtr<u8>) -> i32 {
    if old.is_null() || new.is_null() {
        set_errno(env, EFAULT);
        return -1;
    }
    let (Ok(old), Ok(new)) = (env.mem.cstr_at_utf8(old), env.mem.cstr_at_utf8(new)) else {
        set_errno(env, EINVAL);
        return -1;
    };
    match env.fs.rename(GuestPath::new(old), GuestPath::new(new)) {
        Ok(()) => 0,
        Err(err) => {
            let errno = match err {
                FsError::DoesNotExist | FsError::NonexistentParentDir => ENOENT,
                FsError::IsDirectory => EISDIR,
                FsError::AccessDenied | FsError::ReadonlyParentDir => EACCES,
                FsError::InvalidParentDir => ENOTDIR,
                _ => EIO,
            };
            set_errno(env, errno);
            -1
        }
    }
}

pub fn getcwd(env: &mut Environment, buf_ptr: MutPtr<u8>, buf_size: GuestUSize) -> MutPtr<u8> {
    let working_directory = env.fs.working_directory();
    if !env.fs.is_dir(working_directory) {
        // TODO: set errno to ENOENT
        log!(
            "Warning: getcwd({:?}, {:#x}) failed, returning NULL",
            buf_ptr,
            buf_size
        );
        return Ptr::null();
    }

    let working_directory = env.fs.working_directory().as_str().as_bytes();

    if buf_ptr.is_null() {
        // The buffer size argument is presumably ignored in this mode.
        // This mode is an extension, which might explain the strange API.
        let res = env.mem.alloc_and_write_cstr(working_directory);
        log_dbg!("getcwd(NULL, _) => {:?} ({:?})", res, working_directory);
        return res;
    }

    // Includes space for null terminator
    let res_size: GuestUSize = u32::try_from(working_directory.len()).unwrap() + 1;

    if buf_size < res_size {
        // TODO: set errno to EINVAL or ERANGE as appropriate
        log!(
            "Warning: getcwd({:?}, {:#x}) failed, returning NULL",
            buf_ptr,
            buf_size
        );
        return Ptr::null();
    }

    let buf = env.mem.bytes_at_mut(buf_ptr, res_size);
    buf[..(res_size - 1) as usize].copy_from_slice(working_directory);
    buf[(res_size - 1) as usize] = b'\0';

    log_dbg!(
        "getcwd({:?}, {:#x}) => {:?}, wrote {:?} ({:#x} bytes)",
        buf_ptr,
        buf_size,
        buf_ptr,
        working_directory,
        res_size
    );
    buf_ptr
}

fn chdir(env: &mut Environment, path_ptr: ConstPtr<u8>) -> i32 {
    // TODO: handle errno properly
    set_errno(env, 0);

    let path = GuestPath::new(env.mem.cstr_at_utf8(path_ptr).unwrap());
    match env.fs.change_working_directory(path) {
        Ok(new) => {
            log_dbg!(
                "chdir({:?}) => 0, new working directory: {:?}",
                path_ptr,
                new,
            );
            0
        }
        Err(()) => {
            log!("Warning: chdir({:?}) failed, could not change working directory to {:?}, returning -1", path_ptr, path);
            // TODO: set errno
            -1
        }
    }
}
// Resolve at open time so chdir cannot reinterpret relative names. Stay
// inside the guest FS. TODO: track directory identity across renames.
pub(super) fn directory_stream_fd(env: &mut Environment, path: &GuestPath) -> FileDescriptor {
    let parts = crate::fs::resolve_path(path, Some(env.fs.working_directory()));
    let file = PosixFileHostObject {
        directory_path: Some(format!("/{}", parts.join("/"))),
        file: GuestFile::Directory,
        needs_flush: false,
        reached_eof: false,
        flags: FD_CLOEXEC,
        status_flags: O_RDONLY,
    };
    find_or_create_fd(env, file)
}

pub(super) fn fchdir(env: &mut Environment, fd: FileDescriptor) -> i32 {
    let error = if fd < 0 || reject_unknown_fd(env, fd) {
        EBADF
    } else if fd < NORMAL_FILENO_BASE {
        ENOTDIR
    } else if let Some(path) = env.libc_state.posix_io.file_for_fd(fd)
        .and_then(|file| file.directory_path.as_deref())
    {
        if env.fs.change_working_directory(GuestPath::new(path)).is_ok() {
            return 0;
        }
        ENOENT
    } else {
        ENOTDIR
    };
    set_errno(env, error);
    -1
}

fn fcntl(
    env: &mut Environment,
    fd: FileDescriptor,
    cmd: FileControlCommand,
    args: DotDotDot,
) -> i32 {
    // TODO: handle errno properly
    set_errno(env, 0);

    if reject_negative_fd(env, fd) {
        return -1;
    }

    // stdin/stdout/stderr are process descriptors even though their host
    // streams are not stored in the ordinary file table. Darwin permits the
    // flag queries on them; routing them through file_for_fd would subtract
    // NORMAL_FILENO_BASE and panic before it could report a result.
    if fd < NORMAL_FILENO_BASE {
        return match cmd {
            F_GETFD => 0,
            F_SETFD => {
                let flags: i32 = args.start().next(env);
                if flags & !FD_CLOEXEC != 0 {
                    set_errno(env, EINVAL);
                    -1
                } else {
                    0
                }
            }
            F_GETFL => standard_descriptor_status_flags(fd).unwrap(),
            F_SETFL => {
                // The guest can set advisory status bits, but the emulator's
                // console streams are synchronous. Accepting the supported
                // bits preserves the descriptor contract without claiming
                // asynchronous host I/O.
                let flags: i32 = args.start().next(env);
                if flags & !(O_APPEND | O_NONBLOCK) != 0 {
                    set_errno(env, EINVAL);
                    -1
                } else {
                    0
                }
            }
            _ => {
                set_errno(env, EINVAL);
                -1
            }
        };
    }

    if reject_unknown_fd(env, fd) {
        set_errno(env, EBADF);
        return -1;
    }

    match cmd {
        F_GETFD => {
            let file = env.libc_state.posix_io.file_for_fd(fd).unwrap();
            return file.flags;
        }
        F_SETFD => {
            // SET/GETFD are responsible for managing the CLOEXEC flag on an FD.
            // When set, exec* calls automatically close open FDs to prevent
            // them from leaking. Since touchHLE only runs a single process and
            // non-jailbroken apps can not call exec* functions, it's safe to
            // ignore the flag being set.

            // TODO: When exec* is added implement CLOEXEC functionality
            let flags: i32 = args.start().next(env);
            assert!(matches!(flags, FD_CLOEXEC | 0));
            if flags & FD_CLOEXEC == FD_CLOEXEC {
                log!(
                    "TODO: fcntl({}, F_SETFD, {}) called. CLOEXEC currently not supported.",
                    fd,
                    flags
                );
            }
            let file = env.libc_state.posix_io.file_for_fd(fd).unwrap();
            file.flags = flags;
        }
        F_GETFL => {
            let file = env.libc_state.posix_io.file_for_fd(fd).unwrap();
            return file.status_flags;
        }
        F_SETFL => {
            // Only these can be changed, the access mode can't.
            const CHANGEABLE: i32 = O_APPEND | O_NONBLOCK;
            let new_flags: i32 = args.start().next(env);
            let file = env.libc_state.posix_io.file_for_fd(fd).unwrap();
            file.status_flags = (file.status_flags & !CHANGEABLE) | (new_flags & CHANGEABLE);
            log_dbg!("fcntl({}, F_SETFL, {:#x})", fd, new_flags);
        }
        F_GETLK => {
            let lock_ptr: MutPtr<flock> = args.start().next(env);
            let mut lock = env.mem.read(lock_ptr);

            if let Err(error_code) = validate_lock(env, fd, &lock) {
                set_errno(env, error_code);
                return -1;
            }

            // Since locks are never set, claim no conflict by setting lock_type
            // to F_UNLCK. For more info check F_SETLK match arm.
            // TODO: actually check locks set by other processes and return
            // a conflict if it exists
            log!(
                "TODO: fcntl({}, F_GETLK, {:?}) called. Locking unimplemented, any conflicts will be unreported.",
                fd,
                lock
            );
            lock.lock_type = F_UNLCK;
            env.mem.write(lock_ptr, lock);
        }
        F_SETLK => {
            let lock_ptr: MutPtr<flock> = args.start().next(env);
            let lock = env.mem.read(lock_ptr);

            if let Err(error_code) = validate_lock(env, fd, &lock) {
                set_errno(env, error_code);
                return -1;
            }

            // POSIX locks are process based which means that any threads within
            // a process don't conflict with its own process's locks.
            // For example, setting a lock that conflicts with another lock set
            // by a thread in the same process results in the lock being either:
            // upgraded, extended, split, etc., but it will not conflict.
            // Practically, since touchHLE supports only one process, POSIX
            // locks don't do anything, so they can temporarily be ignored.
            // TODO: Actually set locks when multiproccess support is added and
            // the file system supports it.
            log_once!("TODO: fcntl(F_SETLK) called. Locking unimplemented, ignoring lock.");
        }
        F_NOCACHE => {
            let mut args = args.start();
            let arg: i32 = args.next(env);
            assert_eq!(arg, 1);
            log!(
                "TODO: Ignoring enabling F_NOCACHE for file descriptor {}",
                fd
            );
        }
        F_RDADVISE => {
            log_dbg!("TODO: Ignoring F_RDADVISE for file descriptor {}", fd);
        }
        _ => unimplemented!(),
    }
    0 // success
}

fn standard_descriptor_status_flags(fd: FileDescriptor) -> Option<OpenFlag> {
    match fd {
        STDIN_FILENO => Some(O_RDONLY),
        STDOUT_FILENO | STDERR_FILENO => Some(O_WRONLY),
        _ => None,
    }
}

fn reject_negative_fd(env: &mut Environment, fd: FileDescriptor) -> bool {
    if fd >= 0 {
        return false;
    }
    set_errno(env, EBADF);
    true
}

/// Darwin reports EBADF for both descriptors beyond the table and vacant
/// slots left by close(2). Checking only the vector boundary allowed a
/// nonnegative closed descriptor through to an unwrap in F_GETFL.
fn reject_unknown_fd(env: &Environment, fd: FileDescriptor) -> bool {
    fd >= NORMAL_FILENO_BASE
        && !env
            .libc_state
            .posix_io
            .files
            .get(fd_to_file_idx(fd))
            .is_some_and(Option::is_some)
}

fn flock(env: &mut Environment, fd: FileDescriptor, operation: FLockFlag) -> i32 {
    // TODO: handle errno properly
    set_errno(env, 0);

    log!("TODO: flock({:?}, {:?})", fd, operation);
    0
}

pub fn fsync(env: &mut Environment, fd: FileDescriptor) -> i32 {
    let Some(file) = env.libc_state.posix_io.file_for_fd(fd) else {
        log!(
            "Warning: fsync({:?}) called with unknown fd, returning -1",
            fd,
        );
        set_errno(env, EBADF);
        return -1;
    };

    match file.file.sync_all() {
        Ok(()) => 0,
        Err(error) => {
            match error.kind() {
                std::io::ErrorKind::PermissionDenied => {
                    log!(
                        "Warning: fsync({:?}) sync failed with error: {:?}, returning 0 to match expected behavior",
                        fd,
                        error
                    );
                    return 0;
                }
                std::io::ErrorKind::Unsupported => set_errno(env, EINVAL),
                std::io::ErrorKind::Interrupted => set_errno(env, EINTR),
                _ => set_errno(env, EIO),
            }

            log!(
                "Warning: fsync({:?}) sync failed with error: {:?}, returning -1",
                fd,
                error
            );
            -1
        }
    }
}

/// Flush pending writes for every writable file currently open by the guest.
///
/// Darwin's `sync(2)` has no return value, so individual host flush failures
/// can only be reported to the log. Guest writes already update their backing
/// host files synchronously; this makes their durability boundary explicit
/// without changing descriptor state or suppressing later close-time checks.
pub fn sync(env: &mut Environment) {
    let mut flushed = 0usize;
    let mut failed = 0usize;

    for file in env.libc_state.posix_io.files.iter_mut().flatten() {
        if !file.needs_flush {
            continue;
        }

        match file.file.sync_all() {
            Ok(()) => flushed += 1,
            Err(error) => {
                failed += 1;
                log!("Warning: sync() could not flush an open guest file: {error:?}");
            }
        }
    }

    log_dbg!("sync() flushed {flushed} open guest files; {failed} failed");
}

pub fn ftruncate(env: &mut Environment, fd: FileDescriptor, len: off_t) -> i32 {
    if len < 0 {
        set_errno(env, EINVAL);
        return -1;
    }
    if fd < NORMAL_FILENO_BASE {
        set_errno(env, EBADF);
        return -1;
    }
    let Some(file) = env.libc_state.posix_io.file_for_fd(fd) else {
        set_errno(env, EBADF);
        return -1;
    };
    match file.file.set_len(len as u64) {
        Ok(()) => 0,
        Err(_) => {
            set_errno(env, EIO);
            -1
        }
    }
}

fn truncate(env: &mut Environment, path_ptr: ConstPtr<u8>, len: off_t) -> i32 {
    // TODO: handle errno properly
    set_errno(env, 0);

    let path_string = match env.mem.cstr_at_utf8(path_ptr) {
        Ok(s) => s.to_owned(),
        Err(_) => {
            return -1; // TODO: set errno
        }
    };

    let fd = open_direct(env, path_ptr, O_WRONLY);
    if fd < 0 {
        log_dbg!("truncate('{}', {}) => -1", path_string, len);
        return -1;
    }

    let res = ftruncate(env, fd, len);

    close(env, fd);

    log_dbg!("truncate('{}', {}) => {}", path_string, len, res);
    res
}

/// Extended attributes are primarily used by older iOS apps to mark files as
/// excluded from backup. The host-side virtual filesystem does not preserve
/// xattrs, but accepting the request is preferable to failing an otherwise
/// valid save operation.
fn setxattr(
    env: &mut Environment,
    path: ConstPtr<u8>,
    name: ConstPtr<u8>,
    _value: ConstVoidPtr,
    size: GuestUSize,
    position: u32,
    options: i32,
) -> i32 {
    let path = env.mem.cstr_at_utf8(path).unwrap_or("<invalid path>");
    let name = env.mem.cstr_at_utf8(name).unwrap_or("<invalid name>");
    log_dbg!(
        "setxattr({:?}, {:?}, {} bytes, position {}, options {:#x}) ignored",
        path,
        name,
        size,
        position,
        options
    );
    set_errno(env, 0);
    0
}

fn umask(env: &mut Environment, mask: mode_t) -> mode_t {
    let mask = mask & 0o777;
    let previous = std::mem::replace(&mut env.libc_state.posix_io.file_creation_mask, mask);
    log_dbg!("umask({:#o}) -> {:#o}", mask, previous);
    env.diagnostic_campaign_event(
        "posix-files",
        "umask new,previous",
        [u32::from(mask), u32::from(previous), 0, 0, 0, 0, 0, 0],
    );
    previous
}

pub const FUNCTIONS: FunctionExports = &[
    export_c_func!(open(_, _, _)),
    export_c_func!(creat(_, _)),
    export_c_func!(read(_, _, _)),
    export_c_func!(aio_read(_)),
    export_c_func!(aio_error(_)),
    export_c_func!(aio_return(_)),
    export_c_func!(pread(_, _, _, _)),
    export_c_func!(write(_, _, _)),
    export_c_func!(pwrite(_, _, _, _)),
    export_c_func!(lseek(_, _, _)),
    export_c_func!(close(_)),
    export_c_func!(rename(_, _)),
    export_c_func!(getcwd(_, _)),
    export_c_func!(chdir(_)),
    export_c_func!(fchdir(_)),
    export_c_func!(fcntl(_, _, _)),
    export_c_func!(flock(_, _)),
    export_c_func!(fsync(_)),
    export_c_func!(sync()),
    export_c_func!(ftruncate(_, _)),
    export_c_func!(truncate(_, _)),
    export_c_func!(setxattr(_, _, _, _, _, _)),
    export_c_func!(umask(_)),
];

/// Helper function, not part of API
fn find_or_create_fd(env: &mut Environment, host_object: PosixFileHostObject) -> FileDescriptor {
    let idx = if let Some(free_idx) = env
        .libc_state
        .posix_io
        .files
        .iter()
        .position(|f| f.is_none())
    {
        env.libc_state.posix_io.files[free_idx] = Some(host_object);
        free_idx
    } else {
        let idx = env.libc_state.posix_io.files.len();
        env.libc_state.posix_io.files.push(Some(host_object));
        idx
    };
    file_idx_to_fd(idx)
}

/// Helper function for socket creation, not part of API
pub fn find_or_create_socket(env: &mut Environment) -> FileDescriptor {
    let host_object = PosixFileHostObject {
        file: GuestFile::Socket,
        directory_path: None,
        needs_flush: false,
        reached_eof: false,
        flags: 0,
        status_flags: O_RDWR,
    };
    find_or_create_fd(env, host_object)
}

/// Helper function for socket check, not part of API
/// Whether `O_NONBLOCK` is set for a file descriptor, for sockets.
pub fn is_nonblocking(env: &mut Environment, fd: FileDescriptor) -> bool {
    env.libc_state
        .posix_io
        .file_for_fd(fd)
        .is_some_and(|file| file.status_flags & O_NONBLOCK != 0)
}

pub fn is_socket(env: &mut Environment, fd: FileDescriptor) -> bool {
    let guest_file = &env
        .libc_state
        .posix_io
        .files
        .get(fd_to_file_idx(fd))
        .unwrap()
        .as_ref()
        .unwrap()
        .file;
    matches!(guest_file, GuestFile::Socket)
}

/// Helper function to validate lock, not part of API. Assumes fd is a valid
/// file descriptor
fn validate_lock(env: &mut Environment, fd: FileDescriptor, lock: &flock) -> Result<(), i32> {
    let lock_type = lock.lock_type;
    if !matches!(lock_type, F_RDLCK | F_UNLCK | F_WRLCK) {
        return Err(EINVAL);
    }

    let whence = lock.whence as i32;
    let lock_start = match whence {
        SEEK_SET => lock.start,
        SEEK_CUR => {
            let file = env.libc_state.posix_io.file_for_fd(fd).unwrap();
            let file_position = file.file.stream_position().unwrap();
            file_position as i64 + lock.start
        }
        SEEK_END => {
            let file = env.libc_state.posix_io.file_for_fd(fd).unwrap();
            let size: i64 = file.file.stream_len().unwrap().try_into().unwrap();
            size + lock.start
        }
        _ => {
            return Err(EINVAL);
        }
    };

    if lock_start < 0 {
        return Err(EINVAL);
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phase28_poll_read_preserves_cursor_and_consumes_result_once() {
        let mut env = Environment::new_fake_for_test();
        let mut file = std::env::current_exe().and_then(std::fs::File::open).unwrap();
        let mut expected = [0u8; 4];
        file.read_exact(&mut expected).unwrap();
        env.libc_state.posix_io.files.push(Some(PosixFileHostObject {
            directory_path: None,
            file: GuestFile::File(file), needs_flush: false, reached_eof: false,
            flags: 0, status_flags: O_RDONLY,
        }));
        let buf = env.mem.alloc(4);
        let ptr = env.mem.alloc(48).cast::<u32>();
        let cb = ptr.cast_const().cast();
        for (i, value) in [3, 0, 0, buf.to_bits(), 4, 0, 0].into_iter().enumerate() {
            env.mem.write(ptr + i as u32, value);
        }
        assert_eq!(aio_read(&mut env, cb), 0);
        assert_eq!(aio_read(&mut env, cb), -1);
        assert_eq!(aio_error(&mut env, cb), 0);
        assert_eq!(aio_return(&mut env, cb), 4);
        assert_eq!(env.mem.bytes_at(buf.cast(), 4), &expected);
        assert_eq!(lseek(&mut env, 3, 0, SEEK_CUR), 4);
        assert_eq!(aio_return(&mut env, cb), -1);
        assert_eq!(aio_error(&mut env, cb), EINVAL);
        env.mem.write(ptr + 6, 1u32);
        assert_eq!(aio_read(&mut env, cb), -1);
        env.mem.write(ptr + 6, 0u32);
        env.mem.write(ptr + 1, u32::MAX);
        assert_eq!(aio_read(&mut env, cb), 0);
        assert_eq!(aio_return(&mut env, cb), 0);
        assert_eq!(eof(&mut env, 3), 0);
        assert_eq!(lseek(&mut env, 3, 0, SEEK_CUR), 4);
    }

    fn guest_c_string(env: &mut Environment, value: &[u8]) -> ConstPtr<u8> {
        env.mem.alloc_and_write_cstr(value).cast_const()
    }

    #[test]
    fn random_device_aliases_open_read_and_close_through_posix_descriptors() {
        let mut env = Environment::new_fake_for_test();
        for path in [b"/dev/random".as_slice(), b"/dev/urandom".as_slice()] {
            let path = guest_c_string(&mut env, path);
            let fd = open_direct(&mut env, path, O_RDONLY);
            assert!(fd >= NORMAL_FILENO_BASE);
            let buffer = env.mem.alloc(32);
            assert_eq!(read(&mut env, fd, buffer.cast(), 32), 32);
            assert_eq!(lseek(&mut env, fd, 0, SEEK_SET), -1);
            assert_eq!(crate::libc::errno::get_errno(&mut env), ESPIPE);
            assert_eq!(close(&mut env, fd), 0);
        }
    }

    #[test]
    fn random_devices_reject_write_access() {
        let mut env = Environment::new_fake_for_test();
        let path = guest_c_string(&mut env, b"/dev/urandom");
        assert_eq!(open_direct(&mut env, path, O_WRONLY), -1);
        assert_eq!(crate::libc::errno::get_errno(&mut env), EACCES);
    }

    #[test]
    fn fchdir_distinguishes_missing_and_non_directory_descriptors() {
        let mut env = Environment::new_fake_for_test();
        for (fd, errno) in [(-1, EBADF), (0, ENOTDIR), (99, EBADF)] {
            assert_eq!(fchdir(&mut env, fd), -1);
            assert_eq!(crate::libc::errno::get_errno(&mut env), errno);
        }
    }

    #[test]
    fn fcntl_on_negative_descriptor_reports_bad_file_descriptor() {
        let mut env = Environment::new_fake_for_test();
        assert!(reject_negative_fd(&mut env, -1));
        assert_eq!(crate::libc::errno::get_errno(&mut env), EBADF);
    }

    #[test]
    fn fcntl_rejects_nonnegative_vacant_descriptor_slot() {
        let env = Environment::new_fake_for_test();
        assert!(reject_unknown_fd(&env, NORMAL_FILENO_BASE));
    }

    #[test]
    fn standard_descriptors_are_not_treated_as_file_table_slots() {
        assert_eq!(
            standard_descriptor_status_flags(STDIN_FILENO),
            Some(O_RDONLY)
        );
        assert_eq!(
            standard_descriptor_status_flags(STDOUT_FILENO),
            Some(O_WRONLY)
        );
        assert_eq!(
            standard_descriptor_status_flags(STDERR_FILENO),
            Some(O_WRONLY)
        );
        assert_eq!(standard_descriptor_status_flags(NORMAL_FILENO_BASE), None);
    }

    #[test]
    fn dev_248_umask_returns_previous_mask_and_limits_to_permission_bits() {
        let mut env = Environment::new_fake_for_test();
        assert_eq!(umask(&mut env, 0o077), 0o022);
        assert_eq!(umask(&mut env, 0o1777), 0o077);
        assert_eq!(env.libc_state.posix_io.file_creation_mask, 0o777);
    }
}
