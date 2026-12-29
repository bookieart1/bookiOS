/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! NSCache with retained keys and deterministic oldest-entry eviction.
//! No memory-pressure notifications or discardable-content callbacks yet.
use super::NSUInteger;
use crate::objc::NSZonePtr;
use crate::objc::{id, msg, nil, objc_classes, release, retain, ClassExports, HostObject};
use crate::Environment;
use std::collections::VecDeque;

#[derive(Default)]
struct Cache {
    entries: VecDeque<(id, id, NSUInteger)>,
    cost: u64,
    cost_limit: NSUInteger,
    count_limit: NSUInteger,
}
impl HostObject for Cache {}

fn find(env: &mut Environment, cache: id, key: id) -> Option<usize> {
    let mut i = 0;
    while let Some(&(candidate, _, _)) = env.objc.borrow::<Cache>(cache).entries.get(i) {
        if candidate == key || msg![env; candidate isEqual:key] {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn remove(env: &mut Environment, cache: id, index: usize) {
    let state = env.objc.borrow_mut::<Cache>(cache);
    let Some((key, value, cost)) = state.entries.remove(index) else { return };
    state.cost -= u64::from(cost);
    release(env, key);
    release(env, value);
}

fn trim(env: &mut Environment, cache: id) {
    loop {
        let c = env.objc.borrow::<Cache>(cache);
        if (c.count_limit == 0 || c.entries.len() <= c.count_limit as usize)
            && (c.cost_limit == 0 || c.cost <= u64::from(c.cost_limit)) { break; }
        remove(env, cache, 0);
    }
}

pub const CLASSES: ClassExports = objc_classes! {
(env, this, _cmd);

@implementation NSCache: NSObject
+ (id)allocWithZone:(NSZonePtr)_zone {
    env.objc.alloc_object(this, Box::new(Cache::default()), &mut env.mem)
}
- (id)objectForKey:(id)key {
    let Some(i) = find(env, this, key) else { return nil };
    env.objc.borrow::<Cache>(this).entries[i].1
}
- (())setObject:(id)value forKey:(id)key {
    () = msg![env; this setObject:value forKey:key cost:0u32];
}
- (())setObject:(id)value forKey:(id)key cost:(NSUInteger)cost {
    assert!(key != nil && value != nil);
    retain(env, key);
    retain(env, value);
    if let Some(i) = find(env, this, key) { remove(env, this, i); }
    let c = env.objc.borrow_mut::<Cache>(this);
    c.cost += u64::from(cost);
    c.entries.push_back((key, value, cost));
    trim(env, this);
}
- (())removeObjectForKey:(id)key {
    if let Some(i) = find(env, this, key) { remove(env, this, i); }
}
- (())removeAllObjects {
    let c = env.objc.borrow_mut::<Cache>(this);
    c.cost = 0;
    for (key, value, _) in std::mem::take(&mut c.entries) {
        release(env, key);
        release(env, value);
    }
}
- (NSUInteger)countLimit { env.objc.borrow::<Cache>(this).count_limit }
- (NSUInteger)totalCostLimit { env.objc.borrow::<Cache>(this).cost_limit }
- (())setCountLimit:(NSUInteger)limit {
    env.objc.borrow_mut::<Cache>(this).count_limit = limit;
    trim(env, this);
}
- (())setTotalCostLimit:(NSUInteger)limit {
    env.objc.borrow_mut::<Cache>(this).cost_limit = limit;
    trim(env, this);
}
- (())dealloc {
    () = msg![env; this removeAllObjects];
    env.objc.dealloc_object(this, &mut env.mem)
}
@end
};

#[test]
fn phase28_cache_owns_keys_and_values_until_replacement_or_eviction() {
    use crate::objc::msg_class;
    let env = &mut Environment::new_fake_for_test_with_thread();
    let stack = env.mem.alloc(0x1000);
    env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x1000;
    let cache: id = msg_class![env; NSCache new];
    let a: id = msg_class![env; NSObject new];
    let b: id = msg_class![env; NSObject new];
    let v: id = msg_class![env; NSObject new];
    () = msg![env; cache setObject:v forKey:a];
    () = msg![env; cache setObject:v forKey:a cost:2u32];
    release(env, v);
    let found: id = msg![env; cache objectForKey:a];
    assert_eq!(found, v);
    () = msg![env; cache setObject:b forKey:b cost:2u32];
    () = msg![env; cache setTotalCostLimit:3u32];
    let gone: id = msg![env; cache objectForKey:a];
    assert_eq!(gone, nil);
    () = msg![env; cache setCountLimit:1u32];
    () = msg![env; cache setObject:a forKey:a];
    let gone: id = msg![env; cache objectForKey:b];
    assert_eq!(gone, nil);
    () = msg![env; cache removeObjectForKey:a];
    assert!(env.objc.borrow::<Cache>(cache).entries.is_empty());
    release(env, a);
    release(env, b);
    release(env, cache);
    env.mem.free(stack);
}
