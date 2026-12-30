import Domain.Interface

namespace ZIL.Domain.Extension

variable {H : Host} {L : Layout} {t : Static H} {s : State H} {m : Mem}
variable {a : Source H} {post : Bool → Static H}

theorem beginMatch (h : BaseSound H) (L : Layout) : Match L (initial H) (empty H) blank :=
  ⟨h.initial, ZIL.Domain.initial L, rfl, by simp [initial], fun _ => rfl, fun _ => rfl⟩

theorem Match.safe (i : Match L t s m) (h : BaseSound H) : SafeState s (observe t.ctx) := by
  refine ⟨h.valid i.base, i.rep.symm ▸ validRefs i.inv, i.rep.symm ▸ rawAlias i.inv, ?_, ?_⟩
  · intro j addr e
    rw [i.saved] at e
    obtain ⟨x, _, hx⟩ := Option.bind_eq_some_iff.mp e
    rw [i.rep]
    exact (validRefs i.inv).1 x addr hx
  · intro j d r addr v snap
    have linked := i.links j
    unfold Linked at linked
    split at linked
    · rw [linked] at snap; contradiction
    · obtain ⟨_, _, b, w, hw, hb, val⟩ := linked
      rw [hw] at snap
      cases snap
      exact ⟨hb, val⟩

theorem targetReady (h : BaseSound H) (i : Match L t s m) (ok : Typed L t a post) :
    SafeStep s (observe t.ctx) (compile a) := by
  cases ok with
  | base allowed _ => exact h.progress i.base allowed
  | graph check _ => simpa only [compile, SafeStep, i.rep] using rawReady i.inv check
  | save _ _ _ root => simpa only [compile, SafeStep, i.rep] using boundOfRoot i.inv root
  | restore j x y d old root _ =>
    obtain ⟨addr, v, rx, hv⟩ := boundOfRoot i.inv root
    refine ⟨addr, v, ?_, ?_⟩
    · rw [i.saved, old]
      exact rx
    · rw [i.rep]; exact hv
  | discard => trivial
  | attach _ _ _ _ _ loan _ => exact h.resolve i.base loan

private theorem unchanged {c : Ctx} {k : Bool → Ctx} {op : Op} {x : Reg} {u : Token}
    (ok : Check L c op k) (root : c.env x = some u) (preserved : ∃ u', (k (taken m op)).env x = some u') :
    (run m op).reg x = m.reg x := by
  cases ok with
  | enter | move | exit => rfl
  | place _ _ y _ _ free | copy _ y _ _ free | borrow _ y _ _ _ _ _ free _ | follow _ _ y _ _ free =>
    have ne : x ≠ y := by rintro rfl; simp [free] at root
    simp [run, Mem.alloc, Mem.set, ne]
  | forget y =>
    have ne : x ≠ y := by
      rintro rfl
      obtain ⟨u', hu'⟩ := preserved
      simp [Ctx.bind] at hu'
    simp [run, Mem.set, ne]
  | store y _ _ _ _ _ _ => cases hy : m.reg y <;> simp [run, Mem.write, hy]

private theorem linksGraph {k : Bool → Ctx} {op : Op}
    (i : Match L t s m) (ok : Check L t.ctx op k) (b : Bool) (j : Nat) :
    Linked {t with ctx := k b, deps := fun r => transfer (lower op) (t.deps r)}
      (execute s (.graph (lower op))) j := by
  have pre := i.links j
  unfold Linked at pre ⊢
  simp only [execute]
  cases hd : t.deps j with
  | none =>
    rw [hd] at pre
    dsimp only at pre
    rw [pre]
    cases lower op <;> rfl
  | some pair =>
    obtain ⟨d,r⟩ := pair
    rw [hd] at pre
    obtain ⟨live, shared, addr, v, snap, ref, val⟩ := pre
    rw [snap]
    cases ok with
    | enter o _ _ =>
      have ne := Nat.ne_of_lt (i.inv.fresh _ live)
      exact ⟨by simpa [Ctx.openAt, Ctx.live, ne] using live, shared, addr, v, rfl, ref, val⟩
    | move j o n _ _ =>
      have still : (t.ctx.move j n).live d := by
        by_cases eq : d = j
        · exact ⟨n, by simp [Ctx.move, eq]⟩
        · simpa [Ctx.move, Ctx.live, eq] using live
      exact ⟨still, shared, addr, v, rfl, ref, val⟩
    | place | copy | borrow | forget | store | follow => exact ⟨live, shared, addr, v, rfl, ref, val⟩
    | exit j o p _ _ safe =>
      cases p with
      | none =>
        by_cases eq : d = j
        · simp [lower, transfer, eq]
        · simp only [lower, transfer, ite_eq_right eq]
          exact ⟨(exit_live _ _ _ _).mpr ⟨eq, live⟩, shared, addr, v, rfl, ref, val⟩
      | some parent =>
        have active : (t.ctx.exit j (some parent)).live (rename j parent d) := by
          rw [exit_live]
          by_cases eq : d = j
          · rw [rename, ite_eq_left eq]
            exact ⟨Nat.ne_of_lt safe.2.2.1, safe.2.1⟩
          · rw [rename, ite_eq_right eq]
            exact ⟨eq, live⟩
        exact ⟨active, shared, addr, v, rfl, ref, val⟩

theorem graphStep {k : Bool → Ctx} {op : Op} (i : Match L t s m)
    (ok : Check L t.ctx op k) (keep : PreserveRoots t k) :
    Match L {t with ctx := k (taken m op), deps := fun j => transfer (lower op) (t.deps j)}
        (execute s (.graph (lower op))) (run m op) := by
  refine ⟨i.base, preservation i.inv ok, ?_, ?_, ?_, linksGraph i ok _⟩
  · simp only [execute, i.rep, lowerCorrect]
  · intro j x stored
    exact keep j x stored _
  · intro j
    simp only [execute, i.saved]
    cases e : t.roots j with
    | none => rfl
    | some x =>
      obtain ⟨u, hu⟩ := i.root j x e
      exact (unchanged ok hu (keep j x e _)).symm

theorem composeStep (h : BaseSound H) (i : Match L t s m) (ok : Typed L t a post) :
    let b := nextBit s (compile a)
    event (observe t.ctx) a = observe (post b).ctx ∧
      ∃ n, Match L (post b) (execute s (compile a)) n := by
  cases ok with
  | @base instr k allowed stable =>
    refine ⟨rfl, m, h.preserve i.base allowed, i.inv, i.rep, i.root, i.saved, ?_⟩
    intro j
    have pre := i.links j
    unfold Linked at pre ⊢
    simp only [compile, nextBit, execute]
    split at pre
    · rename_i e
      exact pre
    · rename_i d r e
      obtain ⟨live, loan, addr, v, snap, ref, val⟩ := pre
      obtain ⟨still, loc, same⟩ := h.freeze i.base allowed (stable j d r e) loan ref val
      exact ⟨live, still, addr, v, snap, loc, same⟩
  | @graph op k check keep =>
    simp only [compile, nextBit, i.rep, branchLower, event]
    exact ⟨observeStep check _, _, graphStep i check keep⟩
  | save j x u root =>
    refine ⟨rfl, m, i.base, i.inv, i.rep, ?_, ?_, i.links⟩
    · intro l y saved
      by_cases eq : l = j
      · simp [eq] at saved
        subst y
        exact ⟨_, root⟩
      · exact i.root l y (by simpa [eq] using saved)
    · intro l
      by_cases eq : l = j <;> simp [compile, execute, eq, i.saved, i.rep, put, erase]
  | restore j x y d old root free =>
    have ready := Check.copy (L := L) x y d root free
    have keep : PreserveRoots t (fun _ => t.ctx.bind y (some (ptr d))) := by
      intro l z saved _
      obtain ⟨u, hz⟩ := i.root l z saved
      have ne : z ≠ y := by rintro rfl; simp [free] at hz
      exact ⟨u, by simpa [Ctx.bind, ne] using hz⟩
    have eq : execute s (compile (.restore j y)) = execute s (.graph (lower (.copy x y))) := by
      simp [execute, compile, lower, exec, i.saved, old, i.rep, erase, transfer]
    refine ⟨observeStep ready false, run m (.copy x y), ?_⟩
    rw [eq]
    exact graphStep i ready keep
  | discard j =>
    refine ⟨rfl, m, i.base, i.inv, i.rep, ?_, ?_, i.links⟩
    · intro l x saved
      by_cases eq : l = j
      · simp [eq] at saved
      · exact i.root l x (by simpa [eq] using saved)
    · intro l
      by_cases eq : l = j <;> simp [compile, execute, eq, i.saved, put]
  | attach j d o r cap loan _ =>
    refine ⟨rfl, m, i.base, i.inv, i.rep, i.root, i.saved, ?_⟩
    intro l
    by_cases eq : l = j
    · obtain ⟨addr, v, ref, val⟩ := h.resolve i.base loan
      subst l
      simp only [Linked, execute, compile, here]
      exact ⟨⟨o, cap⟩, loan, addr, v, by simp [ref, val], ref, val⟩
    · simpa only [Linked, execute, compile, away eq] using i.links l

end ZIL.Domain.Extension
