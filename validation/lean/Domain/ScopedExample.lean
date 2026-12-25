import Domain.Scoped

-- A cancelled writer, an owner Drop that unlinks its self-edge and a slot
-- destructor that reads a pinned ordinary value before returning the loan.
namespace ZIL.Domain.Scoped.Example
open Extension Parallel Async Cleanup
open Extension.Client (localHost localSound Cmd)

abbrev T := Static localHost

def g : Grant := ⟨some 0, true⟩
def write : Touch := ⟨1, 1, 0, true, some 0⟩

def dispose : Plan localHost where
  owner := 0
  before := [.graph (.store none 1 0 none), .graph (.forget 1), .graph (.forget 0)]
  slot _ := [Cmd.read]

def w : Scope localHost where
  domain := 0
  parent := none
  dispatch := .loans id
  effects e := e = write
  plan _ := dispose
  next _ := 6
  onAlias := 5

def program : Code localHost
  | 0 => .act (.base Cmd.lend) (fun _ => 1)
  | 1 => .act (.graph (.enter 0 0)) (fun _ => 2)
  | 2 => .act (.graph (.place 0 0 0 7)) (fun _ => 3)
  | 3 => .act (.attach 0 0 0 0) (fun _ => 4)
  | 4 => .act (.graph (.borrow 0 1 0 g)) (fun _ => 5)
  | 5 => .scope w
  | 6 => .act (.base Cmd.finish) (fun _ => 7)
  | 7 => .act (.base Cmd.drop) (fun _ => 8)
  | _ => .stop

def lent : T := {Extension.initial localHost with base := Client.Phase.lent}
def opened : T := {lent with ctx := start.openAt 0}
def placed : T := {opened with ctx := opened.ctx.bind 0 (some (ptr 0))}
def pinned : T := {placed with deps := put placed.deps 0 (some (0,0))}
def active : T := {pinned with ctx := pinned.ctx.bind 1 (some ⟨0,some g⟩)}
def cleared : T := {active with ctx := (active.ctx.bind 1 none).bind 0 none}

def closed (t : T) := (∀ d, ¬ t.ctx.live d) ∧ (∀ j, t.deps j = none)

def cert : Cert localHost
  | 0, t => t = Extension.initial localHost
  | 1, t => t = lent
  | 2, t => t = opened
  | 3, t => t = placed
  | 4, t => t = pinned
  | 5, t => t = active
  | 6, t => t.base = Client.Phase.lent ∧ closed t
  | 7, t => t.base = Client.Phase.owned ∧ closed t
  | _, t => closed t

theorem destructors (xs : List Addr) :
    Checks Examples.graph cleared (fun v => Checks Examples.graph v (cert 6)
      [lastOp dispose 0 none]) (bodies dispose xs) := by
  induction xs with
  | cons a xs ih =>
    exact ⟨_, .base Client.Accept.read (fun _ _ _ _ => rfl), fun _ => ih⟩
  | nil =>
    refine ⟨_, .graph (.exit 0 0 none rfl (by simp [Leaf, Examples.graph]) ?_)
      (by simp [PreserveRoots, cleared, active, pinned, placed, opened, lent, Extension.initial]), ?_⟩
    · intro x u hu
      simp [cleared, active, pinned, placed, opened, lent, Ctx.bind, Ctx.openAt, start, put] at hu
      repeat' split at hu
      all_goals simp_all
    · intro b
      refine ⟨rfl, ?_, ?_⟩
      · intro d
        simp [Ctx.live, Ctx.exit, cleared, active, pinned, placed, opened, Ctx.bind, Ctx.openAt, start, put]
      · intro j
        by_cases e : j = 0 <;>
          simp [cleared, active, pinned, placed, opened, lent, Extension.initial, lower, transfer, e]

theorem ownerDrop : Legal Examples.graph active dispose 0 none (cert 6) := by
  refine ⟨⟨0, rfl⟩, by simp [dispose, ordinary], fun _ => List.Perm.refl _, ?_⟩
  have noRoots : ∀ j, active.roots j = none := fun _ => rfl
  refine ⟨_, .graph (.store 1 0 0 none (.borrowed g rfl (.inr rfl) (fun _ => rfl))
    (by simp) (by simp)) (by simp [PreserveRoots, noRoots]), fun _ =>
    ⟨_, .graph (.forget 1) (by simp [PreserveRoots, noRoots]), fun _ =>
    ⟨_, .graph (.forget 0) (by simp [PreserveRoots, noRoots]), fun _ => ?_⟩⟩⟩
  exact fun xs _ _ => destructors xs

theorem checked : WellTyped Examples.graph program cert := by
  refine ⟨rfl, ?_⟩
  intro pc t ok
  match pc with
  | 0 => subst t; exact ⟨trivial, _, .base Client.Accept.lend (by simp [Extension.initial]), fun _ => rfl⟩
  | 1 =>
    subst t
    exact ⟨trivial, _, .graph (.enter 0 (by simp [lent, Extension.initial, Ctx.free, start])
      (by simp [Examples.graph])) (by simp [PreserveRoots, lent, Extension.initial]), fun _ => rfl⟩
  | 2 =>
    subst t
    exact ⟨trivial, _, .graph (.place 0 0 0 7 rfl rfl)
      (by simp [PreserveRoots, opened, lent, Extension.initial]), fun _ => rfl⟩
  | 3 => subst t; exact ⟨trivial, _, .attach 0 0 0 0 rfl ⟨rfl,rfl⟩ rfl, fun _ => rfl⟩
  | 4 =>
    subst t
    refine ⟨trivial, _, .graph (.borrow 0 1 0 0 g rfl rfl rfl ?_)
      (by simp [PreserveRoots, pinned, placed, opened, lent, Extension.initial]), fun _ => rfl⟩
    intro x u hu
    simp [pinned, placed, opened, Ctx.bind, Ctx.openAt, start, put] at hu
    rw [← hu.2]; simp [ptr, Compatible]
  | 5 =>
    subst t
    refine ⟨rfl, ?_, by simp [w], ?_⟩
    · rintro e rfl
      exact ⟨⟨g, rfl, .inr rfl, fun _ => rfl, fun _ => rfl⟩,
        Check.store 1 0 0 (some 0) (.borrowed g rfl (.inr rfl) (fun _ => rfl))
          (by rintro _ h; cases h; rfl) (fun _ => Nat.le_refl _)⟩
    · intro r; cases r <;> exact ownerDrop
  | 6 =>
    obtain ⟨phase, closed⟩ := ok
    exact ⟨trivial, _, .base (by rw [phase]; exact Client.Accept.finish)
      (by simp [closed.2]), fun _ => ⟨rfl, closed⟩⟩
  | 7 =>
    obtain ⟨phase, closed⟩ := ok
    exact ⟨trivial, _, .base (k := fun _ => Client.Phase.gone) (by rw [phase]; exact Client.Accept.drop)
      (by simp [closed.2]), fun _ => closed⟩
  | _ + 8 => exact ok.1

theorem allSchedules {pc s q} (tr : Runs program pc s q) : Safe program pc s q :=
  safeCore localSound checked (by intro pc api n; unfold program; split <;> simp) tr

def startState := Client.eval [.base Cmd.lend, .graph (.enter 0 0), .graph (.place 0 0 0 7),
  .attach 0 0 0 0, .graph (.borrow 0 1 0 g)]

theorem reached : Runs program 5 startState (observe active.ctx) := by
  have a := Runs.step (code := program) .init (a := .base Cmd.lend) (n := fun _ => 1) rfl
  have b := a.step (a := .graph (.enter 0 0)) (n := fun _ => 2) rfl
  have c := b.step (a := .graph (.place 0 0 0 7)) (n := fun _ => 3) rfl
  have d := c.step (a := .attach 0 0 0 0) (n := fun _ => 4) rfl
  have e := d.step (a := .graph (.borrow 0 1 0 g)) (n := fun _ => 5) rfl
  have eq : observe active.ctx = put (fun _ => none) 1 (some g) := by
    funext x
    by_cases h : x = 1 <;> by_cases k : x = 0 <;>
      simp [observe, active, pinned, placed, opened, Ctx.bind, Ctx.openAt, start, put, ptr, h, k]
  rw [eq]
  exact e

def waiting : Book := [Signal.spawn 1, .issue write, .park 1, .discard 1,
  .leave .tail, .cancel, .seal 1].foldl tick {}

theorem pending : Within w startState waiting startState := by
  have a := Within.step (w := w) (s := startState) .start (z := .spawn 1) ⟨rfl, rfl⟩ trivial
  have b := a.step (z := .issue write) ⟨⟨_, rfl, rfl, rfl⟩, .inl rfl⟩ rfl
  have c := b.step (z := .park 1) ⟨_, rfl, rfl⟩ trivial
  have d := c.step (z := .discard 1) ⟨_, rfl, rfl⟩ trivial
  have e := d.step (z := .leave .tail) rfl trivial
  have f := e.step (z := .cancel) ⟨(by intro h; cases h), ⟨1, _, rfl, by intro h; cases h⟩⟩ trivial
  exact f.step (z := .seal 1) ⟨_, rfl, .inr rfl⟩ trivial

-- A missing handle, a cancellation request and a closed producer all coexist with
-- an outstanding write. Releasing on any of those signals would invalidate the write.
theorem earlyReleaseRejected :
    (∀ r, ¬ Joined waiting r) ∧ ¬ Async.Accept waiting (.finish 1) ∧
    Async.Accept waiting (.complete write) ∧
    ¬ ReadyAt (execute startState (.graph (.release 0))) (observe active.ctx) write := by
  refine ⟨?_, ?_, ⟨_, rfl, rfl⟩, ?_⟩
  · intro r j
    exact Async.Phase.noConfusion (show Async.Phase.sealed = .done from j.2 1 _ rfl)
  · rintro ⟨job, hj, _, clear⟩
    have eq : waiting.jobs 1 = some ⟨.sealed, some write, false⟩ := rfl
    rw [eq] at hj
    cases hj
    exact Option.noConfusion clear
  · intro ready
    obtain ⟨a, f, reg, data⟩ := ready.1.1
    have addr : some 7 = some a := reg
    cases addr
    exact Option.noConfusion (show none = some f from data)

def completed := tick (tick waiting (.complete write)) (.finish 1)
def committed := Parallel.act startState write
def disposed := close w .cancel committed

theorem cancellation :
    Within w startState completed committed ∧ Joined completed .cancel ∧
    committed.graph.load 0 0 = some 7 ∧
    (eval committed dispose.before).graph.load 0 0 = none ∧
    ledger dispose (eval committed dispose.before).graph 0 none = [7] ∧
    disposed.graph.data 7 = none ∧ disposed.imports 0 = none ∧
    ∃ s q, Runs program 8 s q ∧ Done s ∧ (s.base : Client.Local).slot = none := by
  have drain := pending.step (z := .complete write) earlyReleaseRejected.2.2.1 trivial
  have endRun : Within w startState completed committed :=
    drain.step (z := .finish 1) ⟨_, rfl, rfl, rfl⟩ trivial
  have join : Joined completed .cancel := by
    refine ⟨rfl, ?_⟩
    intro j job hj
    by_cases one : j = 1
    · subst j
      have eq : completed.jobs 1 = some ⟨.done, none, false⟩ := rfl
      rw [eq] at hj; cases hj; rfl
    · simp [completed, waiting, List.foldl, tick, Book.edit, put, write, one] at hj
  have exited := reached.leave (w := w) rfl trivial endRun join
  have finish := exited.step (a := .base Cmd.finish) (n := fun _ => 7) rfl
  have drop := finish.step (a := .base Cmd.drop) (n := fun _ => 8) rfl
  exact ⟨endRun, join, rfl, rfl, rfl, rfl, rfl, _, _, drop, (allSchedules drop).2, rfl⟩

end ZIL.Domain.Scoped.Example
