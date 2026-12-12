-- Lean 4.15.0, no Mathlib. Each key is an allocation identity, not an address.
import Std
namespace Zil

abbrev Path := List Nat
def Under (p q : Path) : Prop := ∃ t, q = p ++ t

-- Two ancestors of the same leaf are comparable, including the whole slot [].
theorem comparable {p q r : Path} (hp : Under p r) (hq : Under q r) :
    Under p q ∨ Under q p := by
  obtain ⟨a, ha⟩ := hp
  obtain ⟨b, hb⟩ := hq
  have e : p ++ a = q ++ b := ha.symm.trans hb
  clear ha hb
  induction p generalizing q with
  | nil => exact Or.inl ⟨q, rfl⟩
  | cons x xs ih =>
    cases q with
    | nil => exact Or.inr ⟨x :: xs, rfl⟩
    | cons y ys =>
      simp only [List.cons_append, List.cons.injEq] at e
      obtain ⟨rfl, tail⟩ := e
      rcases ih tail with ⟨t,h⟩ | ⟨t,h⟩
      · exact Or.inl ⟨t, by simp [h]⟩
      · exact Or.inr ⟨t, by simp [h]⟩

structure Desc where
  -- possible (domain,slot) pairs after instantiation and valid refinements
  roots : Nat → Nat → Prop
  types : Nat → Prop
  path : Path
  write : Bool

structure Atom where
  domain : Nat
  slot : Nat
  leaf : Path

-- Slot typing is functional. Types describe the WHOLE slot.
abbrev Typing := Nat → Nat → Nat
def Covers (H : Typing) (a : Desc) (x : Atom) : Prop :=
  a.roots x.domain x.slot ∧ a.types (H x.domain x.slot) ∧ Under a.path x.leaf

def Separate (a b : Desc) : Prop :=
  (∀ d i, a.roots d i → ¬ b.roots d i) ∨
  (∀ t, a.types t → ¬ b.types t) ∨
  (¬ Under a.path b.path ∧ ¬ Under b.path a.path)

def Allowed (a b : Desc) : Prop :=
  (a.write = false ∧ b.write = false) ∨ Separate a b

theorem fields {H : Typing} {a b : Desc} {x y : Atom}
    (ha : Covers H a x) (hb : Covers H b y) (ok : Allowed a b)
    (w : a.write = true ∨ b.write = true) : x ≠ y := by
  intro eq
  subst y
  obtain ⟨ra, ta, pa⟩ := ha
  obtain ⟨rb, tb, pb⟩ := hb
  rcases ok with ⟨e,f⟩ | excl | diff | ⟨np,nq⟩
  · simp [e,f] at w
  · exact excl _ _ ra rb
  · exact diff _ ta tb
  · exact (comparable pa pb).elim np nq

-- A scoped, unbounded event language. A use includes a last use via a
-- derived reference or a destructor. A final loan endpoint can be a use.
inductive Ev where
  | enter (d : Nat)
  | useD (d : Nat)
  | close (d : Nat)

abbrev S := Nat → Prop
def add (s : S) (d : Nat) : S := fun x => x = d ∨ s x
def del (s : S) (d : Nat) : S := fun x => x ≠ d ∧ s x
def Need (d : Nat) (es : List Ev) := Ev.useD d ∈ es ∨ Ev.close d ∈ es

-- Static: monotone allocation history; only close consults the future.
def Check (seen : S) : List Ev → Prop
  | [] => True
  | .enter d :: es => ¬ seen d ∧ Check (add seen d) es
  | .useD d :: es => seen d ∧ Check seen es
  | .close d :: es => seen d ∧ ¬ Need d es ∧ Check seen es

-- Dynamic: addressability table that deletes on close, no look-ahead.
def Runs (live : S) : List Ev → Prop
  | [] => True
  | .enter d :: es => ¬ live d ∧ Runs (add live d) es
  | .useD d :: es => live d ∧ Runs live es
  | .close d :: es => live d ∧ Runs (del live d) es

theorem later {d e es} (h : Need d es) : Need d (e :: es) :=
  h.imp (List.Mem.tail e) (List.Mem.tail e)

theorem preservation {es : List Ev} {seen live : S}
    (ok : Check seen es) (past : ∀ d, live d → seen d)
    (inv : ∀ d, seen d → Need d es → live d) : Runs live es := by
  induction es generalizing seen live with
  | nil => trivial
  | cons e es ih =>
    cases e with
    | enter d =>
      obtain ⟨fresh,rest⟩ := ok
      refine ⟨fun h => fresh (past d h), ih rest ?_ ?_⟩
      · exact fun x h => Or.imp_right (past x) h
      · intro x h n
        exact Or.imp_right (fun hx => inv x hx (later n)) h
    | useD d =>
      obtain ⟨old,rest⟩ := ok
      exact ⟨inv d old (.inl (.head _)), ih rest past
        (fun x h n => inv x h (later n))⟩
    | close d =>
      obtain ⟨old,dead,rest⟩ := ok
      refine ⟨inv d old (.inr (.head _)), ih rest ?_ ?_⟩
      · exact fun x h => past x h.2
      · intro x h n
        exact ⟨fun eq => dead (eq ▸ n), inv x h (later n)⟩

theorem no_dangling {es : List Ev} (ok : Check (fun _ => False) es) :
    Runs (fun _ => False) es :=
  preservation ok (fun _ h => h) (fun _ h _ => h)

-- Removing the close test while retaining allocation dominance fails.
example : ¬ Runs (fun _ => False) [.enter 0, .close 0, .useD 0] := by
  simp [Runs, del]

#print axioms fields
#print axioms no_dangling
end Zil
