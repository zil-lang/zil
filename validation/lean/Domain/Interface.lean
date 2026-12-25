import Domain.Monitor

-- Ordinary ownership may use any semantics. Its proof obligations mention no graph state.
-- The two heaps are distinct allocation spaces. Crossing either boundary is explicit.
namespace ZIL.Domain.Extension

structure Host where
  State : Type
  Typing : Type
  Instr : Type
  Value : Type
  init : State
  start : Typing
  step : State → Instr → State
  branch : State → Instr → Bool
  check : Typing → Instr → (Bool → Typing) → Prop
  inv : Typing → State → Prop
  safe : State → Prop
  ready : State → Instr → Prop
  ref : State → Reg → Option Addr
  heap : State → Addr → Option Value
  shared : Typing → Reg → Prop
  keeps : Typing → Instr → Reg → Prop

-- Keeping a loan is stronger than having a loan under the same name after a call.
structure BaseSound (H : Host) : Prop where
  initial : H.inv H.start H.init
  valid : ∀ {t s}, H.inv t s → H.safe s
  progress : ∀ {t s i k}, H.inv t s → H.check t i k → H.ready s i
  preserve : ∀ {t s i k}, H.inv t s → H.check t i k → H.inv (k (H.branch s i)) (H.step s i)
  resolve : ∀ {t s r}, H.inv t s → H.shared t r → ∃ a v, H.ref s r = some a ∧ H.heap s a = some v
  freeze : ∀ {t s i k r a v}, H.inv t s → H.check t i k → H.keeps t i r →
    H.shared t r → H.ref s r = some a → H.heap s a = some v →
    H.shared (k (H.branch s i)) r ∧ H.ref (H.step s i) r = some a ∧ H.heap (H.step s i) a = some v

-- Hidden roots stand for fields of a container or closure. Each external shared borrow
-- is retained until the destination pool dies, including across nested lane commits.
structure Static (H : Host) where
  base : H.Typing
  ctx : Ctx
  roots : Nat → Option Reg
  deps : Nat → Option (Id × Reg)

structure State (H : Host) where
  base : H.State
  graph : Flat
  saved : Nat → Option Addr
  imports : Nat → Option (Id × Reg × Addr × H.Value)

variable {H : Host}

def initial (H : Host) : Static H := ⟨H.start, start, fun _ => none, fun _ => none⟩
def empty (H : Host) : State H := ⟨H.init, erase blank, fun _ => none, fun _ => none⟩

-- The generic operation set distinguishes typed graph operations from erased instructions.
inductive Action (H : Host) (G : Type) where
  | base (i : H.Instr)
  | graph (g : G)
  | save (key x : Nat)
  | restore (key out : Nat)
  | discard (key : Nat)
  | attach (key d owner r : Nat)

abbrev Source (H : Host) := Action H Op
abbrev Target (H : Host) := Action H Inst

def compile : Source H → Target H
  | .base i => .base i
  | .graph op => .graph (lower op)
  | .save j x => .save j x
  | .restore j y => .restore j y
  | .discard j => .discard j
  | .attach j d _ r => .attach j d 0 r

def transfer {α : Type} (i : Inst) (p : Option (Id × α)) : Option (Id × α) :=
  match i, p with
  | .release d, some (j, _) => if j = d then none else p
  | .splice d z, some (j, r) => some (rename d z j, r)
  | _, _ => p

def execute (s : State H) : Target H → State H
  | .base i => {s with base := H.step s.base i}
  | .graph g => {s with graph := exec s.graph g, imports := fun j => transfer g (s.imports j)}
  | .save j x => {s with saved := put s.saved j (s.graph.reg x)}
  | .restore j y => {s with graph := {s.graph with reg := put s.graph.reg y (s.saved j)}}
  | .discard j => {s with saved := put s.saved j none}
  | .attach j d _ r =>
    let snap := do
      let a ← H.ref s.base r
      let v ← H.heap s.base a
      pure (d, r, a, v)
    {s with imports := put s.imports j snap}

def nextBit (s : State H) : Target H → Bool
  | .base i => H.branch s.base i
  | .graph g => branch s.graph g
  | _ => false

def event (q : Watch) : Source H → Watch
  | .graph op => record q op
  | _ => q

-- A hidden copy cannot be discharged by last-use analysis of its source.
def PreserveRoots (t : Static H) (k : Bool → Ctx) :=
  ∀ j x, t.roots j = some x → ∀ b, (k b).env x = t.ctx.env x

inductive Typed (L : Layout) (t : Static H) : Source H → (Bool → Static H) → Prop
  | base {i k} (ok : H.check t.base i k)
      (stable : ∀ j d r, t.deps j = some (d,r) → H.keeps t.base i r) :
      Typed L t (.base i) (fun b => {t with base := k b})
  | graph {op k} (ok : Check L t.ctx op k) (keep : PreserveRoots t k) :
      Typed L t (.graph op) (fun b => {t with ctx := k b, deps := fun j => transfer (lower op) (t.deps j)})
  | save (j x : Nat) (u : Token) (root : t.ctx.env x = some u) :
      Typed L t (.save j x) (fun _ => {t with roots := put t.roots j (some x)})
  | restore (j x y d : Nat) (old : t.roots j = some x) (ptrOnly : t.ctx.env x = some (ptr d))
      (free : t.ctx.env y = none) :
      Typed L t (.restore j y) (fun _ => {t with ctx := t.ctx.bind y (some (ptr d))})
  | discard (j : Nat) :
      Typed L t (.discard j) (fun _ => {t with roots := put t.roots j none})
  | attach (j d o r : Nat) (cap : t.ctx.owner d = some o) (loan : H.shared t.base r)
      (free : t.deps j = none) :
      Typed L t (.attach j d o r) (fun _ => {t with deps := put t.deps j (some (d,r))})

def Linked (t : Static H) (s : State H) (j : Nat) :=
  match t.deps j with
  | none => s.imports j = none
  | some (d,r) => t.ctx.live d ∧ H.shared t.base r ∧
      ∃ a v, s.imports j = some (d,r,a,v) ∧ H.ref s.base r = some a ∧ H.heap s.base a = some v

structure Match (L : Layout) (t : Static H) (s : State H) (m : Mem) : Prop where
  base : H.inv t.base s.base
  inv : Inv L t.ctx m
  rep : s.graph = erase m
  root : ∀ j x, t.roots j = some x → ∃ u, t.ctx.env x = some u
  saved : ∀ j, s.saved j = (t.roots j).bind m.reg
  links : ∀ j, Linked t s j

-- Observable safety at the target, independent of the static context and layout.
def SafeState (s : State H) (q : Watch) :=
  H.safe s.base ∧ ValidRefs s.graph ∧ Aliasing s.graph q ∧
  (∀ j a, s.saved j = some a → ∃ v, s.graph.data a = some v) ∧
  (∀ j d r a v, s.imports j = some (d,r,a,v) → H.ref s.base r = some a ∧ H.heap s.base a = some v)

def SafeStep (s : State H) (q : Watch) : Target H → Prop
  | .base i => H.ready s.base i
  | .graph g => NoFault s.graph q g
  | .save _ x => s.graph.bound x
  | .restore j _ => ∃ a v, s.saved j = some a ∧ s.graph.data a = some v
  | .discard _ => True
  | .attach _ _ _ r => ∃ a v, H.ref s.base r = some a ∧ H.heap s.base a = some v

end ZIL.Domain.Extension
