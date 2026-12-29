import Std

-- ZIL-0.10 spec/scope.md §§3–10. SSA names denote live roots, including captures.
-- One homogeneous graph schema per domain. Fields are disjoint leaves.
-- Identities and loans are proof data. A register or edge contains only a nullable abstract slot address.
namespace ZIL.Domain

abbrev Id := Nat
abbrev Reg := Nat
abbrev Addr := Nat
abbrev Field := Nat

def put {α : Type} (m : Nat → α) (x : Nat) (v : α) (y : Nat) := if y = x then v else m y

@[simp] theorem here {α : Type} (m : Nat → α) (x : Nat) (v : α) : put m x v x = v := by
  simp [put]

@[simp] theorem away {α : Type} {x y : Nat} (n : y ≠ x) (m : Nat → α) (v : α) :
    put m x v y = m y := ite_eq_right n

-- Dst is the declared target of each pointer field. Equal bank means possible aliasing.
-- Parent is fixed at lane creation. Ids are birth numbers, never variable names.
structure Layout where
  dst : Id → Field → Id
  parent : Id → Option Id
  bank : Id → Id

def rename (d p i : Id) := if i = d then p else i

structure Grant where
  field : Option Field
  write : Bool
  deriving DecidableEq

def Grant.hits (g : Grant) (f : Field) := g.field = none ∨ g.field = some f

def Grant.compat (g h : Grant) : Prop :=
  ∀ f, g.hits f → h.hits f → g.write = false ∧ h.write = false

structure Token where
  dom : Id
  loan : Option Grant
  deriving DecidableEq

def ptr (d : Id) : Token := ⟨d, none⟩

def Compatible (L : Layout) (a b : Token) : Prop :=
  ∀ g h, a.loan = some g → b.loan = some h → L.bank a.dom = L.bank b.dom → g.compat h

-- No heap or runtime register appears in the typing context.
structure Ctx where
  next : Id
  owner : Id → Option Reg
  env : Reg → Option Token

def Ctx.live (c : Ctx) (d : Id) := ∃ o, c.owner d = some o
def Ctx.free (c : Ctx) (o : Reg) := ∀ d, c.owner d ≠ some o
def Ctx.bind (c : Ctx) (x : Reg) (t : Option Token) := {c with env := put c.env x t}
def Ctx.openAt (c : Ctx) (o : Reg) :=
  {c with owner := put c.owner c.next (some o), next := c.next + 1}
def Ctx.move (c : Ctx) (d : Id) (o : Reg) := {c with owner := put c.owner d (some o)}

def CanHold (L : Layout) (c : Ctx) (t : Token) :=
  ∀ y u, c.env y = some u → Compatible L t u

-- A copy cannot confer authority. A derived reference remains usable after its source dies.
inductive Access (L : Layout) (c : Ctx) (x : Reg) (d : Id) (f : Field) (w : Bool) : Option Reg → Prop
  | direct (o : Reg) (root : c.env x = some (ptr d)) (cap : c.owner d = some o)
      (guard : CanHold L c ⟨d, some ⟨some f, w⟩⟩) : Access L c x d f w (some o)
  | borrowed (g : Grant) (root : c.env x = some ⟨d, some g⟩)
      (covers : g.hits f) (mode : w = true → g.write = true) : Access L c x d f w none

-- Global field types allow arbitrary same-domain cycles and inward-to-outward links.
-- Dependencies are checked on live types, never by scanning the object graph.
def Leaf (L : Layout) (c : Ctx) (d : Id) :=
  ∀ i, c.live i → i ≠ d → L.parent i ≠ some d ∧ ∀ f, L.dst i f ≠ d

def Released (c : Ctx) (d : Id) :=
  ∀ x t, c.env x = some t → t.dom ≠ d

-- The surviving lane roots form the result tuple. Borrow sources are never promoted.
def ExitOK (L : Layout) (c : Ctx) (d : Id) : Option Id → Prop
  | none => Released c d
  | some p => L.parent d = some p ∧ c.live p ∧ p < d ∧
      (∀ f, L.dst p f = rename d p (L.dst d f) ∧ L.dst p f ≤ p) ∧
      (∀ x t, c.env x = some t → t.dom = d → t.loan = none)

def promote (d : Id) (toParent : Option Id) (t : Token) : Token :=
  match toParent with
  | none => t
  | some p => {t with dom := rename d p t.dom}

def Ctx.exit (c : Ctx) (d : Id) (p : Option Id) :=
  {c with owner := put c.owner d none, env := fun x => (c.env x).map (promote d p)}

-- An arena's membership is allocator metadata, not a generation attached to a pointer.
structure Cell where
  arena : Id
  edge : Field → Option Addr

abbrev Heap := Addr → Option Cell

structure Mem where
  live : Id → Bool
  top : Addr
  heap : Heap
  reg : Reg → Option Addr

def At (h : Heap) (a : Addr) (d : Id) := ∃ v, h a = some v ∧ v.arena = d
def Points (m : Mem) (x : Reg) (d : Id) := ∃ a, m.reg x = some a ∧ At m.heap a d

structure Inv (L : Layout) (c : Ctx) (m : Mem) : Prop where
  fresh : ∀ i, c.live i → i < c.next
  unique : ∀ i j o, c.owner i = some o → c.owner j = some o → i = j
  openIff : ∀ i, m.live i = true ↔ c.live i
  parents : ∀ i p, c.live i → L.parent i = some p → c.live p ∧ p < i ∧ L.bank i = L.bank p
  bound : ∀ a v, m.heap a = some v → a < m.top
  resident : ∀ a v, m.heap a = some v → c.live v.arena
  edges : ∀ a v f b, m.heap a = some v → v.edge f = some b → At m.heap b (L.dst v.arena f) ∧ L.dst v.arena f ≤ v.arena
  roots : ∀ x t, c.env x = some t → Points m x t.dom
  empty : ∀ x, c.env x = none → m.reg x = none
  compatible : ∀ x y t u, x ≠ y → c.env x = some t → c.env y = some u → Compatible L t u

def start : Ctx := ⟨0, fun _ => none, fun _ => none⟩
def blank : Mem := ⟨fun _ => false, 0, fun _ => none, fun _ => none⟩

theorem initial (L : Layout) : Inv L start blank := by
  constructor <;> simp [start, blank, Ctx.live]

-- The allocator may reuse any free address, including the address of a revoked slot.
def Mem.choose (m : Mem) (hint : Addr) :=
  if (m.heap hint).isSome then m.top else hint

def Mem.alloc (m : Mem) (d : Id) (x : Reg) (hint : Addr) : Mem :=
  let a := m.choose hint
  {m with top := max m.top (a+1), heap := put m.heap a (some ⟨d, fun _ => none⟩),
          reg := put m.reg x (some a)}

def Mem.read (m : Mem) (x : Reg) (f : Field) : Option Addr := do
  let a ← m.reg x
  let v ← m.heap a
  v.edge f

def Mem.set (m : Mem) (x : Reg) (a : Option Addr) := {m with reg := put m.reg x a}

def Mem.write (m : Mem) (x : Reg) (f : Field) (b : Option Addr) : Mem :=
  match m.reg x with
  | none => m
  | some a => {m with heap := put m.heap a ((m.heap a).map fun v => {v with edge := put v.edge f b})}

def retire (d : Id) (p : Option Id) (v : Cell) : Option Cell :=
  if v.arena = d then p.map fun i => {v with arena := i} else some v

def Mem.exit (m : Mem) (d : Id) (p : Option Id) : Mem :=
  {m with live := put m.live d false, heap := fun a => (m.heap a).bind (retire d p)}

-- Core operations. Ownership and borrow annotations erase in run. Follow branches on a nullable field, not a liveness test.
inductive Op where
  | enter (d : Id) (owner : Reg)
  | move (d : Id) (old new : Reg)
  | place (d : Id) (owner out : Reg) (hint : Addr)
  | copy (src out : Reg)
  | borrow (src out owner : Reg) (g : Grant)
  | forget (x : Reg)
  | store (via : Option Reg) (x : Reg) (f : Field) (y : Option Reg)
  | follow (via : Option Reg) (x : Reg) (f : Field) (out : Reg)
  | exit (d : Id) (owner : Reg) (parent : Option Id)

def run (m : Mem) : Op → Mem
  | .enter d _ => {m with live := put m.live d true}
  | .move .. => m
  | .place d _ x hint => m.alloc d x hint
  | .copy x y | .borrow x y _ _ => m.set y (m.reg x)
  | .forget x => m.set x none
  | .store _ x f y => m.write x f (y.bind m.reg)
  | .follow _ x f z => m.set z (m.read x f)
  | .exit d _ p => m.exit d p

def taken (m : Mem) : Op → Bool
  | .follow _ x f _ => (m.read x f).isSome
  | _ => false

def present (m : Mem) (x : Reg) := ∃ a v, m.reg x = some a ∧ m.heap a = some v

-- Dynamic errors are specified separately, including silent invalid accesses of total run.
def Ready (m : Mem) : Op → Prop
  | .enter d _ => m.live d = false
  | .move .. => True
  | .place d _ _ hint => m.live d = true ∧ m.heap (m.choose hint) = none
  | .copy x _ | .borrow x _ _ _ => present m x
  | .forget _ => True
  | .store _ x _ y => present m x ∧ ∀ r, y = some r → present m r
  | .follow _ x _ _ => present m x
  | .exit d _ p => m.live d = true ∧ ∀ i, p = some i → m.live i = true ∧ i ≠ d

-- The post-context depends only on the nullable branch. All premises are static.
inductive Check (L : Layout) (c : Ctx) : Op → (Bool → Ctx) → Prop
  | enter (o : Reg) (free : c.free o)
      (lane : ∀ p, L.parent c.next = some p → c.live p ∧ L.bank c.next = L.bank p) :
      Check L c (.enter c.next o) (fun _ => c.openAt o)
  | move (d o n : Nat) (src : c.owner d = some o) (free : c.free n) :
      Check L c (.move d o n) (fun _ => c.move d n)
  | place (d o x hint : Nat) (cap : c.owner d = some o) (free : c.env x = none) :
      Check L c (.place d o x hint) (fun _ => c.bind x (some (ptr d)))
  | copy (x y d : Nat) (root : c.env x = some (ptr d)) (free : c.env y = none) :
      Check L c (.copy x y) (fun _ => c.bind y (some (ptr d)))
  | borrow (x y d o : Nat) (g : Grant) (root : c.env x = some (ptr d))
      (cap : c.owner d = some o) (free : c.env y = none) (guard : CanHold L c ⟨d, some g⟩) :
      Check L c (.borrow x y o g) (fun _ => c.bind y (some ⟨d, some g⟩))
  | forget (x : Reg) : Check L c (.forget x) (fun _ => c.bind x none)
  | store {via : Option Reg} (x f d : Nat) (y : Option Reg) (access : Access L c x d f true via)
      (src : ∀ r, y = some r → c.env r = some (ptr (L.dst d f)))
      (life : y ≠ none → L.dst d f ≤ d) :
      Check L c (.store via x f y) (fun _ => c)
  | follow {via : Option Reg} (x f z d : Nat) (access : Access L c x d f false via) (free : c.env z = none) :
      Check L c (.follow via x f z) (fun hit => c.bind z (if hit then some (ptr (L.dst d f)) else none))
  | exit (d o : Nat) (p : Option Id) (cap : c.owner d = some o)
      (leaf : Leaf L c d) (ok : ExitOK L c d p) :
      Check L c (.exit d o p) (fun _ => c.exit d p)

end ZIL.Domain
