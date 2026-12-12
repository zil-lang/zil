-- Lean 4.15.0. An unbounded ownership/event calculus for §5.1 / §9 / §10.
import Std
namespace Zil.Linear

abbrev Id := Nat
abbrev Root := Nat
abbrev Held := Id × Root
def ids (l : List Held) : List Id := l.map Prod.fst

-- Only the active variant / initialized fields occur. Every linear shell
-- has its own id, including an empty linear container.
inductive Tree where
  | empty
  | one (k : Id)
  | pair (x y : Tree)
def flatten : Tree → List Id
  | .empty => []
  | .one k => [k]
  | .pair x y => flatten x ++ flatten y

inductive EndOp where
  | consume (k : Id)
  | abandon (k : Id)
  deriving DecidableEq, Repr

def target : EndOp → Id
  | .consume k | .abandon k => k

def consumes : List EndOp → List Id
  | [] => []
  | .consume k :: es => k :: consumes es
  | .abandon _ :: es => consumes es

def abandons : List EndOp → List Id
  | [] => []
  | .consume _ :: es => abandons es
  | .abandon k :: es => k :: abandons es

-- Execute a possibly partial cleanup recipe. The head must still be owned.
-- 'forced' contains roots for which abandon, not a child consumer, is required.
def legal (forced : List Id) : EndOp → Bool
  | .consume k => decide (k ∉ forced)
  | .abandon _ => true

def drain (forced : List Id) : List Id → List EndOp → Option (List Id)
  | pending, [] => some pending
  | pending, e :: es =>
      if target e ∈ pending ∧ legal forced e = true then
        drain forced (pending.erase (target e)) es
      else none

theorem erase_one {l : List Id} {x : Id} (h : x ∈ l) (k : Id) :
    l.count k = (l.erase x).count k + if x == k then 1 else 0 := by
  by_cases hx : x = k
  · subst x
    have hpos := List.count_pos_iff.mpr h
    simp only [List.count_erase, beq_self_eq_true, if_true]
    omega
  · simp [List.count_erase, hx]

theorem drain_account {forced pending es rest}
    (ok : drain forced pending es = some rest) (k : Id) :
    pending.count k = rest.count k + (consumes es).count k + (abandons es).count k := by
  induction es generalizing pending with
  | nil =>
    simp [drain] at ok
    simp [ok, consumes, abandons]
  | cons e es ih =>
    simp only [drain] at ok
    split at ok
    next h =>
      have he := erase_one h.1 k
      have hr := ih ok
      cases e <;> simp only [target, consumes, abandons, List.count_cons] at * <;> omega
    next => contradiction

theorem forced_not_consumed {forced pending es rest}
    (ok : drain forced pending es = some rest) {k : Id} (h : k ∈ forced) :
    k ∉ consumes es := by
  induction es generalizing pending with
  | nil => simp [consumes]
  | cons e es ih =>
    simp only [drain] at ok
    split at ok
    next hp =>
      have h' := ih ok
      cases e with
      | abandon _ => exact h'
      | consume x =>
        have hn : x ∉ forced := of_decide_eq_true hp.2
        have ne : k ≠ x := fun he => hn (he ▸ h)
        simp [consumes, ne, h']
    next => contradiction

theorem automatic (forced pending : List Id) :
    drain forced pending (pending.map EndOp.abandon) = some [] := by
  induction pending with
  | nil => rfl
  | cons k xs ih => simp [drain, target, legal, ih]

-- Tree traversal, not a map over a set: multiplicity matters.
def forward : Tree → List EndOp
  | .empty => []
  | .one k => [.abandon k]
  | .pair x y => forward x ++ forward y

theorem forward_ok (f : List Id) (t : Tree) :
    drain f (flatten t) (forward t) = some [] := by
  have he : forward t = (flatten t).map EndOp.abandon := by
    induction t <;> simp_all [forward, flatten]
  rw [he]
  exact automatic _ _

inductive Reason where
  | normal | unknown | successReturn | breakLoop | nextRound
  | errorKnown | noneKnown | unwind | cancel
  deriving DecidableEq, Repr

def failure : Reason → Bool
  | .errorKnown | .noneKnown | .unwind | .cancel => true
  | _ => false

-- Static policy for leftovers. Crossing a lane does not change the reason.
def permits (r : Reason) (pending : List Id) : Prop :=
  failure r = true ∨ pending = []

structure Ledger where
  minted : List Id
  live : List Held
  used : List Id
  dropped : List Id

def inv (s : Ledger) : Prop := ∀ k : Id,
  s.minted.count k ≤ 1 ∧
  s.minted.count k = (ids s.live).count k + s.used.count k + s.dropped.count k

def route (dst : Root) (l : List Held) : List Held :=
  l.map (fun t => (t.1, dst))

theorem ids_route (d l) : ids (route d l) = ids l := by
  simp [ids, route, Function.comp_def]

theorem ids_append (l m) : ids (l ++ m) = ids l ++ ids m :=
  List.map_append _ _ _

-- All owners in the exiting scopes must be accounted for; results may
-- include a consumer's error payload. 'outside' roots survive the exit.
structure Cut (s : Ledger) where
  leaving : List Root
  outside : List Held
  result : List Held
  pending : List Held
  dst : Root
  partition : s.live.Perm (outside ++ result ++ pending)
  old : ∀ t ∈ outside, t.2 ∉ leaving
  localRoots : ∀ t ∈ result ++ pending, t.2 ∈ leaving
  new : dst ∉ leaving

def commit {s : Ledger} (c : Cut s) (es : List EndOp) : Ledger :=
  ⟨s.minted, c.outside ++ route c.dst c.result,
   consumes es ++ s.used, abandons es ++ s.dropped⟩

theorem partition_count {s : Ledger} (c : Cut s) (k : Id) :
    (ids s.live).count k = (ids c.outside).count k +
      (ids c.result).count k + (ids c.pending).count k := by
  have h := (c.partition.map Prod.fst).count_eq k
  simpa [ids, List.count_append, Nat.add_assoc] using h

-- One local primitive verifies concrete ownership, one scope rule verifies
-- all cleanup actions. A transfer never generates a new id.
inductive Step : Ledger → Ledger → Prop where
  | create (s : Ledger) (k : Id) (p : Root) (fresh : k ∉ s.minted) :
      Step s {s with minted := k :: s.minted, live := (k,p) :: s.live}
  | move (s : Ledger) (x : Id) (a b : Root) (l r : List Held)
      (atSource : s.live = l ++ (x,a) :: r) :
      Step s {s with live := l ++ (x,b) :: r}
  | consume (s : Ledger) (x : Id) (a : Root) (l r : List Held)
      (atSource : s.live = l ++ (x,a) :: r) :
      Step s {s with live := l ++ r, used := x :: s.used}
  | leave {s : Ledger} (c : Cut s) (why : Reason) (forced : List Id) (es : List EndOp)
      (canLeave : permits why (ids c.pending))
      (complete : drain forced (ids c.pending) es = some []) : Step s (commit c es)

theorem preservation {s t} (h : inv s) (st : Step s t) : inv t := by
  intro k
  obtain ⟨small, eq⟩ := h k
  cases st with
  | create x p fresh =>
    simp only [ids, List.map_cons, List.count_cons] at *
    by_cases hx : x = k
    · subst x
      have h0 := List.count_eq_zero.mpr fresh
      simp only [beq_self_eq_true, if_true]
      omega
    · simp only [beq_eq_false_iff_ne.mpr hx, Bool.false_eq_true, if_false, Nat.add_zero]
      exact ⟨small, eq⟩
  | move x a b l r src =>
    simp [ids, src] at eq ⊢
    exact ⟨small, eq⟩
  | consume x a l r src =>
    simp only [src, ids, List.map_append, List.map_cons, List.count_cons,
      List.count_append] at eq ⊢
    omega
  | leave c why f es _ complete =>
    have hr := drain_account complete k
    have hp := partition_count c k
    simp only [List.count_nil] at hr
    simp only [commit, ids_append, ids_route, List.count_append]
    omega

inductive Run : Ledger → Ledger → Prop where
  | nil (s : Ledger) : Run s s
  | snoc {s t u} : Run s t → Step t u → Run s u

def initial : Ledger := ⟨[], [], [], []⟩
theorem initial_inv : inv initial := by intro k; simp [initial, ids]

theorem L2_prefix {s t} (h : inv s) (run : Run s t) : inv t := by
  induction run with
  | nil => exact h
  | snoc _ st ih => exact preservation ih st

theorem L2_closed {t} (run : Run initial t) (closed : t.live = [])
    {k} (issued : k ∈ t.minted) : t.used.count k + t.dropped.count k = 1 := by
  obtain ⟨n, eq⟩ := L2_prefix initial_inv run k
  have pos := List.count_pos_iff.mpr issued
  simp [closed, ids] at eq
  omega

-- If a complete checked recipe is interrupted (process abort or a diverging
-- operation), every already completed prefix is itself executable.
theorem drain_prefix {f l a b r} (ok : drain f l (a ++ b) = some r) :
    ∃ mid, drain f l a = some mid ∧ drain f mid b = some r := by
  induction a generalizing l with
  | nil => exact ⟨l, rfl, ok⟩
  | cons e a ih =>
    simp only [List.cons_append, drain] at ok ⊢
    split at ok
    next hp => simp only [hp, if_true]; exact ih ok
    next => contradiction

theorem L2_abort_prefix {s : Ledger} (h : inv s) (c : Cut s) {f a b}
    (ok : drain f (ids c.pending) (a ++ b) = some []) :
    ∃ rest, drain f (ids c.pending) a = some rest ∧ ∀ k : Id,
      s.minted.count k =
        (ids c.outside).count k + (ids c.result).count k + rest.count k +
        (s.used.count k + (consumes a).count k) +
        (s.dropped.count k + (abandons a).count k) := by
  obtain ⟨mid, prefixOk, _⟩ := drain_prefix ok
  refine ⟨mid, prefixOk, ?_⟩
  intro k
  have e := (h k).2
  have p := partition_count c k
  have d := drain_account prefixOk k
  omega

-- Pointwise statement for a token actually present at a departing root.
theorem L2_exit {s : Ledger} (h : inv s) (c : Cut s) {f es}
    (ok : drain f (ids c.pending) es = some []) {k p}
    (owned : (k,p) ∈ s.live) (going : p ∈ c.leaving) :
    (ids c.result).count k + (consumes es).count k + (abandons es).count k = 1 := by
  have hp : k ∈ ids c.result ++ ids c.pending := by
    have mem := c.partition.mem_iff.mp owned
    rw [List.append_assoc, List.mem_append] at mem
    rcases mem with outside | inside
    · exact False.elim (c.old _ outside going)
    · rw [← ids_append]
      exact List.mem_map.mpr ⟨(k,p), inside, rfl⟩
  have pos := List.count_pos_iff.mpr hp
  rw [List.count_append] at pos
  obtain ⟨n, eq⟩ := h k
  have part := partition_count c k
  have d := drain_account ok k
  simp only [List.count_nil] at d
  omega

theorem L2_abandon {s : Ledger} (h : inv s) (c : Cut s) {f es k}
    (ok : drain f (ids c.pending) es = some [])
    (pending : k ∈ ids c.pending) (must : k ∈ f) :
    (abandons es).count k = 1 := by
  have zero := List.count_eq_zero.mpr (forced_not_consumed ok must)
  have pos := List.count_pos_iff.mpr pending
  obtain ⟨n, eq⟩ := h k
  have part := partition_count c k
  have d := drain_account ok k
  simp only [List.count_nil] at d
  omega

theorem L2_no_departed_roots {s : Ledger} (c : Cut s) (es : List EndOp)
    (t : Held) (present : t ∈ (commit c es).live) : t.2 ∉ c.leaving := by
  rcases List.mem_append.mp present with old | moved
  · exact c.old _ old
  · obtain ⟨x, _, rfl⟩ := List.mem_map.mp moved
    exact c.new

theorem terminal_monotone {s t} (run : Run s t) (k : Id) :
    s.used.count k ≤ t.used.count k ∧ s.dropped.count k ≤ t.dropped.count k := by
  induction run with
  | nil => exact ⟨Nat.le_refl _, Nat.le_refl _⟩
  | snoc _ step ih =>
    cases step <;> simp only [commit, List.count_cons, List.count_append] <;> omega

theorem terminal_unique {s t} (h : inv s) (run : Run s t) {k}
    (done : s.used.count k + s.dropped.count k = 1) :
    (ids t.live).count k = 0 ∧
    s.used.count k = t.used.count k ∧ s.dropped.count k = t.dropped.count k := by
  obtain ⟨small, eq⟩ := L2_prefix h run k
  obtain ⟨c, a⟩ := terminal_monotone run k
  omega

-- Constructive progress for automatic cleanups after any validated cut.
theorem automatic_exit {s : Ledger} (c : Cut s) {why : Reason}
    (allow : permits why (ids c.pending)) :
    ∃ t, Step s t ∧ ∀ x ∈ t.live, x.2 ∉ c.leaving := by
  let es := (ids c.pending).map EndOp.abandon
  exact ⟨commit c es, Step.leave c why (ids c.pending) es allow (automatic _ _),
    L2_no_departed_roots c es⟩

theorem normal_no_leftovers {r pending} (normal : failure r = false)
    (ok : permits r pending) : pending = [] := by
  simp [permits, normal] at ok
  exact ok

-- Complete automatic outlet, including individual per-id outcomes.
theorem L2_auto {s : Ledger} (h : inv s) (c : Cut s) {why}
    (allow : permits why (ids c.pending)) :
    ∃ es, Step s (commit c es) ∧
      (∀ k ∈ ids c.pending, (abandons es).count k = 1) ∧
      (∀ k p, (k,p) ∈ s.live → p ∈ c.leaving →
       (ids c.result).count k + (consumes es).count k + (abandons es).count k = 1) := by
  have good := automatic (ids c.pending) (ids c.pending)
  exact ⟨_, Step.leave c why _ _ allow good,
    fun _ hk => L2_abandon h c good hk hk, fun _ _ own going => L2_exit h c good own going⟩

-- A source simulation must establish this predicate; its definition does
-- not assume an invariant or unique terminal events in the conclusion.
def Lowers {Config : Type} (admissible : Config → Prop)
    (edge : Config → Config → Prop) (obs : Config → Ledger) : Prop :=
  ∀ a b, admissible a → edge a b → admissible b ∧ Run (obs a) (obs b)

inductive Steps {Config : Type} (edge : Config → Config → Prop) :
    Config → Config → Prop where
  | stop (c : Config) : Steps edge c c
  | next {a b c} : edge a b → Steps edge b c → Steps edge a c

theorem source_L2_if_lowered {Config : Type} {adm : Config → Prop}
    {edge : Config → Config → Prop} {obs : Config → Ledger} {x y}
    (lower : Lowers adm edge obs) (start : adm x) (h : inv (obs x))
    (steps : Steps edge x y) : inv (obs y) := by
  induction steps with
  | stop => exact h
  | next step _ ih =>
    obtain ⟨ok, run⟩ := lower _ _ start step
    exact ih ok (L2_prefix h run)

#print axioms L2_auto
#print axioms source_L2_if_lowered
-- Tests checked by kernel reduction. No native_decide.
example : ¬ permits .breakLoop [7] := by simp [permits, failure]
example : ¬ permits .unknown [7] := by simp [permits, failure]
example : ¬ permits .successReturn [7] := by simp [permits, failure]
example : permits .cancel [7] := Or.inl rfl
example : drain [1] [1,2] [.abandon 1, .consume 2] = some [] := by decide
example : drain [1] [1,2] [.consume 1, .abandon 2] = none := by decide
example : drain [1] [1,2] [.abandon 1, .abandon 1] = none := by decide
example : drain [1] [1,2] [.abandon 1] = some [2] := by decide

#print axioms drain_account
#print axioms forward_ok
#print axioms preservation
#print axioms L2_prefix
#print axioms L2_closed
#print axioms L2_exit
#print axioms L2_abandon
#print axioms L2_abort_prefix
#print axioms L2_no_departed_roots
#print axioms automatic_exit
#print axioms terminal_unique
#print axioms normal_no_leftovers
end Zil.Linear
