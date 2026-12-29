import Domain.Borrow

namespace ZIL.Domain.Examples

-- Straight-line programs are a special case of the CFG theorem, including both read outcomes.
def Accept (L : Layout) (c : Ctx) : List Op → Prop
  | [] => ∀ d, ¬ c.live d
  | op :: ops => ∃ k, Check L c op k ∧ ∀ b, Accept L (k b) ops

def codeOf (ops : List Op) : Code := fun pc =>
  (ops.drop pc).head?.map fun op => (op, fun _ => pc+1)

theorem verifyList {L : Layout} {ops : List Op} (h : Accept L start ops) :
    Verified (codeOf ops) L (fun pc c => Accept L c (ops.drop pc)) := by
  refine ⟨by simpa, ?_⟩
  intro pc c accept
  unfold codeOf
  cases e : ops.drop pc with
  | nil => simpa [e, Accept] using accept
  | cons op rest =>
    rw [e] at accept
    obtain ⟨k, ok, more⟩ := accept
    have tail : ops.drop (pc+1) = rest := by rw [← List.drop_drop, e]; rfl
    exact ⟨k, ok, fun b => by change Accept L (k b) (ops.drop (pc+1)); rw [tail]; exact more b⟩

-- A two-node ring, moved owner, copied handle, shared borrow of one field.
-- The source dies first. A disjoint write and allocation can proceed under the loan.
def graph : Layout := ⟨fun d _ => d, fun _ => none, id⟩

def readFirst : Grant := ⟨some 0, false⟩

def ring : List Op :=
  [.enter 0 0, .place 0 0 0 7, .place 0 0 1 8, .store (some 0) 0 0 (some 1),
   .store (some 0) 1 0 (some 0), .move 0 0 9, .copy 0 2, .borrow 0 3 9 readFirst,
   .forget 0, .store (some 9) 2 1 (some 1), .place 0 9 4 7, .follow none 3 0 5,
   .forget 5, .forget 3, .forget 2, .forget 1, .forget 4, .exit 0 9 none]

private theorem push {L : Layout} {c : Ctx} {x : Reg} {t : Token} {b : Option Token}
    (more : ∀ u, b = some u → Compatible L t u) (old : CanHold L c t) :
    CanHold L (c.bind x b) t := by
  intro y u h
  by_cases eq : y = x
  · exact more _ (by simpa [Ctx.bind, eq] using h)
  · exact old y u (by simpa [Ctx.bind, eq] using h)

private theorem pushPtr {L : Layout} {c : Ctx} {x d : Nat} {t : Token}
    (old : CanHold L c t) : CanHold L (c.bind x (some (ptr d))) t :=
  push (by rintro u hu; cases hu; simp [ptr, Compatible]) old

theorem ringChecked : Accept graph start ring := by
  refine ⟨_, .enter 0 (by simp [Ctx.free, start]) (by simp [graph]), fun _ =>
    ⟨_, .place 0 0 0 7 rfl rfl, fun _ =>
    ⟨_, .place 0 0 1 8 rfl rfl, fun _ => ?_⟩⟩⟩
  have w0 : CanHold graph ((start.openAt 0).bind 0 (some (ptr 0)) |>.bind 1 (some (ptr 0)))
      ⟨0, some ⟨some 0, true⟩⟩ := by
    exact pushPtr (pushPtr (by simp [CanHold, Ctx.openAt, start]))
  refine ⟨_, .store 0 0 0 (some 1) (.direct 0 rfl rfl w0)
    (by rintro _ h; cases h; rfl) (fun _ => Nat.le_refl _), fun _ =>
    ⟨_, .store 1 0 0 (some 0) (.direct 0 rfl rfl w0)
    (by rintro _ h; cases h; rfl) (fun _ => Nat.le_refl _), fun _ =>
    ⟨_, .move 0 0 9 rfl (by simp [Ctx.free, Ctx.openAt, Ctx.bind, start, put]),
      fun _ => ⟨_, .copy 0 2 0 rfl rfl, fun _ => ?_⟩⟩⟩⟩
  refine ⟨_, .borrow 0 3 0 9 readFirst rfl rfl rfl ?_, fun _ => ⟨_, .forget 0, fun _ => ?_⟩⟩
  · apply pushPtr
    change CanHold graph (((start.openAt 0).bind 0 (some (ptr 0))).bind 1 (some (ptr 0))) _
    exact pushPtr (pushPtr (by simp [CanHold, Ctx.openAt, start]))
  refine ⟨_, .store 2 1 0 (some 1) (.direct 9 rfl rfl ?_)
    (by rintro _ h; cases h; rfl) (fun _ => Nat.le_refl _), fun _ =>
    ⟨_, .place 0 9 4 7 rfl rfl, fun _ =>
    ⟨_, .follow 3 0 5 0 (.borrowed readFirst rfl (.inr rfl) (by simp)) rfl, fun hit => ?_⟩⟩⟩
  · apply push (by simp)
    apply push
    · rintro u hu
      cases hu
      intro g h hg hh _ j hj hk
      cases hg
      cases hh
      simp [Grant.hits, readFirst] at hj hk
      subst j; contradiction
    · apply pushPtr
      change CanHold graph (((start.openAt 0).bind 0 (some (ptr 0))).bind 1 (some (ptr 0))) _
      exact pushPtr (pushPtr (by simp [CanHold, Ctx.openAt, start]))
  refine ⟨_, .forget 5, fun _ => ⟨_, .forget 3, fun _ => ⟨_, .forget 2, fun _ =>
    ⟨_, .forget 1, fun _ => ⟨_, .forget 4, fun _ => ⟨_, .exit 0 9 none rfl ?_ ?_, fun _ => ?_⟩⟩⟩⟩⟩⟩
  · simp [Leaf, graph]
  · intro y t ht
    simp [Ctx.bind, Ctx.openAt, Ctx.move, start, put] at ht
    repeat' first | split at ht | simp_all
  · simp [Accept, Ctx.live, Ctx.exit, Ctx.bind, Ctx.move, Ctx.openAt, start, put]
    intro d
    split <;> simp_all

theorem ringSafe {pc : Nat} {m : Mem} (runs : Executes (codeOf ring) pc m) :
    Safe (codeOf ring) pc m := memorySafety (verifyList ringChecked) runs

def after (ops : List Op) := ops.foldl run blank

example : let m := after (ring.take 12)
          m.read 2 0 = some 8 ∧ m.read 1 0 = some 7 ∧ m.reg 4 = some 9 ∧ m.reg 5 = some 8 := by
  decide +kernel

-- The inner lane commits. The outer one aborts, then its parent's allocator reuses a slot.
def lanes : Layout where
  dst i f := if f = 0 then i else 0
  parent i := if i = 0 then none else some (i-1)
  bank _ := 0

def nested : List Op :=
  [.enter 0 0, .place 0 0 0 11, .enter 1 1, .place 1 1 1 12, .enter 2 2, .place 2 2 2 13,
   .store (some 2) 2 1 (some 0), .exit 2 2 (some 1), .store (some 1) 1 0 (some 2),
   .forget 2, .forget 1, .exit 1 1 none, .place 0 0 3 13, .forget 3, .forget 0, .exit 0 0 none]

private theorem newest {c : Ctx} {d : Id} (bound : ∀ i, c.live i → i ≤ d) : Leaf lanes c d := by
  intro i live ne
  have lt := Nat.lt_of_le_of_ne (bound _ live) ne
  simp [lanes]
  constructor
  · intro; exact Nat.ne_of_lt (Nat.lt_of_le_of_lt (Nat.sub_le i 1) lt)
  · intro f; split
    · exact ne
    · exact Nat.ne_of_lt (Nat.lt_of_le_of_lt (Nat.zero_le i) lt)

theorem nestedChecked : Accept lanes start nested := by
  refine ⟨_, .enter 0 (by simp [Ctx.free, start]) (by simp [lanes, start]), fun _ =>
    ⟨_, .place 0 0 0 11 rfl rfl, fun _ =>
    ⟨_, .enter 1 (by simp [Ctx.free, start, Ctx.openAt, Ctx.bind, put])
      (by intro p e; change some 0 = some p at e; cases e; exact ⟨⟨0, rfl⟩, rfl⟩), fun _ =>
    ⟨_, .place 1 1 1 12 rfl rfl, fun _ =>
    ⟨_, .enter 2 ?_ (by intro p e; change some 1 = some p at e; cases e; exact ⟨⟨1, rfl⟩, rfl⟩), fun _ =>
    ⟨_, .place 2 2 2 13 rfl rfl, fun _ => ?_⟩⟩⟩⟩⟩⟩
  · intro i
    simp [Ctx.openAt, Ctx.bind, start, put]
    split <;> simp
  refine ⟨_, .store 2 1 2 (some 0) (.direct 2 rfl rfl ?_)
    (by rintro _ h; cases h; rfl) (fun _ => Nat.zero_le _), fun _ =>
    ⟨_, .exit 2 2 (some 1) rfl (newest ?_) ?_, fun _ => ?_⟩⟩
  · intro x t ht
    simp only [Ctx.openAt, Ctx.bind, start, put] at ht
    repeat' split at ht
    all_goals first | contradiction | (cases ht; simp [Compatible, ptr])
  · intro i live
    simp [Ctx.live, Ctx.bind, Ctx.openAt, start, put] at live
    repeat' split at live
    all_goals simp_all <;> omega
  · refine ⟨rfl, ⟨1, rfl⟩, by decide, ?_, ?_⟩
    · intro f
      by_cases e : f = 0 <;> simp [lanes, rename, e]
    · intro x t ht
      simp only [Ctx.openAt, Ctx.bind, start, put] at ht
      repeat' split at ht
      all_goals first | contradiction | (cases ht; simp [ptr])
  refine ⟨_, .store 1 0 1 (some 2) (.direct 1 rfl rfl ?_)
    (by rintro _ h; cases h; rfl) (fun _ => Nat.le_refl _), fun _ =>
    ⟨_, .forget 2, fun _ => ⟨_, .forget 1, fun _ =>
    ⟨_, .exit 1 1 none rfl (newest ?_) ?_, fun _ => ?_⟩⟩⟩⟩
  · intro x t ht
    simp only [Ctx.exit, Ctx.openAt, Ctx.bind, start, put] at ht
    repeat' split at ht
    all_goals simp [promote, ptr] at ht <;> subst t <;> simp [Compatible]
  · intro i live
    simp [Ctx.live, Ctx.exit, Ctx.bind, Ctx.openAt, start, put] at live
    repeat' split at live
    all_goals simp_all <;> omega
  · intro x t ht
    simp only [Ctx.exit, Ctx.openAt, Ctx.bind, start, put] at ht
    repeat' split at ht
    all_goals simp_all [promote, ptr, rename] <;> subst t <;> decide
  refine ⟨_, .place 0 0 3 13 rfl rfl, fun _ =>
    ⟨_, .forget 3, fun _ => ⟨_, .forget 0, fun _ =>
    ⟨_, .exit 0 0 none rfl (newest ?_) ?_, fun _ => ?_⟩⟩⟩⟩
  · intro i live
    simp [Ctx.live, Ctx.exit, Ctx.bind, Ctx.openAt, start, put] at live
    repeat' split at live
    all_goals simp_all <;> omega
  · intro x t ht
    simp only [Ctx.exit, Ctx.openAt, Ctx.bind, start, put] at ht
    repeat' split at ht
    all_goals simp_all
  · intro i live
    simp [Ctx.live, Ctx.exit, Ctx.bind, Ctx.openAt, start, put] at live
    repeat' split at live
    all_goals simp_all

theorem nestedSafe {pc : Nat} {m : Mem} (runs : Executes (codeOf nested) pc m) :
    Safe (codeOf nested) pc m := memorySafety (verifyList nestedChecked) runs

example : let staged := after (nested.take 9)
          let aborted := after (nested.take 12)
          let reuse := after (nested.take 13)
          staged.read 1 0 = some 13 ∧ staged.read 2 1 = some 11 ∧
          (aborted.heap 12).isSome = false ∧ (aborted.heap 13).isSome = false ∧
          reuse.reg 3 = some 13 ∧ reuse.read 3 1 = none := by decide +kernel

end ZIL.Domain.Examples
