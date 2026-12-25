import Domain.Safety

namespace ZIL.Domain
variable {L : Layout} {c : Ctx} {m n : Mem} {x a d o : Nat} {k : Bool → Ctx}

-- Partial reclamation may leave arbitrary private debris, even stale edges among dead
-- cells. Survivor roots and cells are unchanged. Drop code cannot acquire hidden roots.
structure Retains (m n : Mem) : Prop where
  roots : n.reg = m.reg
  cells : ∀ a v, m.heap a = some v → n.heap a = some v

theorem samePaths (i : Inv L c m) (r : Retains m n) : Reach n x a ↔ Reach m x a := by
  constructor
  · intro p
    induction p with
    | root a root => exact .root a (by rwa [r.roots] at root)
    | edge _ h e ih =>
      obtain ⟨_, v, _, hv, _⟩ := reachable i ih
      rw [r.cells _ _ hv] at h
      cases h
      exact .edge ih hv e
  · intro p
    induction p with
    | root a root => exact .root a (by rwa [r.roots])
    | edge _ h e ih => exact .edge ih (r.cells _ _ h) e

-- The predicate chooses any intermediate subset, independently of order and graph shape.
def partialRelease (m : Mem) (d : Id) (freed : Addr → Bool) : Mem :=
  {m with live := put m.live d false, heap := fun a =>
    if freed a then (m.exit d none).heap a else m.heap a}

theorem retainsSurvivors (m : Mem) (d : Id) (freed : Addr → Bool) :
    Retains (m.exit d none) (partialRelease m d freed) := by
  refine ⟨rfl, ?_⟩
  intro a v hv
  simp only [partialRelease]
  split
  · exact hv
  · obtain ⟨u, hu, _, _, keep⟩ := surviving hv
    have ne : u.arena ≠ d := fun h => keep h rfl
    rw [kept hu ne none] at hv
    exact hu.trans hv

-- Every accessible slot is live and has the same contents throughout the entire teardown.
theorem teardownSafety (i : Inv L c m) (ok : Check L c (.exit d o none) k)
    (freed : Addr → Bool) (p : Reach (partialRelease m d freed) x a) :
    ∃ v, v.arena ≠ d ∧ m.heap a = some v ∧ (partialRelease m d freed).heap a = some v ∧
      (m.exit d none).heap a = some v ∧ m.live v.arena = true := by
  have final : Inv L (k false) (m.exit d none) := preservation i ok
  have retain := retainsSurvivors m d freed
  obtain ⟨_, v, _, hv, live, _⟩ := reachable final ((samePaths final retain).mp p)
  have still := (final.openIff _).mpr live
  have ne : v.arena ≠ d := by
    intro e
    simp [Mem.exit, e] at still
  have eq := (retainsSurvivors m d (fun _ => false)).cells a v hv
  exact ⟨v, ne, eq, retain.cells a v hv, hv, by simpa [Mem.exit, ne] using still⟩

end ZIL.Domain
