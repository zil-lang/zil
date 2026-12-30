import Domain.Client
import Domain.Compact

-- Operational heterogeneous row buffers (supporting duplicate external shared origins),
-- soundness of mutation-only borrow reachability (`close_mutated` / `reach_mutated`),
-- pure scope-pointer handle detachment, and an end-to-end cyclic CFG publication witness.
namespace ZIL.Domain.Publication

open ZIL.Domain
open ZIL.Domain.Extension

-- =========================================================================
-- 1. Operational heterogeneous row buffers: Vec<(Node@r, T^)>
-- =========================================================================

structure Row where
  rootKey : Nat
  importKey : Option Nat
  deriving DecidableEq

structure RowBuf where
  rows : List Row
  deriving DecidableEq

def RowBuf.empty : RowBuf := ⟨[]⟩

def RowBuf.push (b : RowBuf) (rk : Nat) (ik : Option Nat) : RowBuf :=
  ⟨b.rows ++ [⟨rk, ik⟩]⟩

def RowBuf.get (b : RowBuf) (i : Nat) : Option Row :=
  b.rows[i]?

def RowBuf.resolve {H : Host} (s : State H) (b : RowBuf) (i : Nat) :
    Option (Addr × Option (Id × Reg × Addr × H.Value)) := do
  let row ← b.get i
  let a ← s.saved row.rootKey
  pure (a, row.importKey.bind s.imports)

-- Every row stores a plain region handle (`ptr d`, never a loan grant) and an
-- optional external shared host borrow pinned to region `d`. Multiple rows may
-- share the same `importKey` or use distinct keys referencing the same host
-- register `r`.
def RowEntryOK {H : Host} (t : Static H) (d : Id) (row : Row) : Prop :=
  (∃ x, t.roots row.rootKey = some x ∧ t.ctx.env x = some (ptr d)) ∧
  ∀ k, row.importKey = some k → ∃ r, t.deps k = some (d, r)

def RowWellTyped {H : Host} (t : Static H) (d : Id) (b : RowBuf) : Prop :=
  ∀ row ∈ b.rows, RowEntryOK t d row

theorem rowBuf_empty_ok {H : Host} (t : Static H) (d : Id) :
    RowWellTyped t d RowBuf.empty := by
  intro row h
  nomatch h

theorem rowBuf_push_ok {H : Host} {t : Static H} {d : Id} {b : RowBuf}
    {rk : Nat} {ik : Option Nat}
    (hb : RowWellTyped t d b)
    (hrow : RowEntryOK t d ⟨rk, ik⟩) :
    RowWellTyped t d (b.push rk ik) := by
  intro row hmem
  simp only [RowBuf.push, List.mem_append, List.mem_singleton] at hmem
  rcases hmem with h | rfl
  · exact hb row h
  · exact hrow

-- Pushing two rows that reference the exact same external host register `r`
-- (either via the same import key or two distinct import keys bound to `(d, r)`)
-- preserves `RowWellTyped`.
theorem rowBuf_push_duplicate_shared_origin {H : Host} {t : Static H} {d : Id} {b : RowBuf}
    {rk1 rk2 k1 k2 x1 x2 r : Nat}
    (hb : RowWellTyped t d b)
    (h1 : t.roots rk1 = some x1 ∧ t.ctx.env x1 = some (ptr d))
    (h2 : t.roots rk2 = some x2 ∧ t.ctx.env x2 = some (ptr d))
    (hk1 : t.deps k1 = some (d, r))
    (hk2 : t.deps k2 = some (d, r)) :
    RowWellTyped t d ((b.push rk1 (some k1)).push rk2 (some k2)) := by
  apply rowBuf_push_ok
  · apply rowBuf_push_ok hb
    refine ⟨⟨x1, h1⟩, ?_⟩
    intro k hk
    cases hk
    exact ⟨r, hk1⟩
  · refine ⟨⟨x2, h2⟩, ?_⟩
    intro k hk
    cases hk
    exact ⟨r, hk2⟩

-- Dynamic indexing by any host-state-dependent selector `ν : H.State → Nat`
-- yields a live region slot in `d` and an exact, pinned external host referent.
theorem rowBuf_dynamic_get_safe {H : Host} {L : Layout} {t : Static H} {s : State H} {m : Mem}
    {d : Id} {b : RowBuf}
    (sim : Match L t s m) (hb : RowWellTyped t d b)
    (ν : H.State → Nat) (inBounds : ν s.base < b.rows.length) :
    ∃ a optImp,
      b.resolve s (ν s.base) = some (a, optImp) ∧
      At m.heap a d ∧
      (∃ v, s.graph.data a = some v) ∧
      (∀ d' r ha hv, optImp = some (d', r, ha, hv) →
        d' = d ∧ H.ref s.base r = some ha ∧ H.heap s.base ha = some hv) := by
  have hget : b.get (ν s.base) = some b.rows[ν s.base] := by
    simp [RowBuf.get, List.getElem?_eq_getElem inBounds]
  have hmem : b.rows[ν s.base] ∈ b.rows := List.getElem_mem inBounds
  obtain ⟨⟨x, hroot, henv⟩, hdep⟩ := hb _ hmem
  obtain ⟨a, hreg, hat⟩ := sim.inv.roots x (ptr d) henv
  have hsaved : s.saved b.rows[ν s.base].rootKey = some a := by
    rw [sim.saved, hroot]
    exact hreg
  obtain ⟨v, hv, hdom⟩ := hat
  refine ⟨a, b.rows[ν s.base].importKey.bind s.imports, ?_, ⟨v, hv, hdom⟩, ?_, ?_⟩
  · simp [RowBuf.resolve, hget, hsaved]
  · rw [sim.rep]
    exact ⟨v.edge, by simp [erase, hv]⟩
  · intro d' r ha hv' himp
    obtain ⟨k, hk_eq, hsk⟩ := Option.bind_eq_some_iff.mp himp
    obtain ⟨r0, hdk⟩ := hdep k hk_eq
    have hlink := sim.links k
    unfold Linked at hlink
    rw [hdk] at hlink
    obtain ⟨_, _, ha0, hv0, hsnap, href, hheap⟩ := hlink
    rw [hsnap] at hsk
    cases hsk
    exact ⟨rfl, href, hheap⟩

-- Committing lane `d` into parent `p` promotes every row's region handle from `d`
-- to `p` without promoting any loans, keeps every slot address intact, and transfers
-- every per-row external shared borrow to `p` while preserving host referents/values.
theorem rowBuf_commit_preserves {H : Host} {L : Layout} {t : Static H} {s : State H} {m : Mem}
    {d o p : Id} {b : RowBuf}
    (sim : Match L t s m) (hb : RowWellTyped t d b)
    (ok : Check L t.ctx (.exit d o (some p)) (fun _ => t.ctx.exit d (some p)))
    (keep : PreserveRoots t (fun _ => t.ctx.exit d (some p))) :
    let post : Static H :=
      { t with ctx := t.ctx.exit d (some p),
               deps := fun j => transfer (lower (.exit d o (some p))) (t.deps j) }
    let s' := execute s (compile (.graph (.exit d o (some p))))
    let m' := run m (.exit d o (some p))
    Match L post s' m' ∧
    RowWellTyped post p b ∧
    (∀ i, i < b.rows.length →
      ∃ a optImp,
        b.resolve s i = some (a, optImp) ∧
        At m'.heap a p ∧
        (∀ r ha hv, optImp = some (d, r, ha, hv) →
          b.resolve s' i = some (a, some (p, r, ha, hv)) ∧
          H.ref s'.base r = some ha ∧ H.heap s'.base ha = some hv)) := by
  have sim' : Match L
      { t with ctx := t.ctx.exit d (some p),
               deps := fun j => transfer (lower (.exit d o (some p))) (t.deps j) }
      (execute s (compile (.graph (.exit d o (some p)))))
      (run m (.exit d o (some p))) :=
    graphStep sim ok keep
  have hb' : RowWellTyped
      { t with ctx := t.ctx.exit d (some p),
               deps := fun j => transfer (lower (.exit d o (some p))) (t.deps j) }
      p b := by
    intro row hmem
    obtain ⟨⟨x, hroot, henv⟩, hdep⟩ := hb row hmem
    refine ⟨⟨x, hroot, ?_⟩, ?_⟩
    · simp only [Ctx.exit, henv, Option.map_some, promote, ptr, rename, ite_true]
    · intro k hk
      obtain ⟨r, hdk⟩ := hdep k hk
      exact ⟨r, by simp [lower, transfer, hdk, rename]⟩
  refine ⟨sim', hb', ?_⟩
  intro i hi
  have hget : b.get i = some b.rows[i] := by
    simp [RowBuf.get, List.getElem?_eq_getElem hi]
  have hmem : b.rows[i] ∈ b.rows := List.getElem_mem hi
  obtain ⟨⟨x, hroot, henv⟩, hdep⟩ := hb _ hmem
  obtain ⟨a, hreg, v, hv, hdom⟩ := sim.inv.roots x (ptr d) henv
  have hsaved : s.saved b.rows[i].rootKey = some a := by
    rw [sim.saved, hroot]
    exact hreg
  have hat' : At (run m (.exit d o (some p))).heap a p := by
    refine ⟨{ v with arena := p }, ?_, rfl⟩
    simp [run, Mem.exit, hv, retire, hdom, ptr]
  refine ⟨a, b.rows[i].importKey.bind s.imports, ?_, hat', ?_⟩
  · simp [RowBuf.resolve, hget, hsaved]
  · intro r ha hv0 himp
    obtain ⟨k, hk_eq, hsk⟩ := Option.bind_eq_some_iff.mp himp
    obtain ⟨r0, hdk⟩ := hdep k hk_eq
    have hlink := sim.links k
    unfold Linked at hlink
    rw [hdk] at hlink
    obtain ⟨_, _, ha0, hv1, hsnap, href, hheap⟩ := hlink
    rw [hsnap] at hsk
    cases hsk
    refine ⟨?_, href, hheap⟩
    simp [RowBuf.resolve, hget, execute, compile, hsaved, hk_eq, lower, transfer, hsnap, rename]

-- Any checked host step preserving `t.deps` preserves `RowWellTyped` and every
-- row's resolved slot address and external host referent/value.
theorem rowBuf_host_step_preserves {H : Host} {L : Layout} {t : Static H} {s : State H} {m : Mem}
    {d : Id} {b : RowBuf} {instr : H.Instr} {k : Bool → H.Typing}
    (hSound : BaseSound H) (sim : Match L t s m) (hb : RowWellTyped t d b)
    (allowed : H.check t.base instr k)
    (stable : ∀ j d' r, t.deps j = some (d', r) → H.keeps t.base instr r) :
    let bit := nextBit s (compile (.base instr))
    let post : Static H := { t with base := k bit }
    let s' := execute s (compile (.base instr))
    Match L post s' m ∧
    RowWellTyped post d b ∧
    (∀ i, i < b.rows.length → b.resolve s' i = b.resolve s i) := by
  have simDirect : Match L { t with base := k (nextBit s (compile (.base instr))) }
      (execute s (compile (.base instr))) m := by
    refine ⟨hSound.preserve sim.base allowed, sim.inv, sim.rep, sim.root, sim.saved, ?_⟩
    intro j
    have pre := sim.links j
    unfold Linked at pre ⊢
    simp only [compile, nextBit, execute]
    split at pre
    · exact pre
    · rename_i d' r e
      obtain ⟨live, loan, addr, v, snap, ref, val⟩ := pre
      obtain ⟨still, loc, same⟩ := hSound.freeze sim.base allowed (stable j d' r e) loan ref val
      exact ⟨live, still, addr, v, snap, loc, same⟩
  refine ⟨simDirect, hb, ?_⟩
  intro i _
  simp [RowBuf.resolve, execute, compile]

-- Rolling back lane `d` clears every per-row external import pinned to `d` and
-- reclaims all slots owned by `d`.
theorem rowBuf_rollback_discharges {H : Host} {L : Layout} {t : Static H} {s : State H} {m : Mem}
    {d o : Id} {b : RowBuf}
    (sim : Match L t s m) (hb : RowWellTyped t d b) :
    let s' := execute s (compile (.graph (.exit d o none)))
    (∀ row ∈ b.rows, ∀ k, row.importKey = some k → s'.imports k = none) ∧
    (∀ row ∈ b.rows, ∀ a, s.saved row.rootKey = some a → s'.graph.data a = none) := by
  refine ⟨?_, ?_⟩
  · intro row hmem k hk
    obtain ⟨_, hdep⟩ := hb row hmem
    obtain ⟨r, hdk⟩ := hdep k hk
    have hlink := sim.links k
    unfold Linked at hlink
    rw [hdk] at hlink
    obtain ⟨_, _, ha, hv, hsnap, _, _⟩ := hlink
    simp [execute, compile, lower, transfer, hsnap]
  · intro row hmem a hsaved
    obtain ⟨⟨x, hroot, henv⟩, _⟩ := hb row hmem
    obtain ⟨a0, hreg, v, hv, hdom⟩ := sim.inv.roots x (ptr d) henv
    simp [sim.saved, hroot, hreg] at hsaved
    subst hsaved
    simp [execute, compile, lower, exec, sim.rep, erase, hv, hdom, ptr]

-- Connecting operational row buffers to compact `u32`/`u16` offset safety.
theorem rowBuf_compact_fits {H : Host} {L : Layout} {t : Static H} {s : State H} {m : Mem}
    {d : Id} {b : RowBuf}
    (sim : Match L t s m) (hb : RowWellTyped t d b)
    (req : Addr → Compact.Request) (width : Id → Nat)
    (realized : ∀ a v, m.heap a = some v →
      Compact.Hit (req a) ∧ (req a).cap.toNat ≤ 2 ^ width v.arena)
    (ν : H.State → Nat) (inBounds : ν s.base < b.rows.length) :
    ∃ a optImp,
      b.resolve s (ν s.base) = some (a, optImp) ∧
      Compact.Fits (req a) (width d) := by
  obtain ⟨a, optImp, hres, ⟨v, hv, hdom⟩, _, _⟩ := rowBuf_dynamic_get_safe sim hb ν inBounds
  obtain ⟨hit, cap⟩ := realized a v hv
  rw [hdom] at cap
  exact ⟨a, optImp, hres, Compact.compactSafety hit cap⟩

-- =========================================================================
-- 2. Soundness of mutation-only borrow reachability (`close_mutated` / `reach_mutated`)
--    Directly justifies Fix 1 in `crates/zil-semantics/src/borrow.rs`.
-- =========================================================================

abbrev Place := Nat

inductive LoanKind where
  | shared
  | exclusive
  deriving DecidableEq

structure Loan where
  target : Place
  kind : LoanKind
  deriving DecidableEq

abbrev CarryMap := Place → List Loan

def Conflicts (a b : Loan) : Prop :=
  a.target = b.target ∧ (a.kind = .exclusive ∨ b.kind = .exclusive)

-- Full transitive reachability (the old overly conservative `reach` in `borrow.rs`),
-- which follows both `shared` and `exclusive` loans.
inductive ReachAll (carries : CarryMap) (root : Place) : Loan → Prop
  | direct {l : Loan} (h : l ∈ carries root) : ReachAll carries root l
  | step {l l' : Loan} (h1 : ReachAll carries root l) (h2 : l' ∈ carries l.target) :
      ReachAll carries root l'

-- Mutation-only transitive reachability (`reach_mutated` in `borrow.rs`):
-- a structural mutation through `root` (e.g., `Vec.push(&mut v, elem)`) can mutate
-- `root` itself and any place reachable through `exclusive` loans carried by `root`,
-- but NEVER mutates through a `shared` reference stored inside `root`.
inductive MutReach (carries : CarryMap) (root : Place) : Place → Prop
  | self : MutReach carries root root
  | step {p q : Place} (hp : MutReach carries root p)
      (hex : ⟨q, .exclusive⟩ ∈ carries p) : MutReach carries root q

-- Soundness Theorem 1: If no place in `MutReach carries root` conflicts with an
-- incoming argument loan `argLoan`, then `argLoan.target` is strictly disjoint
-- from every place actually mutated by the structural operation.
theorem mutReach_sound_disjoint {carries : CarryMap} {root : Place} {argLoan : Loan}
    (noConflict : ∀ p, MutReach carries root p → ¬ Conflicts ⟨p, .exclusive⟩ argLoan) :
    ∀ p, MutReach carries root p → argLoan.target ≠ p := by
  intro p hp heq
  exact noConflict p hp ⟨heq.symm, Or.inl rfl⟩

-- Soundness Theorem 2: Any live borrow (shared OR exclusive) of the container `root`
-- itself (such as `let elem = v.at(0)` before `v.push(...)`) is ALWAYS caught.
theorem mutReach_catches_container_borrow (carries : CarryMap) (root : Place) (k : LoanKind) :
    ∃ p, MutReach carries root p ∧ Conflicts ⟨p, .exclusive⟩ ⟨root, k⟩ :=
  ⟨root, MutReach.self, rfl, Or.inl rfl⟩

-- Soundness Theorem 3: If container `root` already carries an `exclusive` loan of `x`
-- (e.g., `v.push((a, x~))`), pushing another borrow of `x` (shared or exclusive) is
-- ALWAYS caught.
theorem mutReach_catches_duplicate_exclusive {carries : CarryMap} {root x : Place} (k : LoanKind)
    (hasEx : ⟨x, .exclusive⟩ ∈ carries root) :
    ∃ p, MutReach carries root p ∧ Conflicts ⟨p, .exclusive⟩ ⟨x, k⟩ :=
  ⟨x, MutReach.step MutReach.self hasEx, rfl, Or.inl rfl⟩

-- Soundness Theorem 4: Even though `MutReach` permits pushing `x^` twice into `v`,
-- `v` still carries `⟨x, .shared⟩`, so any later mutation of `x` (`⟨x, .exclusive⟩`)
-- still conflicts with `v`'s carried shared loan.
theorem carried_shared_blocks_source_mutation {carries : CarryMap} {v x : Place}
    (hasShared : ⟨x, .shared⟩ ∈ carries v) :
    ∃ l ∈ carries v, Conflicts ⟨x, .exclusive⟩ l :=
  ⟨⟨x, .shared⟩, hasShared, rfl, Or.inl rfl⟩

-- Precision Theorem: When `v` carries only `⟨x, .shared⟩` (with `v ≠ x`),
-- `MutReach` has NO conflict with a second `⟨x, .shared⟩` push, whereas `ReachAll`
-- produces a false conflict on `x`.
theorem mutReach_admits_duplicate_shared_unlike_reachAll
    {v x : Place} (hne : x ≠ v) :
    let carries : CarryMap := fun p => if p = v then [⟨x, .shared⟩] else []
    (∀ p, MutReach carries v p → ¬ Conflicts ⟨p, .exclusive⟩ ⟨x, .shared⟩) ∧
    (∃ l, ReachAll carries v l ∧ l.target = x) := by
  intro carries
  refine ⟨?_, ?_⟩
  · intro p hp hc
    have hpv : p = v := by
      cases hp with
      | self => rfl
      | step hp' hex =>
        rename_i q
        have hq : q = v := by
          cases hp' with
          | self => rfl
          | step _ hex' =>
            simp only [carries] at hex'
            split at hex' <;> simp at hex'
        subst hq
        simp only [carries, ite_true, List.mem_singleton] at hex
        cases hex
    rw [hpv] at hc
    exact hne hc.1.symm
  · refine ⟨⟨x, .shared⟩, ReachAll.direct ?_, rfl⟩
    simp [carries]

-- =========================================================================
-- 3. Pure `ScopePtr` handle copy detachment (Fix 4 in `borrow.rs` & `lib.rs`)
-- =========================================================================

-- Restoring a plain region pointer `ptr d` from a saved container root introduces
-- a handle with zero loan (`loan = none`), compatible with every live token `u`,
-- without altering external dependencies.
theorem pure_scope_ptr_restore_compatible {H : Host} {L : Layout} {t : Static H}
    {j x y d : Nat}
    (old : t.roots j = some x) (ptrOnly : t.ctx.env x = some (ptr d)) (free : t.ctx.env y = none) :
    Typed L t (.restore j y) (fun _ => { t with ctx := t.ctx.bind y (some (ptr d)) }) ∧
    (∀ u, Compatible L (ptr d) u) := by
  refine ⟨Typed.restore j x y d old ptrOnly free, ?_⟩
  intro u g h hg _ _
  simp [ptr] at hg

-- =========================================================================
-- 4. End-to-end cyclic CFG publication witness from empty state
--    (2-node cycle + 2 rows carrying the SAME external shared host borrow)
-- =========================================================================

open ZIL.Domain.Extension.Client

def cyclicCfgRows : List A :=
  [ .base Cmd.lend,                  -- 0: lend host x (reg 0, value 42)
    .graph (.enter 0 0),             -- 1: enter parent region 0 (owner 0)
    .graph (.enter 1 1),             -- 2: enter staging lane 1 (owner 1)
    .graph (.place 1 1 0 7),         -- 3: alloc block a at addr 7 -> reg 0
    .graph (.place 1 1 1 8),         -- 4: alloc block b at addr 8 -> reg 1
    .graph (.store (some 1) 0 0 (some 1)), -- 5: a.next = b (7 -> 8)
    .graph (.store (some 1) 1 0 (some 0)), -- 6: b.next = a (8 -> 7, cycle!)
    .save 0 0,                       -- 7: row 0 rootKey=0 <- a (reg 0)
    .save 1 1,                       -- 8: row 1 rootKey=1 <- b (reg 1)
    .attach 0 1 1 0,                 -- 9: row 0 importKey=0 <- host reg 0 (x^)
    .attach 1 1 1 0,                 -- 10: row 1 importKey=1 <- SAME host reg 0 (x^)!
    .graph (.exit 1 1 (some 0)),     -- 11: commit lane 1 -> parent 0 (no loan promotion)
    .base Cmd.read,                  -- 12: ordinary host read while both rows live
    .restore 0 2,                    -- 13: copy plain handle a -> reg 2
    .restore 1 3,                    -- 14: copy plain handle b -> reg 3
    .discard 0,                      -- 15: drop row 0 saved root
    .discard 1,                      -- 16: drop row 1 saved root
    .graph (.forget 3),              -- 17
    .graph (.forget 2),              -- 18
    .graph (.forget 1),              -- 19
    .graph (.forget 0),              -- 20
    .graph (.exit 0 0 none),         -- 21: release parent region 0 (discharges both imports)
    .base Cmd.finish,                -- 22: end host shared borrow
    .base Cmd.drop ]                 -- 23: drop host value

def cyclicRowBuf : RowBuf :=
  (RowBuf.empty.push 0 (some 0)).push 1 (some 1)

theorem cyclicCfgRowsChecked : Checks (Extension.initial localHost) cyclicCfgRows := by
  refine ⟨_, .base Accept.lend (by simp [Extension.initial]), fun _ =>
    ⟨_, .graph (.enter 0 (by simp [Extension.initial, Ctx.free, start]) (by simp [Extension.initial, start, Examples.lanes]))
      (by simp [PreserveRoots, Extension.initial]), fun _ =>
    ⟨_, .graph (.enter 1 (by simp [Extension.initial, Ctx.free, start, Ctx.openAt, put])
      (by intro p e; change some 0 = some p at e; cases e; exact ⟨⟨0, rfl⟩, rfl⟩))
      (by simp [PreserveRoots, Extension.initial]), fun _ =>
    ⟨_, .graph (.place 1 1 0 7 rfl rfl) (by simp [PreserveRoots, Extension.initial]), fun _ =>
    ⟨_, .graph (.place 1 1 1 8 rfl rfl) (by simp [PreserveRoots, Extension.initial]), fun _ => ?_⟩⟩⟩⟩⟩
  have w1 : CanHold Examples.lanes
      ((((start.openAt 0).openAt 1).bind 0 (some (ptr 1))).bind 1 (some (ptr 1)))
      ⟨1, some ⟨some 0, true⟩⟩ := by
    intro y u hu
    simp only [Ctx.bind, Ctx.openAt, start, put] at hu
    repeat' split at hu
    all_goals first | contradiction | (cases hu; simp [Compatible, ptr])
  refine ⟨_, .graph (.store 0 0 1 (some 1) (.direct 1 rfl rfl w1)
        (by rintro _ h; cases h; rfl) (fun _ => Nat.le_refl _))
      (by simp [PreserveRoots, Extension.initial]), fun _ =>
    ⟨_, .graph (.store 1 0 1 (some 0) (.direct 1 rfl rfl w1)
        (by rintro _ h; cases h; rfl) (fun _ => Nat.le_refl _))
      (by simp [PreserveRoots, Extension.initial]), fun _ =>
    ⟨_, .save 0 0 (ptr 1) rfl, fun _ =>
    ⟨_, .save 1 1 (ptr 1) rfl, fun _ =>
    ⟨_, .attach 0 1 1 0 rfl ⟨rfl, rfl⟩ rfl, fun _ =>
    ⟨_, .attach 1 1 1 0 rfl ⟨rfl, rfl⟩ rfl, fun _ => ?_⟩⟩⟩⟩⟩⟩
  -- Commit lane 1 -> parent 0 while both saved roots & duplicate shared imports are live!
  refine ⟨_, .graph (.exit 1 1 (some 0) rfl ?_ ?_) ?_, fun _ =>
    ⟨_, .base Accept.read (fun _ _ _ _ => rfl), fun _ =>
    ⟨_, .restore 0 0 2 0 rfl rfl rfl, fun _ =>
    ⟨_, .restore 1 1 3 0 rfl rfl rfl, fun _ =>
    ⟨_, .discard 0, fun _ =>
    ⟨_, .discard 1, fun _ => ?_⟩⟩⟩⟩⟩⟩
  · intro i live ne
    simp [Extension.initial, Ctx.live, Ctx.bind, Ctx.openAt, start, put, ne] at live
    subst i
    simp [Examples.lanes]
  · refine ⟨rfl, ⟨0, rfl⟩, by decide, ?_, ?_⟩
    · intro f
      by_cases e : f = 0 <;> simp [Examples.lanes, rename, e]
    · intro x u hu
      simp only [Extension.initial, Ctx.openAt, Ctx.bind, start, put] at hu
      repeat' split at hu
      all_goals first | contradiction | (cases hu; exact fun _ => rfl)
  · intro j x hroot _
    simp only [Extension.initial, Ctx.exit, Ctx.bind, Ctx.openAt, start, put] at hroot ⊢
    repeat' split at hroot
    all_goals first | contradiction | (cases hroot; exact ⟨ptr 0, by simp [promote, ptr, rename]⟩)
  -- Cleanup registers, release parent 0, finish host borrow, drop host value.
  refine ⟨_, .graph (.forget 3) ?_, fun _ =>
    ⟨_, .graph (.forget 2) ?_, fun _ =>
    ⟨_, .graph (.forget 1) ?_, fun _ =>
    ⟨_, .graph (.forget 0) ?_, fun _ =>
    ⟨_, .graph (.exit 0 0 none rfl ?_ ?_) ?_, fun _ =>
    ⟨_, .base Accept.finish ?_, fun _ =>
    ⟨_, .base Accept.drop ?_, fun _ => ?_⟩⟩⟩⟩⟩⟩⟩
  · intro j x hj _
    simp only [Extension.initial, put] at hj
    repeat' split at hj
    all_goals contradiction
  · intro j x hj _
    simp only [Extension.initial, put] at hj
    repeat' split at hj
    all_goals contradiction
  · intro j x hj _
    simp only [Extension.initial, put] at hj
    repeat' split at hj
    all_goals contradiction
  · intro j x hj _
    simp only [Extension.initial, put] at hj
    repeat' split at hj
    all_goals contradiction
  · intro i live ne
    simp [Extension.initial, Ctx.live, Ctx.exit, Ctx.bind, Ctx.openAt, start, put, ne] at live
  · intro x u hu
    simp only [Extension.initial, Ctx.exit, Ctx.bind, Ctx.openAt, start, put] at hu
    repeat' split at hu
    all_goals simp_all
  · intro j x hj _
    simp only [Extension.initial, put] at hj
    repeat' split at hj
    all_goals contradiction
  · intro j d r link
    by_cases e1 : j = 1
    · simp [transfer, lower, put, e1, rename] at link
    · by_cases e0 : j = 0 <;> simp [Extension.initial, transfer, lower, put, e1, e0, rename] at link
  · intro j d r link
    by_cases e1 : j = 1
    · simp [transfer, lower, put, e1, rename] at link
    · by_cases e0 : j = 0 <;> simp [Extension.initial, transfer, lower, put, e1, e0, rename] at link
  · intro i live
    simp [Extension.initial, Ctx.live, Ctx.exit, Ctx.bind, Ctx.openAt, start, put] at live
    repeat' split at live
    all_goals simp_all

theorem cyclicCfgRowsSafe {past pc s}
    (steps : Runs (emit (listCode cyclicCfgRows)) past pc s) :
    Extension.Safe (emit (listCode cyclicCfgRows)) pc s (audit (listCode cyclicCfgRows) past) :=
  relativeSafety localSound (certificate cyclicCfgRowsChecked) steps

-- Concrete computational verification of the committed cyclic graph, both
-- duplicate-origin rows, and clean final teardown from `empty localHost`.
theorem cyclicCfgRowsWitness :
    let committed := eval (cyclicCfgRows.take 15)
    let finished := eval cyclicCfgRows
    -- Cyclic edges in committed parent region 0: 7 -> 8 -> 7
    (committed.graph.data 7).bind (fun e => e 0) = some 8 ∧
    (committed.graph.data 8).bind (fun e => e 0) = some 7 ∧
    -- Both rows in `cyclicRowBuf` resolve to distinct blocks sharing host reg 0 = 42
    cyclicRowBuf.resolve committed 0 = some (7, some (0, 0, 0, (42 : Nat))) ∧
    cyclicRowBuf.resolve committed 1 = some (8, some (0, 0, 0, (42 : Nat))) ∧
    -- Restored plain handles point to the two cyclic blocks
    committed.graph.reg 2 = some 7 ∧
    committed.graph.reg 3 = some 8 ∧
    -- After release + finish + drop, both imports and host slot are cleanly gone
    finished.imports 0 = none ∧
    finished.imports 1 = none ∧
    (finished.base : Local).slot = none := by
  exact ⟨rfl, rfl, rfl, rfl, rfl, rfl, rfl, rfl, rfl⟩

end ZIL.Domain.Publication
