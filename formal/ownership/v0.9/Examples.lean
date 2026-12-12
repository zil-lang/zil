import Source
namespace Zil.Core
open Seq

theorem pre {F e s p f u d P}
    (eq : resolve e p = some (f,u)) (ok : legal s u) (rest : Has F d f (shift s u) P) :
    Has F (.seq (.prim p) d) e s P := by
  refine .seq (Q := exactPost f (shift s u)) (.prim eq ok ⟨rfl,rfl⟩) ?_
  rintro _ _ ⟨rfl,rfl⟩
  exact rest

theorem steadyLoop {F e s body rest P}
    (h : Has F body e s (exactPost e s)) (k : Has F rest e s P) :
    Has F (.seq (.loop body) rest) e s P := by
  refine .seq (Q := exactPost e s) (.loop (I := exactPost e s) ⟨rfl,rfl⟩ ?_ ?_) ?_
  · rintro _ _ ⟨rfl,rfl⟩; exact h
  · exact fun _ _ z => z
  · rintro _ _ ⟨rfl,rfl⟩; exact k

def library : Lib := fun _ => ⟨[([1],true)],[([1],true)]⟩
def demo : Cmd :=
  .seq (.prim (.newD 0 true))
  (.seq (.prim (.alloc 0 2))
  (.seq (.prim (.alias 0 2 3))
  (.seq (.prim (.field 0 2 true ([0],false)))
  (.seq (.prim (.move 0 1))
  (.seq (.loop (.branch (.call 0 1 3) .skip))
  (.seq (.prim (.via false))
  (.seq (.prim .endLoan) (.prim (.close 1 true)))))))))

def finished : Post := fun _ s => (∀ d x, ¬ s.meta.own d x) ∧ s.loans = []

set_option maxHeartbeats 800000 in
theorem demo_accept : Accept library demo := by
  refine Stack.more (Q := finished) ?_ (fun _ _ h => .done h.1 h.2)
  unfold demo
  repeat' first
    | apply pre rfl
    | apply steadyLoop
    | apply Has.branch
    | exact Has.skip ⟨rfl,rfl⟩
    | apply Has.call
    | refine Has.prim rfl ?_ ?_
    | exact ⟨rfl,rfl⟩
    | exact rfl
  all_goals simp [legal,shift,after,change,Seq.bind,unbind,start,blank,add,compatible,
    Under,describe,library,conforms,grant,resolve,locate,put,initial,finished,_root_.guard] <;> try simp_all

-- An underreported field cannot be hidden by modifying the summary.
theorem bad_summary : ¬ conforms ⟨[([0],true)],[([1],true)]⟩ := by
  simp [conforms]

theorem alias_blocked (d k : Nat) (p : Path) (s : Context) (x : Nat) (hold : Bool)
    (held : (⟨describe ⟨d,k,p,false⟩,⟨d,k,p,false⟩⟩ : Cert) ∈ s.loans) :
    ¬ legal s (some (.access x hold ⟨describe ⟨d,k,p,true⟩,⟨d,k,p,true⟩⟩)) := by
  intro h
  have c := h.2.2.2 _ held
  simp [compatible,describe,Under] at c

theorem stale_blocked {e : Env} {p x d k d' mob}
    (old : e.ptr p = some (d,k)) (current : e.dom x = some (d',mob))
    (different : d' ≠ d) : locate e x p = none := by
  simp [locate,current,old,different,_root_.guard]

#print axioms demo_accept
#print axioms alias_blocked
#print axioms stale_blocked

def between : Post := fun e s =>
  finished e s ∧ e.dom 0 = none ∧ (∀ d, s.born d → d < e.next) ∧
    (∀ d k, s.meta.alloc d k → d < e.next)

def rounds : Cmd := .loop (scope 0 (.prim (.alloc 0 1)))

theorem rounds_accept (F : Lib) : Accept F rounds := by
  refine Stack.more (Q := finished) (.loop (I := between) ?_ ?_
    (fun _ _ h => h.1)) (fun _ _ h => .done h.1 h.2)
  · simp [initial,start,blank,between,finished]
  · rintro e s ⟨⟨vac,loans⟩,dom,past,old⟩
    have un : ¬ s.born e.next := fun a => (Nat.lt_irrefl _ (past _ a))
    have no : ∀ k, ¬ s.meta.alloc e.next k :=
      fun k a => Nat.lt_irrefl _ (old _ _ a)
    unfold scope
    refine pre (f := ⟨e.next+1,put e.dom 0 (some (e.next,false)),e.ptr⟩)
      (u := some (.enter e.next 0)) ?_ ⟨un,fun i => vac i 0⟩ ?_
    · simp [resolve,dom,_root_.guard]
    apply pre rfl
    · exact ⟨Or.inl ⟨rfl,rfl⟩,no _⟩
    refine .prim rfl ?_ ?_
    · simp [legal,shift,after,change,Seq.bind,loans]
    · simp [between,finished,put,shift,after,change,Seq.bind,unbind,loans,vac,add]
      refine ⟨fun _ _ ne eq => (ne eq).elim,⟨by omega,?_⟩,?_⟩
      · intro d h; have := past d h; omega
      · intro d k h; rcases h with ⟨eq,_⟩ | h
        · omega
        · have := old d k h; omega
#print axioms rounds_accept
end Zil.Core
