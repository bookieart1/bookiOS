/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! File and memory streams. No run loop events yet.

use super::{ns_string, NSInteger, NSUInteger};
use crate::dyld::{ConstantExports, HostConstant};
use crate::libc::posix_io;
use crate::mem::{ConstPtr, ConstVoidPtr, MutVoidPtr};
use crate::objc::{
    autorelease, id, msg, msg_class, nil, objc_classes, release, retain, ClassExports, HostObject,
    NSZonePtr,
};

const MEMORY_KEY: &str = "NSStreamDataWrittenToMemoryStreamKey";
const OFFSET_KEY: &str = "NSStreamFileCurrentOffsetKey";
pub const CONSTANTS: ConstantExports = &[
    ("_NSStreamDataWrittenToMemoryStreamKey", HostConstant::NSString(MEMORY_KEY)),
    ("_NSStreamFileCurrentOffsetKey", HostConstant::NSString(OFFSET_KEY)),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_output_stream_keeps_independent_snapshots_after_close() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let stack = env.mem.alloc(0x10000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let stream: id = msg_class![env; NSOutputStream outputStreamToMemory];
        let key = ns_string::get_static_str(env, MEMORY_KEY);
        let buf = env.mem.alloc_and_write_cstr(b"abc");
        let src: ConstVoidPtr = buf.cast_const().cast();
        let closed: i32 = msg![env; stream write:src maxLength:3u32];
        assert_eq!(closed, -1);
        () = msg![env; stream open];
        let space: bool = msg![env; stream hasSpaceAvailable];
        assert!(space);
        let n: i32 = msg![env; stream write:src maxLength:3u32];
        assert_eq!(n, 3);
        let first: id = msg![env; stream propertyForKey:key];
        let n: i32 = msg![env; stream write:src maxLength:2u32];
        assert_eq!(n, 2);
        () = msg![env; stream close];
        let last: id = msg![env; stream propertyForKey:key];
        let n: i32 = msg![env; stream write:src maxLength:1u32];
        assert_eq!(n, -1);
        assert_eq!(super::super::ns_data::to_rust_slice(env, first), b"abc");
        assert_eq!(super::super::ns_data::to_rust_slice(env, last), b"abcab");
        env.mem.free(buf.cast());
        () = msg![env; pool drain];
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = 0;
        env.mem.free(stack);
    }

    #[test]
    fn memory_input_reads_partial_chunks_and_closes() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let stack = env.mem.alloc(0x1000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x1000;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let buf = env.mem.alloc(4);
        env.mem.bytes_at_mut(buf.cast(), 4).copy_from_slice(b"abcd");
        let src = buf.cast_const();
        let data: id = msg_class![env; NSData dataWithBytes:src length:4u32];
        let stream: id = msg_class![env; NSInputStream inputStreamWithData:data];
        let n: i32 = msg![env; stream read:buf maxLength:3u32];
        assert_eq!(n, -1);
        () = msg![env; stream open];
        let n: i32 = msg![env; stream read:buf maxLength:3u32];
        assert_eq!(n, 3);
        let available: bool = msg![env; stream hasBytesAvailable];
        assert!(available);
        let n: i32 = msg![env; stream read:buf maxLength:4u32];
        assert_eq!(n, 1);
        assert_eq!(env.mem.bytes_at(buf.cast(), 4), b"dbcd");
        let n: i32 = msg![env; stream read:buf maxLength:4u32];
        assert_eq!(n, 0);
        let status: u32 = msg![env; stream streamStatus];
        assert_eq!(status, NSStreamStatusAtEnd);
        () = msg![env; stream close];
        let n: i32 = msg![env; stream read:buf maxLength:4u32];
        assert_eq!(n, -1);
        () = msg![env; pool drain];
        env.mem.free(buf);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = 0;
        env.mem.free(stack);
    }

    #[test]
    fn stream_schedule_state_tracks_schedule_and_remove() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let stream: id = msg_class![env; NSStream alloc];
        () = msg![env; stream scheduleInRunLoop:nil forMode:nil];
        assert!(env.objc.borrow::<NSStreamHostObject>(stream).scheduled);
        () = msg![env; stream removeFromRunLoop:nil forMode:nil];
        assert!(!env.objc.borrow::<NSStreamHostObject>(stream).scheduled);
        release(env, stream);
    }
}
use crate::Environment;

type NSStreamStatus = NSUInteger;
const NSStreamStatusNotOpen: NSStreamStatus = 0;
const NSStreamStatusOpen: NSStreamStatus = 2;
const NSStreamStatusAtEnd: NSStreamStatus = 5;
const NSStreamStatusClosed: NSStreamStatus = 6;
const NSStreamStatusError: NSStreamStatus = 7;

#[derive(Default)]
struct NSStreamHostObject {
    memory_input: id,
    input_position: NSUInteger,
    memory_output: id,
    /// `NSString*` of the file's path.
    path: id,
    /// The flags to `open()` it with.
    open_flags: i32,
    fd: Option<posix_io::FileDescriptor>,
    status: NSStreamStatus,
    scheduled: bool,
}
impl HostObject for NSStreamHostObject {}

fn init_with_path(env: &mut Environment, this: id, path: id, open_flags: i32) -> id {
    retain(env, path);
    let host_object = env.objc.borrow_mut::<NSStreamHostObject>(this);
    host_object.path = path;
    host_object.open_flags = open_flags;
    this
}

fn open_fd(env: &mut Environment, this: id) -> Option<posix_io::FileDescriptor> {
    let host_object = env.objc.borrow::<NSStreamHostObject>(this);
    (host_object.status == NSStreamStatusOpen).then_some(host_object.fd?)
}

fn bytes_left(env: &mut Environment, fd: posix_io::FileDescriptor) -> NSUInteger {
    let pos = posix_io::lseek(env, fd, 0, posix_io::SEEK_CUR);
    let end = posix_io::lseek(env, fd, 0, posix_io::SEEK_END);
    posix_io::lseek(env, fd, pos, posix_io::SEEK_SET);
    (end - pos).clamp(0, NSUInteger::MAX.into()) as NSUInteger
}

pub const CLASSES: ClassExports = objc_classes! {

(env, this, _cmd);

@implementation NSStream: NSObject

+ (id)allocWithZone:(NSZonePtr)_zone {
    let host_object = Box::<NSStreamHostObject>::default();
    env.objc.alloc_object(this, host_object, &mut env.mem)
}

- (())open {
    let &NSStreamHostObject { path, open_flags, status, .. } = env.objc.borrow(this);
    if status != NSStreamStatusNotOpen {
        return;
    }
    let host = env.objc.borrow::<NSStreamHostObject>(this);
    if host.memory_output != nil || host.memory_input != nil {
        env.objc.borrow_mut::<NSStreamHostObject>(this).status = NSStreamStatusOpen;
        return;
    }
    let path_str: ConstPtr<u8> = msg![env; path UTF8String];
    let fd = posix_io::open_direct(env, path_str, open_flags);
    log_dbg!("[(NSStream*){:?} open] {:?} => fd {}", this, ns_string::to_rust_string(env, path), fd);
    let host_object = env.objc.borrow_mut::<NSStreamHostObject>(this);
    if fd == -1 {
        host_object.status = NSStreamStatusError;
    } else {
        host_object.fd = Some(fd);
        host_object.status = NSStreamStatusOpen;
    }
}

- (())close {
    let host_object = env.objc.borrow_mut::<NSStreamHostObject>(this);
    let fd = host_object.fd.take();
    host_object.status = NSStreamStatusClosed;
    if let Some(fd) = fd {
        posix_io::close(env, fd);
    }
}

- (NSStreamStatus)streamStatus {
    env.objc.borrow::<NSStreamHostObject>(this).status
}

- (id)streamError {
    nil
}

- (id)propertyForKey:(id)key {
    if key == nil { return nil; }
    match ns_string::to_rust_string(env, key).as_ref() {
        MEMORY_KEY => {
            let data = env.objc.borrow::<NSStreamHostObject>(this).memory_output;
            if data == nil { return nil; }
            let snapshot: id = msg![env; data copy];
            autorelease(env, snapshot)
        }
        OFFSET_KEY => {
            let Some(fd) = open_fd(env, this) else { return nil; };
            let offset = posix_io::lseek(env, fd, 0, posix_io::SEEK_CUR);
            if offset < 0 { return nil; }
            msg_class![env; NSNumber numberWithLongLong:offset]
        }
        _ => nil,
    }
}

- (())scheduleInRunLoop:(id)_run_loop forMode:(id)_mode {
    // File streams are polled synchronously today, and network stream
    // creation truthfully fails. Remember the scheduling contract without
    // inventing callback delivery.
    env.objc.borrow_mut::<NSStreamHostObject>(this).scheduled = true;
}

- (())removeFromRunLoop:(id)_run_loop forMode:(id)_mode {
    env.objc.borrow_mut::<NSStreamHostObject>(this).scheduled = false;
}

- (())dealloc {
    let host_object = env.objc.borrow_mut::<NSStreamHostObject>(this);
    let (path, fd, data) = (host_object.path, host_object.fd.take(), host_object.memory_output);
    let input = host_object.memory_input;
    release(env, input);
    release(env, data);
    if let Some(fd) = fd {
        posix_io::close(env, fd);
    }
    release(env, path);
    env.objc.dealloc_object(this, &mut env.mem)
}

@end

@implementation NSInputStream: NSStream

+ (id)inputStreamWithData:(id)data {
    let stream: id = msg![env; this alloc];
    let stream: id = msg![env; stream initWithData:data];
    autorelease(env, stream)
}

+ (id)inputStreamWithFileAtPath:(id)path { // NSString*
    let new: id = msg_class![env; NSInputStream alloc];
    let new: id = msg![env; new initWithFileAtPath:path];
    autorelease(env, new)
}

- (id)initWithData:(id)data {
    if data == nil {
        release(env, this);
        return nil;
    }
    let snapshot: id = msg![env; data copy];
    env.objc.borrow_mut::<NSStreamHostObject>(this).memory_input = snapshot;
    this
}

- (id)initWithFileAtPath:(id)path { // NSString*
    init_with_path(env, this, path, posix_io::O_RDONLY)
}

- (NSInteger)read:(MutVoidPtr)buffer maxLength:(NSUInteger)max_length {
    let &NSStreamHostObject { memory_input, input_position, status, .. } = env.objc.borrow(this);
    if memory_input != nil {
        if status == NSStreamStatusAtEnd { return 0; }
        if status != NSStreamStatusOpen { return -1; }
        let length: NSUInteger = msg![env; memory_input length];
        let count = max_length.min(length - input_position).min(i32::MAX as u32);
        if count != 0 {
            if buffer.is_null() { return -1; }
            let bytes: ConstVoidPtr = msg![env; memory_input bytes];
            env.mem.memmove(buffer, bytes + input_position, count);
        }
        let host = env.objc.borrow_mut::<NSStreamHostObject>(this);
        host.input_position += count;
        if host.input_position == length { host.status = NSStreamStatusAtEnd; }
        return count as NSInteger;
    }
    let Some(fd) = open_fd(env, this) else {
        return if env.objc.borrow::<NSStreamHostObject>(this).status == NSStreamStatusAtEnd {
            0
        } else {
            -1
        };
    };
    // Asking for more than is left is normal for a stream, but read() would
    // warn about it.
    let length = max_length.min(bytes_left(env, fd));
    if length == 0 {
        env.objc.borrow_mut::<NSStreamHostObject>(this).status = NSStreamStatusAtEnd;
        return 0;
    }
    posix_io::read(env, fd, buffer, length)
}

- (bool)hasBytesAvailable {
    let &NSStreamHostObject { memory_input, input_position, status, .. } = env.objc.borrow(this);
    if memory_input != nil {
        let length: NSUInteger = msg![env; memory_input length];
        return status == NSStreamStatusOpen && input_position < length;
    }
    open_fd(env, this).is_some_and(|fd| bytes_left(env, fd) > 0)
}

@end

@implementation NSOutputStream: NSStream

+ (id)outputStreamToMemory {
    let stream: id = msg![env; this alloc];
    let stream: id = msg![env; stream initToMemory];
    autorelease(env, stream)
}

+ (id)outputStreamToFileAtPath:(id)path // NSString*
                        append:(bool)append {
    let new: id = msg_class![env; NSOutputStream alloc];
    let new: id = msg![env; new initToFileAtPath:path append:append];
    autorelease(env, new)
}

- (id)initToMemory {
    let data: id = msg_class![env; NSMutableData dataWithCapacity:0u32];
    retain(env, data);
    env.objc.borrow_mut::<NSStreamHostObject>(this).memory_output = data;
    this
}

- (id)initToFileAtPath:(id)path // NSString*
                append:(bool)append {
    let flags = posix_io::O_WRONLY
        | posix_io::O_CREAT
        | if append { posix_io::O_APPEND } else { posix_io::O_TRUNC };
    init_with_path(env, this, path, flags)
}

- (NSInteger)write:(ConstVoidPtr)buffer maxLength:(NSUInteger)max_length {
    let host = env.objc.borrow::<NSStreamHostObject>(this);
    if host.memory_output != nil {
        if host.status != NSStreamStatusOpen || max_length > i32::MAX as u32 { return -1; }
        if max_length == 0 { return 0; }
        if buffer.is_null() { return -1; }
        let data = host.memory_output;
        let bytes = buffer.cast::<u8>();
        () = msg![env; data appendBytes:bytes length:max_length];
        return max_length as NSInteger;
    }
    match open_fd(env, this) {
        Some(fd) => posix_io::write(env, fd, buffer, max_length),
        None => -1,
    }
}

- (bool)hasSpaceAvailable {
    let host = env.objc.borrow::<NSStreamHostObject>(this);
    host.status == NSStreamStatusOpen && (host.memory_output != nil || host.fd.is_some())
}

@end

};
