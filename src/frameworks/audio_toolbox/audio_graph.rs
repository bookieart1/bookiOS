//! Historical AudioToolbox graph support for the output and mixer units
//! rendered by this emulator. All unit handles are owned by the graph.
use super::{audio_components::*, audio_unit::*};
use crate::{
    dyld::FunctionExports,
    export_c_func,
    frameworks::carbon_core::{paramErr, OSStatus},
    mem::{ConstPtr, MutPtr, MutVoidPtr},
    Environment,
};
use std::collections::HashMap;
type Graph = MutVoidPtr;
type Unit = AudioComponentInstance;
type Node = i32;
const NO_NODE: i32 = -10860;
const INVALID_CONNECTION: i32 = -10861;
const INVALID_UNIT: i32 = -10862;
const BUSY: i32 = -10863;
#[derive(Default)]
pub(super) struct State(HashMap<Graph, Plan>);
#[derive(Default)]
struct Plan {
    nodes: Vec<(AudioComponentDescription, Unit)>,
    output: Option<Node>,
    opened: bool,
    initialized: bool,
    connection: Option<Node>,
    dirty: bool,
}
impl Plan {
    fn node(&self, n: Node) -> Option<&(AudioComponentDescription, Unit)> {
        self.nodes.get(n.checked_sub(1)? as usize)
    }
    fn output(&self) -> Option<Unit> {
        Some(self.node(self.output?)?.1).filter(|v| !v.is_null())
    }
}
fn graphs(env: &mut Environment) -> &mut HashMap<Graph, Plan> {
    &mut env.framework_state.audio_toolbox.graphs.0
}
// NodeInfo hands out borrowed units. A separate dispose would leave
// the graph pointing at a freed address that could be reused by a new unit.
pub(super) fn owns(env: &Environment, unit: Unit) -> bool {
    !unit.is_null() && env.framework_state.audio_toolbox.graphs.0.values()
        .any(|plan| plan.nodes.iter().any(|node| node.1 == unit))
}

fn NewAUGraph(env: &mut Environment, out: MutPtr<Graph>) -> OSStatus {
    if out.is_null() {
        return paramErr;
    }
    let g = env.mem.alloc(1);
    graphs(env).insert(g, Plan::default());
    env.mem.write(out, g);
    0
}
fn AUGraphAddNode(
    env: &mut Environment,
    g: Graph,
    desc: ConstPtr<AudioComponentDescription>,
    out: MutPtr<Node>,
) -> OSStatus {
    if desc.is_null() || out.is_null() {
        return paramErr;
    }
    let d = env.mem.read(desc);
    let Some(plan) = graphs(env).get_mut(&g) else {
        return paramErr;
    };
    if plan.opened {
        return BUSY;
    }
    let n = plan.nodes.len() as i32 + 1;
    if d.component_type == crate::frameworks::core_audio_types::fourcc(b"auou") {
        if plan.output.is_some() {
            return INVALID_UNIT;
        }
        plan.output = Some(n);
    }
    plan.nodes.push((d, Unit::null()));
    plan.dirty = true;
    env.mem.write(out, n);
    0
}
fn AUGraphOpen(env: &mut Environment, g: Graph) -> OSStatus {
    let Some(plan) = graphs(env).get(&g) else {
        return paramErr;
    };
    if plan.opened {
        return 0;
    }
    let specs: Vec<_> = plan.nodes.iter().map(|v| v.0).collect();
    let mut components = Vec::new();
    for d in specs {
        let ptr = env.mem.alloc_and_write(d);
        let c = AudioComponentFindNext(env, AudioComponent::null(), ptr.cast_const());
        env.mem.free(ptr.cast());
        if c.is_null() {
            return INVALID_UNIT;
        }
        components.push(c);
    }
    let out = env.mem.alloc_and_write(Unit::null());
    let mut created = Vec::new();
    for c in components {
        let code = AudioComponentInstanceNew(env, c, out);
        if code != 0 {
            for u in created {
                AudioComponentInstanceDispose(env, u);
            }
            env.mem.free(out.cast());
            return code;
        }
        created.push(env.mem.read(out));
    }
    env.mem.free(out.cast());
    let plan = graphs(env).get_mut(&g).unwrap();
    for (node, u) in plan.nodes.iter_mut().zip(created) {
        node.1 = u;
    }
    plan.opened = true;
    apply(env, g)
}
fn AUGraphNodeInfo(
    env: &mut Environment,
    g: Graph,
    n: Node,
    d: MutPtr<AudioComponentDescription>,
    out: MutPtr<Unit>,
) -> OSStatus {
    let Some(plan) = graphs(env).get(&g) else {
        return paramErr;
    };
    let Some(&(spec, u)) = plan.node(n) else {
        return NO_NODE;
    };
    if !d.is_null() {
        env.mem.write(d, spec);
    }
    if !out.is_null() {
        env.mem.write(out, u);
    }
    0
}
fn AUGraphGetNodeCount(env: &mut Environment, g: Graph, out: MutPtr<u32>) -> OSStatus {
    if out.is_null() {
        return paramErr;
    }
    let Some(plan) = graphs(env).get(&g) else {
        return paramErr;
    };
    let count = plan.nodes.len() as u32;
    env.mem.write(out, count);
    0
}
fn AUGraphGetIndNode(env: &mut Environment, g: Graph, index: u32, out: MutPtr<Node>) -> OSStatus {
    if out.is_null() {
        return paramErr;
    }
    let Some(plan) = graphs(env).get(&g) else {
        return paramErr;
    };
    if index as usize >= plan.nodes.len() {
        return NO_NODE;
    }
    env.mem.write(out, index as i32 + 1);
    0
}
fn apply(env: &mut Environment, g: Graph) -> OSStatus {
    let Some(plan) = graphs(env).get(&g) else {
        return paramErr;
    };
    if !plan.opened {
        return 0;
    }
    let Some(sink) = plan.output() else { return 0 };
    let source = plan.connection.and_then(|n| plan.node(n)).map(|v| v.1);
    if rendering(env, sink) {
        return BUSY;
    }
    let units = &mut super::audio_components::State::get(&mut env.framework_state)
        .audio_component_instances;
    if source.is_some_and(|s| !units.contains_key(&s)) {
        return INVALID_UNIT;
    }
    let Some(host) = units.get_mut(&sink) else {
        return INVALID_UNIT;
    };
    host.connected_source = source;
    if source.is_some() {
        host.render_callback = None;
    }
    0
}
fn AUGraphConnectNodeInput(
    env: &mut Environment,
    g: Graph,
    source: Node,
    bus: u32,
    dest: Node,
    input: u32,
) -> OSStatus {
    let Some(plan) = graphs(env).get_mut(&g) else {
        return paramErr;
    };
    if plan.node(source).is_none() || plan.node(dest).is_none() {
        return NO_NODE;
    }
    if source == dest || bus != 0 || input != 0 || plan.output != Some(dest) {
        return INVALID_CONNECTION;
    }
    plan.connection = Some(source);
    plan.dirty = true;
    if plan.initialized {
        return 0;
    }
    apply(env, g)
}
fn AUGraphDisconnectNodeInput(env: &mut Environment, g: Graph, dest: Node, input: u32) -> OSStatus {
    let Some(plan) = graphs(env).get_mut(&g) else {
        return paramErr;
    };
    if plan.node(dest).is_none() {
        return NO_NODE;
    }
    if plan.output != Some(dest) || input != 0 || plan.connection.is_none() {
        return INVALID_CONNECTION;
    }
    plan.connection = None;
    plan.dirty = true;
    if plan.initialized {
        return 0;
    }
    apply(env, g)
}
fn AUGraphSetNodeInputCallback(
    env: &mut Environment,
    g: Graph,
    n: Node,
    bus: u32,
    callback: ConstPtr<AURenderCallbackStruct>,
) -> OSStatus {
    let Some(plan) = graphs(env).get(&g) else {
        return paramErr;
    };
    let Some(&(_, u)) = plan.node(n) else {
        return NO_NODE;
    };
    if u.is_null() {
        return INVALID_UNIT;
    }
    if plan.output == Some(n) && plan.connection.is_some() {
        return INVALID_CONNECTION;
    }
    if rendering(env, u) {
        return BUSY;
    }
    let status = AudioUnitSetProperty(env, u, 23, 1, bus, callback.cast(), 8);
    if status == 0 {
        graphs(env).get_mut(&g).unwrap().dirty = true;
    }
    status
}
fn AUGraphUpdate(env: &mut Environment, g: Graph, out: MutPtr<u8>) -> OSStatus {
    let status = apply(env, g);
    if status != 0 {
        return status;
    }
    let p = graphs(env).get_mut(&g).unwrap();
    let changed = std::mem::take(&mut p.dirty);
    if !out.is_null() {
        env.mem.write(out, changed as u8);
    }
    0
}
fn AUGraphInitialize(env: &mut Environment, g: Graph) -> OSStatus {
    let Some(plan) = graphs(env).get(&g) else {
        return paramErr;
    };
    if plan.initialized {
        return 0;
    }
    let Some(u) = plan.output() else {
        return INVALID_UNIT;
    };
    let status = apply(env, g);
    if status != 0 {
        return status;
    }
    let status = AudioUnitInitialize(env, u);
    if status == 0 {
        let p = graphs(env).get_mut(&g).unwrap();
        p.initialized = true;
        p.dirty = false;
    }
    status
}
fn AUGraphIsInitialized(env: &mut Environment, g: Graph, out: MutPtr<u8>) -> OSStatus {
    if out.is_null() {
        return paramErr;
    }
    let Some(plan) = graphs(env).get(&g) else {
        return paramErr;
    };
    let v = plan.initialized;
    env.mem.write(out, v as u8);
    0
}
fn AUGraphIsRunning(env: &mut Environment, g: Graph, out: MutPtr<u8>) -> OSStatus {
    if out.is_null() {
        return paramErr;
    }
    let Some(plan) = graphs(env).get(&g) else {
        return paramErr;
    };
    let u = plan.output();
    let running = u
        .and_then(|v| {
            super::audio_components::State::get(&mut env.framework_state)
                .audio_component_instances
                .get(&v)
        })
        .is_some_and(|h| h.started);
    env.mem.write(out, running as u8);
    0
}
fn AUGraphStart(env: &mut Environment, g: Graph) -> OSStatus {
    let Some(plan) = graphs(env).get(&g) else {
        return paramErr;
    };
    if !plan.initialized {
        return INVALID_UNIT;
    }
    let Some(u) = plan.output() else {
        return INVALID_UNIT;
    };
    AudioOutputUnitStart(env, u)
}
fn AUGraphStop(env: &mut Environment, g: Graph) -> OSStatus {
    let Some(plan) = graphs(env).get(&g) else {
        return paramErr;
    };
    let Some(u) = plan.output() else { return 0 };
    AudioOutputUnitStop(env, u)
}
fn AUGraphUninitialize(env: &mut Environment, g: Graph) -> OSStatus {
    let Some(plan) = graphs(env).get(&g) else {
        return paramErr;
    };
    if !plan.initialized {
        return 0;
    }
    let Some(u) = plan.output() else {
        return INVALID_UNIT;
    };
    let status = AudioUnitUninitialize(env, u);
    if status == 0 {
        graphs(env).get_mut(&g).unwrap().initialized = false;
    }
    status
}
fn AUGraphClose(env: &mut Environment, g: Graph) -> OSStatus {
    let Some(plan) = graphs(env).get(&g) else {
        return paramErr;
    };
    if !plan.opened {
        return 0;
    }
    let units: Vec<_> = plan.nodes.iter().map(|v| v.1).collect();
    if units.iter().any(|&u| rendering(env, u)) {
        return BUSY;
    }
    let status = AUGraphUninitialize(env, g);
    if status != 0 {
        return status;
    }
    for u in units {
        let status = dispose_owned_unit(env, u);
        if status != 0 {
            return status;
        }
    }
    let p = graphs(env).get_mut(&g).unwrap();
    for v in &mut p.nodes {
        v.1 = Unit::null();
    }
    p.opened = false;
    0
}
fn DisposeAUGraph(env: &mut Environment, g: Graph) -> OSStatus {
    let status = AUGraphClose(env, g);
    if status != 0 {
        return status;
    }
    graphs(env).remove(&g);
    env.mem.free(g);
    0
}
// CAShow is diagnostic. Only inspect recognized handles, never treat an
// arbitrary guest address as a host object.
fn CAShow(env: &mut Environment, object: MutVoidPtr) {
    if let Some(plan) = graphs(env).get(&object) {
        echo!("AUGraph {object:?} open={} initialized={} output={:?} source={:?}",
            plan.opened, plan.initialized, plan.output, plan.connection);
        for (index, (desc, unit)) in plan.nodes.iter().enumerate() {
            let kind = desc.component_type;
            let subtype = desc.component_sub_type;
            echo!("node {} type={kind:#x} subtype={subtype:#x} unit={unit:?}", index + 1);
        }
    } else {
        let units = &super::audio_components::State::get(&mut env.framework_state).audio_component_instances;
        if let Some(u) = units.get(&object.cast()) {
            echo!("AudioUnit {object:?} {:?} started={} buses={}", u.kind, u.started, u.input_element_count);
        } else {
            echo!("CAShow unknown object {object:?}");
        }
    }
}

pub const FUNCTIONS: FunctionExports = &[
    export_c_func!(CAShow(_)),
    export_c_func!(NewAUGraph(_)),
    export_c_func!(AUGraphAddNode(_, _, _)),
    export_c_func!(AUGraphOpen(_)),
    export_c_func!(AUGraphNodeInfo(_, _, _, _)),
    export_c_func!(AUGraphGetNodeCount(_, _)),
    export_c_func!(AUGraphGetIndNode(_, _, _)),
    export_c_func!(AUGraphConnectNodeInput(_, _, _, _, _)),
    export_c_func!(AUGraphDisconnectNodeInput(_, _, _)),
    export_c_func!(AUGraphSetNodeInputCallback(_, _, _, _)),
    export_c_func!(AUGraphUpdate(_, _)),
    export_c_func!(AUGraphInitialize(_)),
    export_c_func!(AUGraphIsInitialized(_, _)),
    export_c_func!(AUGraphIsRunning(_, _)),
    export_c_func!(AUGraphStart(_)),
    export_c_func!(AUGraphStop(_)),
    export_c_func!(AUGraphUninitialize(_)),
    export_c_func!(AUGraphClose(_)),
    export_c_func!(DisposeAUGraph(_)),
];
#[test]
fn phase33_graph_connections() {
    use crate::frameworks::core_audio_types::fourcc;
    let env = &mut Environment::new_fake_for_test_with_thread();
    env.bundle.set_fake_identity_for_test();
    let handle = env.mem.alloc_and_write(Graph::null());
    assert_eq!(NewAUGraph(env, handle), 0);
    let g = env.mem.read(handle);
    let n = env.mem.alloc_and_write(0i32);
    for (t, s) in [(b"auou", b"rioc"), (b"aumx", b"3dem")] {
        let d = env.mem.alloc_and_write(AudioComponentDescription {
            component_type: fourcc(t),
            component_sub_type: fourcc(s),
            component_manufacturer: fourcc(b"appl"),
            component_flags: 0,
            component_flags_mask: 0,
        });
        assert_eq!(AUGraphAddNode(env, g, d.cast_const(), n), 0);
    }
    assert_eq!(AUGraphStart(env, g), INVALID_UNIT);
    assert_eq!(
        AUGraphConnectNodeInput(env, g, 1, 0, 1, 0),
        INVALID_CONNECTION
    );
    assert_eq!(AUGraphConnectNodeInput(env, g, 3, 0, 1, 0), NO_NODE);
    assert_eq!(AUGraphConnectNodeInput(env, g, 2, 0, 1, 0), 0);
    for _ in 0..2 {
        assert_eq!(AUGraphOpen(env, g), 0);
        let out = env.mem.alloc_and_write(Unit::null());
        assert_eq!(AUGraphNodeInfo(env, g, 1, MutPtr::null(), out), 0);
        let sink = env.mem.read(out);
        assert_eq!(AUGraphNodeInfo(env, g, 2, MutPtr::null(), out), 0);
        let source = env.mem.read(out);
        assert_ne!(source, sink);
        assert_eq!(AudioComponentInstanceDispose(env, source), BUSY);
        assert_eq!(AudioComponentInstanceDispose(env, sink), BUSY);
        assert_eq!(
            super::audio_components::State::get(&mut env.framework_state).audio_component_instances
                [&sink]
                .connected_source,
            Some(source)
        );
        assert_eq!(AUGraphInitialize(env, g), 0);
        let flag = env.mem.alloc_and_write(0u8);
        assert_eq!(AUGraphIsInitialized(env, g, flag), 0);
        assert_eq!(env.mem.read(flag), 1);
        assert_eq!(AUGraphIsRunning(env, g, flag), 0);
        assert_eq!(env.mem.read(flag), 0);
        assert_eq!(AUGraphClose(env, g), 0);
        assert!(
            super::audio_components::State::get(&mut env.framework_state)
                .audio_component_instances
                .is_empty()
        );
    }
    assert_eq!(DisposeAUGraph(env, g), 0);
    assert_eq!(DisposeAUGraph(env, g), paramErr);
}
