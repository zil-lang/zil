import Domain.Safety

namespace ZIL.Domain
variable {L : Layout} {c : Ctx} {m : Mem} {x y d j f a : Nat} {w : Bool} {g h : Grant}

theorem sameArena (ax : Points m x d) (ay : Points m y j)
    (rx : m.reg x = some a) (ry : m.reg y = some a) : d = j := by
  obtain ⟨b, rb, u, hu, rfl⟩ := ax
  obtain ⟨k, rk, v, hv, rfl⟩ := ay
  rw [rx] at rb
  rw [ry] at rk
  cases rb
  cases rk
  rw [hu] at hv
  cases hv
  rfl

-- Different reference names, including those derived from copies, may only share reads.
theorem noConflictingLoans (i : Inv L c m) (diff : x ≠ y)
    (bx : c.env x = some ⟨d, some g⟩) (by' : c.env y = some ⟨j, some h⟩)
    (rx : m.reg x = some a) (ry : m.reg y = some a) (gx : g.hits f) (hy : h.hits f) :
    g.write = false ∧ h.write = false := by
  have eq : d = j := sameArena (i.roots _ _ bx) (i.roots _ _ by') rx ry
  exact i.compatible _ _ _ _ diff bx by' g h rfl rfl (congrArg L.bank eq) f gx hy

-- A direct operation takes an instantaneous loan. A held unique reference can use itself.
theorem noConflictingAccess {via : Option Reg} (i : Inv L c m) (b : c.env x = some ⟨d, some g⟩)
    (hit : g.hits f) (ac : Access L c y j f w via)
    (rx : m.reg x = some a) (ry : m.reg y = some a) :
    (x = y ∧ (w = true → g.write = true)) ∨ (g.write = false ∧ w = false) := by
  have eq : j = d := sameArena (ac.points i) (i.roots _ _ b) ry rx
  cases ac with
  | direct o root cap guard =>
    exact .inr (guard x _ b _ g rfl rfl (congrArg L.bank eq) f (.inr rfl) hit).symm
  | borrowed k root covers mode =>
    by_cases e : x = y
    · subst y
      rw [b] at root
      cases root
      exact .inl ⟨rfl, mode⟩
    · obtain ⟨rg, rk⟩ := noConflictingLoans i e b root rx ry hit covers
      exact .inr ⟨rg, by simpa [rk] using mode⟩

-- Any active reference protects storage even if there is no surviving domain pointer.
theorem loanPinsDomain {o : Reg} {p : Option Id} {post : Bool → Ctx}
    (b : c.env x = some ⟨d, some g⟩) : ¬ Check L c (.exit d o p) post := by
  intro ok
  cases ok with
  | exit _ _ p _ _ safe =>
    cases p with
    | none => exact safe _ _ b rfl
    | some q => exact Option.noConfusion (safe.2.2.2.2 _ _ b rfl)

-- Prove a concrete frame property, including publication, reuse, and writes via aliases.
def Stable (m n : Mem) (a f : Nat) :=
  ∀ v, m.heap a = some v → ∃ u, n.heap a = some u ∧ u.arena = v.arena ∧ u.edge f = v.edge f

theorem freezeStep {op : Op} {post : Bool → Ctx}
    (i : Inv L c m) (ok : Check L c op post)
    (b : c.env x = some ⟨d, some g⟩) (rx : m.reg x = some a)
    (shared : g.write = false) (hit : g.hits f) : Stable m (run m op) a f := by
  intro v hv
  cases ok with
  | enter | move | copy | borrow | forget | follow => exact ⟨v, hv, rfl, rfl⟩
  | place j o y hint _ _ =>
    have ne : a ≠ m.choose hint := by
      intro e
      rw [e, i.unused] at hv
      contradiction
    exact ⟨v, by simpa [run, Mem.alloc, ne] using hv, rfl, rfl⟩
  | store y k j src ac _ _ =>
    obtain ⟨u, ry, cell, hc, _⟩ := ac.points i
    by_cases e : u = a
    · subst u
      have disjoint : f ≠ k := by
        intro fk
        subst k
        rcases noConflictingAccess i b hit ac rx ry with h | h <;> simp [shared] at h
      exact ⟨{v with edge := put v.edge k (src.bind m.reg)},
        by simp [run, Mem.write, ry, hv], rfl, away disjoint _ _⟩
    · exact ⟨v, by simpa [run, Mem.write, ry, Ne.symm e] using hv, rfl, rfl⟩
  | exit j o p cap leaf safe =>
    obtain ⟨z, rz, u, hu, eq⟩ := i.roots _ _ b
    rw [rx] at rz
    cases rz
    rw [hv] at hu
    cases hu
    have diff : v.arena ≠ j := by
      intro e
      have dj : d = j := eq.symm.trans e
      rw [← dj] at cap leaf safe
      exact loanPinsDomain b (Check.exit (L := L) d o p cap leaf safe)
    exact ⟨v, kept hv diff p, rfl, rfl⟩

-- A lifetime ends at forget, including when the same register is reused immediately.
inductive During (L : Layout) (x : Reg) (d : Id) (g : Grant) : Ctx → Mem → Ctx → Mem → Prop
  | refl (c : Ctx) (m : Mem) : During L x d g c m c m
  | step {c m s n op post} (prefixRun : During L x d g c m s n)
      (ok : Check L s op post) (persists : (post (taken n op)).env x = some ⟨d, some g⟩) :
      During L x d g c m (post (taken n op)) (run n op)

theorem frozen {s : Ctx} {n : Mem} (i : Inv L c m) (b : c.env x = some ⟨d, some g⟩)
    (rx : m.reg x = some a) (shared : g.write = false) (hit : g.hits f)
    (steps : During L x d g c m s n) :
    Inv L s n ∧ s.env x = some ⟨d, some g⟩ ∧ n.reg x = some a ∧ Stable m n a f := by
  induction steps with
  | refl => exact ⟨i, b, rx, fun v hv => ⟨v, hv, rfl, rfl⟩⟩
  | @step s n op post _ ok still ih =>
    obtain ⟨inv, bx, addr, frame⟩ := ih
    refine ⟨preservation inv ok, still, ?_, ?_⟩
    · cases ok with
      | enter | move | exit => exact addr
      | copy _ z _ _ free | borrow _ z _ _ _ _ _ free _ | follow _ _ z _ _ free
      | place _ _ z _ _ free =>
        have ne : x ≠ z := by rintro rfl; simp [free] at bx
        simpa [run, Mem.set, Mem.alloc, ne] using addr
      | forget z =>
        have ne : x ≠ z := by rintro rfl; simp [Ctx.bind] at still
        simpa [run, Mem.set, ne] using addr
      | store y k j src ac _ _ =>
        obtain ⟨u, ry, _⟩ := ac.points inv
        simpa [run, Mem.write, ry] using addr
    · intro v hv
      obtain ⟨u, hu, arena, edge⟩ := frame v hv
      obtain ⟨w, hw, eq, same⟩ := freezeStep inv ok bx addr shared hit u hu
      exact ⟨w, hw, eq.trans arena, same.trans edge⟩

end ZIL.Domain
