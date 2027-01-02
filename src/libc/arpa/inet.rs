/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! `arpa/inet.h` (Internet address manipulation routines)

use crate::libc::netdb::socklen_t;
use crate::libc::sys::socket::AF_INET;
use crate::mem::{ConstPtr, ConstVoidPtr, GuestUSize, MutPtr, MutVoidPtr, SafeRead};
use crate::{export_c_func, Environment};

use crate::dyld::{ConstantExports, FunctionExports, HostConstant};
use crate::libc::errno::{set_errno, EAFNOSUPPORT, ENOSPC};
use std::net::Ipv6Addr;

// Darwin sys/socket.h and netinet6/in6.h. These are inline address bytes,
// independent of whether the host transport implements IPv6 sockets.
const AF_INET6: i32 = 30;
fn address_constant(env: &mut Environment, addr: Ipv6Addr) -> ConstVoidPtr {
    let p = env.mem.alloc(16);
    env.mem.bytes_at_mut(p.cast(), 16).copy_from_slice(&addr.octets());
    p.cast_const()
}
pub const CONSTANTS: ConstantExports = &[
    ("_in6addr_any", HostConstant::Custom(|env| address_constant(env, Ipv6Addr::UNSPECIFIED))),
    ("_in6addr_loopback", HostConstant::Custom(|env| address_constant(env, Ipv6Addr::LOCALHOST))),
];
use std::net::{AddrParseError, Ipv4Addr};

#[allow(non_camel_case_types)]
type in_addr_t = u32;

#[derive(Copy, Clone, Debug)]
#[repr(C, packed)]
#[allow(non_camel_case_types)]
struct in_addr {
    s_addr: in_addr_t,
}
unsafe impl SafeRead for in_addr {}

#[derive(Default)]
pub struct State {
    inet_ntoa_buffer: Option<MutPtr<u8>>,
}

fn inet_addr(env: &mut Environment, str: ConstPtr<u8>) -> in_addr_t {
    let inet_addr_str = env.mem.cstr_at_utf8(str).unwrap();
    let Ok(address) = inet_addr_str.parse::<Ipv4Addr>() else {
        log_dbg!("inet_addr: '{}' is not a valid IP address", inet_addr_str);
        return u32::MAX; // INADDR_NONE
    };
    let res = u32::from_le_bytes(address.octets());
    log_dbg!("inet_addr({:?}) => {}", inet_addr_str, res);
    res
}

fn inet_aton(env: &mut Environment, cp: ConstPtr<u8>, pin: MutPtr<in_addr>) -> i32 {
    let str = env.mem.cstr_at_utf8(cp.cast()).unwrap();
    log_dbg!("inet_aton '{}'", str);
    let tmp: Result<Ipv4Addr, AddrParseError> = str.parse();
    let address: Ipv4Addr = match tmp {
        Ok(adr) => adr,
        Err(_err) => {
            log_dbg!("inet_aton: '{}' is not a valid IP address", str);
            return 0;
        }
    };
    let addr = in_addr {
        s_addr: u32::from_le_bytes(address.octets()),
    };
    env.mem.write(pin, addr);
    1
}

fn inet_ntop(
    env: &mut Environment,
    af: i32,
    src: ConstVoidPtr,
    dst: MutPtr<u8>,
    size: socklen_t,
) -> ConstPtr<u8> {
    let binding = match af {
        AF_INET => Ipv4Addr::from(<[u8; 4]>::try_from(env.mem.bytes_at(src.cast(), 4)).unwrap()).to_string(),
        AF_INET6 => Ipv6Addr::from(<[u8; 16]>::try_from(env.mem.bytes_at(src.cast(), 16)).unwrap()).to_string(),
        _ => {
            set_errno(env, EAFNOSUPPORT);
            return ConstPtr::null();
        }
    };
    let addr_bytes = binding.as_bytes();
    let len = addr_bytes.len() as GuestUSize;
    if len >= size {
        set_errno(env, ENOSPC);
        return ConstPtr::null();
    }
    env.mem.bytes_at_mut(dst, len).copy_from_slice(addr_bytes);
    env.mem.write(dst + len, b'\0');
    dst.cast_const()
}

fn inet_ntoa(env: &mut Environment, addr: in_addr_t) -> MutPtr<u8> {
    // struct in_addr contains exactly one 32-bit value and is passed in one
    // register by the 32-bit ARM ABI, so expose that register-sized value here.
    let ipv4_addr = Ipv4Addr::from_bits(u32::from_be(addr));
    let address = ipv4_addr.to_string();
    let address_bytes = address.as_bytes();

    // inet_ntoa returns a pointer to a static buffer that is overwritten by
    // each subsequent call. An IPv4 address needs at most 15 bytes plus NUL.
    let buffer = *env
        .libc_state
        .inet
        .inet_ntoa_buffer
        .get_or_insert_with(|| env.mem.alloc(16).cast());
    let len: GuestUSize = address_bytes.len().try_into().unwrap();
    assert!(len < 16);
    env.mem
        .bytes_at_mut(buffer, len)
        .copy_from_slice(address_bytes);
    env.mem.write(buffer + len, b'\0');
    buffer
}

fn inet_pton(env: &mut Environment, af: i32, src: ConstPtr<u8>, dst: MutVoidPtr) -> i32 {
    if !matches!(af, AF_INET | AF_INET6) {
        set_errno(env, EAFNOSUPPORT);
        return -1;
    }
    let Ok(text) = env.mem.cstr_at_utf8(src) else { return 0 };
    if af == AF_INET6 {
        let Ok(address) = text.parse::<Ipv6Addr>() else { return 0 };
        env.mem.bytes_at_mut(dst.cast(), 16).copy_from_slice(&address.octets());
    } else {
        let Ok(address) = text.parse::<Ipv4Addr>() else { return 0 };
        env.mem.bytes_at_mut(dst.cast(), 4).copy_from_slice(&address.octets());
    }
    1
}

pub const FUNCTIONS: FunctionExports = &[
    export_c_func!(inet_addr(_)),
    export_c_func!(inet_aton(_, _)),
    export_c_func!(inet_ntoa(_)),
    export_c_func!(inet_ntop(_, _, _, _)),
    export_c_func!(inet_pton(_, _, _)),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inet_ntoa_formats_into_a_reused_buffer() {
        let mut env = Environment::new_fake_for_test();

        let first = inet_ntoa(&mut env, u32::from_le_bytes([127, 0, 0, 1]));
        assert_eq!(env.mem.cstr_at_utf8(first.cast_const()), Ok("127.0.0.1"));

        let second = inet_ntoa(&mut env, u32::from_le_bytes([192, 0, 2, 1]));
        assert_eq!(second, first);
        assert_eq!(env.mem.cstr_at_utf8(second.cast_const()), Ok("192.0.2.1"));
    }

    #[test]
    fn phase33_address_conversion_respects_guest_family_and_bounds() {
        let mut env = Environment::new_fake_for_test();
        let dst = env.mem.alloc(46).cast::<u8>();
        let raw = env.mem.alloc(16);
        for (family, text) in [(AF_INET, "192.0.2.1"), (AF_INET6, "::1"), (AF_INET6, "2001:db8::ab")] {
            let name = env.mem.alloc_and_write_cstr(text.as_bytes()).cast_const();
            assert_eq!(inet_pton(&mut env, family, name, raw), 1);
            let len = text.len() as u32;
            env.mem.write(dst, 77u8);
            assert!(inet_ntop(&mut env, family, raw.cast_const(), dst, len).is_null());
            assert_eq!(env.mem.read(dst), 77);
            assert_eq!(inet_ntop(&mut env, family, raw.cast_const(), dst, len + 1), dst.cast_const());
            assert_eq!(env.mem.cstr_at_utf8(dst.cast_const()), Ok(text));
        }
        let addr = address_constant(&mut env, Ipv6Addr::LOCALHOST);
        assert_eq!(env.mem.bytes_at(addr.cast(), 16), &Ipv6Addr::LOCALHOST.octets());
        assert_eq!(inet_pton(&mut env, AF_INET, dst.cast_const(), raw), 0);
        assert_eq!(inet_pton(&mut env, 999, dst.cast_const(), raw), -1);
    }
}
