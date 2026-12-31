// ZUI K1 Bounded-Memory Dynamic Form-B Prototype (verified on official ZIL 0.10.0)
// Independently answers all three review questions from zui-review/README.md:
// 1. Delayed Form-B rebuild AFTER constructor returns (when branch + virtual list),
//    with cross-function generic callback registration into Pool<Box<dyn ..., Ctx<@s>>>.
// 2. Strict 3-tier ownership + O(live) bounded memory after warmup:
//    - App-level: UiCore@s + Model@s + Metrics@s
//    - Revocable instance level: Pool<ActionEntry<@s>> (immediate Drop!) + Pool<ScopeRec>
//      + freelist-reused node/action index slots -> ZERO append-only history tables!
//    - Verified across 1,000 toggles + 200 candidate rollbacks + 1,000 scrolls (5,000 row evictions):
//      post-warmup vec lengths, Pool.len(), live_guards, and live_listeners remain strictly CONSTANT!
// 3. Cross-root attach rejection (same lexical domain @outer), duplicate-child rejection,
//    stale old-frame HitTarget revocation, and late async completion discarded after branch unmount.

struct Metrics {
    live_guards: i64,
    total_drops: i64,
    live_listeners: i64,
    cb_fires: i64,
    branch_builds: i64,
    row_builds: i64,
    row_updates: i64,
    rollbacks: i64,
    late_async_dropped: i64,
    async_applied: i64,
}

struct ResGuard<@s> { m: Metrics@s }
impl<@s> Drop for ResGuard<@s> {
    fn drop(self~) {
        self.m.*.live_guards -= 1;
        self.m.*.total_drops += 1;
    }
}

struct Model {
    open: bool,
    selected_id: i64,
    scroll_top: i64,
    data_rev: i64,
    inject_fail: bool,
    focus_node: i64,
    async_value: i64,
}

enum AttachErr { None, CrossRoot, DuplicateChild, AllocFailed, InjectedFail }
enum DispatchRes { Fired, Revoked }

struct Node {
    alive: bool,
    root_id: i64,
    owner_scope: i64,
    parent_slot: i64, // -1 = unattached
    gen: i64,
    kind: i64,
    label_rev: i64,
    action_slot: i64, // -1 = none
    action_gen: i64,
    children_count: i64,
}

struct El {
    root_id: i64,
    slot: i64, // -1 = none
    gen: i64,
}

fn none_el(root_id: i64) -> El {
    return El { root_id: root_id, slot: -1, gen: 0 };
}

struct HitTarget {
    root_id: i64,
    node_slot: i64,
    node_gen: i64,
    action_slot: i64,
    action_gen: i64,
}

fn empty_hit(root_id: i64) -> HitTarget {
    return HitTarget { root_id: root_id, node_slot: -1, node_gen: 0, action_slot: -1, action_gen: 0 };
}

struct AsyncTicket {
    scope_id: i64,
    req_gen: i64,
}

// Each revocable UI owner scope tracks ONLY the slots it owns; dropped as a whole on revoke!
struct ScopeRec {
    scope_id: i64,
    alive: bool,
    node_slots: Vec<i64>,
    action_slots: Vec<i64>,
    listeners: i64,
    active_req_gen: i64,
}

// App-level mutable core for ONE UI root (bounded freelist-recycled tables!)
struct UiCore<@s> {
    root_id: i64,
    metrics: Metrics@s,
    model: Model@s,
    next_gen: i64,
    next_scope_id: i64,
    cur_scope_slot: i64,
    build_err: AttachErr,
    // Phase-1 queued commands drained in Phase-2 commit()
    pending_toggle_open: bool,
    pending_select_row: i64,
    // Freelist-backed Node table (O(live) bounded!)
    nodes: Vec<Node>,
    free_nodes: Vec<i64>,
    live_nodes: i64,
    // Freelist-backed Scope table (O(live) bounded; Vecs cleared & slot recycled on revoke!)
    scopes: Vec<ScopeRec>,
    free_scopes: Vec<i64>,
    live_scopes: i64,
    // Root + dynamic `when` slot state
    root_scope_slot: i64,
    when_active_scope_slot: i64,
    when_mounted: bool,
    when_branch_btn_hit: HitTarget,
    when_last_async: AsyncTicket,
    // Fixed-window virtual list (5 slots over 10,000 logical rows)
    list_row_keys: Vec<i64>,
    list_row_revs: Vec<i64>,
    list_row_scope_slots: Vec<i64>,
    list_row_hits: Vec<HitTarget>,
}

struct Ctx<@s> {
    _m: Metrics@s,
    _d: Model@s,
    _c: UiCore<@s>@s,
}

trait ActionCb { fn call(self^); }
struct FnAction<F: Fn^() -> ()> { f: F }
impl<F: Fn^() -> ()> ActionCb for FnAction<F> { fn call(self^) { (self.f)(); } }

trait BranchBuilder { fn build(self^) -> El; }
struct FnBranch<F: Fn^() -> El> { f: F }
impl<F: Fn^() -> El> BranchBuilder for FnBranch<F> { fn build(self^) -> El { (self.f)() } }

trait RowBuilder { fn build_row(self^, row_key: i64, content_rev: i64) -> El; }
struct FnRow<F: Fn^(i64, i64) -> El> { f: F }
impl<F: Fn^(i64, i64) -> El> RowBuilder for FnRow<F> {
    fn build_row(self^, row_key: i64, content_rev: i64) -> El { (self.f)(row_key, content_rev) }
}

struct ActionEntry<@s> {
    gen: i64,
    cb: Box<dyn ActionCb, Ctx<@s>>,
}

struct UiHost<@s> {
    core: UiCore<@s>@s,
    // Pool holds actual Box<dyn ActionCb> payloads -> immediate Drop on remove!
    actions: Pool<ActionEntry<@s>>,
    // Freelist-backed key indirection table -> O(live) bounded length!
    action_keys: Vec<Option<Key<@self.actions>>>,
    free_action_slots: Vec<i64>,
    // Delayed builders owned in Pools -> immediately dropped on shutdown!
    branches: Pool<Box<dyn BranchBuilder, Ctx<@s>>>,
    when_builder_key: Option<Key<@self.branches>>,
    row_builders: Pool<Box<dyn RowBuilder, Ctx<@s>>>,
    list_builder_key: Option<Key<@self.row_builders>>,
}

impl<@s> UiCore<@s> {
    fn has_err(self: UiCore<@s>@s) -> bool {
        self.*.build_err match { AttachErr.None => false, _ => true }
    }

    fn alloc_scope(self: UiCore<@s>@s) -> i64 {
        self.*.next_scope_id += 1;
        let sid = self.*.next_scope_id;
        self.*.live_scopes += 1;
        let flen = self.*.free_scopes.len();
        if flen > 0 {
            var slot: i64 = -1;
            self.*.free_scopes.pop() match { Option.Some(v) => { slot = v; }, Option.None() => {} };
            if slot >= 0 && slot < self.*.scopes.len() {
                self.*.scopes[slot].scope_id = sid;
                self.*.scopes[slot].alive = true;
                self.*.scopes[slot].node_slots.clear();
                self.*.scopes[slot].action_slots.clear();
                self.*.scopes[slot].listeners = 0;
                self.*.scopes[slot].active_req_gen = 0;
                return slot;
            }
        }
        let slot = self.*.scopes.len();
        _ = self.*.scopes.reserve(slot + 1);
        _ = self.*.scopes.try_push(ScopeRec {
            scope_id: sid,
            alive: true,
            node_slots: Vec.new(),
            action_slots: Vec.new(),
            listeners: 0,
            active_req_gen: 0,
        });
        return slot;
    }

    fn cur_scope_id(self: UiCore<@s>@s) -> i64 {
        let sslot = self.*.cur_scope_slot;
        if sslot < 0 || sslot >= self.*.scopes.len() { return 0; }
        return self.*.scopes[sslot].scope_id;
    }

    fn start_async(self: UiCore<@s>@s) -> AsyncTicket {
        let sslot = self.*.cur_scope_slot;
        var sid: i64 = 0;
        var rg: i64 = 0;
        if sslot >= 0 && sslot < self.*.scopes.len() {
            self.*.scopes[sslot].active_req_gen += 1;
            sid = self.*.scopes[sslot].scope_id;
            rg = self.*.scopes[sslot].active_req_gen;
        }
        return AsyncTicket { scope_id: sid, req_gen: rg };
    }

    // Late async completion check: MUST discard if scope unmounted OR superseded by newer req_gen!
    fn deliver_async(self: UiCore<@s>@s, ticket: AsyncTicket, value: i64) -> bool {
        var i: i64 = 0;
        let n = self.*.scopes.len();
        while i < n {
            if self.*.scopes[i].alive && self.*.scopes[i].scope_id == ticket.scope_id && self.*.scopes[i].active_req_gen == ticket.req_gen {
                self.*.model.*.async_value = value;
                self.*.metrics.*.async_applied += 1;
                return true;
            }
            i += 1;
        }
        self.*.metrics.*.late_async_dropped += 1;
        return false;
    }

    fn add_listener(self: UiCore<@s>@s) {
        let sslot = self.*.cur_scope_slot;
        if sslot >= 0 && sslot < self.*.scopes.len() {
            self.*.scopes[sslot].listeners += 1;
            self.*.metrics.*.live_listeners += 1;
        }
    }

    fn alloc_node(self: UiCore<@s>@s, kind: i64, label_rev: i64) -> El {
        self.*.next_gen += 1;
        let gen = self.*.next_gen;
        let sid = self.cur_scope_id();
        self.*.live_nodes += 1;
        var slot: i64 = -1;
        if self.*.free_nodes.len() > 0 {
            self.*.free_nodes.pop() match { Option.Some(v) => { slot = v; }, Option.None() => {} };
        }
        let nd = Node {
            alive: true,
            root_id: self.*.root_id,
            owner_scope: sid,
            parent_slot: -1,
            gen: gen,
            kind: kind,
            label_rev: label_rev,
            action_slot: -1,
            action_gen: 0,
            children_count: 0,
        };
        if slot >= 0 && slot < self.*.nodes.len() {
            self.*.nodes[slot] = nd;
        } else {
            slot = self.*.nodes.len();
            _ = self.*.nodes.reserve(slot + 1);
            _ = self.*.nodes.try_push(nd);
        }
        let sslot = self.*.cur_scope_slot;
        if sslot >= 0 && sslot < self.*.scopes.len() {
            let cur_n = self.*.scopes[sslot].node_slots.len();
            _ = self.*.scopes[sslot].node_slots.reserve(cur_n + 1);
            _ = self.*.scopes[sslot].node_slots.try_push(slot);
        }
        return El { root_id: self.*.root_id, slot: slot, gen: gen };
    }

    fn attach_child(self: UiCore<@s>@s, parent: El, child: El) -> bool {
        if child.slot < 0 { return true; }
        // 1. Cross-root rejection (even inside the SAME lexical domain!)
        if child.root_id != self.*.root_id {
            self.*.build_err = AttachErr.CrossRoot;
            return false;
        }
        if child.slot >= self.*.nodes.len() {
            self.*.build_err = AttachErr.CrossRoot;
            return false;
        }
        var ok = false;
        var dup = false;
        self.*.nodes.get_mut(child.slot) match {
            Option.Some(cnd) => {
                if !cnd.*.alive || cnd.*.gen != child.gen || cnd.*.root_id != self.*.root_id {
                    ok = false;
                } else if cnd.*.parent_slot >= 0 {
                    dup = true;
                } else {
                    cnd.*.parent_slot = parent.slot;
                    ok = true;
                }
            }
            Option.None() => {}
        };
        if dup {
            self.*.build_err = AttachErr.DuplicateChild;
            return false;
        }
        if !ok {
            self.*.build_err = AttachErr.CrossRoot;
            return false;
        }
        self.*.nodes.get_mut(parent.slot) match {
            Option.Some(pnd) => { pnd.*.children_count += 1; }
            Option.None() => {}
        };
        return true;
    }

    fn col< #N: usize >(self: UiCore<@s>@s, kids: [El; N]) -> El {
        let parent = self.alloc_node(1, 0);
        var i: i64 = 0;
        while i < i64(N) {
            if !self.attach_child(parent, kids[i]) {
                return none_el(self.*.root_id);
            }
            i += 1;
        }
        return parent;
    }

    fn row< #N: usize >(self: UiCore<@s>@s, kids: [El; N]) -> El {
        let parent = self.alloc_node(2, 0);
        var i: i64 = 0;
        while i < i64(N) {
            if !self.attach_child(parent, kids[i]) {
                return none_el(self.*.root_id);
            }
            i += 1;
        }
        return parent;
    }

    fn txt(self: UiCore<@s>@s, label_rev: i64) -> El { self.alloc_node(3, label_rev) }
    fn btn(self: UiCore<@s>@s, label_rev: i64) -> El { self.alloc_node(4, label_rev) }
    fn none(self: UiCore<@s>@s) -> El { none_el(self.*.root_id) }
}

impl<@s> UiHost<@s> {
    fn attach_action<F: Fn^() -> ()>(self: UiHost<@s>@s, el: El, f: F) -> El {
        if el.slot < 0 || self.*.core.has_err() { return el; }
        self.*.core.*.next_gen += 1;
        let gen = self.*.core.*.next_gen;

        box_new.<dyn ActionCb, Ctx<@s>>(FnAction { f: f }) match {
            .ok(b) => {
                let k = self.*.actions.put(ActionEntry { gen: gen, cb: b });
                var aslot: i64 = -1;
                if self.*.free_action_slots.len() > 0 {
                    self.*.free_action_slots.pop() match { Option.Some(v) => { aslot = v; }, Option.None() => {} };
                }
                if aslot >= 0 {
                    self.*.action_keys.get_mut(aslot) match {
                        Option.Some(dst) => { dst.* = Option.Some(k); }
                        Option.None() => {}
                    };
                } else {
                    aslot = self.*.action_keys.len();
                    _ = self.*.action_keys.reserve(aslot + 1);
                    _ = self.*.action_keys.try_push(Option.Some(k));
                }

                let sslot = self.*.core.*.cur_scope_slot;
                if sslot >= 0 && sslot < self.*.core.*.scopes.len() {
                    let cur_a = self.*.core.*.scopes[sslot].action_slots.len();
                    _ = self.*.core.*.scopes[sslot].action_slots.reserve(cur_a + 1);
                    _ = self.*.core.*.scopes[sslot].action_slots.try_push(aslot);
                }
                if el.slot >= 0 && el.slot < self.*.core.*.nodes.len() {
                    self.*.core.*.nodes[el.slot].action_slot = aslot;
                    self.*.core.*.nodes[el.slot].action_gen = gen;
                }
                return el;
            }
            .err(_) => {
                self.*.core.*.build_err = AttachErr.AllocFailed;
                return none_el(self.*.core.*.root_id);
            }
        };
    }

    fn snapshot_hit(self: UiHost<@s>@s, el: El) -> HitTarget {
        if el.slot < 0 || el.slot >= self.*.core.*.nodes.len() { return empty_hit(self.*.core.*.root_id); }
        let nd = self.*.core.*.nodes[el.slot];
        if nd.alive && nd.gen == el.gen {
            return HitTarget {
                root_id: nd.root_id,
                node_slot: el.slot,
                node_gen: nd.gen,
                action_slot: nd.action_slot,
                action_gen: nd.action_gen,
            };
        }
        return empty_hit(self.*.core.*.root_id);
    }

    // Revoke a scope in O(owned_items): immediately Drops Pool actions, recycles ALL node/action/scope slots!
    fn revoke_scope_slot(self: UiHost<@s>@s, scope_slot: i64) {
        if scope_slot < 0 || scope_slot >= self.*.core.*.scopes.len() { return; }
        if !self.*.core.*.scopes[scope_slot].alive { return; }

        let n_actions = self.*.core.*.scopes[scope_slot].action_slots.len();
        let n_nodes = self.*.core.*.scopes[scope_slot].node_slots.len();
        let n_listeners = self.*.core.*.scopes[scope_slot].listeners;

        // 1. Remove every owned action from Pool -> IMMEDIATE Drop + recycle action_slot!
        var i: i64 = 0;
        while i < n_actions {
            let aslot = self.*.core.*.scopes[scope_slot].action_slots[i];
            if aslot >= 0 && aslot < self.*.action_keys.len() {
                self.*.action_keys[aslot] match {
                    Option.Some(k) => { _ = self.*.actions.remove(k); }
                    Option.None() => {}
                };
                self.*.action_keys[aslot] = Option.None();
                let fa = self.*.free_action_slots.len();
                _ = self.*.free_action_slots.reserve(fa + 1);
                _ = self.*.free_action_slots.try_push(aslot);
            }
            i += 1;
        }

        // 2. Mark every owned node dead, bump gen, and push to free_nodes!
        var j: i64 = 0;
        while j < n_nodes {
            let nslot = self.*.core.*.scopes[scope_slot].node_slots[j];
            if nslot >= 0 && nslot < self.*.core.*.nodes.len() {
                if self.*.core.*.nodes[nslot].alive {
                    self.*.core.*.nodes[nslot].alive = false;
                    self.*.core.*.nodes[nslot].gen += 1;
                    self.*.core.*.nodes[nslot].action_slot = -1;
                    self.*.core.*.live_nodes -= 1;
                }
                let fn_len = self.*.core.*.free_nodes.len();
                _ = self.*.core.*.free_nodes.reserve(fn_len + 1);
                _ = self.*.core.*.free_nodes.try_push(nslot);
            }
            j += 1;
        }

        // 3. Decrement listeners, clear scope slot, and recycle scope slot!
        self.*.core.*.metrics.*.live_listeners -= n_listeners;
        self.*.core.*.scopes[scope_slot].alive = false;
        self.*.core.*.scopes[scope_slot].scope_id = 0;
        self.*.core.*.scopes[scope_slot].node_slots.clear();
        self.*.core.*.scopes[scope_slot].action_slots.clear();
        self.*.core.*.scopes[scope_slot].listeners = 0;
        self.*.core.*.scopes[scope_slot].active_req_gen = 0;
        self.*.core.*.live_scopes -= 1;
        let fs_len = self.*.core.*.free_scopes.len();
        _ = self.*.core.*.free_scopes.reserve(fs_len + 1);
        _ = self.*.core.*.free_scopes.try_push(scope_slot);
    }

    fn dispatch_hit(self: UiHost<@s>@s, hit: HitTarget) -> DispatchRes {
        if hit.root_id != self.*.core.*.root_id || hit.node_slot < 0 || hit.action_slot < 0 {
            return DispatchRes.Revoked;
        }
        var ok = false;
        self.*.core.*.nodes.get(hit.node_slot) match {
            Option.Some(nd) => {
                if nd.*.alive && nd.*.gen == hit.node_gen && nd.*.action_slot == hit.action_slot && nd.*.action_gen == hit.action_gen {
                    ok = true;
                }
            }
            Option.None() => {}
        };
        if !ok { return DispatchRes.Revoked; }

        var kcopy: Option<Key<@self.actions>> = Option.None();
        self.*.action_keys.get(hit.action_slot) match {
            Option.Some(v) => { kcopy = v.*; }
            Option.None() => {}
        };
        kcopy match {
            Option.Some(k) => {
                self.*.actions.get(k) match {
                    Option.Some(entry) => {
                        if entry.*.gen != hit.action_gen { return DispatchRes.Revoked; }
                        entry.*.cb.call();
                        return DispatchRes.Fired;
                    }
                    Option.None() => { return DispatchRes.Revoked; }
                };
            }
            Option.None() => { return DispatchRes.Revoked; }
        };
    }

    fn register_when<F: Fn^() -> El>(self: UiHost<@s>@s, f: F) -> El {
        let slot = self.*.core.alloc_node(5, 0);
        box_new.<dyn BranchBuilder, Ctx<@s>>(FnBranch { f: f }) match {
            .ok(b) => { self.*.when_builder_key = Option.Some(self.*.branches.put(b)); }
            .err(_) => { self.*.core.*.build_err = AttachErr.AllocFailed; return none_el(self.*.core.*.root_id); }
        };
        return slot;
    }

    fn register_list<F: Fn^(i64, i64) -> El>(self: UiHost<@s>@s, f: F) -> El {
        let slot = self.*.core.alloc_node(6, 0);
        box_new.<dyn RowBuilder, Ctx<@s>>(FnRow { f: f }) match {
            .ok(b) => { self.*.list_builder_key = Option.Some(self.*.row_builders.put(b)); }
            .err(_) => { self.*.core.*.build_err = AttachErr.AllocFailed; return none_el(self.*.core.*.root_id); }
        };
        return slot;
    }

    fn reconcile_when(self: UiHost<@s>@s) -> bool {
        let want_open = self.*.core.*.model.*.open;
        if want_open == self.*.core.*.when_mounted { return true; }
        if !want_open {
            let old = self.*.core.*.when_active_scope_slot;
            self.*.core.*.when_active_scope_slot = -1;
            self.*.core.*.when_mounted = false;
            self.revoke_scope_slot(old);
            return true;
        }
        let cand = self.*.core.alloc_scope();
        let prev = self.*.core.*.cur_scope_slot;
        self.*.core.*.cur_scope_slot = cand;
        self.*.core.*.build_err = AttachErr.None;

        var built = none_el(self.*.core.*.root_id);
        self.*.when_builder_key match {
            Option.Some(k) => {
                self.*.branches.get(k) match {
                    Option.Some(b) => { built = b.*.build(); }
                    Option.None() => { self.*.core.*.build_err = AttachErr.AllocFailed; }
                };
            }
            Option.None() => { self.*.core.*.build_err = AttachErr.AllocFailed; }
        };
        self.*.core.*.cur_scope_slot = prev;

        if self.*.core.has_err() || built.slot < 0 {
            self.*.core.*.build_err = AttachErr.None;
            self.*.core.*.metrics.*.rollbacks += 1;
            self.revoke_scope_slot(cand);
            return false;
        }
        let old = self.*.core.*.when_active_scope_slot;
        self.*.core.*.when_active_scope_slot = cand;
        self.*.core.*.when_mounted = true;
        self.*.core.*.model.*.focus_node = built.gen;
        self.revoke_scope_slot(old);
        return true;
    }

    fn reconcile_list(self: UiHost<@s>@s) {
        let win_size: i64 = 5;
        let top = self.*.core.*.model.*.scroll_top;
        let cur_rev = self.*.core.*.model.*.data_rev;

        while self.*.core.*.list_row_keys.len() < win_size {
            let n = self.*.core.*.list_row_keys.len();
            _ = self.*.core.*.list_row_keys.reserve(n + 1);
            _ = self.*.core.*.list_row_keys.try_push(-1);
            _ = self.*.core.*.list_row_revs.reserve(n + 1);
            _ = self.*.core.*.list_row_revs.try_push(-1);
            _ = self.*.core.*.list_row_scope_slots.reserve(n + 1);
            _ = self.*.core.*.list_row_scope_slots.try_push(-1);
            _ = self.*.core.*.list_row_hits.reserve(n + 1);
            _ = self.*.core.*.list_row_hits.try_push(empty_hit(self.*.core.*.root_id));
        }

        var slot: i64 = 0;
        while slot < win_size {
            let want_key = top + slot;
            var old_key: i64 = -1;
            var old_rev: i64 = -1;
            var old_sc: i64 = -1;
            self.*.core.*.list_row_keys.get(slot) match { Option.Some(v) => { old_key = v.*; }, Option.None() => {} };
            self.*.core.*.list_row_revs.get(slot) match { Option.Some(v) => { old_rev = v.*; }, Option.None() => {} };
            self.*.core.*.list_row_scope_slots.get(slot) match { Option.Some(v) => { old_sc = v.*; }, Option.None() => {} };

            if old_key == want_key && old_sc >= 0 {
                if old_rev != cur_rev {
                    self.*.core.*.list_row_revs.get_mut(slot) match { Option.Some(v) => { v.* = cur_rev; }, Option.None() => {} };
                    self.*.core.*.metrics.*.row_updates += 1;
                }
            } else {
                let cand = self.*.core.alloc_scope();
                let prev = self.*.core.*.cur_scope_slot;
                self.*.core.*.cur_scope_slot = cand;
                self.*.core.*.build_err = AttachErr.None;

                var row_el = none_el(self.*.core.*.root_id);
                self.*.list_builder_key match {
                    Option.Some(k) => {
                        self.*.row_builders.get(k) match {
                            Option.Some(b) => { row_el = b.*.build_row(want_key, cur_rev); }
                            Option.None() => {}
                        };
                    }
                    Option.None() => {}
                };
                self.*.core.*.cur_scope_slot = prev;

                let hit = self.snapshot_hit(row_el);
                self.*.core.*.list_row_keys.get_mut(slot) match { Option.Some(v) => { v.* = want_key; }, Option.None() => {} };
                self.*.core.*.list_row_revs.get_mut(slot) match { Option.Some(v) => { v.* = cur_rev; }, Option.None() => {} };
                self.*.core.*.list_row_scope_slots.get_mut(slot) match { Option.Some(v) => { v.* = cand; }, Option.None() => {} };
                self.*.core.*.list_row_hits.get_mut(slot) match { Option.Some(v) => { v.* = hit; }, Option.None() => {} };

                self.revoke_scope_slot(old_sc);
            }
            slot += 1;
        }
    }

    fn commit(self: UiHost<@s>@s) -> bool {
        if self.*.core.*.pending_toggle_open {
            self.*.core.*.pending_toggle_open = false;
            self.*.core.*.model.*.open = !self.*.core.*.model.*.open;
        }
        if self.*.core.*.pending_select_row >= 0 {
            self.*.core.*.model.*.selected_id = self.*.core.*.pending_select_row;
            self.*.core.*.pending_select_row = -1;
        }
        let ok = self.reconcile_when();
        self.reconcile_list();
        return ok;
    }

    fn shutdown(self: UiHost<@s>@s) {
        let wsc = self.*.core.*.when_active_scope_slot;
        self.*.core.*.when_active_scope_slot = -1;
        self.*.core.*.when_mounted = false;
        self.revoke_scope_slot(wsc);

        var slot: i64 = 0;
        while slot < self.*.core.*.list_row_scope_slots.len() {
            var sc: i64 = -1;
            self.*.core.*.list_row_scope_slots.get_mut(slot) match {
                Option.Some(v) => { sc = v.*; v.* = -1; }
                Option.None() => {}
            };
            self.revoke_scope_slot(sc);
            slot += 1;
        }

        let rsc = self.*.core.*.root_scope_slot;
        self.*.core.*.root_scope_slot = -1;
        self.revoke_scope_slot(rsc);

        self.*.when_builder_key match { Option.Some(k) => { _ = self.*.branches.remove(k); }, Option.None() => {} };
        self.*.when_builder_key = Option.None();
        self.*.list_builder_key match { Option.Some(k) => { _ = self.*.row_builders.remove(k); }, Option.None() => {} };
        self.*.list_builder_key = Option.None();
    }
}

struct MountedPanel {
    root: El,
    toggle_hit: HitTarget,
}

fn mount_inspector<@s>(h: UiHost<@s>@s, show_hint: bool) -> MountedPanel {
    let u = h.*.core;
    let m = u.*.metrics;
    let model = u.*.model;
    let root_sc = u.alloc_scope();
    u.*.root_scope_slot = root_sc;
    u.*.cur_scope_slot = root_sc;

    m.*.live_guards += 1;
    let root_guard = ResGuard { m: m };
    let toggle_btn = h.attach_action(u.btn(1), move () => {
        let _ = root_guard.m;
        m.*.cb_fires += 1;
        u.*.pending_toggle_open = true;
    });
    let toggle_hit = h.snapshot_hit(toggle_btn);

    let when_slot = h.register_when(move () => {
        m.*.branch_builds += 1;
        u.add_listener();
        u.*.when_last_async = u.start_async();

        m.*.live_guards += 1;
        let close_guard = ResGuard { m: m };
        let close_btn = h.attach_action(u.btn(10), move () => {
            let _ = close_guard.m;
            m.*.cb_fires += 10;
            u.*.pending_toggle_open = true;
        });
        u.*.when_branch_btn_hit = h.snapshot_hit(close_btn);

        if model.*.inject_fail {
            u.*.build_err = AttachErr.InjectedFail;
            return u.none();
        }
        return u.row([ u.txt(20), close_btn ]);
    });

    let list_slot = h.register_list(move (row_key: i64, rev: i64) => {
        m.*.row_builds += 1;
        u.add_listener();
        m.*.live_guards += 1;
        let row_guard = ResGuard { m: m };
        return h.attach_action(
            u.row([ u.txt(row_key), u.btn(rev) ]),
            move () => {
                let _ = row_guard.m;
                m.*.cb_fires += 100;
                u.*.pending_select_row = row_key;
            },
        );
    });

    let root = u.col([
        u.row([ u.txt(0), toggle_btn ]),
        if show_hint { u.txt(99) } else { u.none() },
        when_slot,
        list_slot,
    ]);
    return MountedPanel { root: root, toggle_hit: toggle_hit };
}

fn make_core<@s>(root_id: i64, m: Metrics@s, model: Model@s) -> UiCore<@s> {
    return UiCore {
        root_id: root_id,
        metrics: m,
        model: model,
        next_gen: 0,
        next_scope_id: 0,
        cur_scope_slot: -1,
        build_err: AttachErr.None,
        pending_toggle_open: false,
        pending_select_row: -1,
        nodes: Vec.new(),
        free_nodes: Vec.new(),
        live_nodes: 0,
        scopes: Vec.new(),
        free_scopes: Vec.new(),
        live_scopes: 0,
        root_scope_slot: -1,
        when_active_scope_slot: -1,
        when_mounted: false,
        when_branch_btn_hit: empty_hit(root_id),
        when_last_async: AsyncTicket { scope_id: 0, req_gen: 0 },
        list_row_keys: Vec.new(),
        list_row_revs: Vec.new(),
        list_row_scope_slots: Vec.new(),
        list_row_hits: Vec.new(),
    };
}

fn main() -> i32 {
    outer: {
        let m = Metrics {
            live_guards: 0, total_drops: 0, live_listeners: 0, cb_fires: 0,
            branch_builds: 0, row_builds: 0, row_updates: 0, rollbacks: 0,
            late_async_dropped: 0, async_applied: 0,
        }@outer;
        let model = Model {
            open: false, selected_id: -1, scroll_top: 0, data_rev: 1,
            inject_fail: false, focus_node: 0, async_value: 0,
        }@outer;

        let core1: UiCore<@outer>@outer = make_core(1, m, model)@outer;
        let core2: UiCore<@outer>@outer = make_core(2, m, model)@outer;
        let h1: UiHost<@outer>@outer = UiHost {
            core: core1,
            actions: Pool.new(),
            action_keys: Vec.new(),
            free_action_slots: Vec.new(),
            branches: Pool.new(),
            when_builder_key: Option.None(),
            row_builders: Pool.new(),
            list_builder_key: Option.None(),
        }@outer;

        // 1. Cross-root & duplicate-child rejection in the SAME lexical domain `@outer`
        let foreign_el = core2.txt(777);
        _ = core1.col([ foreign_el ]);
        core1.*.build_err match { AttachErr.CrossRoot => { core1.*.build_err = AttachErr.None; }, _ => { return 10; } };
        let dup_el = core1.txt(888);
        _ = core1.col([ dup_el, dup_el ]);
        core1.*.build_err match { AttachErr.DuplicateChild => { core1.*.build_err = AttachErr.None; }, _ => { return 11; } };

        // 2. Mount panel & initial commit (mount_inspector() RETURNS before any dynamic loop!)
        let panel = mount_inspector(h1, true);
        if panel.root.slot < 0 || core1.has_err() { return 12; }
        if !h1.commit() { return 13; }
        if m.*.live_guards != 6 || m.*.live_listeners != 5 || h1.*.actions.len() != 6 { return 14; }

        // Warmup 1 toggle + 1 scroll to establish exact high-water table sizes
        _ = h1.dispatch_hit(panel.toggle_hit);
        if !h1.commit() { return 15; }
        let live_ticket = core1.*.when_last_async;
        if !core1.deliver_async(live_ticket, 42) || model.*.async_value != 42 { return 16; }
        _ = h1.dispatch_hit(core1.*.when_branch_btn_hit);
        if !h1.commit() { return 17; }
        // Late async arriving AFTER branch unmount MUST be discarded!
        if core1.deliver_async(live_ticket, 999) || model.*.async_value != 42 || m.*.late_async_dropped != 1 { return 18; }

        model.*.scroll_top = 5;
        _ = h1.commit();

        // Snapshot post-warmup high-water marks for ALL internal tables!
        let hw_nodes_vec = core1.*.nodes.len();
        let hw_scopes_vec = core1.*.scopes.len();
        let hw_akeys_vec = h1.*.action_keys.len();

        // 3. Stress loop: 1,000 toggles + 200 candidate rollbacks + 1,000 scrolls (5,000 row evictions)
        var t: i64 = 0;
        while t < 1000 {
            h1.dispatch_hit(panel.toggle_hit) match { DispatchRes.Fired => {}, _ => { return 20; } };
            if !h1.commit() { return 21; }
            let stale_async = core1.*.when_last_async;
            let stale_hit = core1.*.when_branch_btn_hit;
            if h1.*.actions.len() != 7 || m.*.live_guards != 7 || m.*.live_listeners != 6 { return 22; }

            h1.dispatch_hit(stale_hit) match { DispatchRes.Fired => {}, _ => { return 23; } };
            if !h1.commit() { return 24; }
            if h1.*.actions.len() != 6 || m.*.live_guards != 6 || m.*.live_listeners != 5 { return 25; }

            // Old visible frame hit & late async from unmounted branch MUST BOTH be rejected!
            h1.dispatch_hit(stale_hit) match { DispatchRes.Revoked => {}, _ => { return 26; } };
            if core1.deliver_async(stale_async, 12345) { return 27; }
            t += 1;
        }

        let saved_focus = model.*.focus_node;
        var f: i64 = 0;
        while f < 200 {
            model.*.inject_fail = true;
            model.*.open = true;
            if h1.commit() { return 30; }
            if core1.*.when_mounted || model.*.focus_node != saved_focus { return 31; }
            if h1.*.actions.len() != 6 || m.*.live_guards != 6 || m.*.live_listeners != 5 { return 32; }
            h1.dispatch_hit(core1.*.when_branch_btn_hit) match { DispatchRes.Revoked => {}, _ => { return 33; } };
            model.*.open = false;
            model.*.inject_fail = false;
            f += 1;
        }

        var old_row_hit = empty_hit(1);
        core1.*.list_row_hits.get(0) match { Option.Some(v) => { old_row_hit = v.*; }, Option.None() => {} };

        var s: i64 = 2;
        while s <= 1001 {
            model.*.scroll_top = s * 5;
            _ = h1.commit();
            if h1.*.actions.len() != 6 || m.*.live_guards != 6 || m.*.live_listeners != 5 { return 40; }
            s += 1;
        }

        // BOUNDED MEMORY PROOF: ZERO growth in ANY table after 1,000 toggles + 200 rollbacks + 1,000 scrolls!
        if core1.*.nodes.len() != hw_nodes_vec { return 41; }
        if core1.*.scopes.len() != hw_scopes_vec { return 42; }
        if h1.*.action_keys.len() != hw_akeys_vec { return 43; }
        // Exact drop count: warmup (1 toggle + 5 scroll) + 1000 toggles + 200 rollbacks + 5000 scrolls = 6206!
        if m.*.total_drops != 6206 { return 44; }
        if m.*.late_async_dropped != 1001 || model.*.async_value != 42 { return 45; }

        // Stale row hit rejected; live row hit selects row 5005; same-key content rev updates without rebuild!
        h1.dispatch_hit(old_row_hit) match { DispatchRes.Revoked => {}, _ => { return 46; } };
        var cur_row_hit = empty_hit(1);
        core1.*.list_row_hits.get(0) match { Option.Some(v) => { cur_row_hit = v.*; }, Option.None() => {} };
        h1.dispatch_hit(cur_row_hit) match { DispatchRes.Fired => {}, _ => { return 47; } };
        _ = h1.commit();
        if model.*.selected_id != 5005 { return 48; }

        let rb_before = m.*.row_builds;
        let dr_before = m.*.total_drops;
        model.*.data_rev = 2;
        _ = h1.commit();
        if m.*.row_updates != 5 || m.*.row_builds != rb_before || m.*.total_drops != dr_before { return 49; }

        // 4. Clean Shutdown -> 0 live guards, 0 listeners, 0 Pool actions, 0 live scopes, 6212 total drops!
        h1.shutdown();
        if m.*.live_guards != 0 || m.*.live_listeners != 0 || h1.*.actions.len() != 0 { return 50; }
        if core1.*.live_scopes != 0 || m.*.total_drops != 6212 { return 51; }
    }
    return 0;
}
