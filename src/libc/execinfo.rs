/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! Darwin execinfo.h. Walk the guest's ARM frame chain, never the host stack.
use crate::dyld::{export_c_func, FunctionExports};
use crate::mem::{ConstPtr, MutPtr, Ptr};
use crate::Environment;
use std::ops::RangeInclusive;

fn frames(
    env: &Environment,
    stack: RangeInclusive<u32>,
    mut fp: u32,
    mut lr: u32,
    capacity: usize,
    host: u32,
    exit: u32,
) -> Vec<u32> {
    let mut result = Vec::new();
    for _ in 0..crate::environment::MAX_STACK_TRACE_FRAMES {
        if lr == 0 || lr == exit || result.len() == capacity {
            break;
        }
        if lr != host {
            result.push(lr);
        }
        if result.len() == capacity
            || fp % 4 != 0
            || !stack.contains(&fp)
            || !fp.checked_add(7).is_some_and(|end| stack.contains(&end))
        {
            break;
        }
        let next = env.mem.read(ConstPtr::<u32>::from_bits(fp));
        lr = env.mem.read(ConstPtr::<u32>::from_bits(fp + 4));
        // On a downward-growing stack earlier frames live at higher addresses.
        if next <= fp {
            if next == 0 && lr != 0 && lr != host && lr != exit {
                result.push(lr);
            }
            break;
        }
        fp = next;
    }
    result
}

fn backtrace(env: &mut Environment, out: MutPtr<u32>, count: i32) -> i32 {
    if count <= 0 || out.is_null() {
        return 0;
    }
    let Some(stack) = env.threads[env.current_thread].stack.clone() else {
        return 0;
    };
    let regs = env.cpu.regs();
    let addresses = frames(
        env,
        stack,
        regs[crate::abi::FRAME_POINTER],
        regs[crate::cpu::Cpu::LR],
        count as usize,
        env.dyld.return_to_host_routine().addr_with_thumb_bit(),
        env.dyld.thread_exit_routine().addr_with_thumb_bit(),
    );
    for (i, &addr) in addresses.iter().enumerate() {
        env.mem.write(out + i as u32, addr);
    }
    addresses.len() as i32
}

fn describe(env: &Environment, index: u32, addr: u32) -> String {
    let pc = addr & !1;
    let Some(bin) = env.bins.iter().find(|bin| {
        bin.text_segment_base.is_some_and(|start| start <= pc && pc < bin.last_segment_end)
    }) else {
        return format!("{index:<4}???  0x{addr:08x}");
    };
    let name = bin.name.rsplit('/').next().unwrap_or(&bin.name);
    let mut line = format!("{index:<4}{name:<30} 0x{addr:08x}");
    if let Some((symbol, &base)) = bin.exported_symbols.iter()
        .filter(|(_, &base)| (base & !1) <= pc)
        .max_by_key(|(_, &base)| base & !1)
    {
        let symbol = symbol.strip_prefix('_').unwrap_or(symbol);
        line.push_str(&format!(" {symbol} + {}", pc - (base & !1)));
    }
    line
}

fn backtrace_symbols(
    env: &mut Environment,
    addresses: ConstPtr<u32>,
    count: i32,
) -> MutPtr<MutPtr<u8>> {
    if addresses.is_null() || count <= 0 || count as usize > crate::environment::MAX_STACK_TRACE_FRAMES {
        return Ptr::null();
    }
    // The pointer table and all C strings must be freed with one guest free().
    let mut total = count as u32 * 4;
    let mut lines = Vec::new();
    for index in 0..count as u32 {
        let line = describe(env, index, env.mem.read(addresses + index));
        let Some(size) = u32::try_from(line.len()).ok().and_then(|n| n.checked_add(1))
            .and_then(|n| total.checked_add(n)) else { return Ptr::null() };
        lines.push((total, line));
        total = size;
    }
    let block: MutPtr<u8> = env.mem.alloc(total).cast();
    let table: MutPtr<MutPtr<u8>> = block.cast();
    for (index, (offset, line)) in lines.into_iter().enumerate() {
        let value = block + offset;
        env.mem.write(table + index as u32, value);
        let len = line.len() as u32;
        env.mem.bytes_at_mut(value, len).copy_from_slice(line.as_bytes());
        env.mem.write(value + len, 0u8);
    }
    table
}

pub const FUNCTIONS: FunctionExports = &[
    export_c_func!(backtrace(_, _)),
    export_c_func!(backtrace_symbols(_, _)),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phase26_walk_bounds_skip_bridges_and_preserve_thumb() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let p: MutPtr<u32> = env.mem.alloc(24).cast();
        let a = p.to_bits();
        for (i, v) in [a + 8, 0x10, a + 16, 0x3001, 0, 0x4000].into_iter().enumerate() {
            env.mem.write(p + i as u32, v);
        }
        let walk = |e: &Environment, end, count| frames(e, a..=end, a, 0x2001, count, 0x10, 0x20);
        assert_eq!(walk(&env, a + 23, 12), [0x2001, 0x3001, 0x4000]);
        assert_eq!(walk(&env, a + 23, 1), [0x2001]);
        assert_eq!(walk(&env, a + 6, 12), [0x2001]);
        env.mem.write(p + 2, a);
        assert_eq!(walk(&env, a + 23, 12), [0x2001]);
        assert_eq!(backtrace(&mut env, p, 0), 0);
        env.mem.free(p.cast());
    }

    #[test]
    fn phase26_symbols_are_one_guest_allocation() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let addresses: MutPtr<u32> = env.mem.alloc(8).cast();
        env.mem.write(addresses, 0x3001);
        env.mem.write(addresses + 1, 0x4000);
        let table = backtrace_symbols(&mut env, addresses.cast_const(), 2);
        let first = env.mem.read(table);
        let second = env.mem.read(table + 1);
        assert_eq!(first.to_bits(), table.to_bits() + 8);
        assert!(env.mem.cstr_at_utf8(first).unwrap().ends_with("0x00003001"));
        assert!(env.mem.cstr_at_utf8(second).unwrap().ends_with("0x00004000"));
        assert_eq!(second.to_bits(), first.to_bits() + env.mem.cstr_at(first).len() as u32 + 1);
        env.mem.free(table.cast());
        env.mem.free(addresses.cast());
    }
}
