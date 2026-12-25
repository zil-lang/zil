import Domain.Model

namespace ZIL.Domain

variable {L : Layout} {c : Ctx} {m : Mem} {d x y f : Nat} {w : Bool}

theorem Points.present (h : Points m x d) : present m x := by
  obtain ⟨a, r, v, e, _⟩ := h
  exact ⟨a, v, r, e⟩

theorem Access.points {via : Option Reg} (ac : Access L c x d f w via) (i : Inv L c m) : Points m x d := by
  cases ac with
  | direct _ root _ _ | borrowed _ root _ _ => exact i.roots _ _ root

theorem Compatible.symm {a b : Token} (ok : Compatible L a b) : Compatible L b a := by
  intro g h hg hh eq j hj hk
  exact (ok h g hh hg eq.symm j hk hj).symm

theorem plain (L : Layout) (c : Ctx) (d : Id) : CanHold L c (ptr d) := by
  simp [CanHold, Compatible, ptr]

theorem Inv.bind (i : Inv L c m) (x : Reg) (b : Option Token) (r : Option Addr)
    (hit : ∀ t, b = some t → (∃ a, r = some a ∧ At m.heap a t.dom) ∧ CanHold L c t)
    (miss : b = none → r = none) :
    Inv L (c.bind x b) (m.set x r) := by
  refine {i with roots := ?_, empty := ?_, compatible := ?_}
  · intro y t h
    by_cases e : y = x
    · subst y
      simp only [Ctx.bind, here] at h
      simpa only [Points, Mem.set, here] using (hit t h).1
    · simp only [Ctx.bind, away e] at h
      simpa only [Points, Mem.set, away e] using i.roots y t h
  · intro y h
    by_cases e : y = x
    · subst y
      simpa [Mem.set] using miss (by simpa [Ctx.bind] using h)
    · simpa only [Mem.set, away e] using i.empty y (by simpa [Ctx.bind, e] using h)
  · intro j k a u ne hj hk
    by_cases ex : j = x
    · subst j
      simp only [Ctx.bind, here] at hj
      simp only [Ctx.bind, away (Ne.symm ne)] at hk
      exact (hit a hj).2 _ _ hk
    · simp only [Ctx.bind, away ex] at hj
      by_cases ey : k = x
      · subst k
        simp only [Ctx.bind, here] at hk
        exact ((hit u hk).2 _ _ hj).symm
      · simp only [Ctx.bind, away ey] at hk
        exact i.compatible _ _ _ _ ne hj hk

theorem Inv.new (i : Inv L c m) : ¬ c.live c.next := fun h => Nat.lt_irrefl _ (i.fresh _ h)

theorem Inv.enter (i : Inv L c m) (o : Reg) (free : c.free o)
    (lane : ∀ p, L.parent c.next = some p → c.live p ∧ L.bank c.next = L.bank p) :
    Inv L (c.openAt o) (run m (.enter c.next o)) := by
  have iffLive (a : Id) : (c.openAt o).live a ↔ a = c.next ∨ c.live a := by
    by_cases e : a = c.next <;> simp [Ctx.live, Ctx.openAt, e]
  have keep (a : Id) (h : c.live a) := (iffLive a).mpr (.inr h)
  refine {i with fresh := ?_, unique := ?_, openIff := ?_, parents := ?_, resident := ?_}
  · intro a ha
    rcases (iffLive a).mp ha with rfl | h
    · exact Nat.lt_succ_self _
    · exact Nat.lt_succ_of_lt (i.fresh _ h)
  · intro a b u ha hb
    by_cases ea : a = c.next <;> by_cases eb : b = c.next <;>
      simp [Ctx.openAt, ea, eb] at ha hb ⊢
    · subst u
      exact (free _ hb).elim
    · subst u
      exact (free _ ha).elim
    · exact i.unique _ _ _ ha hb
  · intro a
    rw [iffLive]
    by_cases e : a = c.next <;> simp [run, e, i.openIff]
  · intro a p ha hp
    rcases (iffLive a).mp ha with rfl | h
    · obtain ⟨live, bank⟩ := lane p hp
      exact ⟨keep _ live, i.fresh _ live, bank⟩
    · obtain ⟨live, lt, bank⟩ := i.parents _ _ h hp
      exact ⟨keep _ live, lt, bank⟩
  · exact fun a v h => keep _ (i.resident a v h)

theorem Inv.move (i : Inv L c m) {o n : Reg} (src : c.owner d = some o) (free : c.free n) :
    Inv L (c.move d n) m := by
  have iffLive (a : Id) : (c.move d n).live a ↔ c.live a := by
    by_cases e : a = d <;> simp [Ctx.live, Ctx.move, e, src]
  refine {i with fresh := ?_, unique := ?_, openIff := ?_, parents := ?_, resident := ?_}
  · exact fun a h => i.fresh a ((iffLive a).mp h)
  · intro a b u ha hb
    by_cases ea : a = d <;> by_cases eb : b = d <;>
      simp [Ctx.move, ea, eb] at ha hb ⊢
    · subst u
      exact (free _ hb).elim
    · subst u
      exact (free _ ha).elim
    · exact i.unique _ _ _ ha hb
  · exact fun a => (i.openIff a).trans (iffLive a).symm
  · simp only [iffLive]
    exact i.parents
  · exact fun a v h => (iffLive _).mpr (i.resident a v h)

theorem Inv.unused (i : Inv L c m) (hint : Addr) : m.heap (m.choose hint) = none := by
  unfold Mem.choose
  split
  · cases e : m.heap m.top with
    | none => rfl
    | some v => exact (Nat.lt_irrefl _ (i.bound _ _ e)).elim
  · rename_i h
    simpa using h

theorem Inv.place (i : Inv L c m) (live : c.live d) (x : Reg) (hint : Addr) :
    Inv L (c.bind x (some (ptr d))) (m.alloc d x hint) := by
  let a := m.choose hint
  let node : Cell := ⟨d, fun _ => none⟩
  let m' := {m with top := max m.top (a+1), heap := put m.heap a (some node)}
  have fresh : m.heap a = none := i.unused hint
  have keep {k : Addr} {v : Cell} (h : m.heap k = some v) : m'.heap k = some v := by
    have ne : k ≠ a := by rintro rfl; simp [fresh] at h
    simpa [m', ne] using h
  have liftAt {k j : Nat} (h : At m.heap k j) : At m'.heap k j := by
    obtain ⟨v, hv, hj⟩ := h
    exact ⟨v, keep hv, hj⟩
  have ext : Inv L c m' := by
    refine {i with bound := ?_, resident := ?_, edges := ?_, roots := ?_}
    · intro k v h
      by_cases e : k = a
      · subst k
        exact Nat.lt_of_lt_of_le (Nat.lt_succ_self _) (Nat.le_max_right _ _)
      · simp only [m', away e] at h
        exact Nat.lt_of_lt_of_le (i.bound _ _ h) (Nat.le_max_left _ _)
    · intro k v h
      by_cases e : k = a
      · simp [m', e] at h
        subst v
        exact live
      · exact i.resident k v (by simpa [m', e] using h)
    · intro k v j b h link
      by_cases e : k = a
      · simp [m', e] at h
        subst v
        contradiction
      · obtain ⟨hb, order⟩ := i.edges k v j b (by simpa [m', e] using h) link
        exact ⟨liftAt hb, order⟩
    · intro k t h
      obtain ⟨b, hb, hv⟩ := i.roots _ _ h
      exact ⟨b, hb, liftAt hv⟩
  apply ext.bind x (some (ptr d)) (some a)
  · rintro t ht
    cases ht
    exact ⟨⟨a, rfl, node, here _ _ _, rfl⟩, plain _ _ _⟩
  · simp

theorem Inv.write {via : Option Reg} (i : Inv L c m) (ac : Access L c x d f true via) (y : Option Reg)
    (src : ∀ r, y = some r → c.env r = some (ptr (L.dst d f)))
    (life : y ≠ none → L.dst d f ≤ d) :
    Inv L c (m.write x f (y.bind m.reg)) := by
  obtain ⟨a, ra, v, hv, rfl⟩ := ac.points i
  let v' := {v with edge := put v.edge f (y.bind m.reg)}
  let h' := put m.heap a (some v')
  have data : ∀ b, y.bind m.reg = some b → At m.heap b (L.dst v.arena f) ∧ L.dst v.arena f ≤ v.arena := by
    intro b hb
    cases y with
    | none => contradiction
    | some z =>
      obtain ⟨k, hk, slot⟩ := i.roots _ _ (src z rfl)
      simp [hk] at hb
      subst b
      exact ⟨slot, life (by simp)⟩
  have liftAt {b j : Nat} (h : At m.heap b j) : At h' b j := by
    by_cases e : b = a
    · subst b
      obtain ⟨u, hu, rfl⟩ := h
      rw [hv] at hu
      cases hu
      exact ⟨v', here _ _ _, rfl⟩
    · simpa [At, h', e] using h
  have eq : m.write x f (y.bind m.reg) = {m with heap := h'} := by simp [Mem.write, ra, hv, h', v']
  rw [eq]
  refine {i with bound := ?_, resident := ?_, edges := ?_, roots := ?_}
  · intro b u h
    by_cases e : b = a
    · subst b
      exact i.bound _ _ hv
    · exact i.bound b u (by simpa [h', e] using h)
  · intro b u h
    by_cases e : b = a
    · simp [h', e] at h
      subst u
      exact i.resident a v hv
    · exact i.resident b u (by simpa [h', e] using h)
  · intro b u j k h link
    suffices At m.heap k (L.dst u.arena j) ∧ L.dst u.arena j ≤ u.arena from ⟨liftAt this.1, this.2⟩
    by_cases e : b = a
    · simp [h', e] at h
      subst u
      by_cases ej : j = f
      · subst j
        exact data k (by simpa [v'] using link)
      · exact i.edges a v j k hv (by simpa [v', ej] using link)
    · exact i.edges b u j k (by simpa [h', e] using h) link
  · intro k t h
    obtain ⟨b, hb, hu⟩ := i.roots _ _ h
    exact ⟨b, hb, liftAt hu⟩

end ZIL.Domain
