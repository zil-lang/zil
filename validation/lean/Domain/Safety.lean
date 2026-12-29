import Domain.Exit

namespace ZIL.Domain

variable {L : Layout} {c : Ctx} {m : Mem} {op : Op} {post : Bool → Ctx}

theorem progress (i : Inv L c m) (ok : Check L c op post) : Ready m op := by
  cases ok with
  | enter => exact Bool.eq_false_iff.mpr (fun live => i.new ((i.openIff _).mp live))
  | move | forget => trivial
  | place d o _ hint cap _ => exact ⟨(i.openIff _).mpr ⟨o, cap⟩, i.unused hint⟩
  | copy _ _ _ root _ | borrow _ _ _ _ _ root _ _ _ => exact (i.roots _ _ root).present
  | store _ _ _ _ ac src _ => exact ⟨(ac.points i).present, fun r h => (i.roots _ _ (src r h)).present⟩
  | follow _ _ _ _ ac _ => exact (ac.points i).present
  | exit d o p cap _ safe =>
    refine ⟨(i.openIff _).mpr ⟨o, cap⟩, ?_⟩
    rintro q rfl
    exact ⟨(i.openIff _).mpr safe.2.1, Nat.ne_of_lt safe.2.2.1⟩

theorem preservation (i : Inv L c m) (ok : Check L c op post) :
    Inv L (post (taken m op)) (run m op) := by
  cases ok with
  | enter o free lane => exact i.enter o free lane
  | move _ _ _ src free => exact i.move src free
  | place _ o x hint cap _ => exact i.place ⟨o, cap⟩ x hint
  | copy x y d root _ =>
    apply i.bind y (some (ptr d)) (m.reg x)
    · rintro t h
      cases h
      exact ⟨i.roots _ _ root, plain _ _ _⟩
    · simp
  | borrow x y d _ g root _ _ guard =>
    apply i.bind y (some ⟨d, some g⟩) (m.reg x)
    · rintro t h
      cases h
      exact ⟨i.roots x (ptr d) root, guard⟩
    · simp
  | forget x => exact i.bind x none none (by simp) (by simp)
  | store _ _ _ y ac src life => exact i.write ac y src life
  | follow x f z d ac _ =>
    obtain ⟨a, r, v, h, rfl⟩ := ac.points i
    simp [run, taken, Mem.read, r, h]
    cases link : v.edge f with
    | none => exact i.bind z none none (by simp) (by simp)
    | some b =>
      apply i.bind z (some (ptr (L.dst v.arena f))) (some b)
      · rintro t ht
        cases ht
        exact ⟨⟨b, rfl, (i.edges _ _ _ _ h link).1⟩, plain _ _ _⟩
      · simp
  | exit _ _ _ _ leaf safe => exact i.exit leaf safe

-- Reachability uses only untagged addresses. No tree, acyclicity or path-length hypothesis.
inductive Reach (m : Mem) (x : Reg) : Addr → Prop
  | root (a : Addr) (r : m.reg x = some a) : Reach m x a
  | edge {a b : Addr} {v : Cell} {f : Field} (path : Reach m x a)
      (h : m.heap a = some v) (link : v.edge f = some b) : Reach m x b

theorem reachable {x a : Nat} (i : Inv L c m) (path : Reach m x a) :
    ∃ t v, c.env x = some t ∧ m.heap a = some v ∧ c.live v.arena ∧ v.arena ≤ t.dom := by
  induction path with
  | root a r =>
    cases e : c.env x with
    | none => simp [i.empty x e] at r
    | some t =>
      obtain ⟨b, rb, v, hv, dom⟩ := i.roots _ _ e
      rw [r] at rb
      cases rb
      exact ⟨t, v, rfl, hv, i.resident _ _ hv, Nat.le_of_eq dom⟩
  | edge _ h link ih =>
    obtain ⟨t, u, root, hu, _, le⟩ := ih
    rw [h] at hu
    cases hu
    obtain ⟨⟨v, hv, dom⟩, rank⟩ := i.edges _ _ _ _ h link
    exact ⟨t, v, root, hv, i.resident _ _ hv, dom ▸ Nat.le_trans rank le⟩

theorem noPrematurePublication {x a d : Nat} {t : Token} (i : Inv L c m)
    (root : c.env x = some t) (older : t.dom < d) (slot : At m.heap a d) : ¬ Reach m x a := by
  intro path
  obtain ⟨u, v, hu, hv, _, le⟩ := reachable i path
  obtain ⟨w, hw, rfl⟩ := slot
  rw [root] at hu
  rw [hv] at hw
  cases hu
  cases hw
  exact Nat.not_le_of_lt older le

theorem noDanglingAfterRelease {a x o : Nat} {v : Cell} (i : Inv L c m)
    (ok : Check L c (.exit v.arena o none) post) (old : m.heap a = some v) :
    ¬ Reach (m.exit v.arena none) x a := by
  intro path
  obtain ⟨_, _, _, h, _⟩ := reachable (preservation i ok) path
  rw [run, reclaimed old] at h
  contradiction

-- Static certificates close both successors. A label may have many context instances
-- (fresh allocations use distinct birth indices). The machine never consults them.
abbrev Code := Nat → Option (Op × (Bool → Nat))
abbrev Certificate := Nat → Ctx → Prop

def Verified (code : Code) (L : Layout) (cert : Certificate) :=
  cert 0 start ∧ ∀ pc c, cert pc c →
    match code pc with
    | none => ∀ d, ¬ c.live d
    | some (op, next) => ∃ post, Check L c op post ∧ ∀ b, cert (next b) (post b)

inductive Executes (code : Code) : Nat → Mem → Prop
  | init : Executes code 0 blank
  | step {pc : Nat} {m : Mem} {op : Op} {next : Bool → Nat}
      (before : Executes code pc m) (fetch : code pc = some (op, next)) :
      Executes code (next (taken m op)) (run m op)

variable {code : Code} {cert : Certificate} {pc : Nat}

theorem simulation (checked : Verified code L cert) (runTo : Executes code pc m) :
    ∃ c, cert pc c ∧ Inv L c m := by
  induction runTo with
  | init => exact ⟨start, checked.1, initial L⟩
  | step _ fetch ih =>
    obtain ⟨s, hs, inv⟩ := ih
    have h := checked.2 _ _ hs
    rw [fetch] at h
    obtain ⟨k, ok, dest⟩ := h
    exact ⟨_, dest _, preservation inv ok⟩

-- Every finite prefix is safe, including nonterminating runs. Terminal memory is empty.
def Safe (code : Code) (pc : Nat) (m : Mem) : Prop :=
  (∀ x a, Reach m x a → ∃ v, m.heap a = some v ∧ m.live v.arena = true) ∧
  match code pc with
  | none => (∀ d, m.live d = false) ∧ (∀ a, m.heap a = none) ∧ (∀ x, m.reg x = none)
  | some (op, _) => Ready m op

theorem memorySafety (checked : Verified code L cert) (runTo : Executes code pc m) :
    Safe code pc m := by
  obtain ⟨s, hs, inv⟩ := simulation checked runTo
  constructor
  · intro x a path
    obtain ⟨_, v, _, hv, live, _⟩ := reachable inv path
    exact ⟨v, hv, (inv.openIff _).mpr live⟩
  · have h := checked.2 _ _ hs
    cases e : code pc with
    | none =>
      simp only [e] at h
      refine ⟨fun d => Bool.eq_false_iff.mpr (fun live => h d ((inv.openIff _).mp live)), ?_, ?_⟩
      · intro a
        cases ha : m.heap a with
        | none => rfl
        | some v => exact (h _ (inv.resident _ _ ha)).elim
      · intro x
        cases r : m.reg x with
        | none => rfl
        | some a =>
          obtain ⟨_, _, _, _, live, _⟩ := reachable inv (.root a r)
          exact (h _ live).elim
    | some pair =>
      obtain ⟨action, next⟩ := pair
      rw [e] at h
      obtain ⟨_, ok, _⟩ := h
      exact progress inv ok

end ZIL.Domain
