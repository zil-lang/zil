import Source
namespace Zil.Core
open Seq

-- Includes pointer-only operations which emit NO kernel event (e.g. alias,
-- passing an argument to a function with empty body).
structure Names (e : Env) (m : Machine) : Prop where
  owns : ∀ x d b, e.dom x = some (d,b) → m.meta.own d x
  issued : ∀ x d k, e.ptr x = some (d,k) → m.meta.alloc d k

theorem lookup {e m x h d k} (ok : Names e m) (p : locate e x h = some (d,k)) :
    m.meta.own d x ∧ m.meta.alloc d k := by
  cases a : e.dom x with
  | none => simp [locate,a] at p
  | some w =>
    obtain ⟨i,b⟩ := w
    cases c : e.ptr h with
    | none => simp [locate,a,c] at p
    | some y =>
      obtain ⟨j,l⟩ := y
      by_cases ij : i = j
      · subst j
        simp [locate,a,c,_root_.guard] at p
        obtain ⟨rfl,rfl⟩ := p
        exact ⟨ok.owns _ _ _ a,ok.issued _ _ _ c⟩
      · simp [locate,a,c,_root_.guard,ij] at p; cases p

theorem names_prim {e m p f u s} (ok : Names e m) (rel : Rel schema s m)
    (eq : resolve e p = some (f,u)) (auth : legal s u) :
    Names f (applyMem m u) := by
  cases p with
  | newD x b =>
    cases a : e.dom x with
    | some _ => simp [resolve,a,_root_.guard] at eq; cases eq
    | none =>
      simp [resolve,a,_root_.guard] at eq
      obtain ⟨rfl,rfl⟩ := eq
      refine ⟨?_,ok.issued⟩
      intro y i j h
      by_cases yx : y = x
      · simp [put,yx] at h
        exact .inl ⟨h.1.symm,yx⟩
      · have old := ok.owns y i j (by simpa [put,yx] using h)
        have oldLive := (rel.existsD i).mpr ⟨y,by rwa [← rel.meta]⟩
        exact .inr ⟨fun he => auth.1 (he ▸ rel.past i oldLive),old⟩
  | move x y =>
    cases a : e.dom x with
    | none => simp [resolve,a] at eq
    | some w =>
      obtain ⟨d,b⟩ := w
      cases b with
      | false => simp [resolve,a,_root_.guard] at eq; cases eq
      | true =>
        cases l : e.dom y with
        | some _ => simp [resolve,a,l,_root_.guard] at eq; cases eq
        | none =>
          simp [resolve,a,l,_root_.guard] at eq
          obtain ⟨rfl,rfl⟩ := eq
          refine ⟨?_,ok.issued⟩
          intro z i j h
          by_cases zy : z = y
          · simp [put,zy] at h
            exact .inl ⟨h.1.symm,zy⟩
          · by_cases zx : z = x
            · simp [put,zy,zx] at h; exact (zy (zx.trans h.1)).elim
            · have old := ok.owns z i j (by simpa [put,zy,zx] using h)
              have src := ok.owns _ _ _ a
              rw [rel.meta] at src
              refine .inr ⟨?_,old⟩
              rw [rel.meta] at old
              intro id
              subst i
              exact zx (rel.owned.1 _ _ _ old src)
  | close x b =>
    cases a : e.dom x with
    | none => simp [resolve,a] at eq
    | some w =>
      obtain ⟨d,l⟩ := w
      by_cases same : l = b
      · subst l
        simp [resolve,a,_root_.guard] at eq
        obtain ⟨rfl,rfl⟩ := eq
        refine ⟨?_,ok.issued⟩
        intro z i j h
        by_cases zx : z = x
        · simp [put,zx] at h
        · have old := ok.owns z i j (by simpa [put,zx] using h)
          have src := ok.owns _ _ _ a
          refine ⟨?_,old⟩
          rw [rel.meta] at src old
          intro id
          subst i
          exact zx (rel.owned.1 _ _ _ old src)
      · simp [resolve,a,_root_.guard,same] at eq; cases eq
  | alloc x h =>
    cases a : e.dom x with
    | none => simp [resolve,a] at eq
    | some w =>
      obtain ⟨d,b⟩ := w
      simp [resolve,a] at eq
      obtain ⟨rfl,rfl⟩ := eq
      refine ⟨ok.owns,?_⟩
      intro y i j p
      by_cases yh : y = h
      · simp [put,yh] at p
        exact .inl ⟨p.1.symm,p.2.symm⟩
      · exact .inr (ok.issued y i j (by simpa [put,yh] using p))
  | alias x h b =>
    cases a : locate e x h with
    | none => simp [resolve,a] at eq
    | some w =>
      obtain ⟨d,k⟩ := w
      simp [resolve,a] at eq
      obtain ⟨rfl,rfl⟩ := eq
      refine ⟨ok.owns,?_⟩
      intro y i j p
      by_cases yb : y = b
      · simp [put,yb] at p
        obtain ⟨rfl,rfl⟩ := p
        exact (lookup ok a).2
      · exact ok.issued y i j (by simpa [put,yb] using p)
  | field x h b a =>
    obtain ⟨w,v⟩ := a
    cases l : locate e x h with
    | none => simp [resolve,l] at eq
    | some p =>
      obtain ⟨d,k⟩ := p
      simp [resolve,l] at eq
      obtain ⟨rfl,rfl⟩ := eq
      exact ⟨ok.owns,ok.issued⟩
  | via | endLoan =>
    simp [resolve] at eq
    obtain ⟨rfl,rfl⟩ := eq
    exact ⟨ok.owns,ok.issued⟩

theorem names_step {F q s u r} (ok : Names q.env q.mem) (sim : Sim F q s)
    (st : Step F q u r) : Names r.env r.mem := by
  have auth := (advance sim st).1
  cases st with
  | @go e c cs m b f v ds planEq _ =>
    cases c with
    | prim p =>
      cases a : resolve e p with
      | none => simp [plan,a] at planEq
      | some z =>
        obtain ⟨g,w⟩ := z
        simp [plan,a] at planEq
        obtain ⟨rfl,rfl,rfl⟩ := planEq
        exact names_prim ok sim.2 a auth
    | call i x h =>
      by_cases t : (locate e x h).isSome = true
      · simp [plan,t] at planEq
        obtain ⟨rfl,rfl,rfl⟩ := planEq
        exact ok
      · simp [plan,t] at planEq
    | _ =>
      simp [plan] at planEq
      obtain ⟨rfl,rfl,rfl⟩ := planEq
      exact ok

theorem trace_names {F q os r} (tr : Trace F q os r) {s} (sim : Sim F q s)
    (n : Names q.env q.mem) : Names r.env r.mem := by
  induction tr generalizing s with
  | nil => exact n
  | cons st _ ih => exact ih (advance sim st).2 (names_step n sim st)

theorem valid_lookup {F c os r x h d k} (ok : Accept F c)
    (tr : Trace F (beginAt c) os r) (ptr : locate r.env x h = some (d,k)) :
    r.mem.live d ∧ r.mem.meta.own d x ∧ r.mem.meta.alloc d k := by
  have rel : Rel schema start empty := by
    constructor <;> simp [start,empty,blank,Alone,Open]
  have sim : Sim F (beginAt c) start := ⟨ok,rel⟩
  have n : Names initial empty := by constructor <;> simp [initial]
  have found := lookup (trace_names tr sim n) ptr
  have rep := (lower tr sim).2.1.2
  exact ⟨(rep.existsD d).mpr ⟨x,by rw [← rep.meta]; exact found.1⟩,found⟩

#print axioms names_step
#print axioms valid_lookup
end Zil.Core

namespace Zil.Core
open Seq
theorem concat {q r t} (a : Star q r) (b : Star r t) : Star q t := by
  induction b with
  | refl => exact a
  | next _ s ih => exact .next ih s

theorem play {os m s} (rel : Rel schema s m) (ok : Checked schema s os) :
    Star ⟨os,m⟩ ⟨[],os.foldl exec m⟩ := by
  induction os generalizing m s with
  | nil => exact .refl
  | cons o os ih =>
    exact concat (.next .refl (.run (Seq.guard rel ok.1))) (ih (maintain rel ok.1) ok.2)

-- Weak simulation: zero target steps on administrative edges, one on each
-- memory action. No assumption of a supplied Seq.LoweringOK witness.
theorem simulation {F c os r} (ok : Accept F c) (tr : Trace F (beginAt c) os r) :
    Checked schema start os ∧ Star ⟨os,empty⟩ ⟨[],r.mem⟩ ∧
    (∀ x h d k, locate r.env x h = some (d,k) →
      r.mem.live d ∧ r.mem.meta.own d x ∧ r.mem.meta.alloc d k) ∧
    ¬ Fault F r ∧ (Closed r ∨ ∃ u q, Step F r u q) := by
  have rel : Rel schema start empty := by
    constructor <;> simp [start,empty,blank,Alone,Open]
  obtain ⟨cert,matchMem,safe⟩ := end_to_end ok tr
  refine ⟨cert,?_,fun _ _ _ _ p => valid_lookup ok tr p,safe⟩
  rw [matchMem]
  exact play rel cert

#print axioms simulation
end Zil.Core
