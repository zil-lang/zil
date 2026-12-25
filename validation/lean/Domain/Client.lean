import Domain.Relative

-- A small, independently proved host. Its stack owns one unboxed value.
namespace ZIL.Domain.Extension.Client

inductive Phase where
  | owned | lent | gone
  deriving DecidableEq

inductive Cmd where
  | lend | read | finish | drop
  deriving DecidableEq

structure Local where
  slot : Option Nat
  borrowed : Bool

def update (s : Local) : Cmd → Local
  | .lend => {s with borrowed := true}
  | .read => s
  | .finish => {s with borrowed := false}
  | .drop => {s with slot := none}

inductive Accept : Phase → Cmd → (Bool → Phase) → Prop
  | lend : Accept .owned .lend (fun _ => .lent)
  | read : Accept .lent .read (fun _ => .lent)
  | finish : Accept .lent .finish (fun _ => .owned)
  | drop : Accept .owned .drop (fun _ => .gone)

def valid (p : Phase) (s : Local) :=
  match p with
  | .owned => s.borrowed = false ∧ s.slot ≠ none
  | .lent => s.borrowed = true ∧ s.slot ≠ none
  | .gone => s.borrowed = false ∧ s.slot = none

def localHost : Host where
  State := Local
  Typing := Phase
  Instr := Cmd
  Value := Nat
  init := ⟨some 42, false⟩
  start := .owned
  step := update
  branch _ _ := false
  check := Accept
  inv := valid
  safe s := s.borrowed = true → s.slot ≠ none
  ready s a := s.slot ≠ none ∧ (a = .drop → s.borrowed = false) ∧ (a = .read → s.borrowed = true)
  ref s r := if r = 0 ∧ s.borrowed then some 0 else none
  heap s a := if a = 0 then s.slot else none
  shared p r := p = .lent ∧ r = 0
  keeps _ i _ := i = .read

theorem localSound : BaseSound localHost := by
  constructor
  · simp [localHost, valid]
  · intro t s inv
    change Phase at t
    cases t <;> simp [localHost, valid] at * <;> simp [inv]
  · intro t s i k inv ok
    cases ok <;> simp [localHost, valid] at * <;> simp [inv]
  · intro t s i k inv ok
    cases ok <;> simp [localHost, valid, update] at * <;> simp [inv]
  · intro t s r inv loan
    obtain ⟨rfl, rfl⟩ := loan
    change Local at s
    obtain ⟨borrowed, owned⟩ := inv
    obtain ⟨v, hv⟩ := Option.ne_none_iff_exists'.mp owned
    exact ⟨0, v, by simp [localHost, borrowed], hv⟩
  · intro t s i k r a v inv ok keeps loan ref val
    cases ok <;> simp [localHost] at keeps
    exact ⟨loan, ref, val⟩

abbrev A := Source localHost

def listCode (xs : List A) : Program A := fun pc =>
  (xs.drop pc).head?.map (fun a => (a, fun _ => pc+1))

def Checks (t : Static localHost) : List A → Prop
  | [] => ∀ d, ¬ t.ctx.live d
  | a :: xs => ∃ k, Typed Examples.lanes t a k ∧ ∀ b, Checks (k b) xs

theorem certificate {xs : List A} (ok : Checks (initial localHost) xs) :
    Extension.Verified Examples.lanes (listCode xs) (fun pc t => Checks t (xs.drop pc)) := by
  refine ⟨by simpa, ?_⟩
  intro pc t h
  unfold listCode
  cases e : xs.drop pc with
  | nil => simpa [e, Checks] using h
  | cons op rest =>
    rw [e] at h
    obtain ⟨k, allow, next⟩ := h
    have tail : xs.drop (pc+1) = rest := by rw [← List.drop_drop, e]; rfl
    exact ⟨k, allow, fun b => by change Checks (k b) (xs.drop (pc+1)); rw [tail]; exact next b⟩

-- An ordinary borrow is attached to a lane, then moves to its parent. An opaque
-- handle is retained across ordinary host work and read back through the saved root.
def mixed : List A :=
  [.base Cmd.lend, .graph (.enter 0 0), .graph (.enter 1 1), .graph (.place 1 1 0 7),
   .attach 0 1 1 0, .graph (.exit 1 1 (some 0)), .save 0 0, .base Cmd.read,
   .restore 0 1, .discard 0, .graph (.forget 0), .graph (.forget 1),
   .graph (.exit 0 0 none), .base Cmd.finish, .base Cmd.drop]

theorem mixedChecked : Checks (initial localHost) mixed := by
  refine ⟨_, .base Accept.lend (by simp [initial]), fun _ =>
    ⟨_, .graph (.enter 0 (by simp [initial, Ctx.free, start]) (by simp [initial, start, Examples.lanes]))
      (by simp [PreserveRoots, initial]), fun _ =>
    ⟨_, .graph (.enter 1 (by simp [initial, Ctx.free, start, Ctx.openAt, put])
      (by intro p e; change some 0 = some p at e; cases e; exact ⟨⟨0, rfl⟩, rfl⟩))
      (by simp [PreserveRoots, initial]), fun _ =>
    ⟨_, .graph (.place 1 1 0 7 rfl rfl) (by simp [PreserveRoots, initial]), fun _ =>
    ⟨_, .attach 0 1 1 0 rfl ⟨rfl, rfl⟩ rfl, fun _ => ?_⟩⟩⟩⟩⟩
  refine ⟨_, .graph (.exit 1 1 (some 0) rfl ?_ ?_) (by simp [PreserveRoots, initial]), fun _ =>
    ⟨_, .save 0 0 (ptr 0) rfl, fun _ =>
    ⟨_, .base Accept.read (fun _ _ _ _ => rfl), fun _ =>
    ⟨_, .restore 0 0 1 0 rfl rfl rfl, fun _ => ⟨_, .discard 0, fun _ => ?_⟩⟩⟩⟩⟩
  · intro i live ne
    simp [initial, Ctx.live, Ctx.bind, Ctx.openAt, start, put, ne] at live
    subst i
    simp [Examples.lanes]
  · refine ⟨rfl, ⟨0, rfl⟩, by decide, ?_, ?_⟩
    · intro f
      by_cases e : f = 0 <;> simp [Examples.lanes, rename, e]
    · intro x u hu
      simp [initial, Ctx.openAt, Ctx.bind, start, put] at hu
      obtain ⟨_, rfl⟩ := hu
      exact fun _ => rfl
  refine ⟨_, .graph (.forget 0) ?_, fun _ => ⟨_, .graph (.forget 1) ?_, fun _ =>
    ⟨_, .graph (.exit 0 0 none rfl ?_ ?_) ?_, fun _ =>
    ⟨_, .base Accept.finish ?_, fun _ => ⟨_, .base Accept.drop ?_, fun _ => ?_⟩⟩⟩⟩⟩
  · simp [PreserveRoots, initial, put]; exact fun _ ne h => (ne h).elim
  · simp [PreserveRoots, initial, put]; exact fun _ ne h => (ne h).elim
  · intro i live ne
    simp [initial, Ctx.live, Ctx.exit, Ctx.bind, Ctx.openAt, start, put, ne] at live
  · intro x u hu
    simp only [initial, Ctx.exit, Ctx.bind, Ctx.openAt, start, put] at hu
    repeat' split at hu
    all_goals simp_all
  · simp [PreserveRoots, initial, put]; exact fun _ ne h => (ne h).elim
  · intro j d r link
    by_cases e : j = 0 <;> simp [initial, transfer, lower, put, e, rename] at link
  · intro j d r link
    by_cases e : j = 0 <;> simp [initial, transfer, lower, put, e, rename] at link
  · intro i live
    simp [initial, Ctx.live, Ctx.exit, Ctx.bind, Ctx.openAt, start, put] at live
    repeat' split at live
    all_goals simp_all

theorem mixedSafe {past pc s} (steps : Runs (emit (listCode mixed)) past pc s) :
    Extension.Safe (emit (listCode mixed)) pc s (audit (listCode mixed) past) :=
  relativeSafety localSound (certificate mixedChecked) steps

def eval (xs : List A) := xs.foldl (fun s act => execute s (compile act)) (empty localHost)

example : let mid := eval (mixed.take 9)
          mid.saved 0 = some 7 ∧ mid.graph.reg 1 = some 7 ∧
          mid.imports 0 = some (0,0,0,(42 : Nat)) ∧
          (eval mixed).imports 0 = none ∧ ((eval mixed).base : Local).slot = none := by
  exact ⟨rfl, rfl, rfl, rfl, rfl⟩

-- Each weakened program is locally admissible on the side that performs the bad action.
-- Losing the cross-boundary obligation is sufficient to break the combined invariant.
def captured : Static localHost :=
  ⟨Phase.owned, (start.openAt 0).bind 0 (some (ptr 0)), put (fun _ => none) 0 (some 0), fun _ => none⟩

theorem hiddenRootRequired :
    (∃ k, Check Examples.graph captured.ctx (.forget 0) k) ∧
    (∀ k, ¬ Typed Examples.graph captured (.graph (.forget 0)) k) ∧
    ∀ q, ¬ SafeState (eval [.graph (.enter 0 0), .graph (.place 0 0 0 7),
      .save 0 0, .graph (.forget 0), .graph (.exit 0 0 none)]) q := by
  refine ⟨⟨_, .forget 0⟩, ?_, ?_⟩
  · intro k bad
    cases bad with
    | graph ok keep =>
      cases ok
      exact Option.noConfusion (show none = some (ptr 0) from keep 0 0 rfl false)
  · intro q safe
    obtain ⟨v, hv⟩ := safe.2.2.2.1 0 7 rfl
    exact Option.noConfusion (show none = some v from hv)

def imported : Static localHost :=
  ⟨Phase.lent, start.openAt 0, fun _ => none, put (fun _ => none) 0 (some (0,0))⟩

theorem externalLoanRequired :
    (∃ k, localHost.check imported.base Cmd.finish k) ∧
    (∀ k, ¬ Typed Examples.lanes imported (.base Cmd.finish) k) ∧
    let s := execute (eval (mixed.take 9)) (.base Cmd.finish)
    localHost.safe s.base ∧ ∀ q, ¬ SafeState s q := by
  refine ⟨⟨_, Accept.finish⟩, ?_, ?_⟩
  · intro k bad
    cases bad with
    | base _ stable => exact Cmd.noConfusion (show Cmd.finish = Cmd.read from stable 0 0 0 rfl)
  · refine ⟨fun h => (Bool.noConfusion (show false = true from h)), ?_⟩
    intro q safe
    have h := safe.2.2.2.2 0 0 0 0 (42 : Nat) rfl
    exact Option.noConfusion (show none = some (0 : Nat) from h.1)

end ZIL.Domain.Extension.Client
