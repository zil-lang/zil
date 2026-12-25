import Domain.Boundaries

-- A separate target for the graph fragment. Membership models an allocator's segments.
-- Neither the payload nor the registers store domain identities, types or permissions.
namespace ZIL.Domain

abbrev Fields := Field → Option Addr

structure Flat where
  top : Addr
  data : Addr → Option Fields
  reg : Reg → Option Addr
  owns : Id → Addr → Bool

def erase (m : Mem) : Flat where
  top := m.top
  data a := (m.heap a).map Cell.edge
  reg := m.reg
  owns d a := (m.heap a).any (fun v => v.arena == d)

inductive Inst where
  | skip
  | alloc (pool : Id) (out : Reg) (hint : Addr)
  | copy (src out : Reg)
  | clear (x : Reg)
  | store (x : Reg) (f : Field) (y : Option Reg)
  | load (x : Reg) (f : Field) (out : Reg)
  | release (pool : Id)
  | splice (pool into : Id)
  deriving DecidableEq

def lower : Op → Inst
  | .enter .. | .move .. => .skip
  | .place d _ x h => .alloc d x h
  | .copy x y | .borrow x y _ _ => .copy x y
  | .forget x => .clear x
  | .store _ x f y => .store x f y
  | .follow _ x f z => .load x f z
  | .exit d _ none => .release d
  | .exit d _ (some p) => .splice d p

def Flat.load (s : Flat) (x : Reg) (f : Field) : Option Addr := do
  let a ← s.reg x
  let fields ← s.data a
  fields f

def Flat.choose (s : Flat) (h : Addr) := if (s.data h).isSome then s.top else h

def exec (s : Flat) : Inst → Flat
  | .skip => s
  | .alloc d x h =>
    let a := s.choose h
    {top := max s.top (a+1), data := put s.data a (some (fun _ => none)),
     reg := put s.reg x (some a), owns := fun i => put (s.owns i) a (d == i)}
  | .copy x y => {s with reg := put s.reg y (s.reg x)}
  | .clear x => {s with reg := put s.reg x none}
  | .store x f y =>
    match s.reg x with
    | none => s
    | some a => {s with data := put s.data a ((s.data a).map fun v => put v f (y.bind s.reg))}
  | .load x f z => {s with reg := put s.reg z (s.load x f)}
  | .release d => {s with data := fun a => if s.owns d a then none else s.data a,
                          owns := put s.owns d (fun _ => false)}
  | .splice d p => {s with owns := fun i a => if s.owns d a then p == i else s.owns i a}

def branch (s : Flat) : Inst → Bool
  | .load x f _ => (s.load x f).isSome
  | _ => false

variable {L : Layout} {c : Ctx} {m : Mem} {op : Op} {k : Bool → Ctx}

theorem Flat.ext {s t : Flat} (a : s.top = t.top) (b : s.data = t.data)
    (h : s.reg = t.reg) (d : s.owns = t.owns) : s = t := by
  cases s; cases t; congr

@[simp] theorem loadErase (m : Mem) (x f : Nat) :
    (erase m).load x f = m.read x f := by
  simp [Flat.load, erase, Mem.read, Option.bind_map, Function.comp_def]

@[simp] theorem chooseErase (m : Mem) (h : Addr) :
    (erase m).choose h = m.choose h := by simp [Flat.choose, erase, Mem.choose]

theorem branchLower (m : Mem) (op : Op) : branch (erase m) (lower op) = taken m op := by
  cases op <;> try rfl
  · simp [lower, branch, taken]
  · rename_i p
    cases p <;> rfl

-- The equality holds on raw operations as well as well-typed ones.
theorem lowerCorrect (m : Mem) (op : Op) :
    exec (erase m) (lower op) = erase (run m op) := by
  cases op with
  | enter | move | copy | borrow | forget => rfl
  | follow => simp only [lower, exec, loadErase]; rfl
  | place d o x h =>
    simp only [lower, exec, chooseErase, run, Mem.alloc]
    refine Flat.ext rfl ?_ rfl ?_
    · funext a
      by_cases e : a = m.choose h <;> simp [erase, put, e]
    · funext i a
      by_cases e : a = m.choose h <;> simp [erase, put, e]
  | store via x f y =>
    cases r : m.reg x with
    | none => simp [lower, exec, run, Mem.write, erase, r]
    | some a =>
      simp only [lower, exec, run, Mem.write, erase, r]
      refine Flat.ext rfl ?_ rfl ?_
      · funext b
        by_cases e : b = a <;> simp [put, e, Function.comp_def]
      · funext i b
        by_cases e : b = a <;> simp [put, e, Function.comp_def]
        cases m.heap a <;> rfl
  | exit d o p =>
    cases p with
    | none =>
      refine Flat.ext rfl ?_ rfl ?_
      · funext a
        simp only [lower, exec, erase, run, Mem.exit]
        cases hv : m.heap a with
        | none => rfl
        | some v => by_cases e : v.arena = d <;> simp [retire, e]
      · funext i a
        simp only [lower, exec, erase, run, Mem.exit, put]
        cases hv : m.heap a with
        | none => split <;> simp [hv]
        | some v =>
          by_cases e : v.arena = d <;> by_cases t : i = d <;>
            simp [hv, retire, e, t] <;> exact Ne.symm t
    | some p =>
      refine Flat.ext rfl ?_ rfl ?_
      · funext a
        simp only [lower, exec, erase, run, Mem.exit]
        cases m.heap a with
        | none => rfl
        | some v => by_cases e : v.arena = d <;> simp [retire, e]
      · funext i a
        simp only [lower, exec, erase, run, Mem.exit]
        cases m.heap a with
        | none => rfl
        | some v => by_cases e : v.arena = d <;> simp [retire, e]

end ZIL.Domain
