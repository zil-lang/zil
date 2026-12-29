import Domain.Model

-- Finite support for executable checking. No fuel bound, no truncation of active names.
namespace ZIL.Domain.Decision

structure Support (c : Ctx) where
  size : Nat
  regs : ∀ x t, c.env x = some t → x < size
  owners : ∀ d o, c.owner d = some o → d < size

def empty : Support start := ⟨0, by simp [start], by simp [start]⟩

def OpBound : Op → Nat
  | .enter d _ | .move d .. => d + 1
  | .place _ _ x _ | .copy _ x | .borrow _ x .. | .follow _ _ _ x => x + 1
  | _ => 0

def advance {c : Ctx} {L : Layout} {op : Op} {k : Bool → Ctx}
    (s : Support c) (ok : Check L c op k) (b : Bool) : Support (k b) where
  size := max s.size (OpBound op)
  regs := by
    intro x t h
    cases ok with
    | enter | move | store => exact Nat.lt_of_lt_of_le (s.regs _ _ h) (Nat.le_max_left _ _)
    | place _ _ y _ _ _ | copy _ y _ _ _ | borrow _ y _ _ _ _ _ _ _ | follow _ _ y _ _ _ =>
      by_cases e : x = y
      · subst x
        exact Nat.lt_of_lt_of_le (Nat.lt_succ_self y) (Nat.le_max_right _ _)
      · simp only [Ctx.bind, away e] at h
        exact Nat.lt_of_lt_of_le (s.regs _ _ h) (Nat.le_max_left _ _)
    | forget y =>
      have ne : x ≠ y := by rintro rfl; simp [Ctx.bind] at h
      simp only [Ctx.bind, away ne] at h
      exact Nat.lt_of_lt_of_le (s.regs _ _ h) (Nat.le_max_left _ _)
    | exit =>
      obtain ⟨_, root, _⟩ := Option.map_eq_some_iff.mp h
      exact Nat.lt_of_lt_of_le (s.regs _ _ root) (Nat.le_max_left _ _)
  owners := by
    intro d o h
    cases ok with
    | enter =>
      by_cases e : d = c.next
      · subst d
        exact Nat.lt_of_lt_of_le (Nat.lt_succ_self _) (Nat.le_max_right _ _)
      · simp only [Ctx.openAt, away e] at h
        exact Nat.lt_of_lt_of_le (s.owners _ _ h) (Nat.le_max_left _ _)
    | move j _ _ src _ =>
      by_cases e : d = j
      · subst d
        exact Nat.lt_of_lt_of_le (s.owners _ _ src) (Nat.le_max_left _ _)
      · simp only [Ctx.move, away e] at h
        exact Nat.lt_of_lt_of_le (s.owners _ _ h) (Nat.le_max_left _ _)
    | exit j _ _ _ _ _ =>
      have ne : d ≠ j := by rintro rfl; simp [Ctx.exit] at h
      simp only [Ctx.exit, away ne] at h
      exact Nat.lt_of_lt_of_le (s.owners _ _ h) (Nat.le_max_left _ _)
    | place | copy | borrow | forget | store | follow =>
      exact Nat.lt_of_lt_of_le (s.owners _ _ h) (Nat.le_max_left _ _)

-- Only finitely many fields can target another domain. Others target their own domain.
structure Schema where
  count : Nat
  field : Id → Field → Id
  parent : Id → Option Id
  bank : Id → Id

def Schema.layout (s : Schema) : Layout where
  dst d f := if f < s.count then s.field d f else d
  parent := s.parent
  bank := s.bank

def optionAll {α : Type} (o : Option α) (P : α → Prop) [dec : ∀ v, Decidable (P v)] :
    Decidable (∀ v, o = some v → P v) :=
  match o with
  | none => isTrue (by simp)
  | some v => decidable_of_iff (P v) (by simp)

def forMap {α : Type} {m : Nat → Option α} {n : Nat}
    (bound : ∀ x a, m x = some a → x < n) (P : Nat → α → Prop)
    [dec : ∀ x a, Decidable (P x a)] : Decidable (∀ x a, m x = some a → P x a) := by
  letI test (i : Fin n) := optionAll (m i.val) (P i.val)
  exact decidable_of_iff (∀ i : Fin n, ∀ v, m i.val = some v → P i.val v)
    ⟨fun h x a e => h ⟨x, bound x a e⟩ a e, fun h i => h i.val⟩

instance liveDec (c : Ctx) (d : Nat) : Decidable (c.live d) :=
  decidable_of_iff ((c.owner d).isSome = true) Option.isSome_iff_exists

instance hitsDec (g : Grant) (f : Field) : Decidable (g.hits f) := by
  unfold Grant.hits
  infer_instance

-- If two footprints intersect, the narrower field (or zero for whole slots) witnesses it.
instance compatDec (g h : Grant) : Decidable (g.compat h) := by
  let f := g.field.getD (h.field.getD 0)
  apply decidable_of_iff (g.hits f → h.hits f → g.write = false ∧ h.write = false)
  constructor
  · intro test j a b
    apply test
    · unfold f
      cases e : g.field <;> simp [Grant.hits, e]
    · rcases a with a | a
      · unfold f
        cases e : h.field <;> simp [Grant.hits, a, e]
      · simpa [f, a] using b
  · exact fun ok => ok f

instance compatibleDec (L : Layout) (a b : Token) : Decidable (Compatible L a b) := by
  letI inner (g : Grant) := optionAll b.loan (fun h => L.bank a.dom = L.bank b.dom → g.compat h)
  letI outer := optionAll a.loan (fun g => ∀ h, b.loan = some h → L.bank a.dom = L.bank b.dom → g.compat h)
  exact decidable_of_iff (∀ g, a.loan = some g → ∀ h, b.loan = some h →
    L.bank a.dom = L.bank b.dom → g.compat h)
    ⟨fun p g h eg eh => p g eg h eh, fun p g eg h eh => p g h eg eh⟩

variable {c : Ctx}

def canHold (s : Support c) (L : Layout) (t : Token) : Decidable (CanHold L c t) :=
  forMap s.regs (fun _ u => Compatible L t u)

def allLive (s : Support c) (P : Id → Prop) [dec : ∀ d, Decidable (P d)] :
    Decidable (∀ d, c.live d → P d) := by
  letI test := forMap s.owners (fun d _ => P d)
  exact decidable_of_iff (∀ d o, c.owner d = some o → P d)
    ⟨fun h d ⟨o, e⟩ => h d o e, fun h d o e => h d ⟨o,e⟩⟩

def vacant (s : Support c) (x : Reg) : Decidable (c.free x) := by
  letI test := forMap s.owners (fun _ o => o ≠ x)
  exact decidable_of_iff (∀ d o, c.owner d = some o → o ≠ x)
    ⟨fun h d e => h d x e rfl, fun h d o e eq => h d (eq ▸ e)⟩

def leaf (s : Support c) (l : Schema) (d : Id) : Decidable (Leaf l.layout c d) := by
  letI check (i : Nat) : Decidable (i ≠ d → l.layout.parent i ≠ some d ∧
      ∀ f, l.layout.dst i f ≠ d) := by
    apply decidable_of_iff (i ≠ d → l.parent i ≠ some d ∧ ∀ f : Fin l.count, l.field i f ≠ d)
    constructor
    · intro h ne
      refine ⟨(h ne).1, ?_⟩
      intro f
      by_cases e : f < l.count
      · simpa [Schema.layout, e] using (h ne).2 ⟨f,e⟩
      · simpa [Schema.layout, e] using ne
    · intro h ne
      exact ⟨(h ne).1, fun f => by simpa [Schema.layout, f.isLt] using (h ne).2 f.val⟩
  exact allLive s (fun i => i ≠ d → l.layout.parent i ≠ some d ∧ ∀ f, l.layout.dst i f ≠ d)

def shape (l : Schema) (d p : Id) : Decidable (∀ f,
    l.layout.dst p f = rename d p (l.layout.dst d f) ∧ l.layout.dst p f ≤ p) := by
  apply decidable_of_iff (∀ f : Fin l.count,
    l.field p f = rename d p (l.field d f) ∧ l.field p f ≤ p)
  constructor
  · intro h f
    by_cases e : f < l.count
    · simpa [Schema.layout, e] using h ⟨f,e⟩
    · simp [Schema.layout, e, rename]
  · intro h f
    simpa [Schema.layout, f.isLt] using h f.val

def exitOK (s : Support c) (l : Schema) (d : Nat) (p : Option Id) :
    Decidable (ExitOK l.layout c d p) := by
  cases p with
  | none => exact forMap s.regs (fun _ t => t.dom ≠ d)
  | some p =>
    letI test := shape l d p
    letI loans := forMap s.regs (fun _ t => t.dom = d → t.loan = none)
    simp only [ExitOK]
    infer_instance

end ZIL.Domain.Decision
