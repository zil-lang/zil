import Domain.Erasure

namespace ZIL.Domain

-- Ghost observations only. Neither exec nor branch takes this argument.
abbrev Watch := Reg → Option Grant
def observe (c : Ctx) : Watch := fun x => (c.env x).bind Token.loan
def record (q : Watch) : Op → Watch
  | .borrow _ y _ g => put q y (some g)
  | .forget x => put q x none
  | _ => q

-- These predicates refer to actual slot equality, without using the static alias partition.
def ValidRefs (s : Flat) :=
  (∀ x a, s.reg x = some a → ∃ v, s.data a = some v) ∧
  (∀ a v f b, s.data a = some v → v f = some b → ∃ u, s.data b = some u) ∧
  (∀ a v, s.data a = some v → ∃ d, s.owns d a = true ∧ ∀ j, s.owns j a = true → d = j) ∧
  (∀ d a, s.owns d a = true → ∃ v, s.data a = some v)

def Aliasing (s : Flat) (q : Watch) :=
  (∀ x g, q x = some g → ∃ a, s.reg x = some a) ∧
  ∀ x y a g h f, x ≠ y → q x = some g → q y = some h → s.reg x = some a →
    s.reg y = some a → g.hits f → h.hits f → g.write = false ∧ h.write = false

def Flat.bound (s : Flat) (x : Reg) := ∃ a v, s.reg x = some a ∧ s.data a = some v

def MayTouch (s : Flat) (q : Watch) (x : Reg) (f : Field) (write : Bool) :=
  s.bound x ∧ (∀ g, q x = some g → g.hits f ∧ (write = true → g.write = true)) ∧
  ∀ y a h, y ≠ x → s.reg x = some a → s.reg y = some a → q y = some h → h.hits f →
    h.write = false ∧ write = false

-- All slots in a released pool must be unreachable even through other pools' private nodes.
def NoFault (s : Flat) (q : Watch) : Inst → Prop
  | .skip | .clear _ => True
  | .alloc _ _ hint => s.data (s.choose hint) = none
  | .copy x _ => s.bound x
  | .load x f _ => MayTouch s q x f false
  | .store x f y => MayTouch s q x f true ∧ ∀ r, y = some r → s.bound r
  | .splice d p => d ≠ p ∧ ∀ a x, s.owns d a = true → s.reg x = some a → q x = none
  | .release d => ∀ a, s.owns d a = true →
      (∀ x, s.reg x ≠ some a) ∧
      (∀ b v f, s.owns d b = false → s.data b = some v → v f ≠ some a)

variable {L : Layout} {c : Ctx} {m : Mem} {op : Op} {k : Bool → Ctx}

theorem observeStep (ok : Check L c op k) (b : Bool) :
    record (observe c) op = observe (k b) := by
  funext x
  cases ok with
  | enter | move | store => rfl
  | place _ _ y _ _ free | copy _ y _ _ free =>
    by_cases e : x = y <;> simp [observe, record, Ctx.bind, e, free, ptr]
  | follow _ _ y _ _ free =>
    cases b <;> by_cases e : x = y <;> simp [observe, record, Ctx.bind, e, free, ptr]
  | borrow _ y _ _ _ _ _ _ _ | forget y =>
    by_cases e : x = y <;> simp [observe, record, Ctx.bind, put, e]
  | exit d o p _ _ _ =>
    simp only [observe, record, Ctx.exit]
    cases c.env x <;> cases p <;> rfl

theorem validRefs (i : Inv L c m) : ValidRefs (erase m) := by
  refine ⟨?_, ?_, ?_, ?_⟩
  · intro x a r
    obtain ⟨_, v, _, hv, _⟩ := reachable i (.root a (x := x) r)
    exact ⟨v.edge, by simp [erase, hv]⟩
  · intro a v f b h e
    obtain ⟨u, hu, rfl⟩ := Option.map_eq_some.mp h
    obtain ⟨w, hw, _⟩ := (i.edges _ _ _ _ hu e).1
    exact ⟨w.edge, by simp [erase, hw]⟩
  · intro a v h
    obtain ⟨u, hu, rfl⟩ := Option.map_eq_some.mp h
    exact ⟨u.arena, by simp [erase, hu], by simp [erase, hu]⟩
  · intro d a h
    cases e : m.heap a with
    | none => simp [erase, e] at h
    | some v => exact ⟨v.edge, by simp [erase, e]⟩

theorem watched {x : Nat} {g : Grant} (h : observe c x = some g) :
    ∃ d, c.env x = some ⟨d, some g⟩ := by
  obtain ⟨⟨d, l⟩, e, rfl⟩ := Option.bind_eq_some.mp h
  exact ⟨d, e⟩

theorem rawAlias (i : Inv L c m) : Aliasing (erase m) (observe c) := by
  constructor
  · intro x g h
    obtain ⟨_, e⟩ := watched h
    obtain ⟨a, r, _⟩ := i.roots _ _ e
    exact ⟨a, r⟩
  · intro x y a g h f ne one two rx ry fx fy
    obtain ⟨_, bx⟩ := watched one
    obtain ⟨_, by'⟩ := watched two
    exact noConflictingLoans i ne bx by' rx ry fx fy

theorem boundOfRoot {x t} (i : Inv L c m) (root : c.env x = some t) : (erase m).bound x := by
  obtain ⟨a, r, v, hv, _⟩ := i.roots _ _ root
  exact ⟨a, v.edge, r, by simp [erase, hv]⟩

theorem rawAccess {x d f w via} (i : Inv L c m) (ac : Access L c x d f w via) :
    MayTouch (erase m) (observe c) x f w := by
  refine ⟨?_, ?_, ?_⟩
  · cases ac with
    | direct _ root _ _ | borrowed _ root _ _ => exact boundOfRoot i root
  · intro g h
    cases ac with
    | direct _ root _ _ => simp [observe, root, ptr] at h
    | borrowed g' root covers mode =>
      simp [observe, root] at h
      subst g
      exact ⟨covers, mode⟩
  · intro y a h ne rx ry hy hit
    obtain ⟨_, b⟩ := watched hy
    exact (noConflictingAccess i b hit ac ry rx).resolve_left (fun p => ne p.1)

theorem rawReady (i : Inv L c m) (ok : Check L c op k) :
    NoFault (erase m) (observe c) (lower op) := by
  have post := preservation i ok
  cases ok with
  | enter | move | forget => trivial
  | place _ _ _ hint _ _ =>
    simp only [lower, NoFault, chooseErase]
    simp [erase, i.unused]
  | copy _ _ _ root _ | borrow _ _ _ _ _ root _ _ _ => exact boundOfRoot i root
  | follow _ _ _ _ ac _ => exact rawAccess i ac
  | store _ _ _ _ ac src _ => exact ⟨rawAccess i ac, fun r h => boundOfRoot i (src r h)⟩
  | exit d o p cap leaf ok =>
    cases p with
    | some p =>
      refine ⟨Ne.symm (Nat.ne_of_lt ok.2.2.1), ?_⟩
      intro a x mem r
      cases e : observe c x with
      | none => rfl
      | some g =>
        obtain ⟨j, bj⟩ := watched e
        obtain ⟨b, rb, v, hv, h⟩ := i.roots _ _ bj
        change m.reg x = some a at r
        rw [r] at rb
        cases rb
        simp [erase, hv] at mem
        exact Option.noConfusion (ok.2.2.2.2 x _ bj (h.symm.trans mem))
    | none =>
      intro a mem
      cases hv : m.heap a with
      | none => simp [erase, hv] at mem
      | some v =>
        simp [erase, hv] at mem
        subst d
        have left := noResidual post (a := a) (reclaimed hv)
        refine ⟨left.1, ?_⟩
        intro b w f other old
        obtain ⟨u, hu, rfl⟩ := Option.map_eq_some.mp old
        simp [erase, hu] at other
        exact left.2 b u f (kept hu other none)

end ZIL.Domain
