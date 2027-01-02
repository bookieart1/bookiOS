/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! Miscellaneous parts of `unistd.h`

use crate::dyld::{export_c_func, FunctionExports};
use crate::fs::{FsError, GuestPath};
use crate::libc::errno::{
    set_errno, EACCES, EFAULT, EIO, EINVAL, ENOENT, ENOTDIR, ENOTEMPTY, EROFS, ESRCH,
};
use crate::libc::posix_io::{FileDescriptor, STDERR_FILENO, STDIN_FILENO, STDOUT_FILENO};
use crate::mem::{ConstPtr, GuestISize, GuestUSize, MutPtr, PAGE_SIZE};
use crate::Environment;
use std::time::Duration;

#[allow(non_camel_case_types)]
type useconds_t = u32;

const F_OK: i32 = 0; // file existence
const X_OK: i32 = 1; // execute/search permission
const W_OK: i32 = 2; // write permission
const R_OK: i32 = 4; // read permission

/// SycConf name type. This alias is for readability, POSIX just uses `int`.
type SysConfName = i32;
const _SC_CLK_TCK: SysConfName = 3;
const _SC_OPEN_MAX: SysConfName = 5;
const _SC_PAGESIZE: SysConfName = 29;
const _SC_NPROCESSORS_ONLN: SysConfName = 58;

fn sleep(env: &mut Environment, seconds: u32) -> u32 {
    env.sleep(Duration::from_secs(seconds.into()));
    // sleep() returns the amount of time remaining that should have been slept,
    // but wasn't, if the thread was woken up early by a signal.
    // touchHLE never does that currently, so 0 is always correct here.
    0
}

fn usleep(env: &mut Environment, useconds: useconds_t) -> i32 {
    // TODO: handle errno properly
    set_errno(env, 0);

    use crate::frameworks::audio_toolbox::audio_unit;
    let requested = Duration::from_micros(useconds.into());
    let start = std::time::Instant::now();
    loop {
        audio_unit::service_yielding_output(env, useconds);
        set_errno(env, 0);
        let remaining = requested.saturating_sub(start.elapsed());
        if let Some(interval) = audio_unit::polling_interval(env).filter(|&t| t < remaining) {
            env.sleep(interval);
        } else {
            env.sleep(remaining);
            break;
        }
    }
    0 // success
}

#[allow(non_camel_case_types)]
pub type pid_t = i32;
#[allow(non_camel_case_types)]
type gid_t = u32;

pub fn getpid(_env: &mut Environment) -> pid_t {
    // Not a real value, since touchHLE only simulates a single process.
    // PID 0 would be init, which is a bit unrealistic, so let's go with 1.
    1
}

fn kill(env: &mut Environment, pid: pid_t, signal: i32) -> i32 {
    // POSIX signal 0 is a process-existence/permission probe and sends no
    // signal. touchHLE simulates one process, whose synthetic PID is getpid().
    if signal == 0 {
        if pid == getpid(env) {
            return 0;
        }
        set_errno(env, ESRCH);
        return -1;
    }
    unimplemented!("kill({pid}, {signal})")
}
fn getppid(_env: &mut Environment) -> pid_t {
    // Included just for completeness. Surely no app ever calls this.
    0
}
fn getgid(_env: &mut Environment) -> gid_t {
    // Simulate the mobile application group, independent of the host user.
    501
}

fn isatty(env: &mut Environment, fd: FileDescriptor) -> i32 {
    // TODO: handle errno properly
    set_errno(env, 0);

    if [STDIN_FILENO, STDOUT_FILENO, STDERR_FILENO].contains(&fd) {
        1
    } else {
        0
    }
}

fn access(env: &mut Environment, path: ConstPtr<u8>, mode: i32) -> i32 {
    set_errno(env, 0);

    let binding = env.mem.cstr_at_utf8(path).unwrap();
    let guest_path = GuestPath::new(&binding);
    let (exists, read, write, execute) = env.fs.access(guest_path);

    if mode & !(R_OK | W_OK | X_OK) != 0 {
        set_errno(env, EINVAL);
        return -1;
    }
    if !exists {
        set_errno(env, ENOENT);
        return -1;
    }

    // POSIX permits any bitwise combination of R_OK, W_OK and X_OK. F_OK is
    // zero, so reaching this point is already a successful existence check.
    if mode & W_OK != 0 && !write {
        set_errno(env, EROFS);
        return -1;
    }
    if (mode & R_OK != 0 && !read) || (mode & X_OK != 0 && !execute) {
        set_errno(env, EACCES);
        return -1;
    }

    0
}

fn unlink(env: &mut Environment, path: ConstPtr<u8>) -> i32 {
    // TODO: handle errno properly
    set_errno(env, 0);

    log_dbg!("unlink({:?} '{:?}')", path, env.mem.cstr_at_utf8(path));

    let path_str = env.mem.cstr_at_utf8(path).unwrap();
    let guest_path = GuestPath::new(&path_str);
    match env.fs.remove(guest_path) {
        Ok(()) => 0,
        Err(_) => {
            log!(
                "unlink({:?} '{:?}') failed",
                path,
                env.mem.cstr_at_utf8(path)
            );
            -1
        }
    }
}

fn rmdir(env: &mut Environment, path: ConstPtr<u8>) -> i32 {
    set_errno(env, 0);
    if path.is_null() {
        set_errno(env, EFAULT);
        return -1;
    }

    let Ok(path_str) = env.mem.cstr_at_utf8(path) else {
        set_errno(env, EFAULT);
        return -1;
    };
    let path_str = path_str.to_owned();
    let guest_path = GuestPath::new(&path_str);
    if !env.fs.exists(guest_path) {
        set_errno(env, ENOENT);
        return -1;
    }
    if env.fs.is_file(guest_path) {
        set_errno(env, ENOTDIR);
        return -1;
    }

    match env.fs.remove(guest_path) {
        Ok(()) => 0,
        Err(err) => {
            let errno = match &err {
                FsError::DirectoryNotEmpty => ENOTEMPTY,
                FsError::DoesNotExist | FsError::NonexistentParentDir => ENOENT,
                FsError::InvalidParentDir => ENOTDIR,
                FsError::ReadonlyParentDir => EROFS,
                FsError::AccessDenied => EACCES,
                FsError::IoError(_) => EIO,
                FsError::AlreadyExist | FsError::IsDirectory => EINVAL,
            };
            set_errno(env, errno);
            log!("rmdir({:?} '{:?}') failed with {:?}", path, path_str, err);
            -1
        }
    }
}

fn gethostname(env: &mut Environment, name: MutPtr<u8>, namelen: GuestUSize) -> i32 {
    // TODO: define unique hostname once networking is supported
    let hostname = "touchHLE";
    let len: GuestUSize = hostname.len().try_into().unwrap();
    // TODO: check against HOST_NAME_MAX
    assert!(namelen > len);
    env.mem
        .bytes_at_mut(name, len)
        .copy_from_slice(hostname.as_bytes());
    env.mem.write(name + len, b'\0');
    0 // Success
}

// Guest memory has no contiguous program break. Report allocation
// failure so allocators can use anonymous mmap without overlapping our heap.
fn sbrk(env: &mut Environment, _increment: GuestISize) -> crate::mem::MutVoidPtr {
    set_errno(env, crate::libc::errno::ENOMEM);
    crate::mem::MutVoidPtr::from_bits(u32::MAX)
}

fn getpagesize(_env: &mut Environment) -> i32 {
    PAGE_SIZE.try_into().unwrap()
}

fn readlink(
    env: &mut Environment,
    path: ConstPtr<u8>,
    buf: MutPtr<u8>,
    buf_size: GuestISize,
) -> GuestISize {
    log!(
        "TODO: readlink({:?} '{}', {:?}, {}) -> -1",
        path,
        env.mem.cstr_at_utf8(path).unwrap(),
        buf,
        buf_size,
    );
    // Current implementation of guest's file system doesn't
    // support symbolic links, so the call should unconditionally fail.
    set_errno(env, EINVAL);
    -1
}

fn getdtablesize(_env: &mut Environment) -> i32 {
    // Both macOS 15.7.4 and iOS 4.0.1 reports same dtable size.
    // TODO: Issue an error on `open` if table is full.
    256
}

fn sysconf(_env: &mut Environment, name: i32) -> i32 {
    match name {
        _SC_CLK_TCK => 100,
        _SC_OPEN_MAX => getdtablesize(_env),
        _SC_PAGESIZE => PAGE_SIZE.try_into().unwrap(),
        _SC_NPROCESSORS_ONLN => 1,
        _ => unimplemented!("TODO: sysconf(name: {})", name),
    }
}

pub const FUNCTIONS: FunctionExports = &[
    export_c_func!(sleep(_)),
    export_c_func!(usleep(_)),
    export_c_func!(getpid()),
    export_c_func!(kill(_, _)),
    export_c_func!(getppid()),
    export_c_func!(isatty(_)),
    export_c_func!(access(_, _)),
    export_c_func!(unlink(_)),
    export_c_func!(rmdir(_)),
    export_c_func!(gethostname(_, _)),
    export_c_func!(sbrk(GuestISize)),
    export_c_func!(getpagesize()),
    export_c_func!(getgid()),
    export_c_func!(readlink(_, _, _)),
    export_c_func!(getdtablesize()),
    export_c_func!(sysconf(_)),
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::libc::errno::get_errno;

    #[test]
    fn absent_program_break_reports_failure() {
        let mut env = Environment::new_fake_for_test_with_thread();
        for delta in [0, 4096, -4096] {
            assert_eq!(sbrk(&mut env, delta).to_bits(), u32::MAX);
            assert_eq!(get_errno(&mut env), crate::libc::errno::ENOMEM);
        }
    }

    #[test]
    fn signal_zero_checks_the_synthetic_process_without_signalling() {
        let mut env = Environment::new_fake_for_test_with_thread();
        set_errno(&mut env, EINVAL);
        assert_eq!(kill(&mut env, 1, 0), 0);
        assert_eq!(get_errno(&mut env), EINVAL);
        assert_eq!(kill(&mut env, 99, 0), -1);
        assert_eq!(get_errno(&mut env), ESRCH);
    }
}
