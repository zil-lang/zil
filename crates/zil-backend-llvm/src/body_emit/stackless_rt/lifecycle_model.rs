//! Exhaustive BFS state-space model checker for the unified two-token async task
//! lifecycle and capacity state machine (`task.rs` + `group.rs`).
//!
//! Verifies all legal interleavings of reservation, start, execution finish,
//! handle drop, scope walking (`groupwalk`), quiescence window (`window`),
//! scope draining, and cross-scope / cross-generation slot reuse for both
//! `--no-heap` and host modes, asserting zero stale-handle ABA, exact capacity
//! conservation, single result drop, and zero premature physical reuse.

use std::collections::{HashSet, VecDeque};

const Q_QUIESCED: u8 = 1;
const Q_HANDLE_REL: u8 = 4;
const Q_RECLAIMABLE: u8 = 8;
const Q_EXEC_CLOSING: u8 = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum ExecPc {
    None,
    Running,
    PostState,  // st=Ready, mark_pending done, optional drop_result done; before mark_q
    HostPostEc, // host mode only: set EXEC_CLOSING (16), saw HANDLE_REL==0; before setting QUIESCED (1)
    Done,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum HandlePc {
    None,
    Alive,
    PostDropRes, // hd=1, optional drop_result done
    PostHd2,     // hd=2, sc.det=1; before after_det (the exact old ABA pause point!)
    HostWaitQ, // host mode only: saw EXEC_CLOSING (16), released group, waiting for QUIESCED (1) before setting RECLAIMABLE (8)
    Done,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct TaskSlot {
    used: u8, // 0=free, 1=active, 2=reserved
    gen_id: u8,
    scope: Option<u8>,
    linked: bool,
    st_ready: bool,
    hd: u8,
    rc_dropped: u8,
    q_p: u8,
    has_grp: bool,
    grp_released: bool,
}

impl TaskSlot {
    fn empty() -> Self {
        Self {
            used: 0,
            gen_id: 0,
            scope: None,
            linked: false,
            st_ready: false,
            hd: 0,
            rc_dropped: 0,
            q_p: 0,
            has_grp: false,
            grp_released: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct ThreadRef {
    pc_exec: ExecPc,
    exec_gen: u8,
    pc_handle: HandlePc,
    handle_gen: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct ScopeState {
    used: u8, // 1=open, 2=draining, 0=dropped
    busy: u8,
    det: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct NoHeapState {
    slot: TaskSlot,
    scopes: [ScopeState; 2],
    next_gen: u8,
    max_gens: u8,
    avail: i8,
    reserved: i8,
    active: i8,
    pending: i8,
    // Active execution & handle actors (up to 2 generations so stale actors can overlap a new gen!)
    actors: [ThreadRef; 2],
}

impl NoHeapState {
    fn initial(max_gens: u8) -> Self {
        Self {
            slot: TaskSlot::empty(),
            scopes: [
                ScopeState {
                    used: 1,
                    busy: 0,
                    det: false,
                },
                ScopeState {
                    used: 1,
                    busy: 0,
                    det: false,
                },
            ],
            next_gen: 1,
            max_gens,
            avail: 1,
            reserved: 0,
            active: 0,
            pending: 0,
            actors: [
                ThreadRef {
                    pc_exec: ExecPc::None,
                    exec_gen: 0,
                    pc_handle: HandlePc::None,
                    handle_gen: 0,
                },
                ThreadRef {
                    pc_exec: ExecPc::None,
                    exec_gen: 0,
                    pc_handle: HandlePc::None,
                    handle_gen: 0,
                },
            ],
        }
    }

    fn check_invariants(&self, check_reclaimable_bit: bool) {
        assert!(
            self.avail >= 0 && self.avail <= 1,
            "avail out of bounds: {self:?}"
        );
        assert!(
            self.reserved >= 0 && self.active >= 0 && self.pending >= 0,
            "neg count: {self:?}"
        );
        assert_eq!(
            self.avail + self.reserved + self.active + self.pending,
            1,
            "capacity conservation violated: {self:?}"
        );
        if check_reclaimable_bit {
            // Physical slot & group capacity are released atomically together under --no-heap:
            // avail == 1 iff physical slot is free (used == 0)!
            assert_eq!(
                self.avail == 1,
                self.slot.used == 0,
                "avail/slot desync: {self:?}"
            );
        }
        // Zero stale-handle / stale-exec overlap with a reused slot!
        for a in &self.actors {
            if !matches!(a.pc_exec, ExecPc::None | ExecPc::Done) {
                assert_eq!(
                    self.slot.used, 1,
                    "exec actor running on non-active slot: {self:?}"
                );
                assert_eq!(
                    self.slot.gen_id, a.exec_gen,
                    "ABA VIOLATION: exec actor gen {} touching slot gen {}: {self:?}",
                    a.exec_gen, self.slot.gen_id
                );
            }
            if !matches!(a.pc_handle, HandlePc::None | HandlePc::Done) {
                assert_eq!(
                    self.slot.used, 1,
                    "handle actor running on non-active slot: {self:?}"
                );
                assert_eq!(
                    self.slot.gen_id, a.handle_gen,
                    "ABA VIOLATION: stale handle gen {} touching slot gen {}: {self:?}",
                    a.handle_gen, self.slot.gen_id
                );
            }
        }
        assert!(self.slot.rc_dropped <= 1, "double result drop: {self:?}");
    }

    fn reclaim_slot_if_ready(&mut self, use_reclaimable_bit: bool) -> bool {
        if self.slot.used != 1 || !self.slot.linked {
            return false;
        }
        let Some(si) = self.slot.scope else {
            return false;
        };
        let sc = self.scopes[si as usize];
        if sc.used != 1 || sc.busy != 0 || !sc.det {
            return false;
        }
        let ready = if use_reclaimable_bit {
            (self.slot.q_p & Q_RECLAIMABLE) != 0
        } else {
            // Legacy buggy predicate: hd == 2 && (q_p & 1) != 0
            self.slot.hd == 2 && (self.slot.q_p & Q_QUIESCED) != 0
        };
        if !ready {
            return false;
        }
        self.slot.linked = false;
        self.slot.scope = None;
        if self.slot.has_grp && !self.slot.grp_released {
            self.slot.grp_released = true;
            self.pending -= 1;
            self.avail += 1;
        }
        self.slot.used = 0;
        true
    }

    fn release_group_and_slot_locked(&mut self, use_reclaimable_bit: bool) {
        let can_unlink = self.slot.linked
            && self.slot.scope.is_some_and(|si| {
                let sc = self.scopes[si as usize];
                sc.used == 1 && sc.busy == 0
            });
        if can_unlink {
            self.slot.linked = false;
            self.slot.scope = None;
            if self.slot.has_grp && !self.slot.grp_released {
                self.slot.grp_released = true;
                self.pending -= 1;
                self.avail += 1;
            }
            self.slot.used = 0;
        } else if use_reclaimable_bit {
            self.slot.q_p |= Q_RECLAIMABLE;
        } else {
            // Legacy behavior released group even when unlink failed
            if self.slot.has_grp && !self.slot.grp_released {
                self.slot.grp_released = true;
                self.pending -= 1;
                self.avail += 1;
            }
        }
    }
}

fn explore_noheap(use_reclaimable_bit: bool) -> Result<usize, String> {
    let init = NoHeapState::initial(2);
    let mut visited: HashSet<NoHeapState> = HashSet::new();
    let mut queue: VecDeque<NoHeapState> = VecDeque::new();
    visited.insert(init);
    queue.push_back(init);

    while let Some(st) = queue.pop_front() {
        let res = std::panic::catch_unwind(|| st.check_invariants(use_reclaimable_bit));
        if let Err(e) = res {
            let msg = e
                .downcast_ref::<String>()
                .cloned()
                .or_else(|| e.downcast_ref::<&str>().map(|s| (*s).to_string()))
                .unwrap_or_else(|| "invariant panic".to_string());
            return Err(msg);
        }

        let mut push = |nxt: NoHeapState| {
            if visited.insert(nxt) {
                queue.push_back(nxt);
            }
        };

        // 1. try_reserve(G)
        if st.next_gen <= st.max_gens && st.slot.used != 2 {
            let mut nxt = st;
            if nxt.avail <= 0 {
                let _ = nxt.reclaim_slot_if_ready(use_reclaimable_bit);
            }
            if nxt.avail > 0 {
                nxt.avail -= 1;
                if nxt.slot.used != 0 {
                    let _ = nxt.reclaim_slot_if_ready(use_reclaimable_bit);
                }
                if nxt.slot.used == 0 {
                    nxt.slot.used = 2;
                    nxt.slot.has_grp = true;
                    nxt.reserved += 1;
                } else {
                    nxt.avail += 1;
                }
            }
            push(nxt);
        }

        // 2. reservation_drop
        if st.slot.used == 2 {
            let mut nxt = st;
            nxt.slot.used = 0;
            nxt.slot.has_grp = false;
            nxt.reserved -= 1;
            nxt.avail += 1;
            push(nxt);
        }

        // 3. start reserved task on open scope si (0 or 1)
        if st.slot.used == 2 && st.next_gen <= st.max_gens {
            for si in 0..2u8 {
                if st.scopes[si as usize].used == 1 {
                    let mut nxt = st;
                    let g = nxt.next_gen;
                    nxt.next_gen += 1;
                    nxt.reserved -= 1;
                    nxt.active += 1;
                    nxt.slot = TaskSlot {
                        used: 1,
                        gen_id: g,
                        scope: Some(si),
                        linked: true,
                        st_ready: false,
                        hd: 0,
                        rc_dropped: 0,
                        q_p: 0,
                        has_grp: true,
                        grp_released: false,
                    };
                    let idx = (g - 1) as usize;
                    nxt.actors[idx] = ThreadRef {
                        pc_exec: ExecPc::Running,
                        exec_gen: g,
                        pc_handle: HandlePc::Alive,
                        handle_gen: g,
                    };
                    push(nxt);
                }
            }
        }

        // 4. Advance any exec actor
        for ai in 0..2 {
            match st.actors[ai].pc_exec {
                ExecPc::Running => {
                    let mut nxt = st;
                    nxt.active -= 1;
                    nxt.pending += 1;
                    nxt.slot.st_ready = true;
                    if nxt.slot.hd != 0 && nxt.slot.rc_dropped == 0 {
                        nxt.slot.rc_dropped = 1;
                    }
                    nxt.actors[ai].pc_exec = ExecPc::PostState;
                    push(nxt);
                }
                ExecPc::PostState => {
                    let mut nxt = st;
                    let prev_q = nxt.slot.q_p;
                    nxt.slot.q_p |= Q_QUIESCED;
                    let do_teardown = if use_reclaimable_bit {
                        (prev_q & Q_HANDLE_REL) != 0
                    } else {
                        nxt.slot.hd == 2
                    };
                    if do_teardown {
                        nxt.release_group_and_slot_locked(use_reclaimable_bit);
                    }
                    nxt.actors[ai].pc_exec = ExecPc::Done;
                    push(nxt);
                }
                ExecPc::None | ExecPc::HostPostEc | ExecPc::Done => {}
            }
        }

        // 5. Advance any handle actor
        for ai in 0..2 {
            match st.actors[ai].pc_handle {
                HandlePc::Alive => {
                    let mut nxt = st;
                    nxt.slot.hd = 1;
                    if nxt.slot.st_ready && nxt.slot.rc_dropped == 0 {
                        nxt.slot.rc_dropped = 1;
                    }
                    nxt.actors[ai].pc_handle = HandlePc::PostDropRes;
                    push(nxt);
                }
                HandlePc::PostDropRes => {
                    let mut nxt = st;
                    nxt.slot.hd = 2;
                    if let Some(si) = nxt.slot.scope {
                        nxt.scopes[si as usize].det = true;
                    }
                    nxt.actors[ai].pc_handle = HandlePc::PostHd2;
                    push(nxt);
                }
                HandlePc::PostHd2 => {
                    let mut nxt = st;
                    let prev_q = nxt.slot.q_p;
                    if use_reclaimable_bit {
                        nxt.slot.q_p |= Q_HANDLE_REL;
                    }
                    if (prev_q & Q_QUIESCED) != 0 {
                        nxt.release_group_and_slot_locked(use_reclaimable_bit);
                    }
                    nxt.actors[ai].pc_handle = HandlePc::Done;
                    push(nxt);
                }
                HandlePc::None | HandlePc::HostWaitQ | HandlePc::Done => {}
            }
        }

        // 6. Scope walk_enter / walk_exit (`groupwalk`)
        for si in 0..2usize {
            if st.scopes[si].used == 1 && st.scopes[si].busy == 0 {
                let mut nxt = st;
                nxt.scopes[si].busy = 1;
                push(nxt);
            }
            if st.scopes[si].used == 1 && st.scopes[si].busy == 1 {
                let mut nxt = st;
                nxt.scopes[si].busy = 0;
                if use_reclaimable_bit
                    && nxt.scopes[si].det
                    && nxt.slot.used == 1
                    && nxt.slot.linked
                    && nxt.slot.scope == Some(si as u8)
                    && (nxt.slot.q_p & Q_RECLAIMABLE) != 0
                {
                    nxt.slot.linked = false;
                    nxt.slot.scope = None;
                    if nxt.slot.has_grp && !nxt.slot.grp_released {
                        nxt.slot.grp_released = true;
                        nxt.pending -= 1;
                        nxt.avail += 1;
                    }
                    nxt.slot.used = 0;
                }
                push(nxt);
            }
        }

        // 7. Scope drain (structured concurrency: only once all handles for tasks in that scope finished drop_handle)
        for si in 0..2u8 {
            if st.scopes[si as usize].used == 1 && st.scopes[si as usize].busy == 0 {
                let handles_in_scope_done = st.actors.iter().all(|a| {
                    if st.slot.used == 1
                        && st.slot.scope == Some(si)
                        && a.handle_gen == st.slot.gen_id
                    {
                        matches!(a.pc_handle, HandlePc::None | HandlePc::Done)
                    } else {
                        true
                    }
                });
                let exec_quiesced = !(st.slot.used == 1
                    && st.slot.linked
                    && st.slot.scope == Some(si)
                    && (st.slot.q_p & Q_QUIESCED) == 0);
                if handles_in_scope_done && exec_quiesced {
                    let mut nxt = st;
                    nxt.scopes[si as usize].used = 0;
                    if nxt.slot.used == 1 && nxt.slot.linked && nxt.slot.scope == Some(si) {
                        nxt.slot.linked = false;
                        nxt.slot.scope = None;
                        if nxt.slot.rc_dropped == 0 {
                            nxt.slot.rc_dropped = 1;
                        }
                        if nxt.slot.has_grp && !nxt.slot.grp_released {
                            nxt.slot.grp_released = true;
                            nxt.pending -= 1;
                            nxt.avail += 1;
                        }
                        nxt.slot.used = 0;
                    }
                    push(nxt);
                }
            }
        }
    }
    Ok(visited.len())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct HostState {
    slot: TaskSlot,
    recycled: bool,
    det_hint: bool,
    next_gen: u8,
    avail: i8,
    active: i8,
    pending: i8,
    actors: [ThreadRef; 2],
}

impl HostState {
    fn initial() -> Self {
        Self {
            slot: TaskSlot::empty(),
            recycled: false,
            det_hint: false,
            next_gen: 1,
            avail: 1,
            active: 0,
            pending: 0,
            actors: [
                ThreadRef {
                    pc_exec: ExecPc::None,
                    exec_gen: 0,
                    pc_handle: HandlePc::None,
                    handle_gen: 0,
                },
                ThreadRef {
                    pc_exec: ExecPc::None,
                    exec_gen: 0,
                    pc_handle: HandlePc::None,
                    handle_gen: 0,
                },
            ],
        }
    }

    fn check_invariants(&self) {
        assert!(
            self.avail >= 0 && self.avail <= 1,
            "host avail out of bounds: {self:?}"
        );
        assert_eq!(
            self.avail + self.active + self.pending,
            1,
            "host capacity conservation violated: {self:?}"
        );
        for a in &self.actors {
            if !matches!(a.pc_exec, ExecPc::None | ExecPc::Done) {
                assert!(
                    !self.recycled && self.slot.used == 1 && self.slot.gen_id == a.exec_gen,
                    "HOST ABA VIOLATION: exec gen {} vs slot gen {} recycled={}: {self:?}",
                    a.exec_gen,
                    self.slot.gen_id,
                    self.recycled
                );
            }
            if !matches!(a.pc_handle, HandlePc::None | HandlePc::Done) {
                assert!(
                    !self.recycled && self.slot.used == 1 && self.slot.gen_id == a.handle_gen,
                    "HOST ABA VIOLATION: handle gen {} vs slot gen {} recycled={}: {self:?}",
                    a.handle_gen,
                    self.slot.gen_id,
                    self.recycled
                );
            }
        }
    }
}

fn explore_host(use_reclaimable_bit: bool) -> Result<usize, String> {
    let init = HostState::initial();
    let mut visited: HashSet<HostState> = HashSet::new();
    let mut queue: VecDeque<HostState> = VecDeque::new();
    visited.insert(init);
    queue.push_back(init);

    while let Some(st) = queue.pop_front() {
        let res = std::panic::catch_unwind(|| st.check_invariants());
        if let Err(e) = res {
            let msg = e
                .downcast_ref::<String>()
                .cloned()
                .or_else(|| e.downcast_ref::<&str>().map(|s| (*s).to_string()))
                .unwrap_or_else(|| "invariant panic".to_string());
            return Err(msg);
        }
        let mut push = |nxt: HostState| {
            if visited.insert(nxt) {
                queue.push_back(nxt);
            }
        };

        // 1. Spawn new generation (either initial or popping recycled block)
        if st.next_gen <= 2 && st.avail > 0 && (st.slot.used == 0 || st.recycled) {
            let mut nxt = st;
            let g = nxt.next_gen;
            nxt.next_gen += 1;
            nxt.avail -= 1;
            nxt.active += 1;
            nxt.recycled = false;
            nxt.slot = TaskSlot {
                used: 1,
                gen_id: g,
                scope: Some(0),
                linked: true,
                st_ready: false,
                hd: 0,
                rc_dropped: 0,
                q_p: 0,
                has_grp: true,
                grp_released: false,
            };
            nxt.actors[(g - 1) as usize] = ThreadRef {
                pc_exec: ExecPc::Running,
                exec_gen: g,
                pc_handle: HandlePc::Alive,
                handle_gen: g,
            };
            push(nxt);
        }

        // 2. Host sweep_loop: unified requires (q_p & Q_RECLAIMABLE) != 0; legacy checked hd == 2 && (q_p & 1) != 0.
        let sweep_ready = if use_reclaimable_bit {
            (st.slot.q_p & Q_RECLAIMABLE) != 0
        } else {
            st.slot.hd == 2 && (st.slot.q_p & Q_QUIESCED) != 0
        };
        if st.det_hint && st.slot.used == 1 && st.slot.linked && sweep_ready {
            let mut nxt = st;
            nxt.slot.linked = false;
            nxt.recycled = true;
            nxt.det_hint = false;
            push(nxt);
        }

        // 3. Exec actor steps (exact host mark_q)
        for ai in 0..2 {
            match st.actors[ai].pc_exec {
                ExecPc::Running => {
                    let mut nxt = st;
                    nxt.active -= 1;
                    nxt.pending += 1;
                    nxt.slot.st_ready = true;
                    if nxt.slot.hd != 0 && nxt.slot.rc_dropped == 0 {
                        nxt.slot.rc_dropped = 1;
                    }
                    nxt.actors[ai].pc_exec = ExecPc::PostState;
                    push(nxt);
                }
                ExecPc::PostState => {
                    let mut nxt = st;
                    let prev_ec = nxt.slot.q_p;
                    nxt.slot.q_p |= Q_EXEC_CLOSING;
                    let handle_done = if use_reclaimable_bit {
                        (prev_ec & Q_HANDLE_REL) != 0
                    } else {
                        nxt.slot.hd == 2
                    };
                    if handle_done {
                        assert!(!nxt.slot.grp_released, "double release_group");
                        nxt.slot.grp_released = true;
                        nxt.pending -= 1;
                        nxt.avail += 1;
                        nxt.slot.q_p |= Q_QUIESCED | Q_RECLAIMABLE;
                        nxt.actors[ai].pc_exec = ExecPc::Done;
                    } else {
                        nxt.actors[ai].pc_exec = ExecPc::HostPostEc;
                    }
                    push(nxt);
                }
                ExecPc::HostPostEc => {
                    let mut nxt = st;
                    nxt.slot.q_p |= Q_QUIESCED;
                    nxt.actors[ai].pc_exec = ExecPc::Done;
                    push(nxt);
                }
                ExecPc::None | ExecPc::Done => {}
            }
        }

        // 4. Handle actor steps (exact host after_det)
        for ai in 0..2 {
            match st.actors[ai].pc_handle {
                HandlePc::Alive => {
                    let mut nxt = st;
                    nxt.slot.hd = 1;
                    if nxt.slot.st_ready && nxt.slot.rc_dropped == 0 {
                        nxt.slot.rc_dropped = 1;
                    }
                    nxt.actors[ai].pc_handle = HandlePc::PostDropRes;
                    push(nxt);
                }
                HandlePc::PostDropRes => {
                    let mut nxt = st;
                    nxt.slot.hd = 2;
                    nxt.det_hint = true;
                    nxt.actors[ai].pc_handle = HandlePc::PostHd2;
                    push(nxt);
                }
                HandlePc::PostHd2 => {
                    let mut nxt = st;
                    let prev_dh = nxt.slot.q_p;
                    nxt.slot.q_p |= Q_HANDLE_REL;
                    if (prev_dh & Q_EXEC_CLOSING) != 0 {
                        if use_reclaimable_bit {
                            assert!(!nxt.slot.grp_released, "double release_group");
                        }
                        if !nxt.slot.grp_released {
                            nxt.slot.grp_released = true;
                            nxt.pending -= 1;
                            nxt.avail += 1;
                        }
                        nxt.actors[ai].pc_handle = HandlePc::HostWaitQ;
                    } else {
                        nxt.actors[ai].pc_handle = HandlePc::Done;
                    }
                    push(nxt);
                }
                HandlePc::HostWaitQ => {
                    if (st.slot.q_p & Q_QUIESCED) != 0 {
                        let mut nxt = st;
                        nxt.slot.q_p |= Q_RECLAIMABLE;
                        nxt.actors[ai].pc_handle = HandlePc::Done;
                        push(nxt);
                    }
                }
                HandlePc::None | HandlePc::Done => {}
            }
        }
    }
    Ok(visited.len())
}

#[test]
fn noheap_two_token_state_space_exhaustive_invariants() {
    let states = explore_noheap(true)
        .expect("unified two-token no-heap state machine must satisfy all invariants");
    assert!(
        states >= 200,
        "expected rich reachable no-heap state space, got only {states} states"
    );
}

#[test]
fn noheap_legacy_hd2_predicate_is_caught_by_model_checker() {
    let err = explore_noheap(false)
        .expect_err("legacy hd==2 && q_p&1 predicate MUST fail model check on stale-handle ABA");
    assert!(
        err.contains("ABA VIOLATION")
            || err.contains("avail/slot")
            || err.contains("non-active slot"),
        "unexpected model-checker error: {err}"
    );
}

#[test]
fn host_two_token_state_space_exhaustive_invariants() {
    let states = explore_host(true)
        .expect("unified two-token host state machine must satisfy all invariants");
    assert!(
        states >= 30,
        "expected rich reachable host state space, got only {states} states"
    );
}

#[test]
fn host_legacy_hd2_predicate_is_caught_by_model_checker() {
    let err = explore_host(false)
        .expect_err("legacy host hd==2 && q_p&1 sweep predicate MUST fail on stale-handle ABA");
    assert!(
        err.contains("HOST ABA VIOLATION"),
        "unexpected host model-checker error: {err}"
    );
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum ProducerPc {
    /// Node is still armed in the wait source (timer heap / park bucket / io entry).
    Armed,
    /// Producer holds the wait-source lock and has loaded `%w` from the node.
    LockedLoadedW,
    /// Producer pinned `waker->in_flight` under the wait-source lock (fixed protocol only).
    LockedPinned,
    /// Producer completed step 1 of unlink (either touching node next/prev in the fixed order,
    /// or prematurely publishing `in_list = 0` in the buggy order), still holding the lock.
    LockedUnlinkMid,
    /// Producer cleared node active flag (`hi=-1`/`in_list=0`/`io_sl=0`) and unlocked;
    /// about to call `__zil_async_waker_wake(%w)`.
    UnlockedBeforeWake,
    /// Producer finished `__zil_async_waker_wake(%w)`; about to call `__zil_async_waker_unpin(%w)`.
    AfterWakeBeforeUnpin,
    Done,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum TaskFinishPc {
    Running,
    /// Executing `__zil_async_node_disarm` on wait node 0.
    DisarmNode0,
    /// Executing `__zil_async_node_disarm` on wait node 1.
    DisarmNode1,
    /// Coroutine `drop_fn` frees the heap-allocated frame containing both `%__zil_wait_node`s
    /// (happens BEFORE `__zil_async_waker_wait_quiesce`!).
    DropFrameFreeNodes,
    /// Waiting in `__zil_async_waker_wait_quiesce` (fixed protocol only).
    WaitQuiesce,
    /// Published `QUIESCED | RECLAIMABLE`; scope thread may now `free(task)`.
    Quiesced,
    /// Scope drain freed `%__zil_async_task` (and its embedded `%__zil_waker`).
    Freed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct WakerPinState {
    /// Two concurrent wait sources (e.g., timer + park/cancel in `select`).
    node_active: [bool; 2],
    lock_held: [bool; 2],
    prod_pc: [ProducerPc; 2],
    in_flight: u8,
    nodes_freed: bool,
    task_pc: TaskFinishPc,
}

fn explore_waker_inflight_quiesce(
    use_pin_protocol: bool,
    publish_before_unlink: bool,
) -> Result<usize, String> {
    let init = WakerPinState {
        node_active: [true, true],
        lock_held: [false, false],
        prod_pc: [ProducerPc::Armed, ProducerPc::Armed],
        in_flight: 0,
        nodes_freed: false,
        task_pc: TaskFinishPc::Running,
    };
    let mut visited = HashSet::new();
    let mut q = VecDeque::new();
    visited.insert(init);
    q.push_back(init);

    while let Some(st) = q.pop_front() {
        let mut nexts = Vec::new();
        let mut push = |nxt: WakerPinState| {
            nexts.push(nxt);
        };

        // Producers 0 and 1 (timer pop_expired / park wake_addr / io_reactor).
        for pi in 0..2 {
            match st.prod_pc[pi] {
                ProducerPc::Armed => {
                    if !st.lock_held[pi] {
                        let mut nxt = st;
                        if nxt.node_active[pi] {
                            if st.nodes_freed {
                                return Err(format!(
                                    "WAIT_NODE UAF on load_w (producer {pi}): {st:?}"
                                ));
                            }
                            nxt.lock_held[pi] = true;
                            nxt.prod_pc[pi] = ProducerPc::LockedLoadedW;
                        } else {
                            // Already disarmed by task before producer locked.
                            nxt.prod_pc[pi] = ProducerPc::Done;
                        }
                        push(nxt);
                    }
                }
                ProducerPc::LockedLoadedW => {
                    if use_pin_protocol {
                        if st.task_pc == TaskFinishPc::Freed {
                            return Err(format!("WAKER UAF on pin (producer {pi}): {st:?}"));
                        }
                        let mut nxt = st;
                        nxt.in_flight += 1;
                        nxt.prod_pc[pi] = ProducerPc::LockedPinned;
                        push(nxt);
                    } else if publish_before_unlink {
                        let mut nxt = st;
                        nxt.node_active[pi] = false;
                        nxt.prod_pc[pi] = ProducerPc::LockedUnlinkMid;
                        push(nxt);
                    } else {
                        if st.nodes_freed {
                            return Err(format!("WAIT_NODE UAF on unlink (producer {pi}): {st:?}"));
                        }
                        let mut nxt = st;
                        nxt.prod_pc[pi] = ProducerPc::LockedUnlinkMid;
                        push(nxt);
                    }
                }
                ProducerPc::LockedPinned => {
                    if publish_before_unlink {
                        // Buggy park_unlink_locked order: publish `in_list = 0` BEFORE
                        // reading/clearing `node->next`/`node->prev`.
                        let mut nxt = st;
                        nxt.node_active[pi] = false;
                        nxt.prod_pc[pi] = ProducerPc::LockedUnlinkMid;
                        push(nxt);
                    } else {
                        // Fixed order: read/clear `node->next`/`node->prev` while `node_active`
                        // is still true (so fast-path disarm cannot bypass the lock).
                        if st.nodes_freed {
                            return Err(format!("WAIT_NODE UAF on unlink (producer {pi}): {st:?}"));
                        }
                        let mut nxt = st;
                        nxt.prod_pc[pi] = ProducerPc::LockedUnlinkMid;
                        push(nxt);
                    }
                }
                ProducerPc::LockedUnlinkMid => {
                    if publish_before_unlink {
                        // Step 2 in buggy order: touch `node->next`/`node->prev` AFTER `in_list = 0`!
                        if st.nodes_freed {
                            return Err(format!("WAIT_NODE UAF on unlink (producer {pi}): {st:?}"));
                        }
                        let mut nxt = st;
                        nxt.lock_held[pi] = false;
                        nxt.prod_pc[pi] = ProducerPc::UnlockedBeforeWake;
                        push(nxt);
                    } else {
                        // Step 2 in fixed order: publish `in_list = 0` (release) as the final
                        // node access, then release the bucket/shard lock.
                        if st.nodes_freed {
                            return Err(format!(
                                "WAIT_NODE UAF on publish_detached (producer {pi}): {st:?}"
                            ));
                        }
                        let mut nxt = st;
                        nxt.node_active[pi] = false;
                        nxt.lock_held[pi] = false;
                        nxt.prod_pc[pi] = ProducerPc::UnlockedBeforeWake;
                        push(nxt);
                    }
                }
                ProducerPc::UnlockedBeforeWake => {
                    if st.task_pc == TaskFinishPc::Freed {
                        return Err(format!("WAKER UAF on wake (producer {pi}): {st:?}"));
                    }
                    let mut nxt = st;
                    nxt.prod_pc[pi] = if use_pin_protocol {
                        ProducerPc::AfterWakeBeforeUnpin
                    } else {
                        ProducerPc::Done
                    };
                    push(nxt);
                }
                ProducerPc::AfterWakeBeforeUnpin => {
                    if st.task_pc == TaskFinishPc::Freed {
                        return Err(format!("WAKER UAF on unpin (producer {pi}): {st:?}"));
                    }
                    if st.in_flight == 0 {
                        return Err(format!("WAKER PIN UNDERFLOW (producer {pi}): {st:?}"));
                    }
                    let mut nxt = st;
                    nxt.in_flight -= 1;
                    nxt.prod_pc[pi] = ProducerPc::Done;
                    push(nxt);
                }
                ProducerPc::Done => {}
            }
        }

        // Task finish & scope drain actor.
        match st.task_pc {
            TaskFinishPc::Running => {
                let mut nxt = st;
                nxt.task_pc = TaskFinishPc::DisarmNode0;
                push(nxt);
            }
            TaskFinishPc::DisarmNode0 => {
                if !st.node_active[0] {
                    // Lock-free fast path in node_disarm / timer_disarm!
                    let mut nxt = st;
                    nxt.task_pc = TaskFinishPc::DisarmNode1;
                    push(nxt);
                } else if !st.lock_held[0] {
                    // Slow path: acquire lock, unlink node 0, unlock.
                    let mut nxt = st;
                    nxt.node_active[0] = false;
                    nxt.task_pc = TaskFinishPc::DisarmNode1;
                    push(nxt);
                }
            }
            TaskFinishPc::DisarmNode1 => {
                if !st.node_active[1] {
                    let mut nxt = st;
                    nxt.task_pc = TaskFinishPc::DropFrameFreeNodes;
                    push(nxt);
                } else if !st.lock_held[1] {
                    let mut nxt = st;
                    nxt.node_active[1] = false;
                    nxt.task_pc = TaskFinishPc::DropFrameFreeNodes;
                    push(nxt);
                }
            }
            TaskFinishPc::DropFrameFreeNodes => {
                // `drop_fn` finishes disarming all wait nodes and frees the heap frame
                // containing `%__zil_wait_node` BEFORE `__zil_async_waker_wait_quiesce`.
                let mut nxt = st;
                nxt.nodes_freed = true;
                nxt.task_pc = if use_pin_protocol {
                    TaskFinishPc::WaitQuiesce
                } else {
                    TaskFinishPc::Quiesced
                };
                push(nxt);
            }
            TaskFinishPc::WaitQuiesce => {
                if st.in_flight == 0 {
                    let mut nxt = st;
                    nxt.task_pc = TaskFinishPc::Quiesced;
                    push(nxt);
                }
            }
            TaskFinishPc::Quiesced => {
                let mut nxt = st;
                nxt.task_pc = TaskFinishPc::Freed;
                push(nxt);
            }
            TaskFinishPc::Freed => {}
        }

        // Deadlock check: any non-terminal state MUST have at least one enabled transition.
        let terminal = st.task_pc == TaskFinishPc::Freed
            && st.prod_pc[0] == ProducerPc::Done
            && st.prod_pc[1] == ProducerPc::Done;
        if !terminal && nexts.is_empty() {
            return Err(format!("WAKER PIN DEADLOCK: {st:?}"));
        }
        if terminal && st.in_flight != 0 {
            return Err(format!("WAKER PIN LEAK at terminal state: {st:?}"));
        }

        for nxt in nexts {
            if visited.insert(nxt) {
                q.push_back(nxt);
            }
        }
    }
    Ok(visited.len())
}

#[test]
fn waker_inflight_pin_quiesce_exhaustive_zero_uaf_zero_deadlock() {
    let states = explore_waker_inflight_quiesce(true, false).expect(
        "pinned waker quiesce + unlink-before-publish protocol must have zero WaitNode/Waker UAF, zero deadlock, and zero pin leak",
    );
    assert!(
        states >= 150,
        "expected rich two-producer waker/wait-node quiesce state space, got only {states} states"
    );
}

#[test]
fn waker_legacy_unpinned_unlock_before_wake_is_caught_by_model_checker() {
    let err = explore_waker_inflight_quiesce(false, false)
        .expect_err("legacy unpinned unlock-before-wake MUST fail model check with WAKER UAF");
    assert!(
        err.contains("WAKER UAF on wake"),
        "unexpected model-checker error: {err}"
    );
}

#[test]
fn wait_node_premature_publish_before_unlink_is_caught_by_model_checker() {
    let err = explore_waker_inflight_quiesce(true, true).expect_err(
        "premature in_list=0 publish before WaitNode unlink MUST fail model check with WAIT_NODE UAF",
    );
    assert!(
        err.contains("WAIT_NODE UAF on unlink"),
        "unexpected model-checker error: {err}"
    );
}
