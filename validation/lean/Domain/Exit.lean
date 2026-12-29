import Domain.Steps

namespace ZIL.Domain
variable {L : Layout} {c : Ctx} {m : Mem} {d : Id} {p : Option Id}

def remap (d : Id) (p : Option Id) (i : Id) := if i = d then p.getD d else i

theorem exit_live (c : Ctx) (d i : Id) (p : Option Id) :
    (c.exit d p).live i ↔ i ≠ d ∧ c.live i := by
  by_cases e : i = d <;> simp [Ctx.exit, Ctx.live, e]

theorem surviving {a : Addr} {u : Cell} (h : (m.exit d p).heap a = some u) :
    ∃ v, m.heap a = some v ∧ u.arena = remap d p v.arena ∧ u.edge = v.edge ∧
      (v.arena = d → p ≠ none) := by
  obtain ⟨v, hv, r⟩ := Option.bind_eq_some_iff.mp h
  refine ⟨v, hv, ?_⟩
  by_cases e : v.arena = d
  · cases p <;> simp [retire, e] at r
    subst u
    simp [remap, e]
  · simp [retire, e] at r
    subst u
    simp [remap, e]

theorem preserveAt {a : Addr} {j : Id} (h : At m.heap a j) (keep : j = d → p ≠ none) :
    At (m.exit d p).heap a (remap d p j) := by
  obtain ⟨v, hv, rfl⟩ := h
  by_cases e : v.arena = d
  · cases p with
    | none => exact (keep e rfl).elim
    | some q => exact ⟨{v with arena := q}, by simp [Mem.exit, hv, retire, e], by simp [remap, e]⟩
  · exact ⟨v, by simp [Mem.exit, hv, retire, e], by simp [remap, e]⟩

-- Reclamation and commit have the same proof for every retained source and edge.
theorem Inv.exit (i : Inv L c m) (leaf : Leaf L c d) (ok : ExitOK L c d p) :
    Inv L (c.exit d p) (m.exit d p) := by
  have active {j} (live : c.live j) (keep : j = d → p ≠ none) :
      (c.exit d p).live (remap d p j) := by
    rw [exit_live]
    by_cases e : j = d
    · cases p with
      | none => exact (keep e rfl).elim
      | some q =>
        simp only [remap, ite_eq_left e, Option.getD_some]
        exact ⟨Nat.ne_of_lt ok.2.2.1, ok.2.1⟩
    · simpa [remap, e] using live
  have loan {t : Token} {x g} (root : c.env x = some t) (h : (promote d p t).loan = some g) :
      promote d p t = t := by
    cases p with
    | none => rfl
    | some q =>
      have ne : t.dom ≠ d := by
        intro e
        nomatch ((ok.2.2.2.2 x t root e).symm.trans h)
      simp [promote, rename, ne]
  refine ⟨?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_⟩
  · exact fun j h => i.fresh j ((exit_live _ _ _ _).mp h).2
  · intro a b o ha hb
    have na := ((exit_live _ _ _ _).mp ⟨o, ha⟩).1
    have nb := ((exit_live _ _ _ _).mp ⟨o, hb⟩).1
    exact i.unique a b o (by simpa [Ctx.exit, na] using ha) (by simpa [Ctx.exit, nb] using hb)
  · intro j
    rw [exit_live]
    by_cases e : j = d <;> simp [Mem.exit, e, i.openIff]
  · intro j q hj hp
    obtain ⟨ne, live⟩ := (exit_live _ _ _ _).mp hj
    obtain ⟨hq, lt, eq⟩ := i.parents _ _ live hp
    exact ⟨(exit_live _ _ _ _).mpr ⟨fun e => (leaf j live ne).1 (e ▸ hp), hq⟩, lt, eq⟩
  · intro a u h
    obtain ⟨v, hv, _⟩ := surviving h
    exact i.bound a v hv
  · intro a u h
    obtain ⟨v, hv, eq, _, keep⟩ := surviving h
    rw [eq]
    exact active (i.resident _ _ hv) keep
  · intro a u f b h link
    obtain ⟨v, hv, eq, edges, keep⟩ := surviving h
    rw [edges] at link
    obtain ⟨old, rank⟩ := i.edges _ _ _ _ hv link
    rw [eq]
    by_cases e : v.arena = d
    · cases p with
      | none => exact (keep e rfl).elim
      | some q =>
        rw [e] at old ⊢
        obtain ⟨layout, le⟩ := ok.2.2.2.1 f
        simp only [remap, ite_true, Option.getD_some]
        exact ⟨layout.symm ▸ (show At (m.exit d (some q)).heap b (rename d q (L.dst d f)) from
          preserveAt old (fun _ => by simp)), le⟩
    · have ne := (leaf _ (i.resident _ _ hv) e).2 f
      have kept := preserveAt (d := d) (p := p) old (fun bad => (ne bad).elim)
      simp only [remap, ite_eq_right ne] at kept
      simp only [remap, ite_eq_right e]
      exact ⟨kept, rank⟩
  · intro x t h
    obtain ⟨u, hu, rfl⟩ := Option.map_eq_some_iff.mp h
    obtain ⟨a, r, slot⟩ := i.roots _ _ hu
    have keep : u.dom = d → p ≠ none := by
      intro e hp
      subst p
      exact ok _ _ hu e
    have ht : (promote d p u).dom = remap d p u.dom := by
      cases p <;> by_cases eq : u.dom = d <;> simp [promote, remap, rename, eq]
    exact ⟨a, r, ht.symm ▸ preserveAt slot keep⟩
  · intro x h
    exact i.empty x (by simpa [Ctx.exit] using h)
  · intro x y a b diff ha hb g k hg hk eq
    obtain ⟨t, ht, rfl⟩ := Option.map_eq_some_iff.mp ha
    obtain ⟨u, hu, rfl⟩ := Option.map_eq_some_iff.mp hb
    have et := loan ht hg
    rw [et] at hg eq
    have eu := loan hu hk
    rw [eu] at hk eq
    exact i.compatible _ _ _ _ diff ht hu _ _ hg hk eq

-- Deallocation does not change retained cells. Publishing does not rewrite graph edges.
theorem reclaimed {a : Addr} {v : Cell} (h : m.heap a = some v) :
    (m.exit v.arena none).heap a = none := by simp [Mem.exit, h, retire]

theorem published {a : Addr} {v : Cell} (h : m.heap a = some v) (q : Id) :
    (m.exit v.arena (some q)).heap a = some {v with arena := q} := by simp [Mem.exit, h, retire]

theorem kept {a : Addr} {v : Cell} (h : m.heap a = some v) (ne : v.arena ≠ d) (toP : Option Id) :
    (m.exit d toP).heap a = some v := by simp [Mem.exit, h, retire, ne]

end ZIL.Domain
