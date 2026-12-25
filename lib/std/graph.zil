// A checked, graph-relative ticket table. Keys are values, not references.
// A key from another Graph has no provenance brand and is interpreted in the
// receiving Graph's namespace. Do not use keys as cross-Graph borrowed handles.
// Ticket metadata is fixed at construction. Freed metadata slots are reused
// with monotonically increasing tickets; exhaustion returns Capacity and never
// wraps. Old ticket values never revive in the same Graph.
// collect scans/transfers all nodes and can allocate one scratch Vec.
// Vec elements may move during growth/collect; no node address is stable.

pub enum Error { Capacity, Allocation, Invalid, }
pub enum AddFailure { Capacity, Allocation, }
pub struct AddError { payload: Vec<u8>, pub reason: AddFailure, }
pub struct NodeKey { pub ticket: i64, }
pub struct NodeSnapshot { pub key: NodeKey, pub value: i64, }
pub struct EdgeSnapshot { pub from: NodeKey, pub to: NodeKey, }

struct Node { ticket: i64, value: i64, alive: bool, payload: Vec<u8>, }
struct Edge { from: i64, to: i64, }
pub struct Graph { nodes: Vec<Node>, edges: Vec<Edge>, locations: Vec<i64>, next_ticket: i64, issued: i64, }

fn vec_remove_at<T>(items: Vec<T>~, index: i64) -> T!() {
    let length = items.len();
    if index < 0 || index >= length { return .err(()); }
    var suffix: Vec<T> = Vec.new();
    if !suffix.reserve(length - index - 1) { return .err(()); }
    while items.len() > index + 1 {
        items.pop() match {
            Option.None() => { return .err(()); },
            Option.Some(value) => { suffix.push(value) }
        };
    }
    items.pop() match {
        Option.None() => { return .err(()); },
        Option.Some(removed) => {
            while suffix.len() > 0 {
                suffix.pop() match {
                    Option.None() => { return .err(()); },
                    Option.Some(value) => { items.push(value) }
                };
            }
            return removed;
        }
    };
}

pub fn with_capacity(node_capacity: i64, edge_capacity: i64, ticket_capacity: i64) -> Graph!Error {
    if node_capacity < 0 || edge_capacity < 0 || ticket_capacity < 0 { return .err(Error.Capacity); }
    var nodes: Vec<Node> = Vec.new();
    var edges: Vec<Edge> = Vec.new();
    var locations: Vec<i64> = Vec.new();
    if !nodes.reserve(node_capacity) { return .err(Error.Allocation); }
    if !edges.reserve(edge_capacity) { return .err(Error.Allocation); }
    if !locations.reserve(ticket_capacity) { return .err(Error.Allocation); }
    var at: i64 = 0;
    while at < ticket_capacity {
        locations.try_push(-1) match { .err(_) => { return .err(Error.Invalid); }, .ok(_) => {} };
        at += 1;
    }
    return Graph { nodes: nodes, edges: edges, locations: locations, next_ticket: 0, issued: 0 };
}

fn slot(graph: Graph^, key: NodeKey) -> i64 {
    if key.ticket < 0 || graph.locations.len() == 0 { return -1; }
    let position = graph.locations.at(key.ticket % graph.locations.len()).*;
    if position < 0 || position >= graph.nodes.len() { return -1; }
    let node = graph.nodes.at(position);
    if !node.alive || node.ticket != key.ticket { return -1; }
    return position;
}

pub fn contains(graph: Graph^, key: NodeKey) -> bool { return slot(graph, key) >= 0; }

pub fn get(graph: Graph^, key: NodeKey) -> Option<NodeSnapshot> {
    let position = slot(graph, key);
    if position < 0 { return Option.None; }
    let node = graph.nodes.at(position);
    return Option.Some(NodeSnapshot { key: key, value: node.value });
}

pub fn physical_slot(graph: Graph^, key: NodeKey) -> Option<i64> {
    let position = slot(graph, key);
    if position < 0 { return Option.None; }
    return Option.Some(position);
}

pub fn node_count(graph: Graph^) -> i64 {
    var count: i64 = 0;
    var at: i64 = 0;
    while at < graph.nodes.len() {
        if graph.nodes.at(at).alive { count += 1; }
        at += 1;
    }
    return count;
}

pub fn issued_count(graph: Graph^) -> i64 { return graph.issued; }
// Bounded metadata count, independent of the number of past insertions.
pub fn ticket_slots(graph: Graph^) -> i64 { return graph.locations.len(); }

pub fn add_with_payload(graph: Graph~, value: i64, payload: Vec<u8>) -> NodeKey!AddError {
    let count = graph.locations.len();
    if graph.nodes.len() >= graph.nodes.capacity() || count == 0 || graph.issued == 9223372036854775807 {
        return .err(AddError { payload: payload, reason: AddFailure.Capacity });
    }
    var ticket = graph.next_ticket;
    var seen: i64 = 0;
    while seen < count {
        if ticket == 9223372036854775807 { return .err(AddError { payload: payload, reason: AddFailure.Capacity }); }
        if graph.locations.at(ticket % count).* < 0 { break; }
        ticket += 1;
        seen += 1;
    }
    if seen == count { return .err(AddError { payload: payload, reason: AddFailure.Capacity }); }
    let position = graph.nodes.len();
    let node = Node { ticket: ticket, value: value, alive: true, payload: payload };
    graph.nodes.try_push(node) match {
        .err(original) => {
            return .err(AddError { payload: original.payload, reason: AddFailure.Allocation });
        },
        .ok(_) => {}
    };
    set_location(graph, ticket, position);
    graph.next_ticket = ticket + 1;
    graph.issued += 1;
    return NodeKey { ticket: ticket };
}

pub fn add(graph: Graph~, value: i64) -> NodeKey!Error {
    let payload: Vec<u8> = Vec.new();
    add_with_payload(graph, value, payload) match {
        .err(failed) => {
            failed.reason match {
                AddFailure.Capacity() => { return .err(Error.Capacity); },
                AddFailure.Allocation() => { return .err(Error.Allocation); }
            }
        },
        .ok(key) => { return key; }
    };
}

pub fn recover_payload(failed: AddError) -> Vec<u8> {
    return failed.payload;
}

pub fn payload_len(graph: Graph^, key: NodeKey) -> Option<i64> {
    let position = slot(graph, key);
    if position < 0 { return Option.None; }
    let node = graph.nodes.at(position);
    return Option::<i64>.Some(node.payload.len());
}

pub fn payload_byte(graph: Graph^, key: NodeKey, index: i64) -> Option<u8> {
    let position = slot(graph, key);
    if position < 0 { return Option.None; }
    let node = graph.nodes.at(position);
    let view = node.payload.as_slice();
    if index < 0 || index >= view.len() { return Option.None; }
    let value = view[index];
    return Option::<u8>.Some(value);
}

pub fn remove(graph: Graph~, key: NodeKey) -> bool {
    let position = slot(graph, key);
    if position < 0 { return false; }
    let loc_len = graph.locations.len();
    let place = graph.locations.at_mut(key.ticket % loc_len);
    place.* = -1;
    let node = graph.nodes.at_mut(position);
    node.alive = false;
    return true;
}

// Explicit O(nodes) compaction. No address into a Vec may remain live here.
pub fn collect(graph: Graph~) -> i64!Error {
    let length = graph.nodes.len();
    var scratch: Vec<Node> = Vec.new();
    if !scratch.reserve(length) { return .err(Error.Allocation); }
    var removed: i64 = 0;
    while graph.nodes.len() > 0 {
        graph.nodes.pop() match {
            Option.None() => { return .err(Error.Invalid); },
            Option.Some(node) => {
                if node.alive {
                    scratch.try_push(node) match {
                        .err(_) => { return .err(Error.Invalid); },
                        .ok(_) => {}
                    };
                } else { removed += 1; }
            }
        };
    }
    while scratch.len() > 0 {
        scratch.pop() match {
            Option.None() => { return .err(Error.Invalid); },
            Option.Some(node) => {
                graph.nodes.try_push(node) match {
                    .err(_) => { return .err(Error.Invalid); },
                    .ok(_) => {}
                }
            }
        };
    }
    var position: i64 = 0;
    while position < graph.nodes.len() {
        let ticket = ticket_at(graph, position);
        set_location(graph, ticket, position);
        position += 1;
    }
    // Remove invalid edges with no new allocation. Edge indices are snapshots;
    // a live last edge may move into the removed edge's old position.
    var edge_at: i64 = 0;
    while edge_at < graph.edges.len() {
        let raw = graph.edges.at(edge_at).*;
        let from = NodeKey { ticket: raw.from };
        let to = NodeKey { ticket: raw.to };
        if contains(graph, from) && contains(graph, to) { edge_at += 1; }
        else {
            graph.edges.pop() match {
                Option.None() => { return .err(Error.Invalid); },
                Option.Some(last) => { if edge_at < graph.edges.len() { let place = graph.edges.at_mut(edge_at); place.* = last; } }
            };
        }
    }
    return removed;
}

fn ticket_at(graph: Graph^, position: i64) -> i64 { return graph.nodes.at(position).ticket; }

fn set_location(graph: Graph~, ticket: i64, position: i64) {
    let loc_len = graph.locations.len();
    let place = graph.locations.at_mut(ticket % loc_len);
    place.* = position;
}

pub fn link(graph: Graph~, from: NodeKey, to: NodeKey) -> i64!Error {
    if !contains(graph, from) || !contains(graph, to) { return .err(Error.Invalid); }
    if graph.edges.len() >= graph.edges.capacity() { return .err(Error.Capacity); }
    let index = graph.edges.len();
    graph.edges.try_push(Edge { from: from.ticket, to: to.ticket }) match {
        .err(_) => { return .err(Error.Allocation); },
        .ok(_) => {}
    };
    return index;
}

pub fn edge(graph: Graph^, index: i64) -> Option<EdgeSnapshot> {
    if index < 0 || index >= graph.edges.len() { return Option.None; }
    let raw = graph.edges.at(index).*;
    let from = NodeKey { ticket: raw.from };
    let to = NodeKey { ticket: raw.to };
    if !contains(graph, from) || !contains(graph, to) { return Option.None; }
    return Option.Some(EdgeSnapshot { from: from, to: to });
}

pub fn edge_count(graph: Graph^) -> i64 {
    var count: i64 = 0;
    var at: i64 = 0;
    while at < graph.edges.len() {
        edge(graph, at) match {
            Option.None() => {},
            Option.Some(_) => { count += 1; }
        };
        at += 1;
    }
    return count;
}

// Transfer the actual owned payload. Suffix preparation can fail before any
// mutation; success invalidates the key and updates all moved physical slots.
pub fn take_payload(graph: Graph~, key: NodeKey) -> Vec<u8>!Error {
    let position = slot(graph, key);
    if position < 0 { return .err(Error.Invalid); }
    vec_remove_at::<Node>(graph.nodes~, position) match {
        .err(_) => { return .err(Error.Allocation); },
        .ok(node) => {
            set_location(graph, key.ticket, -1);
            var at: i64 = position;
            while at < graph.nodes.len() {
                if graph.nodes.at(at).alive {
                    let ticket = ticket_at(graph, at);
                    set_location(graph, ticket, at);
                }
                at += 1;
            }
            return node.payload;
        }
    };
}

// Drop all remaining physical nodes and edges without allocating. Metadata,
// backing capacities and the monotonic ticket counter survive for reuse.
pub fn clear(graph: Graph~) -> i64 {
    let count = node_count(graph);
    graph.nodes.clear();
    graph.edges.clear();
    var at: i64 = 0;
    while at < graph.locations.len() { let place = graph.locations.at_mut(at); place.* = -1; at += 1; }
    return count;
}
