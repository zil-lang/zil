import Source
namespace Zil.Boundary
open Core Seq

-- Two scoped workers take the same handle, return unit, never suspend or
-- create a slot. Each field touch is one memory action. Parent waits.
inductive Weave : List Eff → List Eff → List Eff → Prop
  | done : Weave [] [] []
  | left {x xs ys zs} : Weave xs ys zs → Weave (x::xs) ys (x::zs)
  | right {y xs ys zs} : Weave xs ys zs → Weave xs (y::ys) (y::zs)

theorem origin {xs ys zs a} (w : Weave xs ys zs) (h : a ∈ zs) : a ∈ xs ∨ a ∈ ys := by
  induction w with
  | done => cases h
  | left _ ih =>
    rcases List.mem_cons.mp h with eq | rest
    · exact .inl (List.mem_cons.mpr (.inl eq))
    · exact (ih rest).imp_left (List.mem_cons_of_mem _)
  | right _ ih =>
    rcases List.mem_cons.mp h with eq | rest
    · exact .inr (List.mem_cons.mpr (.inl eq))
    · exact (ih rest).imp_right (List.mem_cons_of_mem _)

structure Marks where
  send : Path → Prop
  sync : Path → Prop

def transfer (t : Marks) (a : Eff) := if a.2 then t.send a.1 else t.sync a.1
def region (p : Core.Ptr) (a : Eff) : Region := ⟨p.1,p.2,a.1,a.2⟩
def disjoint (p : Core.Ptr) (a b : Eff) :=
  Allowed (describe (region p a)) (describe (region p b))

structure Fork (e : Env) (s : Context) (x h : Var) (p : Core.Ptr)
    (t : Marks) (f g : Fn) : Prop where
  loc : locate e x h = some p
  left : conforms f
  right : conforms g
  auth : ∀ a, a ∈ f.summary ∨ a ∈ g.summary → grant e s x h a ∧ transfer t a
  apart : ∀ a ∈ f.summary, ∀ b ∈ g.summary, disjoint p a b

theorem no_race {e s x h p t f g} (ok : Fork e s x h p t f g) :
    ∀ a ∈ f.body, ∀ b ∈ g.body, NoClash (region p a) (region p b) := by
  intro a ha b hb
  have valid : ∀ r, Valid schema ⟨describe r,r⟩ := by
    intro r; simp [Valid,describe,Under,schema]
  exact noClash (valid _) (valid _) (ok.apart a (ok.left a ha) b (ok.right b hb))

-- For every actual scheduler order obtain a source typing, not just that
-- the two static lists commute. A caller's outstanding loans still apply.
theorem dispatch {F e s x h p t f g zs cs m}
    (ok : Fork e s x h p t f g) (w : Weave f.body g.body zs)
    (caller : Sim F ⟨e,cs,m⟩ s) :
    (∀ a ∈ zs, transfer t a) ∧ Sim F ⟨e,expand x h zs :: cs,m⟩ s := by
  have all : ∀ a ∈ zs, grant e s x h a ∧ transfer t a := by
    intro a ha
    exact ok.auth a ((origin w ha).imp (ok.left a) (ok.right a))
  refine ⟨fun a ha => (all a ha).2,?_,caller.2⟩
  refine Stack.more (Q := exactPost e s)
    (body_ok zs (fun a ha => (all a ha).1) ⟨rfl,rfl⟩) ?_
  rintro _ _ ⟨rfl,rfl⟩
  exact caller.1

-- Only the unary, effect-only interface of Core has been implemented.
-- In this fragment the schema and every other type fact are fixed.
structure Refines (old new : Lib) : Prop where
  verified : ∀ i, conforms (new i)
  smaller : ∀ i a, a ∈ (new i).summary → a ∈ (old i).summary

theorem replay {F G c e s P} (r : Refines F G) (h : Has F c e s P) :
    Has G c e s P := by
  induction h with
  | prim eq ok post => exact .prim eq ok post
  | skip h => exact .skip h
  | seq _ _ first next => exact .seq first next
  | branch _ _ left right => exact .branch left right
  | loop init _ out body => exact .loop init body out
  | @call i _ _ _ _ _ loc _ grants post =>
    exact .call loc (r.verified i) (fun a ha => grants a (r.smaller i a ha)) post

theorem stack_replay {F G cs e s} (r : Refines F G) (h : Stack F cs e s) :
    Stack G cs e s := by
  induction h with
  | done v l => exact .done v l
  | more head _ tail => exact .more (replay r head) tail

theorem upgrade {F G c os q} (r : Refines F G) (ok : Accept F c)
    (tr : Core.Trace G (beginAt c) os q) :
    Checked schema start os ∧ ¬ Fault G q ∧ (Closed q ∨ ∃ u t, Core.Step G q u t) := by
  have checked : Accept G c := stack_replay r ok
  have h := end_to_end checked tr
  exact ⟨h.1,h.2.2⟩

theorem fork_replay {F G i j e s x h p t} (r : Refines F G)
    (ok : Fork e s x h p t (F i) (F j)) : Fork e s x h p t (G i) (G j) :=
  ⟨ok.loc,r.verified i,r.verified j,
   fun a ha => ok.auth a (ha.imp (r.smaller i a) (r.smaller j a)),
   fun a ha b hb => ok.apart a (r.smaller i a ha) b (r.smaller j b hb)⟩

#print axioms no_race
#print axioms dispatch
#print axioms upgrade
#print axioms fork_replay
end Zil.Boundary
