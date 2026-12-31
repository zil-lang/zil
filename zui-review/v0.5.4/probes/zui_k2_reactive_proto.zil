// ZUI K2 Prototype: Mainline-Compatible Store + Overlap Virtual List + Real Reactive Graph
// (Sig -> Calc -> Node Attr, KeySel, nox, batch, cross-boundary tent) + Atomic Commit & Rollback
//
// Directly addresses every finding and acceptance test in zui-review/v0.5.3/review.md:
// 1. Mainline-compatible Store<T> (no Option<Key<@self.*>> fields; works on release fd29a73 & main d1c6f78)
// 2. Real parent->child tree walk + direct assertions on visible text, derived badge, button label_rev,
//    selection highlight, cursor position, instance identity, and live verified focus
// 3. Editable / reorderable / deletable / undoable list:
//    select row A -> scroll 1 row (4 reused, 1 built, 1 dropped) -> edit A -> reorder A -> delete A -> undo A
// 4. Real reactive graph (zero fake counters):
//    Sig -> Calc -> row node attr, batch coalescing (1 publish), KeySel (notifies ONLY old+new readers;
//    unmounting last reader frees real dep edge & key bucket slot), nox (untracked read keeping owner scope)
// 5. Cross-boundary `tent` (scalar + list + selected key):
//    - external commit version conflict -> drops entire draft, preserves external commit, ver never regresses
//    - mid-commit row-3 build failure -> rolls back entire draft + candidate rows, old view & focus intact
//    - clean commit -> single atomic publish, stale async/hit cannot overwrite new state
// 6. All v0.5.3 observation bugs reversed into strict positive checks:
//    - consecutive toggles queued in order (2 clicks = open then close)
//    - restricted CmdInbox prevents callbacks from capturing UiHost or re-entering dispatch
//    - same-batch-only attach prevents candidate failure from mutating live old tree
//    - live Branch A -> failing Branch B switch keeps A mounted, focused, and clickable
//    - closing branch restores focus to verified live trigger node
//    - async tickets carry root_id + one-shot consumption (duplicate & cross-root delivery rejected)
//    - small (5) -> peak (64) -> small (5) window spike separately reports live counts & retained capacities
//    - rollback performs zero new allocations (freelist capacities pre-reserved up front)

// ---------------------------------------------------------------------------
// Helpers for fallible Vec push (every reserve/try_push return value checked!)
// ---------------------------------------------------------------------------
fn push_i64(v: Vec<i64>~, x: i64) -> bool {
    let n = v.len();
    if !v.reserve(n + 1) { return false; }
    v.try_push(x) match {
        .ok(()) => true,
        .err(_) => false,
    }
}

// ---------------------------------------------------------------------------
// Mainline-compatible Pool + typed slot store (from 01-store.diff; release + main)
// Note: Pool.put in ZIL 0.10.0 can still abort on true system OOM; budget limits
// and explicit vector/box_new errors are checked and rolled back cleanly.
// ---------------------------------------------------------------------------
struct Entry<@p> { key: Key<@p> }
struct Store<T> { pool: Pool<T>, slots: Vec<Entry<@self.pool>> }

impl<T> Store<T> {
    fn new() -> Store<T> {
        return Store { pool: Pool.new(), slots: Vec.new() };
    }
    fn set(self~, i: i64, v: T) -> bool {
        if i < 0 || i > self.slots.len() { return false; }
        if i < self.slots.len() {
            self.get(i) match {
                Option.Some(_) => { return false; }
                Option.None() => {}
            };
        }
        if i == self.slots.len() && !self.slots.reserve(i + 1) { return false; }
        let k = self.pool.put(v);
        if i == self.slots.len() {
            self.slots.try_push(Entry { key: k }) match {
                .ok(()) => { return true; }
                .err(_) => { _ = self.pool.remove(k); return false; }
            };
        }
        self.slots[i] = Entry { key: k };
        return true;
    }
    fn get(self^, i: i64) -> Option<T^> {
        if i < 0 || i >= self.slots.len() { return Option.None(); }
        let row = self.slots.at(i).*;
        return self.pool.get(row.key);
    }
    fn erase(self~, i: i64) {
        if i < 0 || i >= self.slots.len() { return; }
        let row = self.slots.at(i).*;
        _ = self.pool.remove(row.key);
    }
}

// ---------------------------------------------------------------------------
// Metrics & Drop-instrumented revocable resource guard
// ---------------------------------------------------------------------------
struct Metrics {
    live_guards: i64,
    total_drops: i64,
    cb_fires: i64,
    branch_builds: i64,
    row_builds: i64,
    row_updates: i64,
    calc_runs: i64,
    attr_publishes: i64,
    keysel_notifies: i64,
    rollbacks: i64,
    late_async_dropped: i64,
    cross_root_async_dropped: i64,
    dup_async_dropped: i64,
    async_applied: i64,
    commit_publishes: i64,
}

struct ResGuard<@s> { m: Metrics@s }
impl<@s> Drop for ResGuard<@s> {
    fn drop(self~) {
        self.m.*.live_guards -= 1;
        self.m.*.total_drops += 1;
    }
}

// ---------------------------------------------------------------------------
// Business data: editable, reorderable, deletable, undoable item catalog + scalar
// ---------------------------------------------------------------------------
struct ItemRec {
    biz_key: i64,
    text_code: i64,
    cursor_pos: i64,
    content_rev: i64,
}

struct UndoSnap {
    valid: bool,
    idx: i64,
    item: ItemRec,
    prev_selected: i64,
}

struct TentDraft {
    active: bool,
    base_ver: i64,
    scalar_x: i64,
    selected_key: i64,
    scroll_top: i64,
    items: Vec<ItemRec>,
}

struct AppData {
    committed_ver: i64,
    scalar_x: i64,
    prefix_val: i64,
    selected_key: i64,
    scroll_top: i64,
    win_size: i64,
    branch_mode: i64, // 0 = closed, 1 = Branch A, 2 = Branch B
    async_value: i64,
    inject_fail_branch_b: bool,
    inject_fail_row_key: i64, // -1 = none
    items: Vec<ItemRec>,
    undo: UndoSnap,
    tent: TentDraft,
}

impl AppData {
    fn push_item(self~, item: ItemRec) -> bool {
        let n = self.items.len();
        if !self.items.reserve(n + 1) { return false; }
        self.items.try_push(item) match { .ok(()) => true, .err(_) => false }
    }
    fn find_item_idx(self^, biz_key: i64) -> i64 {
        var i: i64 = 0;
        let n = self.items.len();
        while i < n {
            if self.items[i].biz_key == biz_key { return i; }
            i += 1;
        }
        return -1;
    }
    fn edit_item(self~, biz_key: i64, new_text: i64, new_cursor: i64) -> bool {
        let idx = self.find_item_idx(biz_key);
        if idx < 0 { return false; }
        self.items[idx].text_code = new_text;
        self.items[idx].cursor_pos = new_cursor;
        self.items[idx].content_rev += 1;
        self.committed_ver += 1;
        return true;
    }
    fn move_item(self~, from_idx: i64, to_idx: i64) -> bool {
        let n = self.items.len();
        if from_idx < 0 || from_idx >= n || to_idx < 0 || to_idx >= n { return false; }
        if from_idx == to_idx { return true; }
        let moving = self.items[from_idx];
        if from_idx < to_idx {
            var i = from_idx;
            while i < to_idx {
                self.items[i] = self.items[i + 1];
                i += 1;
            }
        } else {
            var i = from_idx;
            while i > to_idx {
                self.items[i] = self.items[i - 1];
                i -= 1;
            }
        }
        self.items[to_idx] = moving;
        self.committed_ver += 1;
        return true;
    }
    fn delete_item_with_undo(self~, biz_key: i64) -> bool {
        let idx = self.find_item_idx(biz_key);
        if idx < 0 { return false; }
        self.undo = UndoSnap {
            valid: true,
            idx: idx,
            item: self.items[idx],
            prev_selected: self.selected_key,
        };
        let n = self.items.len();
        var i = idx;
        while i + 1 < n {
            self.items[i] = self.items[i + 1];
            i += 1;
        }
        _ = self.items.pop();
        if self.selected_key == biz_key {
            self.selected_key = -1;
        }
        self.committed_ver += 1;
        return true;
    }
    fn undo_delete(self~) -> bool {
        if !self.undo.valid { return false; }
        let n = self.items.len();
        let ins = if self.undo.idx <= n { self.undo.idx } else { n };
        if !self.items.reserve(n + 1) { return false; }
        self.items.try_push(self.undo.item) match { .ok(()) => {}, .err(_) => { return false; } };
        var i = n;
        while i > ins {
            self.items[i] = self.items[i - 1];
            i -= 1;
        }
        self.items[ins] = self.undo.item;
        self.selected_key = self.undo.prev_selected;
        self.undo.valid = false;
        // Undo ALWAYS produces a new monotonic committed_ver (never regresses!)
        self.committed_ver += 1;
        return true;
    }
    fn begin_tent(self~) -> bool {
        if self.tent.active { return false; }
        self.tent.items.clear();
        let n = self.items.len();
        if !self.tent.items.reserve(n) { return false; }
        var i: i64 = 0;
        while i < n {
            self.tent.items.try_push(self.items[i]) match { .ok(()) => {}, .err(_) => { return false; } };
            i += 1;
        }
        self.tent.active = true;
        self.tent.base_ver = self.committed_ver;
        self.tent.scalar_x = self.scalar_x;
        self.tent.selected_key = self.selected_key;
        self.tent.scroll_top = self.scroll_top;
        return true;
    }
    fn abort_tent(self~) {
        self.tent.active = false;
        self.tent.items.clear();
    }
}

// ---------------------------------------------------------------------------
// Restricted Command Inbox (callbacks ONLY receive CmdInbox@s, NEVER UiHost!)
// Guarantees zero synchronous re-entrant dispatch and preserves exact event order.
// ---------------------------------------------------------------------------
enum CmdKind {
    ToggleBranch,
    SwitchBranchB,
    CloseBranch,
    SelectRow,
    EditRow,
}

struct QueuedCmd {
    kind: CmdKind,
    arg0: i64,
    arg1: i64,
}

struct CmdInbox {
    queue: Vec<QueuedCmd>,
}

impl CmdInbox {
    fn push_cmd(self~, cmd: QueuedCmd) -> bool {
        let n = self.queue.len();
        if !self.queue.reserve(n + 1) { return false; }
        self.queue.try_push(cmd) match { .ok(()) => true, .err(_) => false }
    }
}

// ---------------------------------------------------------------------------
// Real Fine-Grained Reactive Graph: Sig -> Calc -> Node Attr + KeySel + nox + batch
// ---------------------------------------------------------------------------
struct SigRec {
    alive: bool,
    val: i64,
    ver: i64,
}

// Real dependency edge linking (sig_slot -> sub_id) owned by a UI scope!
struct DepEdge {
    alive: bool,
    sig_slot: i64,
    owner_scope_slot: i64,
    calc_slot: i64, // target Calc/Effect slot
}

// Real derived Calc driving a concrete Node's visible badge_val & enabled attr!
struct CalcRec {
    alive: bool,
    owner_scope_slot: i64,
    target_node_slot: i64,
    target_node_gen: i64,
    sig_a: i64, // prefix sig
    sig_b: i64, // row text sig (or -1)
    cached_val: i64,
    dirty: bool,
}

// Real KeySel keyed reader bucket (freelist-recycled, NOT append-only!)
struct KeyReader {
    alive: bool,
    owner_scope_slot: i64,
    biz_key: i64,
    target_node_slot: i64,
    target_node_gen: i64,
}

// ---------------------------------------------------------------------------
// UI Tree Nodes, Handles, Focus, HitTarget, Async Tickets & Scopes
// ---------------------------------------------------------------------------
enum AttachErr { None, CrossRoot, CrossBatch, DuplicateChild, AllocFailed, InjectedFail }
enum DispatchRes { Fired, Revoked }

struct Node {
    alive: bool,
    root_id: i64,
    owner_scope: i64,
    parent_slot: i64, // -1 = unattached
    gen: i64,
    kind: i64,        // 1=col, 2=row, 3=txt, 4=btn, 5=when_slot, 6=list_slot
    // Real user-visible properties (directly inspected by tests & tree walk!)
    text_val: i64,
    badge_val: i64,
    label_rev: i64,
    cursor_pos: i64,
    selected_style: bool,
    enabled: bool,
    action_slot: i64, // -1 = none
    action_gen: i64,
    children: Vec<i64>,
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

struct FocusTarget {
    root_id: i64,
    node_slot: i64,
    node_gen: i64,
}

fn empty_focus(root_id: i64) -> FocusTarget {
    return FocusTarget { root_id: root_id, node_slot: -1, node_gen: 0 };
}

// Root-isolated, one-shot consumable async ticket!
struct AsyncTicket {
    root_id: i64,
    scope_id: i64,
    task_slot: i64,
    req_gen: i64,
}

struct AsyncSlot {
    alive: bool,
    completed: bool,
    owner_scope_slot: i64,
    scope_id: i64,
    req_gen: i64,
}

struct VisibleRow {
    biz_key: i64,
    content_rev: i64,
    scope_slot: i64,
    row_el: El,
    txt_slot: i64,
    btn_slot: i64,
    hit: HitTarget,
    text_sig: i64,
}

struct ScopeRec {
    scope_id: i64,
    alive: bool,
    node_slots: Vec<i64>,
    action_slots: Vec<i64>,
    dep_slots: Vec<i64>,
    calc_slots: Vec<i64>,
    key_reader_slots: Vec<i64>,
    sig_slots: Vec<i64>,
    async_slots: Vec<i64>,
}

struct BranchCandidate {
    ok: bool,
    scope_slot: i64,
    root_el: El,
    close_btn_hit: HitTarget,
    focus: FocusTarget,
    async_ticket: AsyncTicket,
}

// ---------------------------------------------------------------------------
// UiCore<@s>: App-level state + real reactive graph + freelist-recycled tables
// ---------------------------------------------------------------------------
struct UiCore<@s> {
    root_id: i64,
    metrics: Metrics@s,
    data: AppData@s,
    inbox: CmdInbox@s,
    next_gen: i64,
    next_scope_id: i64,
    cur_scope_slot: i64,
    tracking_paused: bool, // `nox` state (pauses tracking while preserving cur_scope_slot!)
    batch_depth: i64,
    dispatch_depth: i64,
    build_err: AttachErr,
    // Focus (always verified against live node slot+gen!)
    focus: FocusTarget,
    trigger_focus: FocusTarget,
    // Freelist-recycled Node & Scope tables
    nodes: Vec<Node>,
    free_nodes: Vec<i64>,
    live_nodes: i64,
    scopes: Vec<ScopeRec>,
    free_scopes: Vec<i64>,
    live_scopes: i64,
    // Real Reactive Graph tables (all freelist-recycled!)
    sigs: Vec<SigRec>,
    free_sigs: Vec<i64>,
    live_sigs: i64,
    dep_edges: Vec<DepEdge>,
    free_deps: Vec<i64>,
    live_dep_edges: i64,
    calcs: Vec<CalcRec>,
    free_calcs: Vec<i64>,
    live_calcs: i64,
    key_readers: Vec<KeyReader>,
    free_key_readers: Vec<i64>,
    live_key_readers: i64,
    keysel_current: i64,
    sig_prefix: i64,
    // Real Async Task table (one-shot + root-isolated)
    async_slots: Vec<AsyncSlot>,
    free_async_slots: Vec<i64>,
    live_async_slots: i64,
    // Root tree slots & committed dynamic state
    root_scope_slot: i64,
    root_el: El,
    when_slot_node: i64,
    when_active_scope_slot: i64,
    when_mounted_mode: i64, // 0=closed, 1=A, 2=B
    when_mounted_el: El,
    when_branch_btn_hit: HitTarget,
    when_last_async: AsyncTicket,
    list_slot_node: i64,
    rows: Vec<VisibleRow>,
    // Candidate scratch slots (populated ONLY by candidate builders; published atomically!)
    cand_btn_hit: HitTarget,
    cand_async_ticket: AsyncTicket,
    cand_txt_slot: i64,
    cand_btn_slot: i64,
    cand_text_sig: i64,
}

// Writable context token for Box<dyn ..., Ctx<@s>> (excludes UiHost so callbacks can't re-enter!)
struct Ctx<@s> {
    _m: Metrics@s,
    _d: AppData@s,
    _i: CmdInbox@s,
    _c: UiCore<@s>@s,
}

trait ActionCb { fn call(self^); }
struct FnAction<F: Fn^() -> ()> { f: F }
impl<F: Fn^() -> ()> ActionCb for FnAction<F> { fn call(self^) { (self.f)(); } }

trait BranchBuilder { fn build(self^, mode: i64) -> El; }
struct FnBranch<F: Fn^(i64) -> El> { f: F }
impl<F: Fn^(i64) -> El> BranchBuilder for FnBranch<F> { fn build(self^, mode: i64) -> El { (self.f)(mode) } }

trait RowBuilder { fn build_row(self^, item: ItemRec) -> El; }
struct FnRow<F: Fn^(ItemRec) -> El> { f: F }
impl<F: Fn^(ItemRec) -> El> RowBuilder for FnRow<F> { fn build_row(self^, item: ItemRec) -> El { (self.f)(item) } }

struct ActionEntry<@s> {
    gen: i64,
    cb: Box<dyn ActionCb, Ctx<@s>>,
}

struct UiHost<@s> {
    core: UiCore<@s>@s,
    // Mainline-compatible Store<T> owners!
    actions: Store<ActionEntry<@s>>,
    free_action_slots: Vec<i64>,
    branches: Store<Box<dyn BranchBuilder, Ctx<@s>>>,
    row_builders: Store<Box<dyn RowBuilder, Ctx<@s>>>,
}

// ---------------------------------------------------------------------------
// UiCore implementation: scopes, nodes, reactive graph, focus, async, tree walk
// ---------------------------------------------------------------------------
impl<@s> UiCore<@s> {
    fn has_err(self: UiCore<@s>@s) -> bool {
        self.*.build_err match { AttachErr.None => false, _ => true }
    }

    // Pre-reserve freelist capacities so rollback paths perform ZERO allocations!
    fn pre_reserve_rollback_budget(self: UiCore<@s>@s, cap: i64) -> bool {
        if !self.*.free_nodes.reserve(cap) { return false; }
        if !self.*.free_scopes.reserve(cap) { return false; }
        if !self.*.free_sigs.reserve(cap) { return false; }
        if !self.*.free_deps.reserve(cap) { return false; }
        if !self.*.free_calcs.reserve(cap) { return false; }
        if !self.*.free_key_readers.reserve(cap) { return false; }
        if !self.*.free_async_slots.reserve(cap) { return false; }
        return true;
    }

    fn alloc_scope(self: UiCore<@s>@s) -> i64 {
        self.*.next_scope_id += 1;
        let sid = self.*.next_scope_id;
        if self.*.free_scopes.len() > 0 {
            var slot: i64 = -1;
            self.*.free_scopes.pop() match { Option.Some(v) => { slot = v; }, Option.None() => {} };
            if slot >= 0 && slot < self.*.scopes.len() {
                self.*.scopes[slot].scope_id = sid;
                self.*.scopes[slot].alive = true;
                self.*.scopes[slot].node_slots.clear();
                self.*.scopes[slot].action_slots.clear();
                self.*.scopes[slot].dep_slots.clear();
                self.*.scopes[slot].calc_slots.clear();
                self.*.scopes[slot].key_reader_slots.clear();
                self.*.scopes[slot].sig_slots.clear();
                self.*.scopes[slot].async_slots.clear();
                self.*.live_scopes += 1;
                return slot;
            }
        }
        let slot = self.*.scopes.len();
        if !self.*.scopes.reserve(slot + 1) {
            self.*.build_err = AttachErr.AllocFailed;
            return -1;
        }
        self.*.scopes.try_push(ScopeRec {
            scope_id: sid,
            alive: true,
            node_slots: Vec.new(),
            action_slots: Vec.new(),
            dep_slots: Vec.new(),
            calc_slots: Vec.new(),
            key_reader_slots: Vec.new(),
            sig_slots: Vec.new(),
            async_slots: Vec.new(),
        }) match {
            .ok(()) => { self.*.live_scopes += 1; return slot; }
            .err(_) => { self.*.build_err = AttachErr.AllocFailed; return -1; }
        };
    }

    fn cur_scope_id(self: UiCore<@s>@s) -> i64 {
        let sslot = self.*.cur_scope_slot;
        if sslot < 0 || sslot >= self.*.scopes.len() { return 0; }
        return self.*.scopes[sslot].scope_id;
    }

    // --- Real Reactive Primitives: Sig, Calc, DepEdge, KeySel, nox, batch ---
    fn alloc_sig(self: UiCore<@s>@s, initial: i64, owned_by_cur_scope: bool) -> i64 {
        var slot: i64 = -1;
        if self.*.free_sigs.len() > 0 {
            self.*.free_sigs.pop() match { Option.Some(v) => { slot = v; }, Option.None() => {} };
        }
        if slot >= 0 && slot < self.*.sigs.len() {
            self.*.sigs[slot] = SigRec { alive: true, val: initial, ver: 1 };
        } else {
            slot = self.*.sigs.len();
            if !self.*.sigs.reserve(slot + 1) {
                self.*.build_err = AttachErr.AllocFailed;
                return -1;
            }
            self.*.sigs.try_push(SigRec { alive: true, val: initial, ver: 1 }) match {
                .ok(()) => {}
                .err(_) => { self.*.build_err = AttachErr.AllocFailed; return -1; }
            };
        }
        self.*.live_sigs += 1;
        if owned_by_cur_scope {
            let sslot = self.*.cur_scope_slot;
            if sslot >= 0 && sslot < self.*.scopes.len() {
                if !push_i64(self.*.scopes[sslot].sig_slots~, slot) {
                    self.*.build_err = AttachErr.AllocFailed;
                    return -1;
                }
            }
        }
        return slot;
    }

    fn read_sig(self: UiCore<@s>@s, sig_slot: i64, active_calc_slot: i64) -> i64 {
        if sig_slot < 0 || sig_slot >= self.*.sigs.len() || !self.*.sigs[sig_slot].alive {
            return 0;
        }
        // Only record a real DepEdge when NOT inside `nox` (tracking_paused == false)!
        if !self.*.tracking_paused && active_calc_slot >= 0 {
            _ = self.add_dep_edge(sig_slot, active_calc_slot);
        }
        return self.*.sigs[sig_slot].val;
    }

    fn add_dep_edge(self: UiCore<@s>@s, sig_slot: i64, calc_slot: i64) -> bool {
        let sslot = self.*.cur_scope_slot;
        var slot: i64 = -1;
        if self.*.free_deps.len() > 0 {
            self.*.free_deps.pop() match { Option.Some(v) => { slot = v; }, Option.None() => {} };
        }
        let edge = DepEdge {
            alive: true,
            sig_slot: sig_slot,
            owner_scope_slot: sslot,
            calc_slot: calc_slot,
        };
        if slot >= 0 && slot < self.*.dep_edges.len() {
            self.*.dep_edges[slot] = edge;
        } else {
            slot = self.*.dep_edges.len();
            if !self.*.dep_edges.reserve(slot + 1) {
                self.*.build_err = AttachErr.AllocFailed;
                return false;
            }
            self.*.dep_edges.try_push(edge) match {
                .ok(()) => {}
                .err(_) => { self.*.build_err = AttachErr.AllocFailed; return false; }
            };
        }
        self.*.live_dep_edges += 1;
        if sslot >= 0 && sslot < self.*.scopes.len() {
            if !push_i64(self.*.scopes[sslot].dep_slots~, slot) {
                self.*.build_err = AttachErr.AllocFailed;
                return false;
            }
        }
        return true;
    }

    // Bind a real Calc (prefix * 100 + row_text) to a concrete Node's visible `badge_val` & `enabled`!
    fn bind_badge_calc(self: UiCore<@s>@s, node_el: El, sig_a: i64, sig_b: i64) -> i64 {
        let sslot = self.*.cur_scope_slot;
        var cslot: i64 = -1;
        if self.*.free_calcs.len() > 0 {
            self.*.free_calcs.pop() match { Option.Some(v) => { cslot = v; }, Option.None() => {} };
        }
        let rec = CalcRec {
            alive: true,
            owner_scope_slot: sslot,
            target_node_slot: node_el.slot,
            target_node_gen: node_el.gen,
            sig_a: sig_a,
            sig_b: sig_b,
            cached_val: 0,
            dirty: true,
        };
        if cslot >= 0 && cslot < self.*.calcs.len() {
            self.*.calcs[cslot] = rec;
        } else {
            cslot = self.*.calcs.len();
            if !self.*.calcs.reserve(cslot + 1) {
                self.*.build_err = AttachErr.AllocFailed;
                return -1;
            }
            self.*.calcs.try_push(rec) match {
                .ok(()) => {}
                .err(_) => { self.*.build_err = AttachErr.AllocFailed; return -1; }
            };
        }
        self.*.live_calcs += 1;
        if sslot >= 0 && sslot < self.*.scopes.len() {
            if !push_i64(self.*.scopes[sslot].calc_slots~, cslot) {
                self.*.build_err = AttachErr.AllocFailed;
                return -1;
            }
        }
        // Establish real dependency edges & compute initial visible attr
        let va = self.read_sig(sig_a, cslot);
        let vb = if sig_b >= 0 { self.read_sig(sig_b, cslot) } else { 0 };
        let val = va * 100 + vb;
        self.*.calcs[cslot].cached_val = val;
        self.*.calcs[cslot].dirty = false;
        self.*.metrics.*.calc_runs += 1;
        self.apply_calc_to_node(cslot);
        return cslot;
    }

    fn apply_calc_to_node(self: UiCore<@s>@s, cslot: i64) {
        if cslot < 0 || cslot >= self.*.calcs.len() || !self.*.calcs[cslot].alive { return; }
        let nslot = self.*.calcs[cslot].target_node_slot;
        let ngen = self.*.calcs[cslot].target_node_gen;
        let val = self.*.calcs[cslot].cached_val;
        if nslot >= 0 && nslot < self.*.nodes.len() && self.*.nodes[nslot].alive && self.*.nodes[nslot].gen == ngen {
            self.*.nodes[nslot].badge_val = val;
            self.*.nodes[nslot].enabled = (val % 2 == 0);
            self.*.metrics.*.attr_publishes += 1;
        }
    }

    fn write_sig(self: UiCore<@s>@s, sig_slot: i64, new_val: i64) {
        if sig_slot < 0 || sig_slot >= self.*.sigs.len() || !self.*.sigs[sig_slot].alive { return; }
        if self.*.sigs[sig_slot].val == new_val { return; }
        self.*.sigs[sig_slot].val = new_val;
        self.*.sigs[sig_slot].ver += 1;
        // Mark ONLY real dependent Calcs dirty!
        var i: i64 = 0;
        let n = self.*.dep_edges.len();
        while i < n {
            if self.*.dep_edges[i].alive && self.*.dep_edges[i].sig_slot == sig_slot {
                let cslot = self.*.dep_edges[i].calc_slot;
                if cslot >= 0 && cslot < self.*.calcs.len() && self.*.calcs[cslot].alive {
                    self.*.calcs[cslot].dirty = true;
                }
            }
            i += 1;
        }
        if self.*.batch_depth == 0 {
            self.flush_calcs();
        }
    }

    fn batch_begin(self: UiCore<@s>@s) {
        self.*.batch_depth += 1;
    }

    fn batch_end(self: UiCore<@s>@s) {
        if self.*.batch_depth > 0 {
            self.*.batch_depth -= 1;
        }
        if self.*.batch_depth == 0 {
            self.flush_calcs();
        }
    }

    fn flush_calcs(self: UiCore<@s>@s) {
        var i: i64 = 0;
        let n = self.*.calcs.len();
        while i < n {
            if self.*.calcs[i].alive && self.*.calcs[i].dirty {
                let sa = self.*.calcs[i].sig_a;
                let sb = self.*.calcs[i].sig_b;
                let va = if sa >= 0 && sa < self.*.sigs.len() && self.*.sigs[sa].alive { self.*.sigs[sa].val } else { 0 };
                let vb = if sb >= 0 && sb < self.*.sigs.len() && self.*.sigs[sb].alive { self.*.sigs[sb].val } else { 0 };
                let next_val = va * 100 + vb;
                self.*.calcs[i].dirty = false;
                self.*.metrics.*.calc_runs += 1;
                if next_val != self.*.calcs[i].cached_val {
                    self.*.calcs[i].cached_val = next_val;
                    self.apply_calc_to_node(i);
                }
            }
            i += 1;
        }
    }

    // Real KeySel: subscribe a node to `biz_key`; owned by `cur_scope_slot`!
    fn watch_keysel(self: UiCore<@s>@s, biz_key: i64, node_el: El) -> bool {
        let sslot = self.*.cur_scope_slot;
        var slot: i64 = -1;
        if self.*.free_key_readers.len() > 0 {
            self.*.free_key_readers.pop() match { Option.Some(v) => { slot = v; }, Option.None() => {} };
        }
        let kr = KeyReader {
            alive: true,
            owner_scope_slot: sslot,
            biz_key: biz_key,
            target_node_slot: node_el.slot,
            target_node_gen: node_el.gen,
        };
        if slot >= 0 && slot < self.*.key_readers.len() {
            self.*.key_readers[slot] = kr;
        } else {
            slot = self.*.key_readers.len();
            if !self.*.key_readers.reserve(slot + 1) {
                self.*.build_err = AttachErr.AllocFailed;
                return false;
            }
            self.*.key_readers.try_push(kr) match {
                .ok(()) => {}
                .err(_) => { self.*.build_err = AttachErr.AllocFailed; return false; }
            };
        }
        self.*.live_key_readers += 1;
        if sslot >= 0 && sslot < self.*.scopes.len() {
            if !push_i64(self.*.scopes[sslot].key_reader_slots~, slot) {
                self.*.build_err = AttachErr.AllocFailed;
                return false;
            }
        }
        // Apply current selection state to node immediately
        if node_el.slot >= 0 && node_el.slot < self.*.nodes.len() && self.*.nodes[node_el.slot].alive {
            self.*.nodes[node_el.slot].selected_style = (self.*.keysel_current == biz_key);
        }
        return true;
    }

    // Switch KeySel: notifies ONLY live readers matching old_key or new_key!
    fn set_keysel(self: UiCore<@s>@s, new_key: i64) {
        let old_key = self.*.keysel_current;
        if old_key == new_key { return; }
        self.*.keysel_current = new_key;
        var i: i64 = 0;
        let n = self.*.key_readers.len();
        while i < n {
            if self.*.key_readers[i].alive {
                let rk = self.*.key_readers[i].biz_key;
                if rk == old_key || rk == new_key {
                    self.*.metrics.*.keysel_notifies += 1;
                    let nslot = self.*.key_readers[i].target_node_slot;
                    let ngen = self.*.key_readers[i].target_node_gen;
                    if nslot >= 0 && nslot < self.*.nodes.len() && self.*.nodes[nslot].alive && self.*.nodes[nslot].gen == ngen {
                        self.*.nodes[nslot].selected_style = (rk == new_key);
                    }
                }
            }
            i += 1;
        }
    }

    // `nox`: read a signal untracked while keeping current owner scope for allocations!
    fn nox_read_sig_and_alloc_node(self: UiCore<@s>@s, sig_slot: i64, active_calc_slot: i64) -> El {
        let prev = self.*.tracking_paused;
        self.*.tracking_paused = true;
        let v = self.read_sig(sig_slot, active_calc_slot);
        let el = self.txt(v, 1);
        self.*.tracking_paused = prev;
        return el;
    }

    // --- One-shot, root-isolated Async Tickets ---
    fn start_async(self: UiCore<@s>@s) -> AsyncTicket {
        let sslot = self.*.cur_scope_slot;
        let sid = self.cur_scope_id();
        self.*.next_gen += 1;
        let rg = self.*.next_gen;
        var tslot: i64 = -1;
        if self.*.free_async_slots.len() > 0 {
            self.*.free_async_slots.pop() match { Option.Some(v) => { tslot = v; }, Option.None() => {} };
        }
        let rec = AsyncSlot {
            alive: true,
            completed: false,
            owner_scope_slot: sslot,
            scope_id: sid,
            req_gen: rg,
        };
        if tslot >= 0 && tslot < self.*.async_slots.len() {
            self.*.async_slots[tslot] = rec;
        } else {
            tslot = self.*.async_slots.len();
            if !self.*.async_slots.reserve(tslot + 1) {
                self.*.build_err = AttachErr.AllocFailed;
                return AsyncTicket { root_id: self.*.root_id, scope_id: 0, task_slot: -1, req_gen: 0 };
            }
            self.*.async_slots.try_push(rec) match {
                .ok(()) => {}
                .err(_) => { self.*.build_err = AttachErr.AllocFailed; return AsyncTicket { root_id: self.*.root_id, scope_id: 0, task_slot: -1, req_gen: 0 }; }
            };
        }
        self.*.live_async_slots += 1;
        if sslot >= 0 && sslot < self.*.scopes.len() {
            if !push_i64(self.*.scopes[sslot].async_slots~, tslot) {
                self.*.build_err = AttachErr.AllocFailed;
                return AsyncTicket { root_id: self.*.root_id, scope_id: 0, task_slot: -1, req_gen: 0 };
            }
        }
        return AsyncTicket { root_id: self.*.root_id, scope_id: sid, task_slot: tslot, req_gen: rg };
    }

    fn deliver_async(self: UiCore<@s>@s, ticket: AsyncTicket, value: i64) -> bool {
        // 1. Root isolation check (rejects cross-root misdelivery even when scope_id/req_gen collide!)
        if ticket.root_id != self.*.root_id {
            self.*.metrics.*.cross_root_async_dropped += 1;
            return false;
        }
        if ticket.task_slot < 0 || ticket.task_slot >= self.*.async_slots.len() {
            self.*.metrics.*.late_async_dropped += 1;
            return false;
        }
        let slot = self.*.async_slots[ticket.task_slot];
        if !slot.alive || slot.scope_id != ticket.scope_id || slot.req_gen != ticket.req_gen {
            self.*.metrics.*.late_async_dropped += 1;
            return false;
        }
        // 2. One-shot consumption check (rejects duplicate terminal delivery!)
        if slot.completed {
            self.*.metrics.*.dup_async_dropped += 1;
            return false;
        }
        // 3. Verify owner scope is STILL alive
        if slot.owner_scope_slot < 0 || slot.owner_scope_slot >= self.*.scopes.len() || !self.*.scopes[slot.owner_scope_slot].alive {
            self.*.metrics.*.late_async_dropped += 1;
            return false;
        }
        self.*.async_slots[ticket.task_slot].completed = true;
        self.*.data.*.async_value = value;
        self.*.metrics.*.async_applied += 1;
        return true;
    }

    // --- Verified Focus Management ---
    fn is_focus_alive(self: UiCore<@s>@s, f: FocusTarget) -> bool {
        if f.root_id != self.*.root_id || f.node_slot < 0 || f.node_slot >= self.*.nodes.len() {
            return false;
        }
        return self.*.nodes[f.node_slot].alive && self.*.nodes[f.node_slot].gen == f.node_gen;
    }

    fn set_focus_el(self: UiCore<@s>@s, el: El) {
        let cand = FocusTarget { root_id: el.root_id, node_slot: el.slot, node_gen: el.gen };
        if self.is_focus_alive(cand) {
            self.*.focus = cand;
        }
    }

    fn repair_focus_after_unmount(self: UiCore<@s>@s) {
        if self.is_focus_alive(self.*.focus) { return; }
        // Fallback to verified live trigger node (e.g. Toggle button), or clear to empty_focus!
        if self.is_focus_alive(self.*.trigger_focus) {
            self.*.focus = self.*.trigger_focus;
        } else {
            self.*.focus = empty_focus(self.*.root_id);
        }
    }

    // --- Nodes & Same-Batch-Only Attach ---
    fn alloc_node(self: UiCore<@s>@s, kind: i64, text_val: i64, label_rev: i64) -> El {
        let sslot = self.*.cur_scope_slot;
        if sslot < 0 || sslot >= self.*.scopes.len() || !self.*.scopes[sslot].alive {
            self.*.build_err = AttachErr.CrossBatch;
            return none_el(self.*.root_id);
        }
        self.*.next_gen += 1;
        let gen = self.*.next_gen;
        let sid = self.*.scopes[sslot].scope_id;
        var slot: i64 = -1;
        if self.*.free_nodes.len() > 0 {
            self.*.free_nodes.pop() match { Option.Some(v) => { slot = v; }, Option.None() => {} };
        }
        if slot >= 0 && slot < self.*.nodes.len() {
            self.*.nodes[slot].alive = true;
            self.*.nodes[slot].root_id = self.*.root_id;
            self.*.nodes[slot].owner_scope = sid;
            self.*.nodes[slot].parent_slot = -1;
            self.*.nodes[slot].gen = gen;
            self.*.nodes[slot].kind = kind;
            self.*.nodes[slot].text_val = text_val;
            self.*.nodes[slot].badge_val = 0;
            self.*.nodes[slot].label_rev = label_rev;
            self.*.nodes[slot].cursor_pos = 0;
            self.*.nodes[slot].selected_style = false;
            self.*.nodes[slot].enabled = true;
            self.*.nodes[slot].action_slot = -1;
            self.*.nodes[slot].action_gen = 0;
            self.*.nodes[slot].children.clear();
        } else {
            slot = self.*.nodes.len();
            if !self.*.nodes.reserve(slot + 1) {
                self.*.build_err = AttachErr.AllocFailed;
                return none_el(self.*.root_id);
            }
            self.*.nodes.try_push(Node {
                alive: true,
                root_id: self.*.root_id,
                owner_scope: sid,
                parent_slot: -1,
                gen: gen,
                kind: kind,
                text_val: text_val,
                badge_val: 0,
                label_rev: label_rev,
                cursor_pos: 0,
                selected_style: false,
                enabled: true,
                action_slot: -1,
                action_gen: 0,
                children: Vec.new(),
            }) match {
                .ok(()) => {}
                .err(_) => { self.*.build_err = AttachErr.AllocFailed; return none_el(self.*.root_id); }
            };
        }
        self.*.live_nodes += 1;
        if !push_i64(self.*.scopes[sslot].node_slots~, slot) {
            self.*.build_err = AttachErr.AllocFailed;
            return none_el(self.*.root_id);
        }
        return El { root_id: self.*.root_id, slot: slot, gen: gen };
    }

    // Strict attach: validates root_id, live gen, SAME owner batch (prevents polluting old live tree!),
    // no duplicate parent, and appends to parent.children for real tree traversal!
    fn attach_child(self: UiCore<@s>@s, parent: El, child: El) -> bool {
        if child.slot < 0 { return true; }
        if parent.slot < 0 || parent.slot >= self.*.nodes.len() || !self.*.nodes[parent.slot].alive {
            self.*.build_err = AttachErr.CrossBatch;
            return false;
        }
        if child.root_id != self.*.root_id || child.slot >= self.*.nodes.len() {
            self.*.build_err = AttachErr.CrossRoot;
            return false;
        }
        if !self.*.nodes[child.slot].alive || self.*.nodes[child.slot].gen != child.gen || self.*.nodes[child.slot].root_id != self.*.root_id {
            self.*.build_err = AttachErr.CrossRoot;
            return false;
        }
        // Reject attaching a node owned by a DIFFERENT scope/batch! Keeps live old tree read-only!
        if self.*.nodes[child.slot].owner_scope != self.*.nodes[parent.slot].owner_scope {
            self.*.build_err = AttachErr.CrossBatch;
            return false;
        }
        if self.*.nodes[child.slot].parent_slot >= 0 || child.slot == parent.slot {
            self.*.build_err = AttachErr.DuplicateChild;
            return false;
        }
        if !push_i64(self.*.nodes[parent.slot].children~, child.slot) {
            self.*.build_err = AttachErr.AllocFailed;
            return false;
        }
        self.*.nodes[child.slot].parent_slot = parent.slot;
        return true;
    }

    fn col< #N: usize >(self: UiCore<@s>@s, kids: [El; N]) -> El {
        let parent = self.alloc_node(1, 0, 0);
        if parent.slot < 0 { return parent; }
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
        let parent = self.alloc_node(2, 0, 0);
        if parent.slot < 0 { return parent; }
        var i: i64 = 0;
        while i < i64(N) {
            if !self.attach_child(parent, kids[i]) {
                return none_el(self.*.root_id);
            }
            i += 1;
        }
        return parent;
    }

    fn txt(self: UiCore<@s>@s, text_val: i64, label_rev: i64) -> El { self.alloc_node(3, text_val, label_rev) }
    fn btn(self: UiCore<@s>@s, text_val: i64, label_rev: i64) -> El { self.alloc_node(4, text_val, label_rev) }
    fn none(self: UiCore<@s>@s) -> El { none_el(self.*.root_id) }

    // Real tree traversal counting reachable live nodes (walks root + mounted when subtree + mounted list rows!)
    fn count_reachable_from(self: UiCore<@s>@s, node_slot: i64) -> i64 {
        if node_slot < 0 || node_slot >= self.*.nodes.len() || !self.*.nodes[node_slot].alive {
            return 0;
        }
        var total: i64 = 1;
        let k = self.*.nodes[node_slot].kind;
        if k == 5 && self.*.when_mounted_mode != 0 && self.*.when_mounted_el.slot >= 0 {
            total += self.count_reachable_from(self.*.when_mounted_el.slot);
        } else if k == 6 {
            var r: i64 = 0;
            let rn = self.*.rows.len();
            while r < rn {
                total += self.count_reachable_from(self.*.rows[r].row_el.slot);
                r += 1;
            }
        } else {
            var i: i64 = 0;
            let cn = self.*.nodes[node_slot].children.len();
            while i < cn {
                let cslot = self.*.nodes[node_slot].children[i];
                total += self.count_reachable_from(cslot);
                i += 1;
            }
        }
        return total;
    }
}

// ---------------------------------------------------------------------------
// UiHost<@s>: Mainline-safe Store<T> owners + Atomic Candidate Commit
// ---------------------------------------------------------------------------
impl<@s> UiHost<@s> {
    fn pre_reserve_host_budget(self: UiHost<@s>@s, cap: i64) -> bool {
        if !self.*.free_action_slots.reserve(cap) { return false; }
        return self.*.core.pre_reserve_rollback_budget(cap);
    }

    fn attach_action<F: Fn^() -> ()>(self: UiHost<@s>@s, el: El, f: F) -> El {
        if el.slot < 0 || self.*.core.has_err() { return el; }
        self.*.core.*.next_gen += 1;
        let gen = self.*.core.*.next_gen;

        box_new.<dyn ActionCb, Ctx<@s>>(FnAction { f: f }) match {
            .ok(b) => {
                var aslot: i64 = -1;
                if self.*.free_action_slots.len() > 0 {
                    self.*.free_action_slots.pop() match { Option.Some(v) => { aslot = v; }, Option.None() => {} };
                }
                if aslot < 0 { aslot = self.*.actions.slots.len(); }
                if !self.*.actions.set(aslot, ActionEntry { gen: gen, cb: b }) {
                    self.*.core.*.build_err = AttachErr.AllocFailed;
                    return none_el(self.*.core.*.root_id);
                }
                let sslot = self.*.core.*.cur_scope_slot;
                if sslot >= 0 && sslot < self.*.core.*.scopes.len() {
                    if !push_i64(self.*.core.*.scopes[sslot].action_slots~, aslot) {
                        self.*.actions.erase(aslot);
                        self.*.core.*.build_err = AttachErr.AllocFailed;
                        return none_el(self.*.core.*.root_id);
                    }
                }
                self.*.core.*.nodes[el.slot].action_slot = aslot;
                self.*.core.*.nodes[el.slot].action_gen = gen;
                return el;
            }
            .err(_) => {
                self.*.core.*.build_err = AttachErr.AllocFailed;
                return none_el(self.*.core.*.root_id);
            }
        };
    }

    fn snapshot_hit(self: UiHost<@s>@s, el: El) -> HitTarget {
        let u = self.*.core;
        if el.slot < 0 || el.slot >= u.*.nodes.len() { return empty_hit(u.*.root_id); }
        if u.*.nodes[el.slot].alive && u.*.nodes[el.slot].gen == el.gen {
            return HitTarget {
                root_id: u.*.nodes[el.slot].root_id,
                node_slot: el.slot,
                node_gen: u.*.nodes[el.slot].gen,
                action_slot: u.*.nodes[el.slot].action_slot,
                action_gen: u.*.nodes[el.slot].action_gen,
            };
        }
        return empty_hit(u.*.root_id);
    }

    // Safe revoke ordering (GPT-6 §5):
    // 1. Mark scope dead FIRST
    // 2. Invalidate nodes, reactive edges, Calcs, KeySel readers, Sigs, and async slots
    // 3. ONLY THEN erase Pool actions (runs Drop when visible identity & subs are already dead!)
    // Zero-allocation on pre-reserved freelists!
    fn revoke_scope_slot(self: UiHost<@s>@s, scope_slot: i64) {
        let u = self.*.core;
        if scope_slot < 0 || scope_slot >= u.*.scopes.len() { return; }
        if !u.*.scopes[scope_slot].alive { return; }

        // Step 1: Mark scope dead immediately
        u.*.scopes[scope_slot].alive = false;
        u.*.scopes[scope_slot].scope_id = 0;

        // Step 2a: Cancel owned async tickets
        let n_async = u.*.scopes[scope_slot].async_slots.len();
        var a: i64 = 0;
        while a < n_async {
            let tslot = u.*.scopes[scope_slot].async_slots[a];
            if tslot >= 0 && tslot < u.*.async_slots.len() && u.*.async_slots[tslot].alive {
                u.*.async_slots[tslot].alive = false;
                u.*.async_slots[tslot].completed = true;
                u.*.live_async_slots -= 1;
                _ = push_i64(u.*.free_async_slots~, tslot);
            }
            a += 1;
        }

        // Step 2b: Disconnect real reactive DepEdges, Calcs, KeySel readers, and owned Sigs
        let n_deps = u.*.scopes[scope_slot].dep_slots.len();
        var d: i64 = 0;
        while d < n_deps {
            let dslot = u.*.scopes[scope_slot].dep_slots[d];
            if dslot >= 0 && dslot < u.*.dep_edges.len() && u.*.dep_edges[dslot].alive {
                u.*.dep_edges[dslot].alive = false;
                u.*.live_dep_edges -= 1;
                _ = push_i64(u.*.free_deps~, dslot);
            }
            d += 1;
        }

        let n_calcs = u.*.scopes[scope_slot].calc_slots.len();
        var c: i64 = 0;
        while c < n_calcs {
            let cslot = u.*.scopes[scope_slot].calc_slots[c];
            if cslot >= 0 && cslot < u.*.calcs.len() && u.*.calcs[cslot].alive {
                u.*.calcs[cslot].alive = false;
                u.*.calcs[cslot].dirty = false;
                u.*.live_calcs -= 1;
                _ = push_i64(u.*.free_calcs~, cslot);
            }
            c += 1;
        }

        let n_kr = u.*.scopes[scope_slot].key_reader_slots.len();
        var k: i64 = 0;
        while k < n_kr {
            let kslot = u.*.scopes[scope_slot].key_reader_slots[k];
            if kslot >= 0 && kslot < u.*.key_readers.len() && u.*.key_readers[kslot].alive {
                u.*.key_readers[kslot].alive = false;
                u.*.live_key_readers -= 1;
                _ = push_i64(u.*.free_key_readers~, kslot);
            }
            k += 1;
        }

        let n_sigs = u.*.scopes[scope_slot].sig_slots.len();
        var s: i64 = 0;
        while s < n_sigs {
            let sslot = u.*.scopes[scope_slot].sig_slots[s];
            if sslot >= 0 && sslot < u.*.sigs.len() && u.*.sigs[sslot].alive {
                u.*.sigs[sslot].alive = false;
                u.*.live_sigs -= 1;
                _ = push_i64(u.*.free_sigs~, sslot);
            }
            s += 1;
        }

        // Step 2c: Invalidate owned nodes & bump gen
        let n_nodes = u.*.scopes[scope_slot].node_slots.len();
        var j: i64 = 0;
        while j < n_nodes {
            let nslot = u.*.scopes[scope_slot].node_slots[j];
            if nslot >= 0 && nslot < u.*.nodes.len() && u.*.nodes[nslot].alive {
                u.*.nodes[nslot].alive = false;
                u.*.nodes[nslot].gen += 1;
                u.*.nodes[nslot].action_slot = -1;
                u.*.nodes[nslot].parent_slot = -1;
                u.*.nodes[nslot].children.clear();
                u.*.live_nodes -= 1;
                _ = push_i64(u.*.free_nodes~, nslot);
            }
            j += 1;
        }

        // Step 3: Remove actions from Store -> IMMEDIATE Drop of Box<dyn ActionCb> payloads!
        let n_actions = u.*.scopes[scope_slot].action_slots.len();
        var i: i64 = 0;
        while i < n_actions {
            let aslot = u.*.scopes[scope_slot].action_slots[i];
            if aslot >= 0 && aslot < self.*.actions.slots.len() {
                self.*.actions.erase(aslot);
                _ = push_i64(self.*.free_action_slots~, aslot);
            }
            i += 1;
        }

        // Step 4: Clear scope record & recycle scope slot
        u.*.scopes[scope_slot].node_slots.clear();
        u.*.scopes[scope_slot].action_slots.clear();
        u.*.scopes[scope_slot].dep_slots.clear();
        u.*.scopes[scope_slot].calc_slots.clear();
        u.*.scopes[scope_slot].key_reader_slots.clear();
        u.*.scopes[scope_slot].sig_slots.clear();
        u.*.scopes[scope_slot].async_slots.clear();
        u.*.live_scopes -= 1;
        _ = push_i64(u.*.free_scopes~, scope_slot);
    }

    // Phase-1 Input Dispatch: validates live node + gen + Pool key, guards dispatch_depth!
    fn dispatch_hit(self: UiHost<@s>@s, hit: HitTarget) -> DispatchRes {
        let u = self.*.core;
        if hit.root_id != u.*.root_id || hit.node_slot < 0 || hit.action_slot < 0 {
            return DispatchRes.Revoked;
        }
        if hit.node_slot >= u.*.nodes.len() { return DispatchRes.Revoked; }
        if !u.*.nodes[hit.node_slot].alive || u.*.nodes[hit.node_slot].gen != hit.node_gen || u.*.nodes[hit.node_slot].action_slot != hit.action_slot || u.*.nodes[hit.node_slot].action_gen != hit.action_gen {
            return DispatchRes.Revoked;
        }
        // Reject synchronous re-entrant dispatch if somehow invoked while dispatch_depth > 0
        if u.*.dispatch_depth > 0 { return DispatchRes.Revoked; }
        u.*.dispatch_depth += 1;
        var res = DispatchRes.Revoked;
        self.*.actions.get(hit.action_slot) match {
            Option.Some(entry) => {
                if entry.*.gen == hit.action_gen {
                    entry.*.cb.call();
                    res = DispatchRes.Fired;
                }
            }
            Option.None() => {}
        };
        u.*.dispatch_depth -= 1;
        return res;
    }

    fn register_when<F: Fn^(i64) -> El>(self: UiHost<@s>@s, f: F) -> El {
        let slot = self.*.core.alloc_node(5, 0, 0);
        if slot.slot < 0 { return slot; }
        self.*.core.*.when_slot_node = slot.slot;
        box_new.<dyn BranchBuilder, Ctx<@s>>(FnBranch { f: f }) match {
            .ok(b) => {
                if !self.*.branches.set(0, b) {
                    self.*.core.*.build_err = AttachErr.AllocFailed;
                    return none_el(self.*.core.*.root_id);
                }
            }
            .err(_) => {
                self.*.core.*.build_err = AttachErr.AllocFailed;
                return none_el(self.*.core.*.root_id);
            }
        };
        return slot;
    }

    fn register_list<F: Fn^(ItemRec) -> El>(self: UiHost<@s>@s, f: F) -> El {
        let slot = self.*.core.alloc_node(6, 0, 0);
        if slot.slot < 0 { return slot; }
        self.*.core.*.list_slot_node = slot.slot;
        box_new.<dyn RowBuilder, Ctx<@s>>(FnRow { f: f }) match {
            .ok(b) => {
                if !self.*.row_builders.set(0, b) {
                    self.*.core.*.build_err = AttachErr.AllocFailed;
                    return none_el(self.*.core.*.root_id);
                }
            }
            .err(_) => {
                self.*.core.*.build_err = AttachErr.AllocFailed;
                return none_el(self.*.core.*.root_id);
            }
        };
        return slot;
    }

    // Prepare branch candidate WITHOUT touching committed live branch A!
    fn prepare_branch(self: UiHost<@s>@s, want_mode: i64) -> BranchCandidate {
        let u = self.*.core;
        let cand = u.alloc_scope();
        if cand < 0 {
            return BranchCandidate {
                ok: false, scope_slot: -1, root_el: none_el(u.*.root_id),
                close_btn_hit: empty_hit(u.*.root_id), focus: empty_focus(u.*.root_id),
                async_ticket: AsyncTicket { root_id: u.*.root_id, scope_id: 0, task_slot: -1, req_gen: 0 },
            };
        }
        let prev = u.*.cur_scope_slot;
        u.*.cur_scope_slot = cand;
        u.*.build_err = AttachErr.None;
        u.*.cand_btn_hit = empty_hit(u.*.root_id);
        u.*.cand_async_ticket = AsyncTicket { root_id: u.*.root_id, scope_id: 0, task_slot: -1, req_gen: 0 };

        var built = none_el(u.*.root_id);
        self.*.branches.get(0) match {
            Option.Some(b) => { built = b.*.build(want_mode); }
            Option.None() => { u.*.build_err = AttachErr.AllocFailed; }
        };
        u.*.cur_scope_slot = prev;

        if u.has_err() || built.slot < 0 {
            u.*.build_err = AttachErr.None;
            u.*.metrics.*.rollbacks += 1;
            self.revoke_scope_slot(cand);
            return BranchCandidate {
                ok: false, scope_slot: -1, root_el: none_el(u.*.root_id),
                close_btn_hit: empty_hit(u.*.root_id), focus: empty_focus(u.*.root_id),
                async_ticket: AsyncTicket { root_id: u.*.root_id, scope_id: 0, task_slot: -1, req_gen: 0 },
            };
        }
        return BranchCandidate {
            ok: true,
            scope_slot: cand,
            root_el: built,
            close_btn_hit: u.*.cand_btn_hit,
            focus: FocusTarget { root_id: built.root_id, node_slot: built.slot, node_gen: built.gen },
            async_ticket: u.*.cand_async_ticket,
        };
    }

    // Reconcile branch (0=closed, 1=Branch A, 2=Branch B) with live A -> failing B rollback!
    fn reconcile_when(self: UiHost<@s>@s) -> bool {
        let u = self.*.core;
        let want_mode = u.*.data.*.branch_mode;
        if want_mode == u.*.when_mounted_mode { return true; }
        if want_mode == 0 {
            let old = u.*.when_active_scope_slot;
            u.*.when_active_scope_slot = -1;
            u.*.when_mounted_mode = 0;
            u.*.when_mounted_el = none_el(u.*.root_id);
            u.*.when_branch_btn_hit = empty_hit(u.*.root_id);
            self.revoke_scope_slot(old);
            u.repair_focus_after_unmount();
            return true;
        }
        let cand = self.prepare_branch(want_mode);
        if !cand.ok {
            // Keep committed branch_mode & live Branch A untouched!
            u.*.data.*.branch_mode = u.*.when_mounted_mode;
            return false;
        }
        // Atomic swap -> publish candidate -> revoke old branch scope!
        let old = u.*.when_active_scope_slot;
        u.*.when_active_scope_slot = cand.scope_slot;
        u.*.when_mounted_mode = want_mode;
        u.*.when_mounted_el = cand.root_el;
        u.*.when_branch_btn_hit = cand.close_btn_hit;
        u.*.when_last_async = cand.async_ticket;
        u.*.focus = cand.focus;
        self.revoke_scope_slot(old);
        return true;
    }

    // Arbitrary-order stable-key overlap virtual list reconcile!
    // Supports arbitrary reorder, deletion, undo, variable window size (5 -> 64 -> 5),
    // real visible content updates, and whole-window atomic candidate rollback!
    fn reconcile_list_from(self: UiHost<@s>@s, top: i64, win_size: i64, items: Vec<ItemRec>^) -> bool {
        let u = self.*.core;
        let total = items.len();
        var actual_top = top;
        if actual_top < 0 { actual_top = 0; }
        var count = win_size;
        if actual_top >= total {
            count = 0;
        } else if actual_top + count > total {
            count = total - actual_top;
        }

        let old_n = u.*.rows.len();
        var keep: Vec<bool> = Vec.new();
        if !keep.reserve(old_n) { return false; }
        var k0: i64 = 0;
        while k0 < old_n {
            keep.try_push(false) match { .ok(()) => {}, .err(_) => { return false; } };
            k0 += 1;
        }

        var next_rows: Vec<VisibleRow> = Vec.new();
        var fresh_flags: Vec<bool> = Vec.new();
        if !next_rows.reserve(count) || !fresh_flags.reserve(count) { return false; }

        // Phase 1: Prepare entire candidate window (old visible rows stay 100% untouched!)
        var i: i64 = 0;
        while i < count {
            let item = items[actual_top + i];
            // Search existing live window by stable biz_key (works under ANY reorder/delete/insert!)
            var match_j: i64 = -1;
            var j: i64 = 0;
            while j < old_n {
                if !keep[j] && u.*.rows[j].biz_key == item.biz_key && u.*.rows[j].scope_slot >= 0 {
                    match_j = j;
                    break;
                }
                j += 1;
            }

            if match_j >= 0 {
                keep[match_j] = true;
                let reused = u.*.rows[match_j];
                next_rows.try_push(reused) match { .ok(()) => {}, .err(_) => { return false; } };
                fresh_flags.try_push(false) match { .ok(()) => {}, .err(_) => { return false; } };
            } else {
                let sc = u.alloc_scope();
                if sc < 0 {
                    // Roll back ALL freshly built candidate rows so far!
                    var q: i64 = 0;
                    while q < next_rows.len() {
                        if fresh_flags[q] { self.revoke_scope_slot(next_rows[q].scope_slot); }
                        q += 1;
                    }
                    u.*.metrics.*.rollbacks += 1;
                    return false;
                }
                let prev = u.*.cur_scope_slot;
                u.*.cur_scope_slot = sc;
                u.*.build_err = AttachErr.None;
                u.*.cand_txt_slot = -1;
                u.*.cand_btn_slot = -1;
                u.*.cand_text_sig = -1;

                var el = none_el(u.*.root_id);
                self.*.row_builders.get(0) match {
                    Option.Some(b) => { el = b.*.build_row(item); }
                    Option.None() => { u.*.build_err = AttachErr.AllocFailed; }
                };
                u.*.cur_scope_slot = prev;

                let hit = self.snapshot_hit(el);
                if u.has_err() || el.slot < 0 || el.root_id != u.*.root_id || hit.action_slot < 0 ||
                   u.*.nodes[el.slot].owner_scope != u.*.scopes[sc].scope_id {
                    u.*.build_err = AttachErr.None;
                    u.*.metrics.*.rollbacks += 1;
                    self.revoke_scope_slot(sc);
                    var q: i64 = 0;
                    while q < next_rows.len() {
                        if fresh_flags[q] { self.revoke_scope_slot(next_rows[q].scope_slot); }
                        q += 1;
                    }
                    return false;
                }
                let vr = VisibleRow {
                    biz_key: item.biz_key,
                    content_rev: item.content_rev,
                    scope_slot: sc,
                    row_el: el,
                    txt_slot: u.*.cand_txt_slot,
                    btn_slot: u.*.cand_btn_slot,
                    hit: hit,
                    text_sig: u.*.cand_text_sig,
                };
                next_rows.try_push(vr) match { .ok(()) => {}, .err(_) => { return false; } };
                fresh_flags.try_push(true) match { .ok(()) => {}, .err(_) => { return false; } };
            }
            i += 1;
        }

        // Pre-reserve publish & eviction buffers BEFORE Phase 2 mutates any reused row!
        var evicted_scopes: Vec<i64> = Vec.new();
        if !evicted_scopes.reserve(old_n) || !u.*.rows.reserve(count) {
            var q: i64 = 0;
            while q < next_rows.len() {
                if fresh_flags[q] { self.revoke_scope_slot(next_rows[q].scope_slot); }
                q += 1;
            }
            u.*.metrics.*.rollbacks += 1;
            return false;
        }

        // Phase 2: All candidate rows succeeded & publish buffers reserved!
        // Update REAL visible properties on reused rows (text_val, cursor_pos, btn label_rev, Sig -> Calc -> badge_val).
        u.batch_begin();
        var u_i: i64 = 0;
        while u_i < count {
            let item = items[actual_top + u_i];
            if !fresh_flags[u_i] && next_rows[u_i].content_rev != item.content_rev {
                let ts = next_rows[u_i].txt_slot;
                let bs = next_rows[u_i].btn_slot;
                if ts >= 0 && ts < u.*.nodes.len() && u.*.nodes[ts].alive {
                    u.*.nodes[ts].text_val = item.text_code;
                    u.*.nodes[ts].cursor_pos = item.cursor_pos;
                    u.*.nodes[ts].label_rev = item.content_rev;
                }
                if bs >= 0 && bs < u.*.nodes.len() && u.*.nodes[bs].alive {
                    u.*.nodes[bs].label_rev = item.content_rev;
                }
                // Drive reactive Sig -> Calc -> Node badge_val!
                u.write_sig(next_rows[u_i].text_sig, item.text_code);
                next_rows[u_i].content_rev = item.content_rev;
                u.*.metrics.*.row_updates += 1;
            }
            u_i += 1;
        }
        u.batch_end();

        // Phase 3: Infallible atomic publish of new window, then revoke ONLY evicted old rows & repair focus!
        var e_i: i64 = 0;
        while e_i < old_n {
            if !keep[e_i] && u.*.rows[e_i].scope_slot >= 0 {
                _ = push_i64(evicted_scopes~, u.*.rows[e_i].scope_slot);
            }
            e_i += 1;
        }

        u.*.rows.clear();
        var p_i: i64 = 0;
        while p_i < count {
            _ = u.*.rows.try_push(next_rows[p_i]);
            p_i += 1;
        }

        var r_i: i64 = 0;
        while r_i < evicted_scopes.len() {
            self.revoke_scope_slot(evicted_scopes[r_i]);
            r_i += 1;
        }
        u.repair_focus_after_unmount();
        return true;
    }

    // Cross-boundary `tent` commit: atomically validates version conflict + buffer budget + list/UI candidate!
    // On conflict or build failure: discards entire draft, preserves external commit & committed_ver!
    fn commit_tent(self: UiHost<@s>@s) -> bool {
        let u = self.*.core;
        if !u.*.data.*.tent.active { return false; }

        // 1. Version conflict check (external concurrent commit occurred!)
        if u.*.data.*.tent.base_ver != u.*.data.*.committed_ver {
            u.*.data.abort_tent();
            u.*.metrics.*.rollbacks += 1;
            return false;
        }

        // 2. Pre-reserve committed items capacity BEFORE preparing UI candidate!
        let dn = u.*.data.*.tent.items.len();
        if !u.*.data.*.items.reserve(dn) {
            u.*.data.abort_tent();
            u.*.metrics.*.rollbacks += 1;
            return false;
        }

        // 3. Prepare & validate entire candidate UI window against draft items BEFORE mutating committed data!
        let draft_top = u.*.data.*.tent.scroll_top;
        let win_sz = u.*.data.*.win_size;
        if !self.reconcile_list_from(draft_top, win_sz, u.*.data.*.tent.items^) {
            // Candidate failed (e.g. row 3 failed) -> abort ENTIRE tent (scalar + list + selection)!
            u.*.data.abort_tent();
            return false;
        }

        // 4. Single infallible atomic publish of scalar + list + selected_key + KeySel!
        u.*.data.*.scalar_x = u.*.data.*.tent.scalar_x;
        u.*.data.*.scroll_top = draft_top;
        u.*.data.*.selected_key = u.*.data.*.tent.selected_key;
        u.*.data.*.items.clear();
        var i: i64 = 0;
        while i < dn {
            _ = u.*.data.*.items.try_push(u.*.data.*.tent.items[i]);
            i += 1;
        }
        u.*.data.*.committed_ver += 1;
        u.*.data.abort_tent();

        u.set_keysel(u.*.data.*.selected_key);
        u.*.metrics.*.commit_publishes += 1;
        return true;
    }

    // Phase-2 Commit: drains ordered CmdInbox queue, reconciles branch + list + KeySel!
    fn commit(self: UiHost<@s>@s) -> bool {
        let u = self.*.core;
        // Drain ordered command queue (preserves exact click sequence: 2 toggles -> open then close!)
        let qn = u.*.inbox.*.queue.len();
        var qi: i64 = 0;
        while qi < qn {
            let cmd = u.*.inbox.*.queue[qi];
            cmd.kind match {
                CmdKind.ToggleBranch => {
                    if u.*.data.*.branch_mode == 0 {
                        u.*.data.*.branch_mode = 1;
                    } else {
                        u.*.data.*.branch_mode = 0;
                    }
                }
                CmdKind.SwitchBranchB => {
                    u.*.data.*.branch_mode = 2;
                }
                CmdKind.CloseBranch => {
                    u.*.data.*.branch_mode = 0;
                }
                CmdKind.SelectRow => {
                    u.*.data.*.selected_key = cmd.arg0;
                }
                CmdKind.EditRow => {
                    _ = u.*.data.edit_item(cmd.arg0, cmd.arg1, 4);
                }
            };
            qi += 1;
        }
        u.*.inbox.*.queue.clear();

        if !self.reconcile_when() { return false; }
        if !self.reconcile_list_from(u.*.data.*.scroll_top, u.*.data.*.win_size, u.*.data.*.items^) {
            return false;
        }
        u.set_keysel(u.*.data.*.selected_key);
        u.*.metrics.*.commit_publishes += 1;
        return true;
    }

    fn shutdown(self: UiHost<@s>@s) {
        let u = self.*.core;
        let wsc = u.*.when_active_scope_slot;
        u.*.when_active_scope_slot = -1;
        u.*.when_mounted_mode = 0;
        u.*.when_mounted_el = none_el(u.*.root_id);
        self.revoke_scope_slot(wsc);

        var r_i: i64 = 0;
        let rn = u.*.rows.len();
        var row_scopes: Vec<i64> = Vec.new();
        _ = row_scopes.reserve(rn);
        while r_i < rn {
            _ = push_i64(row_scopes~, u.*.rows[r_i].scope_slot);
            r_i += 1;
        }
        u.*.rows.clear();
        var k: i64 = 0;
        while k < row_scopes.len() {
            self.revoke_scope_slot(row_scopes[k]);
            k += 1;
        }

        let rsc = u.*.root_scope_slot;
        u.*.root_scope_slot = -1;
        self.revoke_scope_slot(rsc);

        // Clean app-level prefix sig if allocated
        if u.*.sig_prefix >= 0 && u.*.sig_prefix < u.*.sigs.len() && u.*.sigs[u.*.sig_prefix].alive {
            u.*.sigs[u.*.sig_prefix].alive = false;
            u.*.live_sigs -= 1;
        }
        u.*.focus = empty_focus(u.*.root_id);
        self.*.branches.erase(0);
        self.*.row_builders.erase(0);
    }
}

// ---------------------------------------------------------------------------
// Realistic Form-B Panel Constructor (uses ONLY restricted CmdInbox@s in callbacks!)
// ---------------------------------------------------------------------------
struct MountedPanel {
    root: El,
    toggle_el: El,
    toggle_hit: HitTarget,
}

fn mount_inspector<@s>(h: UiHost<@s>@s, show_hint: bool) -> MountedPanel {
    let u = h.*.core;
    let m = u.*.metrics;
    let data = u.*.data;
    let inbox = u.*.inbox;

    let root_sc = u.alloc_scope();
    u.*.root_scope_slot = root_sc;
    u.*.cur_scope_slot = root_sc;

    // Root toggle button — callback ONLY holds CmdInbox@s (CANNOT capture UiHost or re-enter!)
    m.*.live_guards += 1;
    let root_guard = ResGuard { m: m };
    let toggle_btn = h.attach_action(u.btn(1000, 1), move () => {
        let _ = root_guard.m;
        m.*.cb_fires += 1;
        _ = inbox.*.push_cmd(QueuedCmd { kind: CmdKind.ToggleBranch, arg0: 0, arg1: 0 });
    });
    let toggle_hit = h.snapshot_hit(toggle_btn);
    u.*.trigger_focus = FocusTarget { root_id: toggle_btn.root_id, node_slot: toggle_btn.slot, node_gen: toggle_btn.gen };
    u.set_focus_el(toggle_btn);

    // Delayed `when` branch builder supporting live Branch A (mode=1) -> Branch B (mode=2) switch!
    let when_slot = h.register_when(move (mode: i64) => {
        m.*.branch_builds += 1;
        u.*.cand_async_ticket = u.start_async();

        m.*.live_guards += 1;
        let close_guard = ResGuard { m: m };
        let close_btn = h.attach_action(u.btn(mode * 100, mode), move () => {
            let _ = close_guard.m;
            m.*.cb_fires += 10;
            _ = inbox.*.push_cmd(QueuedCmd { kind: CmdKind.CloseBranch, arg0: 0, arg1: 0 });
        });
        u.*.cand_btn_hit = h.snapshot_hit(close_btn);

        // Demonstrate `nox`: read prefix_sig untracked while keeping owner scope!
        let hint_el = u.nox_read_sig_and_alloc_node(u.*.sig_prefix, -1);

        if mode == 2 && data.*.inject_fail_branch_b {
            u.*.build_err = AttachErr.InjectedFail;
            return u.none();
        }
        return u.row([ hint_el, close_btn ]);
    });

    // Delayed virtual `list` row builder with REAL Sig -> Calc -> Node Attr & KeySel!
    let list_slot = h.register_list(move (item: ItemRec) => {
        m.*.row_builds += 1;
        if data.*.inject_fail_row_key == item.biz_key {
            u.*.build_err = AttachErr.InjectedFail;
            return u.none();
        }
        let txt_el = u.txt(item.text_code, item.content_rev);
        if txt_el.slot >= 0 {
            u.*.nodes[txt_el.slot].cursor_pos = item.cursor_pos;
        }
        let btn_el = u.btn(item.biz_key, item.content_rev);

        // Wire real row text Sig -> Calc -> btn_el.badge_val & btn_el.enabled!
        let text_sig = u.alloc_sig(item.text_code, true);
        _ = u.bind_badge_calc(btn_el, u.*.sig_prefix, text_sig);

        let row_el = u.row([ txt_el, btn_el ]);
        // Wire real KeySel keyed subscription on row_el!
        _ = u.watch_keysel(item.biz_key, row_el);

        m.*.live_guards += 1;
        let row_guard = ResGuard { m: m };
        let bkey = item.biz_key;
        let attached = h.attach_action(row_el, move () => {
            let _ = row_guard.m;
            m.*.cb_fires += 100;
            _ = inbox.*.push_cmd(QueuedCmd { kind: CmdKind.SelectRow, arg0: bkey, arg1: 0 });
        });

        u.*.cand_txt_slot = txt_el.slot;
        u.*.cand_btn_slot = btn_el.slot;
        u.*.cand_text_sig = text_sig;
        return attached;
    });

    let root = u.col([
        u.row([ u.txt(0, 1), toggle_btn ]),
        if show_hint { u.txt(99, 1) } else { u.none() },
        when_slot,
        list_slot,
    ]);
    u.*.root_el = root;
    return MountedPanel { root: root, toggle_el: toggle_btn, toggle_hit: toggle_hit };
}

fn make_core<@s>(root_id: i64, m: Metrics@s, data: AppData@s, inbox: CmdInbox@s) -> UiCore<@s> {
    return UiCore {
        root_id: root_id,
        metrics: m,
        data: data,
        inbox: inbox,
        next_gen: 0,
        next_scope_id: 0,
        cur_scope_slot: -1,
        tracking_paused: false,
        batch_depth: 0,
        dispatch_depth: 0,
        build_err: AttachErr.None,
        focus: empty_focus(root_id),
        trigger_focus: empty_focus(root_id),
        nodes: Vec.new(),
        free_nodes: Vec.new(),
        live_nodes: 0,
        scopes: Vec.new(),
        free_scopes: Vec.new(),
        live_scopes: 0,
        sigs: Vec.new(),
        free_sigs: Vec.new(),
        live_sigs: 0,
        dep_edges: Vec.new(),
        free_deps: Vec.new(),
        live_dep_edges: 0,
        calcs: Vec.new(),
        free_calcs: Vec.new(),
        live_calcs: 0,
        key_readers: Vec.new(),
        free_key_readers: Vec.new(),
        live_key_readers: 0,
        keysel_current: -1,
        sig_prefix: -1,
        async_slots: Vec.new(),
        free_async_slots: Vec.new(),
        live_async_slots: 0,
        root_scope_slot: -1,
        root_el: none_el(root_id),
        when_slot_node: -1,
        when_active_scope_slot: -1,
        when_mounted_mode: 0,
        when_mounted_el: none_el(root_id),
        when_branch_btn_hit: empty_hit(root_id),
        when_last_async: AsyncTicket { root_id: root_id, scope_id: 0, task_slot: -1, req_gen: 0 },
        list_slot_node: -1,
        rows: Vec.new(),
        cand_btn_hit: empty_hit(root_id),
        cand_async_ticket: AsyncTicket { root_id: root_id, scope_id: 0, task_slot: -1, req_gen: 0 },
        cand_txt_slot: -1,
        cand_btn_slot: -1,
        cand_text_sig: -1,
    };
}

// ---------------------------------------------------------------------------
// End-to-End Acceptance Suite (ALL 4 Acceptance Tests from v0.5.3/review.md §7!)
// ---------------------------------------------------------------------------
fn main() -> i32 {
    outer: {
        let m = Metrics {
            live_guards: 0, total_drops: 0, cb_fires: 0,
            branch_builds: 0, row_builds: 0, row_updates: 0,
            calc_runs: 0, attr_publishes: 0, keysel_notifies: 0,
            rollbacks: 0, late_async_dropped: 0, cross_root_async_dropped: 0,
            dup_async_dropped: 0, async_applied: 0, commit_publishes: 0,
        }@outer;

        let data = AppData {
            committed_ver: 1,
            scalar_x: 10,
            prefix_val: 1,
            selected_key: -1,
            scroll_top: 0,
            win_size: 5,
            branch_mode: 0,
            async_value: 0,
            inject_fail_branch_b: false,
            inject_fail_row_key: -1,
            items: Vec.new(),
            undo: UndoSnap { valid: false, idx: 0, item: ItemRec { biz_key: -1, text_code: 0, cursor_pos: 0, content_rev: 0 }, prev_selected: -1 },
            tent: TentDraft { active: false, base_ver: 0, scalar_x: 0, selected_key: -1, scroll_top: 0, items: Vec.new() },
        }@outer;

        // Populate 100 editable items (biz_key = 100..199, text_code = 1000..1099)
        var init_i: i64 = 0;
        while init_i < 100 {
            if !data.*.push_item(ItemRec {
                biz_key: 100 + init_i,
                text_code: 1000 + init_i,
                cursor_pos: 2,
                content_rev: 1,
            }) { return 1; }
            init_i += 1;
        }

        let inbox1 = CmdInbox { queue: Vec.new() }@outer;
        let inbox2 = CmdInbox { queue: Vec.new() }@outer;

        let core1: UiCore<@outer>@outer = make_core(1, m, data, inbox1)@outer;
        let core2: UiCore<@outer>@outer = make_core(2, m, data, inbox2)@outer;
        let h1: UiHost<@outer>@outer = UiHost {
            core: core1,
            actions: Store.new(),
            free_action_slots: Vec.new(),
            branches: Store.new(),
            row_builders: Store.new(),
        }@outer;
        let h2: UiHost<@outer>@outer = UiHost {
            core: core2,
            actions: Store.new(),
            free_action_slots: Vec.new(),
            branches: Store.new(),
            row_builders: Store.new(),
        }@outer;

        // Pre-reserve rollback budgets (zero allocation during rollback!)
        if !h1.pre_reserve_host_budget(256) || !h2.pre_reserve_host_budget(32) { return 2; }
        core1.*.sig_prefix = core1.alloc_sig(1, false);

        // =====================================================================
        // MOUNT ROOT 1 & ROOT 2 (always allocate scope before any node!)
        // =====================================================================
        let panel = mount_inspector(h1, true);
        if panel.root.slot < 0 || core1.has_err() { return 10; }
        if !h1.commit() { return 11; }

        let r2_sc = core2.alloc_scope();
        core2.*.root_scope_slot = r2_sc;
        core2.*.cur_scope_slot = r2_sc;
        let foreign_el = core2.txt(777, 1);

        // Verify real tree walk sees root(7) + 5 rows * 3 nodes = 22 live reachable nodes!
        if core1.count_reachable_from(panel.root.slot) != 22 || core1.*.live_nodes != 22 { return 12; }

        // =====================================================================
        // CHECK 0: Same-batch-only attach (cross-root, duplicate, AND old-tree protection!)
        // =====================================================================
        let test_sc = core1.alloc_scope();
        core1.*.cur_scope_slot = test_sc;
        // (a) Cross-root rejected
        _ = core1.col([ foreign_el ]);
        core1.*.build_err match { AttachErr.CrossRoot => { core1.*.build_err = AttachErr.None; }, _ => { return 13; } };
        // (b) Duplicate child rejected
        let d_el = core1.txt(888, 1);
        _ = core1.col([ d_el, d_el ]);
        core1.*.build_err match { AttachErr.DuplicateChild => { core1.*.build_err = AttachErr.None; }, _ => { return 14; } };
        // (c) Attaching live panel.root from another scope MUST be rejected BEFORE mutating panel.root.parent_slot!
        _ = core1.col([ panel.root, foreign_el ]);
        core1.*.build_err match { AttachErr.CrossBatch => { core1.*.build_err = AttachErr.None; }, _ => { return 15; } };
        h1.revoke_scope_slot(test_sc);
        core1.*.cur_scope_slot = core1.*.root_scope_slot;
        // panel.root.parent_slot MUST STILL BE -1 (unpolluted)!
        if core1.*.nodes[panel.root.slot].parent_slot != -1 { return 16; }

        // =====================================================================
        // ACCEPTANCE TEST 1 (GPT-6 §7 #1):
        // Select row A (biz_key=101) -> scroll 1 row ([0,5)->[1,6)) -> edit A ->
        // reorder A (index 1 -> index 3) -> delete A -> undo A!
        // Verify ACTUAL instance, text, badge, selection, cursor, old actions & live focus!
        // =====================================================================
        let row0_hit = core1.*.rows[0].hit;
        let rowA_initial = core1.*.rows[1]; // biz_key = 101
        if rowA_initial.biz_key != 101 { return 20; }

        // Select row A via real click + focus it!
        h1.dispatch_hit(rowA_initial.hit) match { DispatchRes.Fired => {}, _ => { return 21; } };
        core1.set_focus_el(rowA_initial.row_el);
        let ks_before = m.*.keysel_notifies;
        if !h1.commit() { return 22; }
        // KeySel notified ONLY 1 reader (101), and actual node.selected_style == true!
        if m.*.keysel_notifies != ks_before + 1 { return 23; }
        if !core1.*.nodes[rowA_initial.row_el.slot].selected_style { return 24; }
        if core1.*.nodes[core1.*.rows[0].row_el.slot].selected_style { return 25; }

        // Scroll 1 row: [0,5) -> [1,6). MUST reuse 4 rows, build EXACTLY 1, drop EXACTLY 1!
        let rb1 = m.*.row_builds;
        let td1 = m.*.total_drops;
        data.*.scroll_top = 1;
        if !h1.commit() { return 26; }
        if m.*.row_builds != rb1 + 1 || m.*.total_drops != td1 + 1 { return 27; }
        // Row A moved to visual slot 0 with EXACT SAME instance (scope_slot, node_gen, hit)!
        if core1.*.rows[0].biz_key != 101 || core1.*.rows[0].scope_slot != rowA_initial.scope_slot || core1.*.rows[0].row_el.gen != rowA_initial.row_el.gen { return 28; }
        // Evicted key 100 old hit MUST be Revoked; reused row A old hit MUST STILL Fire!
        h1.dispatch_hit(row0_hit) match { DispatchRes.Revoked => {}, _ => { return 29; } };
        h1.dispatch_hit(rowA_initial.hit) match { DispatchRes.Fired => {}, _ => { return 30; } };
        if !h1.commit() { return 31; }

        // Edit row A (text 1001 -> 1055, cursor 2 -> 4): check ACTUAL node text, cursor, btn label_rev & badge!
        if !data.*.edit_item(101, 1055, 4) { return 32; }
        if !h1.commit() { return 33; }
        let rowA_after_edit = core1.*.rows[0];
        if core1.*.nodes[rowA_after_edit.txt_slot].text_val != 1055 { return 34; }
        if core1.*.nodes[rowA_after_edit.txt_slot].cursor_pos != 4 { return 35; }
        if core1.*.nodes[rowA_after_edit.btn_slot].label_rev != 2 { return 36; }
        // Calc badge = prefix(1)*100 + 1055 = 1155, enabled = (1155 % 2 == 0) == false!
        if core1.*.nodes[rowA_after_edit.btn_slot].badge_val != 1155 || core1.*.nodes[rowA_after_edit.btn_slot].enabled { return 37; }

        // Reorder row A from index 1 -> index 3 (inside window [1,6)) -> 0 rebuilds, 0 drops, SAME instance & focus!
        let rb_reord = m.*.row_builds;
        let td_reord = m.*.total_drops;
        if !data.*.move_item(1, 3) { return 38; }
        if !h1.commit() { return 39; }
        if m.*.row_builds != rb_reord || m.*.total_drops != td_reord { return 40; }
        // Row A is now at visual slot 2 (index 3 - scroll_top 1 = 2), SAME instance, text, cursor, selection & focus!
        let rowA_reord = core1.*.rows[2];
        if rowA_reord.biz_key != 101 || rowA_reord.scope_slot != rowA_initial.scope_slot || rowA_reord.row_el.gen != rowA_initial.row_el.gen { return 41; }
        if core1.*.nodes[rowA_reord.txt_slot].text_val != 1055 || core1.*.nodes[rowA_reord.txt_slot].cursor_pos != 4 { return 42; }
        if !core1.*.nodes[rowA_reord.row_el.slot].selected_style || !core1.is_focus_alive(core1.*.focus) || core1.*.focus.node_gen != rowA_initial.row_el.gen { return 43; }

        // Delete row A (with undo): A immediately dropped, old hit Revoked, focus repaired to LIVE trigger node!
        let td_del = m.*.total_drops;
        if !data.*.delete_item_with_undo(101) { return 44; }
        if !h1.commit() { return 45; }
        if m.*.total_drops != td_del + 1 { return 46; }
        h1.dispatch_hit(rowA_initial.hit) match { DispatchRes.Revoked => {}, _ => { return 47; } };
        if !core1.is_focus_alive(core1.*.focus) || core1.*.focus.node_slot != panel.toggle_el.slot { return 48; }

        // Undo delete: committed_ver strictly monotonic, A restored with text 1055 & cursor 4 & selected!
        let ver_before_undo = data.*.committed_ver;
        if !data.*.undo_delete() || data.*.committed_ver <= ver_before_undo { return 49; }
        if !h1.commit() { return 50; }
        let rowA_undone = core1.*.rows[2];
        if rowA_undone.biz_key != 101 || core1.*.nodes[rowA_undone.txt_slot].text_val != 1055 || core1.*.nodes[rowA_undone.txt_slot].cursor_pos != 4 { return 51; }
        if !core1.*.nodes[rowA_undone.row_el.slot].selected_style { return 52; }

        // =====================================================================
        // ACCEPTANCE TEST 2 (GPT-6 §7 #2):
        // Sig -> Calc -> Attr with batch coalescing (1 publish for 3 writes),
        // KeySel notifies ONLY old & new readers, last-reader unmount frees real dep edges & buckets,
        // and `nox` pauses tracking while preserving owner scope!
        // =====================================================================
        let cr_b = m.*.calc_runs;
        let ap_b = m.*.attr_publishes;
        core1.batch_begin();
        core1.write_sig(core1.*.sig_prefix, 2);
        core1.write_sig(core1.*.sig_prefix, 3);
        core1.write_sig(core1.*.sig_prefix, 4);
        // Nothing computed yet inside batch!
        if m.*.calc_runs != cr_b || m.*.attr_publishes != ap_b { return 55; }
        core1.batch_end();
        // Exactly 5 mounted row Calcs ran ONCE each (NOT 3*5 = 15!), publishing final prefix=4!
        if m.*.calc_runs != cr_b + 5 || m.*.attr_publishes != ap_b + 5 { return 56; }
        // Verify row A's ACTUAL button badge == 4*100 + 1055 = 1455!
        if core1.*.nodes[core1.*.rows[2].btn_slot].badge_val != 1455 { return 57; }

        // KeySel switch from 101 -> 102: notifies ONLY 2 readers (not all 5 rows)!
        let ks2 = m.*.keysel_notifies;
        core1.set_keysel(102);
        data.*.selected_key = 102;
        if m.*.keysel_notifies != ks2 + 2 { return 58; }
        if core1.*.nodes[core1.*.rows[2].row_el.slot].selected_style { return 59; }
        // Row 102 is at visual slot 0 (index 1 after moving 101 to index 3!)
        if core1.*.rows[0].biz_key != 102 || !core1.*.nodes[core1.*.rows[0].row_el.slot].selected_style { return 60; }

        // Verify genuine `nox` with a REAL live active_calc_slot (0):
        // Paired control: normal read_sig(sig_prefix, 0) DOES add +1 DepEdge;
        // nox_read_sig_and_alloc_node(sig_prefix, 0) reads live value 4, adds 0 DepEdges,
        // and owns the allocated node under the branch scope so unmount frees it!
        if core1.*.live_dep_edges != 10 || core1.*.live_key_readers != 5 { return 61; }
        let nox_sc = core1.alloc_scope();
        core1.*.cur_scope_slot = nox_sc;
        let tracked_val = core1.read_sig(core1.*.sig_prefix, 0);
        if tracked_val != 4 || core1.*.live_dep_edges != 11 { return 110; } // tracked read ADDED 1 DepEdge!
        let nox_el = core1.nox_read_sig_and_alloc_node(core1.*.sig_prefix, 0);
        if nox_el.slot < 0 || core1.*.nodes[nox_el.slot].text_val != 4 || core1.*.live_dep_edges != 11 { return 111; } // nox added 0 DepEdges!
        h1.revoke_scope_slot(nox_sc);
        core1.*.cur_scope_slot = core1.*.root_scope_slot;
        // Both the tracked edge and the nox-owned node MUST be immediately freed!
        if core1.*.live_dep_edges != 10 || core1.*.nodes[nox_el.slot].alive { return 112; }

        // Also test CONSECUTIVE CLICKS (2 clicks before commit -> open then close = stays closed!)
        let f_before = m.*.cb_fires;
        _ = h1.dispatch_hit(panel.toggle_hit);
        _ = h1.dispatch_hit(panel.toggle_hit);
        if m.*.cb_fires != f_before + 2 || !h1.commit() || core1.*.when_mounted_mode != 0 { return 62; }

        // Now open Branch A cleanly (1 click -> mode 1), test async one-shot + cross-root + live A -> failing B switch!
        _ = h1.dispatch_hit(panel.toggle_hit);
        if !h1.commit() || core1.*.when_mounted_mode != 1 { return 63; }
        if core1.*.live_dep_edges != 10 { return 64; }
        // Reachable tree now includes Branch A (22 + 3 = 25 nodes)!
        if core1.count_reachable_from(panel.root.slot) != 25 { return 65; }

        // Async one-shot & cross-root isolation!
        let t1 = core1.*.when_last_async;
        if !core1.deliver_async(t1, 77) || data.*.async_value != 77 { return 66; }
        // Duplicate delivery of SAME terminal ticket MUST BE REJECTED!
        if core1.deliver_async(t1, 88) || data.*.async_value != 77 || m.*.dup_async_dropped != 1 { return 67; }
        // Cross-root ticket from core2 MUST BE REJECTED by core1!
        let t2 = core2.start_async();
        if core1.deliver_async(t2, 99) || data.*.async_value != 77 || m.*.cross_root_async_dropped != 1 { return 68; }

        // Live Branch A -> Failing Branch B switch: Branch A MUST STAY MOUNTED, FOCUSED & CLICKABLE!
        let branchA_hit = core1.*.when_branch_btn_hit;
        let branchA_focus = core1.*.focus;
        let branchA_scope = core1.*.when_active_scope_slot;
        data.*.inject_fail_branch_b = true;
        data.*.branch_mode = 2;
        if h1.commit() { return 69; } // MUST fail & rollback Branch B!
        if core1.*.when_mounted_mode != 1 || core1.*.when_active_scope_slot != branchA_scope { return 70; }
        if !core1.is_focus_alive(core1.*.focus) || core1.*.focus.node_gen != branchA_focus.node_gen { return 71; }
        // Branch A's Close button STILL WORKS and closes Branch A, restoring focus to live trigger_focus!
        data.*.inject_fail_branch_b = false;
        h1.dispatch_hit(branchA_hit) match { DispatchRes.Fired => {}, _ => { return 72; } };
        if !h1.commit() || core1.*.when_mounted_mode != 0 { return 73; }
        if !core1.is_focus_alive(core1.*.focus) || core1.*.focus.node_slot != panel.toggle_el.slot { return 74; }
        // After closing Branch A, its `nox`-allocated hint node was ALSO properly freed (back to 22 nodes)!
        if core1.*.live_nodes != 22 { return 75; }

        // =====================================================================
        // ACCEPTANCE TEST 3 (GPT-6 §7 #3):
        // Cross-boundary `tent` (scalar + list + selected_key):
        // (a) External concurrent commit conflict -> draft discarded, external commit preserved, ver never regresses
        // (b) Both failure shapes inside tent: reuse-2-fail-last (top=4, fail 108) AND fresh-window fail row 3 (top=6, fail 108)
        // (c) Clean tent commit -> 1 single atomic publish, old hit & evicted KeySel reader cannot fire/notify
        // =====================================================================
        // (a) Version conflict
        if !data.*.begin_tent() { return 80; }
        data.*.tent.scalar_x = 999;
        data.*.tent.selected_key = 104;
        data.*.tent.items[0].text_code = 8888;
        // Simulate external concurrent commit before tent_commit!
        data.*.scalar_x = 55;
        data.*.committed_ver += 1;
        let ext_ver = data.*.committed_ver;
        if h1.commit_tent() { return 81; } // MUST reject conflict!
        if data.*.scalar_x != 55 || data.*.selected_key != 102 || data.*.committed_ver != ext_ver { return 82; }

        // (b) Both failure shapes inside tent: [4, 6] failing at key 108
        let saved_rows_gen0 = core1.*.rows[0].row_el.gen;
        let saved_ver_b = data.*.committed_ver;
        let saved_scalar_b = data.*.scalar_x;
        let saved_sel_b = data.*.selected_key;
        let saved_live_nodes = core1.*.live_nodes;
        let saved_live_deps = core1.*.live_dep_edges;
        let saved_live_kr = core1.*.live_key_readers;

        for fail_top in [4, 6] {
            if !data.*.begin_tent() { return 83; }
            data.*.tent.scalar_x = 777;
            data.*.tent.selected_key = 108;
            data.*.tent.scroll_top = fail_top;
            data.*.inject_fail_row_key = 108;
            if h1.commit_tent() { return 84; } // MUST fail & rollback EVERYTHING!
            if data.*.scalar_x != saved_scalar_b || data.*.selected_key != saved_sel_b || data.*.committed_ver != saved_ver_b { return 85; }
            if core1.*.rows[0].row_el.gen != saved_rows_gen0 || core1.*.live_nodes != saved_live_nodes { return 86; }
            if core1.*.live_dep_edges != saved_live_deps || core1.*.live_key_readers != saved_live_kr { return 87; }
            // Old row 0 (102) STILL clickable & visible text intact!
            h1.dispatch_hit(core1.*.rows[0].hit) match { DispatchRes.Fired => {}, _ => { return 88; } };
            core1.*.inbox.*.queue.clear();
        }

        // (c) Clear fault & retry clean tent commit -> EXACTLY 1 atomic publish!
        data.*.inject_fail_row_key = -1;
        if !data.*.begin_tent() { return 89; }
        data.*.tent.scalar_x = 777;
        data.*.tent.selected_key = 108;
        data.*.tent.scroll_top = 6;
        let pub_before = m.*.commit_publishes;
        let old_row0_hit_before_tent = core1.*.rows[0].hit;
        if !h1.commit_tent() { return 90; }
        if m.*.commit_publishes != pub_before + 1 { return 91; }
        if data.*.scalar_x != 777 || data.*.selected_key != 108 || data.*.committed_ver != saved_ver_b + 1 { return 92; }
        if core1.*.rows[2].biz_key != 108 || !core1.*.nodes[core1.*.rows[2].row_el.slot].selected_style { return 93; }
        // Pre-tent hit is now Revoked!
        h1.dispatch_hit(old_row0_hit_before_tent) match { DispatchRes.Revoked => {}, _ => { return 94; } };
        // Evicted key 102's last reader was unmounted: switching KeySel 108 -> 102 notifies ONLY 108 (1 notify, NOT 2!)
        let ks_evict = m.*.keysel_notifies;
        core1.set_keysel(102);
        if m.*.keysel_notifies != ks_evict + 1 { return 113; }
        // Switch back 102 -> 108 notifies ONLY 108 (1 notify)!
        core1.set_keysel(108);
        if m.*.keysel_notifies != ks_evict + 2 { return 114; }

        // =====================================================================
        // PEAK-TO-SMALL MEMORY SPIKE CHECK (GPT-6 §5: 5 -> 64 -> 5 rows!)
        // Live counts MUST return strictly to exact 5-row baseline;
        // retained high-water slot capacity stays bounded at 64-row peak (never grows on repeat!).
        // =====================================================================
        data.*.scroll_top = 0;
        data.*.win_size = 64;
        if !h1.commit() { return 95; }
        if core1.*.rows.len() != 64 || core1.*.live_key_readers != 64 || core1.*.live_dep_edges != 128 || h1.*.actions.pool.len() != 65 { return 96; }

        let peak_nodes_cap = core1.*.nodes.len();
        let peak_deps_cap = core1.*.dep_edges.len();
        let peak_kr_cap = core1.*.key_readers.len();

        // Shrink back to 5 rows -> ALL 59 evicted rows, edges, calcs, readers & actions IMMEDIATELY freed!
        data.*.win_size = 5;
        if !h1.commit() { return 97; }
        if core1.*.rows.len() != 5 || core1.*.live_key_readers != 5 || core1.*.live_dep_edges != 10 || h1.*.actions.pool.len() != 6 { return 98; }

        // Repeat 64 -> 5 spike again: retained slot counts MUST NOT grow past first peak!
        data.*.win_size = 64;
        if !h1.commit() { return 99; }
        data.*.win_size = 5;
        if !h1.commit() { return 100; }
        if core1.*.nodes.len() != peak_nodes_cap || core1.*.dep_edges.len() != peak_deps_cap || core1.*.key_readers.len() != peak_kr_cap { return 101; }

        // =====================================================================
        // CLEAN SHUTDOWN OF BOTH ROOTS: ZERO live nodes, scopes, edges, readers, actions, guards!
        // =====================================================================
        h1.shutdown();
        h2.shutdown();
        if core1.*.live_nodes != 0 || core1.*.live_scopes != 0 || core1.*.live_dep_edges != 0 || core1.*.live_calcs != 0 || core1.*.live_key_readers != 0 || core1.*.live_sigs != 0 || core1.*.live_async_slots != 0 { return 102; }
        if core2.*.live_nodes != 0 || core2.*.live_scopes != 0 || core2.*.live_async_slots != 0 { return 103; }
        if h1.*.actions.pool.len() != 0 || m.*.live_guards != 0 { return 104; }
    }
    return 0;
}
