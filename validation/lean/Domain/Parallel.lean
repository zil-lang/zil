import Domain.Relative
import Domain.Client

-- Fork with fixed loans or a guarded pair of roots, join before resuming the parent.
-- Workers can observe fields and install edges. They do not retain new roots.
namespace ZIL.Domain.Parallel
open Extension

structure Touch where
  task : Nat
  x : Reg
  f : Field
  write : Bool
  value : Option Reg := none

abbrev Assignment := Reg → Nat

-- Shared loans may be sent to many tasks. A writer has exactly one destination.
def Assigned (o : Assignment) (q : Watch) (e : Touch) :=
  ∃ g, q e.x = some g ∧ g.hits e.f ∧ (e.write = true → g.write = true) ∧
    (g.write = true → o e.x = e.task)

-- A built-in identity test applies to two current register contents only.
def distinct (s : Flat) (x y : Reg) : Bool :=
  match s.reg x, s.reg y with
  | some a, some b => a != b
  | _, _ => false

inductive Dispatch where
  | loans (o : Assignment)
  | split (owner x y : Reg)

def Dispatch.enabled (s : Flat) : Dispatch → Prop
  | .loans _ => True
  | .split _ x y => distinct s x y = true

def Dispatch.via : Dispatch → Option Reg
  | .loans _ => none
  | .split owner _ _ => some owner

def route (q : Watch) (e : Touch) : Dispatch → Prop
  | .loans o => Assigned o q e
  | .split _ x y => (e.task = 0 ∧ e.x = x) ∨ (e.task = 1 ∧ e.x = y)

def Allowed (L : Layout) (c : Ctx) (o : Dispatch) (e : Touch) :=
  route (observe c) e o ∧
  if e.write then Check L c (.store o.via e.x e.f e.value) (fun _ => c)
  else ∃ d, Access L c e.x d e.f false o.via

variable {L : Layout} {o : Dispatch} {x y : Touch} {a : Addr}
variable {H : Host} {s u v : State H} {t : Static H} {m : Mem}

def act (s : State H) (e : Touch) :=
  if e.write then execute s (.graph (.store e.x e.f e.value)) else s

inductive Interleave (L : Layout) (c : Ctx) (o : Dispatch) (s : State H) : State H → Prop
  | start : Interleave L c o s s
  | step {u e} (pre : Interleave L c o s u) (ok : Allowed L c o e) :
      Interleave L c o s (act u e)

theorem stable (i : Match L t s m) (run : Interleave L t.ctx o s u) :
    u.graph.reg = s.graph.reg ∧ ∃ n, Match L t u n := by
  induction run with
  | start => exact ⟨rfl, m, i⟩
  | @step u e _ ok ih =>
    obtain ⟨reg, n, sim⟩ := ih
    obtain ⟨_, ok⟩ := ok
    unfold act
    split at ok
    · rename_i w
      rw [ite_eq_left w]
      refine ⟨?_, _, graphStep sim ok (fun j x h _ => sim.root j x h)⟩
      simp only [execute, exec]
      split <;> exact reg
    · rename_i r
      rw [ite_eq_right r]
      exact ⟨reg, n, sim⟩

-- Compare actions even at different prefixes, on concrete addresses and leaf fields.
theorem noRace (i : Match L t s m) (enabled : o.enabled s.graph)
    (p : Interleave L t.ctx o s u) (r : Interleave L t.ctx o s v)
    (one : Allowed L t.ctx o x) (two : Allowed L t.ctx o y) (tasks : x.task ≠ y.task)
    (field : x.f = y.f) (rx : u.graph.reg x.x = some a) (ry : v.graph.reg y.x = some a) :
    x.write = false ∧ y.write = false := by
  rw [(stable i p).1] at rx
  rw [(stable i r).1] at ry
  cases o with
  | split owner l rr =>
    change distinct s.graph l rr = true at enabled
    rcases one.1 with ⟨tx, xx⟩ | ⟨tx, xx⟩ <;> rcases two.1 with ⟨ty, yy⟩ | ⟨ty, yy⟩
    · exact (tasks (tx.trans ty.symm)).elim
    · rw [xx] at rx; rw [yy] at ry; simp [distinct, rx, ry] at enabled
    · rw [xx] at rx; rw [yy] at ry; simp [distinct, rx, ry] at enabled
    · exact (tasks (tx.trans ty.symm)).elim
  | loans o =>
    rw [i.rep] at rx ry
    obtain ⟨g, gx, fx, wx, ox⟩ := one.1
    obtain ⟨h, hy, fy, wy, oy⟩ := two.1
    rw [field] at fx
    have shared : g.write = false ∧ h.write = false := by
      by_cases eq : x.x = y.x
      · rw [eq, hy] at gx
        cases gx
        rw [eq] at ox
        have ro := Bool.eq_false_iff.mpr (fun w => tasks ((ox w).symm.trans (oy w)))
        exact ⟨ro, ro⟩
      · exact (rawAlias i.inv).2 _ _ _ _ _ _ eq gx hy rx ry fx fy
    simp [shared.1] at wx
    simp [shared.2] at wy
    exact ⟨wx, wy⟩

def ReadyAt (s : State H) (q : Watch) (e : Touch) :=
  if e.write then NoFault s.graph q (.store e.x e.f e.value)
  else MayTouch s.graph q e.x e.f false ∧
    ∀ b, s.graph.load e.x e.f = some b → ∃ v, s.graph.data b = some v

theorem workerReady (i : Match L t s m) (ok : Allowed L t.ctx o x) :
    ReadyAt s (observe t.ctx) x := by
  obtain ⟨_, ok⟩ := ok
  rw [ReadyAt, i.rep]
  split at ok
  · rename_i w
    rw [ite_eq_left w]
    exact rawReady i.inv ok
  · rename_i r
    rw [ite_eq_right r]
    obtain ⟨_, read⟩ := ok
    refine ⟨rawAccess i.inv read, ?_⟩
    intro b hit
    obtain ⟨a, _, hit⟩ := Option.bind_eq_some_iff.mp hit
    obtain ⟨f, data, edge⟩ := Option.bind_eq_some_iff.mp hit
    exact (validRefs i.inv).2.1 a f _ b data edge

-- At any certified program point, insertion of a scoped worker phase preserves
-- the parent's next-step guarantee, including the state of both boundary tables.
theorem parallelSafety {src : Program (Source H)} {cert : Cert H} {past pc}
    (h : BaseSound H) (checked : Extension.Verified L src cert)
    (toFork : Runs (emit src) past pc s) (owner : Dispatch) (enabled : owner.enabled s.graph) :
    ∃ ctx, observe ctx = audit src past ∧
      (∀ u, Interleave L ctx owner s u →
        Extension.Safe (emit src) pc u (audit src past) ∧
        ∀ e, Allowed L ctx owner e → ReadyAt u (audit src past) e) ∧
      ∀ u v x y a, Interleave L ctx owner s u → Interleave L ctx owner s v →
        Allowed L ctx owner x → Allowed L ctx owner y → x.task ≠ y.task → x.f = y.f →
        u.graph.reg x.x = some a → v.graph.reg y.x = some a →
        x.write = false ∧ y.write = false := by
  obtain ⟨t, m, typed, sim, q⟩ := simulate h checked toFork
  refine ⟨t.ctx, q.symm, ?_, fun _ _ _ _ _ => noRace sim enabled⟩
  intro u workers
  obtain ⟨_, _, joined⟩ := stable sim workers
  rw [q]
  exact ⟨safeAt h checked typed joined, fun _ => workerReady joined⟩

namespace Example
open Client

def writeField (f : Field) : Grant := ⟨some f, true⟩
def setup : List A := [.graph (.enter 0 0), .graph (.place 0 0 0 7),
  .graph (.borrow 0 1 0 (writeField 0)), .graph (.borrow 0 2 0 (writeField 1))]
def splitCtx := ((((start.openAt 0).bind 0 (some (ptr 0))).bind 1
  (some ⟨0, some (writeField 0)⟩)).bind 2 (some ⟨0, some (writeField 1)⟩))
def left : Touch := ⟨1,1,0,true,some 0⟩
def right : Touch := ⟨2,2,1,true,some 0⟩

-- Two tasks write self-edges to disjoint fields of the same node.
theorem disjointWrites :
    (∃ m, Match Examples.graph {Extension.initial localHost with ctx := splitCtx} (eval setup) m) ∧
    Interleave Examples.graph splitCtx (.loans id) (eval setup) (act (act (eval setup) left) right) ∧
    (act (act (eval setup) left) right).graph.load 0 0 = some 7 ∧
    (act (act (eval setup) left) right).graph.load 0 1 = some 7 ∧
    ¬ Assigned id (observe splitCtx) {left with task := 2} := by
  refine ⟨?_, .step (.step .start ?_) ?_, rfl, rfl, ?_⟩
  · have i := beginMatch localSound Examples.graph
    have j := graphStep i (.enter 0 (by simp [Ctx.free, Extension.initial, start]) (by simp [Examples.graph]))
      (by simp [PreserveRoots, Extension.initial])
    have k := graphStep j (.place 0 0 0 7 rfl rfl) (by simp [PreserveRoots, Extension.initial])
    have l := graphStep k (.borrow 0 1 0 0 (writeField 0) rfl rfl rfl (by
      intro x t hx
      simp [Ctx.bind, Ctx.openAt, Extension.initial, start, put] at hx
      rw [← hx.2]; simp [ptr, Compatible])) (by simp [PreserveRoots, Extension.initial])
    refine ⟨_, graphStep l (.borrow 0 2 0 0 (writeField 1) rfl rfl rfl ?_)
      (by simp [PreserveRoots, Extension.initial])⟩
    intro x t hx
    simp only [Ctx.bind, Ctx.openAt, Extension.initial, start, put] at hx
    split at hx
    · cases hx
      intro g h hg hh _ f fg fh
      cases hg
      cases hh
      simp [Grant.hits, writeField] at fg fh
      subst f; contradiction
    · split at hx
      · cases hx; simp [Compatible, ptr]
      · contradiction
  · exact ⟨⟨writeField 0, rfl, .inr rfl, fun _ => rfl, fun _ => rfl⟩,
      Check.store 1 0 0 (some 0) (.borrowed (writeField 0) rfl (.inr rfl) (fun _ => rfl))
        (by rintro _ h; cases h; rfl) (fun _ => Nat.le_refl _)⟩
  · exact ⟨⟨writeField 1, rfl, .inr rfl, fun _ => rfl, fun _ => rfl⟩,
      Check.store 2 1 0 (some 0) (.borrowed (writeField 1) rfl (.inr rfl) (fun _ => rfl))
        (by rintro _ h; cases h; rfl) (fun _ => Nat.le_refl _)⟩
  · rintro ⟨g, _, _, w, owned⟩
    exact absurd (show 1 = 2 from owned (w rfl)) (by decide)

def pair : List A := [.graph (.enter 0 0), .graph (.place 0 0 0 7), .graph (.place 0 0 1 8)]
def pairCtx := ((start.openAt 0).bind 0 (some (ptr 0))).bind 1 (some (ptr 0))
def point (task : Nat) : Touch := ⟨task, task, 0, true, some 0⟩
def joined := act (act (eval pair) (point 0)) (point 1)

-- Two nodes, same field, same domain, different addresses. Both now point to slot 7.
-- The two loaded handles do not inherit the separation of their sources.
theorem guardedWrites :
    (∃ m, Match Examples.graph {Extension.initial localHost with ctx := pairCtx} (eval pair) m) ∧
    (Dispatch.split 0 0 1).enabled (eval pair).graph ∧
    Interleave Examples.graph pairCtx (.split 0 0 1) (eval pair) joined ∧
    distinct joined.graph 0 1 = true ∧
    let afterLoads := exec (exec joined.graph (.load 0 0 2)) (.load 1 0 3)
    afterLoads.reg 2 = some 7 ∧ afterLoads.reg 3 = some 7 ∧
    ¬ (Dispatch.split 0 2 3).enabled afterLoads := by
  have guard : CanHold Examples.graph pairCtx ⟨0, some ⟨some 0, true⟩⟩ := by
    intro x t h
    simp only [pairCtx, Ctx.bind, Ctx.openAt, start, put] at h
    repeat' split at h
    all_goals first | contradiction | (cases h; simp [ptr, Compatible])
  refine ⟨?_, rfl, .step (.step .start ?_) ?_, rfl, rfl, rfl, by change ¬ (false = true); decide⟩
  · have i := beginMatch localSound Examples.graph
    have j := graphStep i (.enter 0 (by simp [Ctx.free, Extension.initial, start]) (by simp [Examples.graph]))
      (by simp [PreserveRoots, Extension.initial])
    have k := graphStep j (.place 0 0 0 7 rfl rfl) (by simp [PreserveRoots, Extension.initial])
    exact ⟨_, graphStep k (.place 0 0 1 8 rfl rfl) (by simp [PreserveRoots, Extension.initial])⟩
  · exact ⟨.inl ⟨rfl,rfl⟩, Check.store 0 0 0 (some 0) (.direct 0 rfl rfl guard)
      (by rintro _ h; cases h; rfl) (fun _ => Nat.le_refl _)⟩
  · exact ⟨.inr ⟨rfl,rfl⟩, Check.store 1 0 0 (some 0) (.direct 0 rfl rfl guard)
      (by rintro _ h; cases h; rfl) (fun _ => Nat.le_refl _)⟩

end Example
end ZIL.Domain.Parallel
