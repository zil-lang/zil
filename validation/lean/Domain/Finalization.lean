import Domain.Quiescence

-- ZIL-0.10 scope §§8–10. Local and owner destructors run with permissions.
-- After revocation, slot destructors may use ordinary resources but no graph operations.
namespace ZIL.Domain.Cleanup
open Extension Async
variable {H : Host} {L : Layout} {s : State H} {t : Static H} {m : Mem}

abbrev Post (H : Host) := Static H → Prop

def Checks (L : Layout) (t : Static H) (P : Post H) : List (Source H) → Prop
  | [] => P t
  | a :: xs => ∃ k, Typed L t a k ∧ ∀ b, Checks L (k b) P xs

-- Target semantics consults neither permissions nor the static exit derivation.
def eval (s : State H) (xs : List (Source H)) : State H := (xs.map compile).foldl execute s
def watch (q : Watch) (xs : List (Source H)) : Watch := xs.foldl event q

def SafeTrace (s : State H) (q : Watch) : List (Source H) → Prop
  | [] => SafeState s q
  | a :: xs => SafeState s q ∧ SafeStep s q (compile a) ∧
      SafeTrace (execute s (compile a)) (event q a) xs

theorem traceSafety {P : Post H} {xs : List (Source H)} (h : BaseSound H)
    (i : Match L t s m) (ok : Checks L t P xs) :
    SafeTrace s (observe t.ctx) xs ∧
    ∃ u n, P u ∧ Match L u (eval s xs) n ∧ watch (observe t.ctx) xs = observe u.ctx := by
  induction xs generalizing t s m with
  | nil => exact ⟨i.safe h, t, m, ok, i, rfl⟩
  | cons a xs ih =>
    obtain ⟨k, can, tail⟩ := ok
    obtain ⟨q, n, post⟩ := composeStep h i can
    obtain ⟨safe, u, w, p, next, audit⟩ := ih post (tail _)
    refine ⟨⟨i.safe h, targetReady h i can, q.symm ▸ safe⟩, u, w, p, next, ?_⟩
    simp only [watch, List.foldl_cons, q]
    exact audit

-- An explicit enumeration model. Any permutation works for memory safety if its
-- destructor bodies type-check in order. No bound on the number of graph nodes.
def members (g : Flat) (d : Id) := (List.range g.top).filter (g.owns d)

theorem exactMembers (i : Match L t s m) (d : Id) (a : Addr) :
    a ∈ members s.graph d ↔ s.graph.owns d a = true := by
  rw [i.rep]
  simp only [members, List.mem_filter, List.mem_range, and_iff_right_iff_imp]
  intro owned
  cases h : m.heap a with
  | none => simp [erase, h] at owned
  | some v => exact i.inv.bound _ v h

structure Plan (H : Host) where
  owner : Reg
  before : List (Source H)
  slot : Addr → List H.Instr
  order : List Addr → List Addr := id

def target (parent : Option Id) (r : Reason) :=
  if r = .tail then parent else none

def ledger (p : Plan H) (g : Flat) (d : Id) (dest : Option Id) :=
  if dest.isSome then [] else p.order (members g d)

def bodies (p : Plan H) (xs : List Addr) : List (Source H) :=
  (xs.flatMap p.slot).map Action.base

def lastOp (p : Plan H) (d : Id) (dest : Option Id) : Source H :=
  .graph (.exit d p.owner dest)

def clean (p : Plan H) (s : State H) (d : Id) (dest : Option Id) : State H :=
  let u := eval s p.before
  let v := eval u (bodies p (ledger p u.graph d dest))
  execute v (compile (lastOp p d dest))

def ordinary : Source H → Prop
  | .graph (.exit ..) => False
  | _ => True

-- Check both outcomes of each nullable read and the slot phase for every possible
-- list of initialized slots. No premise about runtime safety is used here.
def Legal (L : Layout) (t : Static H) (p : Plan H) (d : Id) (dest : Option Id) (P : Post H) :=
  t.ctx.live d ∧ (∀ a ∈ p.before, ordinary a) ∧
  (∀ xs, (p.order xs).Perm xs) ∧
  Checks L t (fun u => ∀ xs : List Addr, xs.Nodup → (dest ≠ none → xs = []) →
    Checks L u (fun v => Checks L v P [lastOp p d dest]) (bodies p xs)) p.before

def Isolated (s : State H) (d : Id) :=
  NoFault s.graph (fun _ => none) (.release d) ∧
  ∀ a, s.graph.owns d a = true → ∀ j, s.saved j ≠ some a

theorem hiddenExcluded {d : Id} {owner : Reg} {k : Bool → Static H}
    (i : Match L t s m) (ok : Typed L t (.graph (.exit d owner none)) k) :
    Isolated s d := by
  cases ok with
  | graph checked _ =>
    have safe : NoFault s.graph (observe t.ctx) (.release d) := by
      rw [i.rep]; exact rawReady i.inv checked
    refine ⟨safe, ?_⟩
    intro a belongs j saved
    rw [i.saved] at saved
    obtain ⟨x, _, root⟩ := Option.bind_eq_some.mp saved
    exact (safe a belongs).1 x (by rw [i.rep]; exact root)

-- The borrowed contents in the host remain pinned until the very last slot destructor.
theorem slotFrame (s : State H) (xs : List H.Instr) :
    let u := eval s (xs.map Action.base)
    u.graph = s.graph ∧ u.saved = s.saved ∧ u.imports = s.imports := by
  induction xs generalizing s with
  | nil => exact ⟨rfl, rfl, rfl⟩
  | cons x xs ih => exact ih (execute s (.base x))

theorem slotWatch (q : Watch) (xs : List H.Instr) : watch q (xs.map Action.base) = q := by
  induction xs with
  | nil => rfl
  | cons _ _ ih => exact ih

-- The observable guarantee includes every prefix of both phases and the exact
-- set of destructor calls, even when the graph contains unreachable cycles.
def SafeExit (p : Plan H) (s : State H) (q : Watch) (d : Id) (dest : Option Id) :=
  let u := eval s p.before
  let xs := ledger p u.graph d dest
  let v := eval u (bodies p xs)
  let q' := watch q p.before
  SafeTrace s q p.before ∧ xs.Nodup ∧
  SafeTrace u q' (bodies p xs) ∧ SafeStep v q' (compile (lastOp p d dest)) ∧
  SafeState (clean p s d dest) q' ∧
  match dest with
  | none => Isolated u d ∧ (∀ a, a ∈ xs ↔ u.graph.owns d a = true) ∧
      (∀ a, a ∈ xs → (clean p s d dest).graph.data a = none)
  | some parent => xs = [] ∧ (clean p s d dest).graph.data = u.graph.data ∧
      ∀ a, u.graph.owns d a = true → (clean p s d dest).graph.owns parent a = true

variable {p : Plan H} {d : Id} {dest : Option Id} {P : Post H}

theorem exitSafety (h : BaseSound H) (i : Match L t s m) (ok : Legal L t p d dest P) :
    SafeExit p s (observe t.ctx) d dest ∧
    ∃ w n, P w ∧ Match L w (clean p s d dest) n ∧ ¬ w.ctx.live d ∧
      watch (observe t.ctx) p.before = observe w.ctx := by
  obtain ⟨_, _, perm, check⟩ := ok
  obtain ⟨first, u, mu, slots, sim, q⟩ := traceSafety h i check
  let pre := eval s p.before
  let xs := ledger p pre.graph d dest
  have unique : xs.Nodup := by
    unfold xs ledger
    split
    · simp
    · exact (perm _).nodup_iff.mpr (List.nodup_range.filter _)
  have emptyIf : dest ≠ none → xs = [] := by
    cases dest <;> simp [xs, ledger]
  obtain ⟨middle, v, mv, last, sim', q'⟩ := traceSafety h sim (slots xs unique emptyIf)
  obtain ⟨k, valid, final⟩ := last
  obtain ⟨mon, n, after⟩ := composeStep h sim' valid
  have done := after.safe h
  have ready := targetReady h sim' valid
  have same : observe u.ctx = observe v.ctx := (slotWatch _ _).symm.trans q'
  have terminal : ∀ b, ¬ (k b).ctx.live d := by
    intro b
    cases valid with
    | graph e _ => cases e; simp [exit_live]
  have monitor : observe v.ctx = observe (k (nextBit (eval pre (bodies p xs)) (compile (lastOp p d dest)))).ctx := mon
  refine ⟨?_, _, n, final _, after, terminal _, q.trans (same.trans monitor)⟩
  rw [← monitor] at done
  rw [← same] at ready done
  refine ⟨first, unique, by rw [q]; exact middle, by rw [q]; exact ready, by rw [q]; exact done, ?_⟩
  have frame := slotFrame pre (xs.flatMap p.slot)
  cases dest with
  | some parent =>
    refine ⟨rfl, rfl, ?_⟩
    intro a ha
    change (exec (eval s p.before).graph (.splice d parent)).owns parent a = true
    simp [exec, ha]
  | none =>
    have sep := hiddenExcluded sim' valid
    have sep' : Isolated pre d := by
      unfold Isolated at sep
      rw [show (eval pre (bodies p xs)).graph = pre.graph from frame.1,
          show (eval pre (bodies p xs)).saved = pre.saved from frame.2.1] at sep
      exact sep
    have mem (a : Addr) : a ∈ xs ↔ pre.graph.owns d a = true :=
      (perm _).mem_iff.trans (exactMembers sim d a)
    refine ⟨sep', mem, ?_⟩
    intro a ha
    change (exec (eval pre (bodies p xs)).graph (.release d)).data a = none
    rw [show (eval pre (bodies p xs)).graph = pre.graph from frame.1]
    simp [exec, (mem _).mp ha]

private theorem prefixSafe {u : State H} {q : Watch} {xs ys : List H.Instr}
    (trace : SafeTrace u q ((xs ++ ys).map Action.base)) :
    SafeState (eval u (xs.map Action.base)) q := by
  induction xs generalizing u with
  | nil =>
    cases ys with
    | nil => exact trace
    | cons _ _ => exact trace.1
  | cons _ _ ih => exact ih trace.2.2

-- Revoked access and pinned host references hold even halfway through a destructor.
theorem duringDrop {q : Watch} (ok : SafeExit p s q d none) (xs ys : List H.Instr)
    (split : (ledger p (eval s p.before).graph d none).flatMap p.slot = xs ++ ys) :
    let u := eval s p.before
    let v := eval u (xs.map Action.base)
    Isolated v d ∧ v.imports = u.imports ∧ SafeState v (watch q p.before) := by
  obtain ⟨_, _, active, _, _, isolated, _⟩ := ok
  have frame := slotFrame (eval s p.before) xs
  refine ⟨?_, frame.2.2, ?_⟩
  · dsimp only
    unfold Isolated
    rw [frame.1, frame.2.1]
    exact isolated
  · unfold bodies at active
    rw [split] at active
    exact prefixSafe active

end ZIL.Domain.Cleanup
