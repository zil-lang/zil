import Examples
import Joined
import Boundary

namespace Zil.Tests
open Core Seq

def arena : Env := ⟨1,put initial.dom 0 (some (0,false)),initial.ptr⟩
def ctx := after start (.enter 0 0)
noncomputable def ram := exec empty (.enter 0 0)
def cleanup : Cmd := .prim (.close 0 false)
def simple : Lanes.Policy := ⟨0,false,false,fun _ => True,fun _ => True,fun _ => True⟩

theorem related : Rel schema ctx ram := by
  have rel : Rel schema start empty := by
    constructor <;> simp [start,empty,blank,Alone,Open]
  exact maintain (op := .enter 0 0) rel (by simp [Permit,Vacant,start,blank])

theorem before : Sim library ⟨arena,[Joined.code 0 2,cleanup],ram⟩ ctx := by
  refine ⟨Stack.more (Q := fun e s => Has library cleanup e s finished)
    (.branch (.prim rfl ?_ (.prim rfl ?_ ?_)) (.skip (.prim rfl ?_ ?_)))
    (fun _ _ k => .more k (fun _ _ f => .done f.1 f.2)),related⟩
  all_goals simp [legal,finished,ctx,start,blank,shift,after,change,Seq.bind,unbind]
  all_goals intros d x neg eq; exact (neg eq).elim

-- A non-vacuous instance of the joint theorem for all six exits.
theorem all_exits (why : Joined.Exit) :
    let os := Joined.emits 0 0 1 (Joined.publish why)
    Checked schema ctx os ∧
    Joined.Align 0 (os.foldl exec ram) (Joined.outHeap (fun _ => none) 1 (Joined.publish why))
    ∧ Linear.inv (Joined.settle why) := by
  have h := Joined.joint (g := simple) (a := fun _ => none) (d := 0) (mob := false)
    before rfl (by simp [Lanes.stable,simple]) (by simp [Lanes.Fit,Joined.cell,simple])
    (by intro _ _ h; cases h) (by simp [Joined.Align,ram,exec,change,empty,blank]) why
  exact ⟨h.2.2.2.2.2.2.2.1,h.2.2.1,h.2.2.2.2.2.2.1⟩

def installed : Env := ⟨2,arena.dom,put arena.ptr 2 (some (0,1))⟩
def placed := after ctx (.place 0 0 1)
def worker (as : List Eff) : Fn := ⟨as,as⟩
def ints : Boundary.Marks := ⟨fun _ => True,fun _ => True⟩
def left := worker [([0],false),([2],false)]
def right := worker [([1],true),([2],false)]

theorem parallel :
    Boundary.Fork installed placed 0 2 (0,1) ints left right := by
  refine ⟨rfl,fun _ h => h,fun _ h => h,?_,?_⟩
  · intro a ha
    simp [left,right,worker] at ha
    rcases ha with (rfl | rfl) | (rfl | rfl) <;>
      refine ⟨⟨_,rfl,?_,rfl⟩,?_⟩ <;>
      simp [legal,placed,ctx,start,blank,after,change,Seq.bind,Boundary.transfer,ints]
  · simp [left,right,worker,Boundary.disjoint,Boundary.region,Allowed,describe,Separate,Under]

theorem conflicting : ¬ Boundary.Fork installed placed 0 2 (0,1) ints left
    (worker [([2],true)]) := by
  intro h
  have sep := h.apart ([2],false) (by simp [left,worker]) ([2],true) (by simp [worker])
  simp [Boundary.disjoint,Boundary.region,Allowed,describe,Separate,Under] at sep

#print axioms all_exits
#print axioms parallel
#print axioms conflicting
end Zil.Tests
