import Domain.Relative
import Domain.Client

-- Fork with a fixed set of loans, join before resuming the parent.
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

def Allowed (L : Layout) (c : Ctx) (o : Assignment) (e : Touch) :=
  Assigned o (observe c) e ∧
  if e.write then Check L c (.store none e.x e.f e.value) (fun _ => c)
  else ∃ d, Access L c e.x d e.f false none

variable {L : Layout} {c : Ctx} {o : Assignment} {x y : Touch} {a : Addr}
variable {H : Host} {s u v : State H} {t : Static H} {m : Mem}

def act (s : State H) (e : Touch) :=
  if e.write then execute s (.graph (.store e.x e.f e.value)) else s

inductive Interleave (L : Layout) (c : Ctx) (o : Assignment) (s : State H) : State H → Prop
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
      rw [if_pos w]
      refine ⟨?_, _, graphStep sim ok (fun _ _ _ _ => rfl)⟩
      simp only [execute, exec]
      split <;> exact reg
    · rename_i r
      rw [if_neg r]
      exact ⟨reg, n, sim⟩

-- Compare actions even at different prefixes, on concrete addresses and leaf fields.
theorem noRace (i : Match L t s m) (p : Interleave L t.ctx o s u) (r : Interleave L t.ctx o s v)
    (one : Allowed L t.ctx o x) (two : Allowed L t.ctx o y) (tasks : x.task ≠ y.task)
    (field : x.f = y.f) (rx : u.graph.reg x.x = some a) (ry : v.graph.reg y.x = some a) :
    x.write = false ∧ y.write = false := by
  rw [(stable i p).1, i.rep] at rx
  rw [(stable i r).1, i.rep] at ry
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
    rw [if_pos w]
    exact rawReady i.inv ok
  · rename_i r
    rw [if_neg r]
    obtain ⟨_, read⟩ := ok
    refine ⟨rawAccess i.inv read, ?_⟩
    intro b hit
    obtain ⟨a, _, hit⟩ := Option.bind_eq_some.mp hit
    obtain ⟨f, data, edge⟩ := Option.bind_eq_some.mp hit
    exact (validRefs i.inv).2.1 a f _ b data edge

-- At any certified program point, insertion of a scoped worker phase preserves
-- the parent's next-step guarantee, including the state of both boundary tables.
theorem parallelSafety {src : Program (Source H)} {cert : Cert H} {past pc}
    (h : BaseSound H) (checked : Extension.Verified L src cert)
    (toFork : Runs (emit src) past pc s) (owner : Assignment) :
    ∃ ctx, observe ctx = audit src past ∧
      (∀ u, Interleave L ctx owner s u →
        Extension.Safe (emit src) pc u (audit src past) ∧
        ∀ e, Allowed L ctx owner e → ReadyAt u (audit src past) e) ∧
      ∀ u v x y a, Interleave L ctx owner s u → Interleave L ctx owner s v →
        Allowed L ctx owner x → Allowed L ctx owner y → x.task ≠ y.task → x.f = y.f →
        u.graph.reg x.x = some a → v.graph.reg y.x = some a →
        x.write = false ∧ y.write = false := by
  obtain ⟨t, m, typed, sim, q⟩ := simulate h checked toFork
  refine ⟨t.ctx, q.symm, ?_, fun _ _ _ _ _ => noRace sim⟩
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
    Interleave Examples.graph splitCtx id (eval setup) (act (act (eval setup) left) right) ∧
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

end Example
end ZIL.Domain.Parallel
