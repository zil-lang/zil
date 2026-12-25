// Directed dependency graph storage, spec parser, and generic two-stack FIFO Queue<T>.
import std.string;
import std.string_map;

pub enum GraphError {
    ParseError,
    Allocation,
    InvalidNode,
    EmptySpec,
}

fn push_vec_growing<T>(items: Vec<T>~, item: T) -> ()!T {
    let cur = items.len();
    if cur >= items.capacity() {
        var next: i64 = 8;
        if cur >= 8 {
            if cur > 4611686018427387903 { return .err(item); }
            next = cur * 2;
        }
        if !items.reserve(next) { return .err(item); }
    }
    return items.try_push(item);
}

// Generic amortized-O(1) FIFO queue backed by two owning Vecs.
pub struct Queue<T> {
    inbox: Vec<T>,
    outbox: Vec<T>,
}

pub fn queue_new<T>() -> Queue<T> {
    return Queue::<T> {
        inbox: Vec.new(),
        outbox: Vec.new()
    };
}

pub fn queue_is_empty<T>(q: Queue<T>^) -> bool {
    return q.inbox.len() == 0 && q.outbox.len() == 0;
}

pub fn queue_push<T>(q: Queue<T>~, item: T) -> ()!T {
    return push_vec_growing::<T>(q.inbox~, item);
}

pub fn queue_pop<T>(q: Queue<T>~) -> Option<T> {
    if q.outbox.len() == 0 {
        while q.inbox.len() > 0 {
            q.inbox.pop() match {
                Option.None() => { break; },
                Option.Some(moved) => {
                    push_vec_growing::<T>(q.outbox~, moved) match {
                        .ok(_) => {},
                        .err(_) => { return Option::<T>.None(); }
                    }
                }
            };
        }
    }
    return q.outbox.pop();
}

// Edge `dependent -> prerequisite` means `dependent` requires `prerequisite` first.
pub struct DepEdge {
    pub dependent: i64,
    pub prerequisite: i64,
}

pub struct DepGraph {
    names: Vec<string.String>,
    edges: Vec<DepEdge>,
    name_to_id: string_map.StringMap,
}

pub fn bytes_eq(a: [u8]^, b: [u8]^) -> bool {
    if a.len() != b.len() { return false; }
    var i: i64 = 0;
    while i < a.len() {
        if a[i] != b[i] { return false; }
        i += 1;
    }
    return true;
}

pub fn bytes_cmp(a: [u8]^, b: [u8]^) -> i32 {
    var i: i64 = 0;
    while i < a.len() && i < b.len() {
        if a[i] < b[i] { return -1; }
        if a[i] > b[i] { return 1; }
        i += 1;
    }
    if a.len() < b.len() { return -1; }
    if a.len() > b.len() { return 1; }
    return 0;
}

pub fn new_graph() -> DepGraph {
    return DepGraph {
        names: Vec.new(),
        edges: Vec.new(),
        name_to_id: string_map.new()
    };
}

pub fn node_count(g: DepGraph^) -> i64 {
    return g.names.len();
}

pub fn edge_count(g: DepGraph^) -> i64 {
    return g.edges.len();
}

pub fn node_name(g: DepGraph^, id: i64) -> [u8]^ {
    return string.as_bytes(g.names.at(id));
}

pub fn edge_at(g: DepGraph^, index: i64) -> DepEdge {
    return g.edges.at(index).*;
}

pub fn find_node(g: DepGraph^, name: [u8]^) -> Option<i64> {
    string.from_utf8(name, 4096) match {
        .err(_) => { return Option::<i64>.None(); },
        .ok(key) => { return string_map.get(g.name_to_id^, key^); }
    };
}

fn ensure_node(g: DepGraph~, name: [u8]^) -> i64!GraphError {
    if name.len() == 0 { return .err(GraphError.ParseError); }
    var i: i64 = 0;
    while i < name.len() {
        let ch = name[i];
        if ch == 32u8 || ch == 9u8 || ch == 10u8 || ch == 13u8 || ch == 44u8 {
            return .err(GraphError.ParseError);
        }
        i += 1;
    }
    string.from_utf8(name, 4096) match {
        .err(_) => { return .err(GraphError.ParseError); },
        .ok(key) => {
            string_map.get(g.name_to_id^, key^) match {
                Option.Some(existing_id) => { return existing_id; },
                Option.None() => {
                    let next_id = g.names.len();
                    string.clone(key^, 4096) match {
                        .err(_) => { return .err(GraphError.Allocation); },
                        .ok(key_copy) => {
                            string_map.insert(g.name_to_id~, key_copy, next_id) match {
                                .err(_) => { return .err(GraphError.Allocation); },
                                .ok(_) => {}
                            }
                        }
                    };
                    push_vec_growing::<string.String>(g.names~, key) match {
                        .err(_) => { return .err(GraphError.Allocation); },
                        .ok(_) => { return next_id; }
                    }
                }
            }
        }
    };
}

fn has_edge(g: DepGraph^, dependent: i64, prerequisite: i64) -> bool {
    var i: i64 = 0;
    while i < g.edges.len() {
        let e = g.edges.at(i).*;
        if e.dependent == dependent && e.prerequisite == prerequisite {
            return true;
        }
        i += 1;
    }
    return false;
}

fn add_edge(g: DepGraph~, dependent: i64, prerequisite: i64) -> ()!GraphError {
    if has_edge(g, dependent, prerequisite) {
        return ();
    }
    push_vec_growing::<DepEdge>(g.edges~, DepEdge {
        dependent: dependent,
        prerequisite: prerequisite
    }) match {
        .err(_) => { return .err(GraphError.Allocation); },
        .ok(_) => { return (); }
    };
}

fn trim_ascii(s: [u8]^) -> [u8]^ {
    var start: i64 = 0;
    var end = s.len();
    while start < end && (s[start] == 32u8 || s[start] == 9u8 || s[start] == 13u8) {
        start += 1;
    }
    while end > start && (s[end - 1] == 32u8 || s[end - 1] == 9u8 || s[end - 1] == 13u8) {
        end -= 1;
    }
    return s[start..end]^;
}

fn find_arrow(s: [u8]^) -> i64 {
    var i: i64 = 0;
    while i + 1 < s.len() {
        if s[i] == 45u8 && s[i + 1] == 62u8 {
            return i;
        }
        i += 1;
    }
    return -1;
}

fn starts_with_bytes(s: [u8]^, prefix: [u8]^) -> bool {
    if s.len() < prefix.len() { return false; }
    var i: i64 = 0;
    while i < prefix.len() {
        if s[i] != prefix[i] { return false; }
        i += 1;
    }
    return true;
}

// Parses a dependency manifest:
//   # comment
//   node <name>
//   dep <dependent> -> <prerequisite>
pub fn parse_spec(raw: [u8]^) -> DepGraph!GraphError {
    let limit: i64 = 1048576;
    var doc = string.empty();
    string.from_utf8(raw, limit) match {
        .err(_) => { return .err(GraphError.ParseError); },
        .ok(s) => { doc = s; }
    };

    var g = new_graph();
    string.lines(doc^, limit) match {
        .err(_) => { return .err(GraphError.ParseError); },
        .ok(line_store) => {
            var i: i64 = 0;
            while i < line_store.len() {
                let raw_line = string.as_bytes(line_store.at(i));
                let line = trim_ascii(raw_line);
                if line.len() == 0 || line[0] == 35u8 {
                    // Blank or comment line.
                } else if starts_with_bytes(line, "node ") {
                    let rest = trim_ascii(line[5..line.len()]^);
                    let _id = ensure_node(g~, rest)!;
                } else if starts_with_bytes(line, "dep ") {
                    let rest = trim_ascii(line[4..line.len()]^);
                    let arrow = find_arrow(rest);
                    if arrow <= 0 || arrow + 2 >= rest.len() {
                        return .err(GraphError.ParseError);
                    }
                    let left = trim_ascii(rest[0..arrow]^);
                    let right = trim_ascii(rest[arrow + 2..rest.len()]^);
                    let dep_id = ensure_node(g~, left)!;
                    let pre_id = ensure_node(g~, right)!;
                    add_edge(g~, dep_id, pre_id)!;
                } else {
                    return .err(GraphError.ParseError);
                }
                i += 1;
            }
        }
    };

    if node_count(g^) == 0 {
        return .err(GraphError.EmptySpec);
    }
    return g;
}
