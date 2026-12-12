import Source
import Lanes
import Linear

-- One coupled source construct. Stage one zero-record in a private lane of
-- root d, then finish. It never exports a private address before commit.
namespace Zil.Joined
open Core Seq
inductive Exit
  | tail | tupleError | earlySuccess | propagate | cancel | unwind
  deriving DecidableEq

def publish : Exit → Bool
  | .tail | .tupleError => true
  | _ => false

def reason : Exit → Linear.Reason
  | .tail | .tupleError => .normal
  | .earlySuccess => .successReturn
  | .propagate => .errorKnown
  | .cancel => .cancel
  | .unwind => .unwind

-- External observation at the exit. The two exits share the same input
-- heap and the same source bindings. Abort returns no private pointer.
def code (x h : Nat) : Cmd := .branch (.prim (.alloc x h)) .skip

def cell : Lanes.Cell := ⟨1,0,⟨[],[],true,true,true⟩⟩
def stage (a : Lanes.Heap) (k : Nat) := Lanes.put a k cell
def outHeap (a : Lanes.Heap) (k : Nat) (b : Bool) :=
  if b then Lanes.commit 0 (stage a k) else Lanes.revoke 0 (stage a k)
def roots (k : Nat) (b : Bool) : Lanes.Value :=
  ⟨if b then [⟨1,k,0⟩] else [],[],true,true,true⟩

def Align (d : Nat) (m : Machine) (a : Lanes.Heap) :=
  ∀ k, m.meta.alloc d k ↔ ∃ c, a k = some c

def emits (d x k : Nat) (b : Bool) : List Op :=
  if b then [.place d x k] else []

theorem batch {F e s m x v d mob cs}
    (i : Sim F ⟨e,code x v :: cs,m⟩ s) (own : e.dom x = some (d,mob)) (b : Bool) :
    ¬ m.meta.alloc d e.next ∧
    ∃ f, Core.Trace F ⟨e,code x v :: cs,m⟩ (emits d x e.next b)
       ⟨f,cs,(emits d x e.next b).foldl exec m⟩ ∧
       (b = true → f.ptr v = some (d,e.next)) ∧ (b = false → f = e) := by
  let u := Op.place d x e.next
  let f : Env := ⟨e.next+1,e.dom,put e.ptr v (some (d,e.next))⟩
  have eq : resolve e (.alloc x v) = some (f,some u) := by
    simp [resolve,own,u,f]
  have yes : Core.Step F ⟨e,code x v :: cs,m⟩ none ⟨e,.prim (.alloc x v)::cs,m⟩ :=
    .go (b := true) rfl trivial
  have no : Core.Step F ⟨e,code x v :: cs,m⟩ none ⟨e,.skip::cs,m⟩ :=
    .go (b := false) rfl trivial
  obtain ⟨_,i'⟩ := advance i yes
  obtain ⟨_,_,_,pl,ok,_⟩ := plan_ok (c := .prim (.alloc x v)) (cs := cs) i'.1 false
  simp [plan,eq] at pl
  obtain ⟨rfl,rfl,rfl⟩ := pl
  have live : Ready m u := (backend i'.2 ok).1
  refine ⟨live.2.2,?_⟩
  cases b with
  | false =>
    have nop : Core.Step F ⟨e,.skip::cs,m⟩ none ⟨e,cs,m⟩ := .go (b := false) rfl trivial
    exact ⟨e,Core.Trace.cons no (.cons nop .nil),by simp,fun _ => rfl⟩
  | true =>
    have take : Core.Step F ⟨e,.prim (.alloc x v)::cs,m⟩ (some u) ⟨f,cs,exec m u⟩ :=
      .go (b := false) (by simp [plan,eq]) live
    exact ⟨f,Core.Trace.cons yes (.cons take .nil),by simp [f,put],by simp⟩

theorem staged {g a k} (gs : Lanes.stable g) (fits : Lanes.Fit g cell.data)
    (wf : Lanes.WF g 0 a) (fresh : a k = none) (b : Bool) :
    Lanes.WF g 1 (stage a k) ∧ Lanes.WF g 0 (outHeap a k b) ∧
    Lanes.Typed (outHeap a k b) 0 (Lanes.publish 0 (roots k b)) ∧
    (b = false → outHeap a k b k = none) := by
  have w : Lanes.WF g 1 a := fun j c h =>
    ⟨Nat.le.step (wf j c h).1,(wf j c h).2⟩
  have ty : Lanes.Typed a 1 cell.data := by intro _ h; cases h
  obtain ⟨mid,valid⟩ := Lanes.placed (c := cell) w fresh rfl fits ty
  cases b with
  | true =>
    have t : Lanes.Typed (stage a k) 1 (roots k true) := by
      intro p hp
      simp [roots] at hp
      subst p
      exact valid
    exact ⟨mid,(Lanes.J1 gs mid t).1,(Lanes.J1 gs mid t).2,by simp⟩
  | false =>
    have t : Lanes.Typed (stage a k) 1 (roots k false) := by intro _ hp; cases hp
    have kept := Lanes.J3 (n := 0) mid t (by intro _ hp; cases hp)
    exact ⟨mid,kept.1,kept.2.1,by simp [outHeap,Lanes.revoke,stage,Lanes.put,cell]⟩

theorem same_slots {g a k m d} (x : Nat) (b : Bool)
    (wf : Lanes.WF g 0 a) (al : Align d m a) (fresh : a k = none) :
    Align d ((emits d x k b).foldl exec m) (outHeap a k b) := by
  intro j
  by_cases e : j = k
  · subst j
    have ne : ¬ m.meta.alloc d k := by simp [al k,fresh]
    cases b <;> simp [emits,exec,change,outHeap,stage,Lanes.put,Lanes.commit,
      Lanes.revoke,cell,ne]
  · cases ha : a j with
    | none =>
      have ne : ¬ m.meta.alloc d j := by simp [al j,ha]
      cases b <;> simp [emits,exec,change,outHeap,stage,Lanes.put,Lanes.commit,
        Lanes.revoke,e,ne,ha]
    | some c =>
      have le := (wf j c ha).1
      have old := (al j).mpr ⟨c,ha⟩
      cases b <;> simp [emits,exec,change,outHeap,stage,Lanes.put,Lanes.commit,
        Lanes.revoke,e,ha,le,old]
      omega

-- Linear resource is local, not a slot. On regular completion it is
-- delivered. Early success returns the resource and revokes.
-- The other early exits abandon the pending token before releasing storage.
def born : Linear.Ledger := ⟨[0],[(0,1)],[],[]⟩

def outlet (x : Exit) : Linear.Cut born :=
  if Linear.failure (reason x) then
    ⟨[1],[],[],[(0,1)],0,by simp [born],by simp,by simp,by simp⟩
  else
    ⟨[1],[],[(0,1)],[],0,by simp [born],by simp,by simp,by simp⟩

def recipe (x : Exit) := (Linear.ids (outlet x).pending).map Linear.EndOp.abandon
def settle (x : Exit) := Linear.commit (outlet x) (recipe x)

theorem account (x : Exit) :
    Linear.Run Linear.initial (settle x) ∧ Linear.inv (settle x) ∧
    (Linear.failure (reason x) = true → (settle x).dropped = [0] ∧ (settle x).live = []) ∧
    (Linear.failure (reason x) = false → (settle x).live = [(0,0)] ∧ (settle x).dropped = []) := by
  have new : Linear.Step Linear.initial born :=
    .create _ 0 1 (by simp [Linear.initial])
  have perm : Linear.permits (reason x) (Linear.ids (outlet x).pending) := by
    unfold Linear.permits; cases x <;> decide
  have run : Linear.Run Linear.initial (settle x) :=
    .snoc (.snoc (.nil _) new) (.leave (outlet x) (reason x) (Linear.ids (outlet x).pending) _ perm (Linear.automatic _ _))
  refine ⟨run,Linear.L2_prefix Linear.initial_inv run,?_⟩
  cases x <;> decide

-- Shared exit, identical slot number, and the same caller continuation in
-- the three projections. No premise postulates any post-state relation.
theorem joint {F e s m x v d mob cs g a}
    (i : Sim F ⟨e,code x v :: cs,m⟩ s) (own : e.dom x = some (d,mob))
    (gs : Lanes.stable g) (fit : Lanes.Fit g cell.data)
    (wf : Lanes.WF g 0 a) (al : Align d m a) (why : Exit) :
    let b := publish why
    let k := e.next
    let os := emits d x k b
    let mem' := os.foldl exec m
    let heap' := outHeap a k b
    Lanes.WF g 1 (stage a k) ∧ Lanes.WF g 0 heap' ∧ Align d mem' heap' ∧
    Lanes.Typed heap' 0 (Lanes.publish 0 (roots k b)) ∧
    (b = false → heap' k = none) ∧ Linear.Run Linear.initial (settle why) ∧
    Linear.inv (settle why) ∧ Checked schema s os ∧
    ∃ f, Core.Trace F ⟨e,code x v :: cs,m⟩ os ⟨f,cs,mem'⟩ ∧
      Sim F ⟨f,cs,mem'⟩ (os.foldl after s) ∧
      (b = true → f.ptr v = some (d,k)) ∧ (b = false → f = e) := by
  obtain ⟨fresh,f,tr,yes,no⟩ := batch i own (publish why)
  have absent : a e.next = none := by
    cases eq : a e.next with
    | none => rfl
    | some c => exact (fresh ((al e.next).mpr ⟨c,eq⟩)).elim
  obtain ⟨mid,last,valid,gone⟩ := staged gs fit wf absent (publish why)
  obtain ⟨cert,sim,_⟩ := Core.lower tr i
  exact ⟨mid,last,same_slots x _ wf al absent,valid,gone,(account why).1,
    (account why).2.1,cert,f,tr,sim,yes,no⟩

#print axioms batch
#print axioms staged
#print axioms same_slots
#print axioms account
#print axioms joint
end Zil.Joined
