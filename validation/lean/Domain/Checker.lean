import Domain.Decision
import Domain.Relative

namespace ZIL.Domain.Decision

variable {c : Ctx}

-- Check all graph instructions using static data only. The kernel erases the proofs.
def authorize (s : Support c) (L : Layout) (x f : Nat) (w : Bool) (via : Option Reg)
    (u : Token) (root : c.env x = some u) :
    Option (PLift (Access L c x u.dom f w via)) := by
  match u, via with
  | ⟨d, none⟩, some o =>
    letI guard := canHold s L ⟨d, some ⟨some f, w⟩⟩
    exact if h : c.owner d = some o ∧ CanHold L c ⟨d, some ⟨some f, w⟩⟩ then
      some ⟨.direct o root h.1 h.2⟩ else none
  | ⟨_, some g⟩, none =>
    exact if h : g.hits f ∧ (w = true → g.write = true) then
      some ⟨.borrowed g root h.1 h.2⟩ else none
  | _, _ => exact none

inductive Result (L : Layout) (c : Ctx) (op : Op) where
  | fixed (t : Ctx) (ok : Check L c op (fun _ => t))
  | fork (k : Bool → Ctx) (ok : Check L c op k)

def checkStep (l : Schema) (s : Support c) (op : Op) : Option (Result l.layout c op) := by
  match op with
  | .enter d o =>
    letI free := vacant s o
    letI lane := optionAll (l.layout.parent c.next)
      (fun p => c.live p ∧ l.layout.bank c.next = l.layout.bank p)
    if e : d = c.next then
      subst d
      exact if h : c.free o ∧ ∀ p, l.layout.parent c.next = some p →
          c.live p ∧ l.layout.bank c.next = l.layout.bank p then
        some (.fixed _ (.enter o h.1 h.2)) else none
    else exact none
  | .move d o n =>
    letI free := vacant s n
    exact if h : c.owner d = some o ∧ c.free n then some (.fixed _ (.move d o n h.1 h.2)) else none
  | .place d o x a =>
    exact if h : c.owner d = some o ∧ c.env x = none then
      some (.fixed _ (.place d o x a h.1 h.2)) else none
  | .copy x y =>
    match e : c.env x with
    | some ⟨d, none⟩ =>
      exact if h : c.env y = none then some (.fixed _ (.copy x y d e h)) else none
    | _ => exact none
  | .borrow x y o g =>
    match e : c.env x with
    | some ⟨d, none⟩ =>
      letI guard := canHold s l.layout ⟨d, some g⟩
      exact if h : c.owner d = some o ∧ c.env y = none ∧ CanHold l.layout c ⟨d, some g⟩ then
        some (.fixed _ (.borrow x y d o g e h.1 h.2.1 h.2.2)) else none
    | _ => exact none
  | .forget x => exact some (.fixed _ (.forget x))
  | .store via x f y =>
    match e : c.env x with
    | none => exact none
    | some u =>
      letI src := optionAll y (fun r => c.env r = some (ptr (l.layout.dst u.dom f)))
      exact do
        let grant ← authorize s l.layout x f true via u e
        if h : (∀ r, y = some r → c.env r = some (ptr (l.layout.dst u.dom f))) ∧
            (y ≠ none → l.layout.dst u.dom f ≤ u.dom) then
          some (.fixed _ (.store x f u.dom y grant.down h.1 h.2)) else none
  | .follow via x f z =>
    match e : c.env x with
    | none => exact none
    | some u =>
      exact do
        let grant ← authorize s l.layout x f false via u e
        if h : c.env z = none then some (.fork _ (.follow x f z u.dom grant.down h)) else none
  | .exit d o p =>
    letI isLeaf := leaf s l d
    letI permitted := exitOK s l d p
    exact if h : c.owner d = some o ∧ Leaf l.layout c d ∧ ExitOK l.layout c d p then
      some (.fixed _ (.exit d o p h.1 h.2.1 h.2.2)) else none

def check (l : Schema) {c : Ctx} (s : Support c) : List Op → Bool
  | [] => @decide _ (allLive s (fun _ => False))
  | op :: tail =>
    match checkStep l s op with
    | none => false
    | some (.fixed _ ok) => check l (advance s ok false) tail
    | some (.fork _ ok) => check l (advance s ok false) tail && check l (advance s ok true) tail

theorem checkSound {l : Schema} {xs : List Op} (s : Support c) (yes : check l s xs = true) :
    Examples.Accept l.layout c xs := by
  induction xs generalizing c with
  | nil =>
    letI closed := allLive s (fun _ => False)
    exact @of_decide_eq_true _ closed yes
  | cons op xs ih =>
    rw [check] at yes
    cases e : checkStep l s op with
    | none => simp [e] at yes
    | some res =>
      rw [e] at yes
      cases res with
      | fixed t ok => exact ⟨_, ok, fun _ => ih (advance s ok false) yes⟩
      | fork k ok =>
        obtain ⟨no, hit⟩ := Bool.and_eq_true_iff.mp yes
        refine ⟨k, ok, ?_⟩
        rintro (_|_)
        · exact ih (advance s ok false) no
        · exact ih (advance s ok true) hit

namespace Backend
open Extension

variable {H : Host} {l : Schema} {xs : List Op}

def liftCode (H : Host) (xs : List Op) : Program (Source H) :=
  fun pc => (Examples.codeOf xs pc).map (fun (op,n) => (.graph op,n))

def fragment (xs : List Op) (pc : Nat) (t : Static H) (l : Schema) :=
  (∀ j, t.roots j = none) ∧ Examples.Accept l.layout t.ctx (xs.drop pc)

theorem checked (H : Host) (yes : check l empty xs = true) :
    Extension.Verified l.layout (liftCode H xs) (fun pc t => fragment xs pc t l) := by
  have v := Examples.verifyList (checkSound empty yes)
  refine ⟨⟨fun _ => rfl, v.1⟩, ?_⟩
  intro pc t h
  have step := v.2 pc t.ctx h.2
  unfold liftCode
  cases e : Examples.codeOf xs pc with
  | none => rw [e] at step; exact step
  | some pair =>
    obtain ⟨op,n⟩ := pair
    rw [e] at step
    obtain ⟨k, ok, rest⟩ := step
    have kept : PreserveRoots t k := by simp [PreserveRoots, h.1]
    exact ⟨_, .graph ok kept, fun b => ⟨h.1, rest b⟩⟩

def build (l : Schema) (xs : List Op) : Option (List Inst) :=
  if check l empty xs then some (xs.map lower) else none

def machine (H : Host) (out : List Inst) : Program (Target H) :=
  fun pc => (out.drop pc).head?.map fun i => (.graph i, fun _ => pc+1)

theorem compiled {out : List Inst} (yes : build l xs = some out) :
    machine H out = emit (liftCode H xs) := by
  simp [build] at yes
  rw [← yes.2]
  funext pc
  simp [machine, emit, liftCode, Examples.codeOf, Function.comp_def, compile]

-- No certificate is supplied by the caller. Both nullable paths were checked, even
-- when the actual allocator or graph contents would take only one of them.
theorem compilerSafety {out : List Inst} {past pc s} (host : BaseSound H)
    (yes : build l xs = some out) (executes : Runs (machine H out) past pc s) :
    Extension.Safe (machine H out) pc s (audit (liftCode H xs) past) := by
  rw [compiled yes] at executes ⊢
  have accept : check l empty xs = true := by simp [build] at yes; exact yes.1
  exact relativeSafety host (checked H accept) executes

end Backend
end ZIL.Domain.Decision
