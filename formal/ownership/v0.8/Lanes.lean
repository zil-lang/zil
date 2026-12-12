import Std
namespace Zil.Lanes

-- A stack of uncommitted segments above one storage root (depth 0).
-- Key = allocation event. Only fully initialized slots enter the heap.
structure Ptr where
  depth : Nat
  key : Nat
  ty : Nat
  deriving DecidableEq

structure Loan where
  expiry : Nat
  exclusive : Bool
  deriving DecidableEq

structure Value where
  ptrs : List Ptr
  loans : List Loan
  send : Bool
  sync : Bool
  dropSend : Bool
  deriving DecidableEq

structure Cell where
  depth : Nat
  ty : Nat
  data : Value
  deriving DecidableEq

abbrev Heap := Nat → Option Cell

-- Predicates for library-specific conditions are explicit parameters.
structure Policy where
  endTime : Nat
  mobile : Bool
  shared : Bool
  declared : Loan → Prop
  ownerOK : Value → Prop
  dropOK : Value → Prop

def Fit (g : Policy) (v : Value) : Prop :=
  (∀ l ∈ v.loans, g.endTime ≤ l.expiry ∧ g.declared l) ∧
  (g.mobile = true → v.send = true ∧ v.dropSend = true) ∧
  (g.shared = true → v.sync = true) ∧ g.ownerOK v ∧ g.dropOK v

def Valid (h : Heap) (d : Nat) (p : Ptr) : Prop :=
  p.depth ≤ d ∧ ∃ c, h p.key = some c ∧ c.depth = p.depth ∧ c.ty = p.ty

def Typed (h : Heap) (d : Nat) (v : Value) : Prop :=
  ∀ p ∈ v.ptrs, Valid h d p

def WF (g : Policy) (n : Nat) (h : Heap) : Prop :=
  ∀ k c, h k = some c → c.depth ≤ n ∧ Fit g c.data ∧ Typed h c.depth c.data

-- Policy predicates may depend on ownership and actual provenance but
-- cannot distinguish hidden depth labels of two otherwise equal values.
def lower (n : Nat) (p : Ptr) : Ptr := {p with depth := min p.depth n}
def publish (n : Nat) (v : Value) : Value := {v with ptrs := v.ptrs.map (lower n)}
def stable (g : Policy) : Prop :=
  ∀ n v, (g.ownerOK v → g.ownerOK (publish n v)) ∧
         (g.dropOK v → g.dropOK (publish n v))
def promote (n : Nat) (c : Cell) : Cell :=
  {c with depth := min c.depth n, data := publish n c.data}
def commit (n : Nat) (h : Heap) : Heap := fun k => (h k).map (promote n)
def revoke (n : Nat) (h : Heap) : Heap := fun k =>
  (h k).bind fun c => if c.depth ≤ n then some c else none

theorem publishTyped {h d v} (n : Nat) (t : Typed h d v) :
    Typed (commit n h) (min d n) (publish n v) := by
  intro p hp
  obtain ⟨q, hq, rfl⟩ := List.mem_map.mp hp
  obtain ⟨le,c,e,cd,ct⟩ := t q hq
  exact ⟨by simp only [lower]; omega, promote n c, by simp [commit,e,lower],
         by simp [promote,lower,cd],ct⟩

theorem J1 {g n h v} (gs : stable g) (ok : WF g (n+1) h) (t : Typed h (n+1) v) :
    WF g n (commit n h) ∧ Typed (commit n h) n (publish n v) := by
  refine ⟨?_, by simpa using publishTyped n t⟩
  intro k c e
  obtain ⟨a,ha,rfl⟩ : ∃ a, h k = some a ∧ promote n a = c := by
    cases ha : h k with
    | none => simp [commit,ha] at e
    | some a => exact ⟨a,rfl,by simpa [commit,ha] using e⟩
  obtain ⟨_,⟨b,m,s,o,r⟩,ty⟩ := ok k a ha
  exact ⟨Nat.min_le_right _ _,⟨b,m,s,(gs n _).1 o,(gs n _).2 r⟩,publishTyped n ty⟩

-- Slot keys and declared target types survive publication without inspection.
theorem resolve {h d p} (ok : Valid h d p) :
    ∃ c, h p.key = some c ∧ c.depth = p.depth ∧ c.ty = p.ty ∧
      ∀ other, h p.key = some other → other = c := by
  obtain ⟨_,c,e,a,b⟩ := ok
  exact ⟨c,e,a,b,fun _ e' => Option.some.inj (e'.symm.trans e)⟩

-- The check is performed at one endpoint per source.  The dynamic
-- interpretation quantifies over every possible observation instant.
def Covers (v : Value) (deadline : Nat) : Prop :=
  ∀ l ∈ v.loans, deadline ≤ l.expiry
def Observes (v : Value) (deadline : Nat) : Prop :=
  ∀ t, t ≤ deadline → ∀ l ∈ v.loans, t ≤ l.expiry

theorem J2 (v : Value) (n deadline : Nat) :
    Covers v deadline ↔ Observes (publish n v) deadline := by
  constructor
  · intro h t ht l hl
    exact Nat.le_trans ht (h l hl)
  · intro h
    exact h deadline (Nat.le_refl _)

theorem tag_short (n : Nat) :
    ¬ Observes (publish n ⟨[⟨n+1,0,0⟩],[⟨1,false⟩],true,true,true⟩) 2 := by
  intro h
  have bad : 2 ≤ 1 := h 2 (Nat.le_refl _) ⟨1,false⟩ (List.Mem.head _)
  omega

inductive Reach (h : Heap) (roots : Value) : Ptr → Prop where
  | root {p} : p ∈ roots.ptrs → Reach h roots p
  | follow {p c q} : Reach h roots p → h p.key = some c →
      q ∈ c.data.ptrs → Reach h roots q

-- An arbitrary finite path, including cycles. 'limit' need not equal
-- the depth of the current execution, e.g. escaping error payloads.
theorem reachable {g m h limit roots p}
    (ok : WF g m h) (ty : Typed h limit roots) (r : Reach h roots p) :
    Valid h limit p := by
  induction r with
  | root hp => exact ty _ hp
  | @follow p c q _ e hp ih =>
    obtain ⟨le,a,ea,cd,_⟩ := ih
    have he := Option.some.inj (ea.symm.trans e)
    subst a
    obtain ⟨ll,b⟩ := (ok _ _ e).2.2 q hp
    exact ⟨by omega,b⟩

theorem kept {h : Heap} {n k c} :
    revoke n h k = some c ↔ h k = some c ∧ c.depth ≤ n := by
  cases ha : h k with
  | none => simp [revoke,ha]
  | some a =>
    by_cases le : a.depth ≤ n
    · simp [revoke,ha,le]
      intro he
      cases he
      exact le
    · simp [revoke,ha,le]
      intro he
      cases he
      omega

theorem keepTyped {h n d v} (le : d ≤ n) (ty : Typed h d v) :
    Typed (revoke n h) d v := by
  intro p hp
  obtain ⟨a,c,e,b,f⟩ := ty p hp
  exact ⟨a,c,kept.mpr ⟨e,by omega⟩,b,f⟩

-- The escape check inspects ONLY the roots in the residual continuation.
-- Every prior path from them still resolves to the identical cell.
theorem J3 {g n h roots}
    (ok : WF g (n+1) h) (ty : Typed h (n+1) roots)
    (out : ∀ p ∈ roots.ptrs, p.depth ≤ n) :
    WF g n (revoke n h) ∧ Typed (revoke n h) n roots ∧
    ∀ p, Reach h roots p →
      ∃ c, h p.key = some c ∧ revoke n h p.key = some c ∧ c.ty = p.ty := by
  have old : Typed h n roots := fun p hp => ⟨out p hp,(ty p hp).2⟩
  refine ⟨?_,keepTyped (Nat.le_refl _) old,?_⟩
  · intro k c he
    obtain ⟨e,le⟩ := kept.mp he
    obtain ⟨_,fit,t⟩ := ok k c e
    exact ⟨le,fit,keepTyped le t⟩
  · intro p r
    obtain ⟨le,c,e,b,f⟩ := reachable ok old r
    exact ⟨c,e,kept.mpr ⟨e,by omega⟩,f⟩

theorem nested_cancel {h : Heap} {k c n}
    (e : h k = some c) (d : c.depth = n+2) :
    commit (n+1) h k = some (promote (n+1) c) ∧
    revoke n (commit (n+1) h) k = none := by
  constructor
  · simp [commit,e]
  · simp [commit,revoke,e,promote,d]
    omega

-- Whole post-write values, including hidden/dropped fields. Patch covers
-- one store, replace/take, or both destinations of an atomic swap.
abbrev Patch := Nat → Option Value

def update (h : Heap) (w : Patch) : Heap := fun k =>
  (h k).map fun c => {c with data := (w k).getD c.data}

def Writes (g : Policy) (h : Heap) (w : Patch) : Prop :=
  ∀ k v, w k = some v → ∃ c, h k = some c ∧ Fit g v ∧ Typed h c.depth v

def Extends (h h' : Heap) : Prop :=
  ∀ k c, h k = some c → ∃ a, h' k = some a ∧ a.depth = c.depth ∧ a.ty = c.ty

theorem weaken {h h' d v} (ext : Extends h h') (ty : Typed h d v) :
    Typed h' d v := by
  intro p hp
  obtain ⟨le,c,e,cd,ct⟩ := ty p hp
  obtain ⟨a,ha,ad,at'⟩ := ext _ c e
  exact ⟨le,a,ha,ad.trans cd,at'.trans ct⟩

theorem writes_preserve {g n h w} (ok : WF g n h) (good : Writes g h w) :
    WF g n (update h w) := by
  have ext : Extends h (update h w) := by
    intro k c e
    exact ⟨{c with data := (w k).getD c.data},by simp [update,e],rfl,rfl⟩
  intro k c e
  cases ha : h k with
  | none => simp [update,ha] at e
  | some a =>
    obtain ⟨le,fa,ta⟩ := ok k a ha
    cases wb : w k with
    | none =>
      have eq : a = c := by simpa [update,ha,wb] using e
      subst c
      exact ⟨le,fa,weaken ext ta⟩
    | some b =>
      obtain ⟨x,hx,fb,tb⟩ := good k b wb
      have xa := Option.some.inj (hx.symm.trans ha)
      subst x
      have eq : {a with data := b} = c := by simpa [update,ha,wb] using e
      subst c
      exact ⟨le,fb,weaken ext tb⟩

def put (h : Heap) (i : Nat) (c : Cell) : Heap :=
  fun k => if k = i then some c else h k

theorem placed {g n h i c} (ok : WF g n h) (fresh : h i = none)
    (d : c.depth = n) (f : Fit g c.data) (t : Typed h n c.data) :
    WF g n (put h i c) ∧ Valid (put h i c) n ⟨n,i,c.ty⟩ := by
  have ext : Extends h (put h i c) := by
    intro k a e
    have ne : k ≠ i := by intro he; subst k; simp [fresh] at e
    exact ⟨a,by simp [put,ne,e],rfl,rfl⟩
  refine ⟨?_,Nat.le_refl _,c,by simp [put],d,rfl⟩
  intro k a e
  by_cases he : k = i
  · have ca : c = a := by simpa [put,he] using e
    subst a
    exact ⟨Nat.le_of_eq d,f,by rw [d]; exact weaken ext t⟩
  · obtain ⟨le,fa,ta⟩ := ok k a (by simpa [put,he] using e)
    exact ⟨le,fa,weaken ext ta⟩

-- Unbounded finite traces. Already committed descendants become ordinary
-- members of the enclosing segment. Policy g remains the FINAL root.
inductive Trace (g : Policy) : Nat → Heap → Prop where
  | empty : Trace g 0 (fun _ => none)
  | enter {n h} : Trace g n h → Trace g (n+1) h
  | alloc {n h i c} : Trace g n h → h i = none → c.depth = n →
      Fit g c.data → Typed h n c.data → Trace g n (put h i c)
  | store {n h w} : Trace g n h → Writes g h w → Trace g n (update h w)
  | done {n h} : Trace g (n+1) h → Trace g n (commit n h)
  | abort {n h} : Trace g (n+1) h → Trace g n (revoke n h)

theorem trace_inv {g n h} (gs : stable g) (tr : Trace g n h) : WF g n h := by
  have emptyTy : ∀ h d, Typed h d ⟨[],[],true,true,true⟩ := by
    intro _ _ _ hp
    cases hp
  induction tr with
  | empty => intro _ _ e; cases e
  | enter _ ih => exact fun k c e => ⟨Nat.le.step (ih k c e).1,(ih k c e).2⟩
  | alloc _ f d a t ih => exact (placed ih f d a t).1
  | store _ good ih => exact writes_preserve ih good
  | done _ ih => exact (J1 gs ih (emptyTy _ _)).1
  | abort _ ih => exact (J3 ih (emptyTy _ _) (by intro _ hp; cases hp)).1

theorem no_short_store {g n h k c l} (gs : stable g) (tr : Trace g n h)
    (e : h k = some c) (hl : l ∈ c.data.loans) :
    g.endTime ≤ l.expiry ∧ g.declared l :=
  (trace_inv gs tr k c e).2.1.1 _ hl

-- Concrete validity can prove two *particular* slots distinct. It does
-- not prove a contract quantified over FUTURE actuals at the parent.
def EveryParent (h : Heap) (n : Nat) (x : Ptr) : Prop :=
  ∀ z, Valid h n z → x.key ≠ z.key

theorem fresh_not_universal {h n x} (hx : Valid h (n+1) x) (hd : x.depth = n+1) :
    EveryParent h n x ∧ ¬ EveryParent (commit n h) n (lower n x) := by
  obtain ⟨_,c,e,b,f⟩ := hx
  constructor
  · intro z hz he
    obtain ⟨le,a,ea,ad,_⟩ := hz
    rw [← he] at ea
    have ac := Option.some.inj (ea.symm.trans e)
    subst a
    omega
  · intro all
    have hx' : Valid (commit n h) n (lower n x) :=
      ⟨Nat.min_le_right _ _,promote n c,by simp [commit,lower,e],
       by simp [promote,lower,b],f⟩
    exact all _ hx' rfl

-- Physical access footprint. 'root' is final storage (not depth);
-- selected leaves may include an entire object or an enum.
structure Access where
  root : Nat
  ptr : Ptr
  leaves : Nat → Prop
  write : Bool

def liftAccess (n : Nat) (a : Access) : Access := {a with ptr := lower n a.ptr}

def Compatible (a b : Access) : Prop :=
  (a.write = false ∧ b.write = false) ∨
  a.root ≠ b.root ∨ a.ptr.key ≠ b.ptr.key ∨
  ∀ f, a.leaves f → ¬ b.leaves f

def Holds (xs : List Access) : Prop := xs.Pairwise Compatible

theorem compatible_preserved (n : Nat) (a b : Access) :
    Compatible (liftAccess n a) (liftAccess n b) ↔ Compatible a b := Iff.rfl

theorem active_preserved (n : Nat) (xs : List Access) :
    Holds (xs.map (liftAccess n)) ↔ Holds xs := by
  simp only [Holds,List.pairwise_map]
  exact Iff.rfl

-- Certificates for closure code must be valid for the full admitted
-- future input set. Pointwise keys may be reclassified, never fabricated.
theorem residual {α : Type} (n : Nat) (code : α → List Access)
    (allowed : α → Prop) (checked : ∀ z, allowed z → Holds (code z)) :
    ∀ z, allowed z → Holds ((code z).map (liftAccess n)) :=
  fun z hz => (active_preserved n _).mpr (checked z hz)

-- Combined normal exit. 'xs' contains old parent loans and surviving
-- derived loans including the ones carried by the outgoing value.
theorem normal {g n h v deadline xs} (gs : stable g) (ok : WF g (n+1) h)
    (t : Typed h (n+1) v) (checks : Covers v deadline) (loans : Holds xs) :
    WF g n (commit n h) ∧ Observes (publish n v) deadline ∧
    Holds (xs.map (liftAccess n)) ∧
    ∀ p, Reach (commit n h) (publish n v) p →
      ∃ c, commit n h p.key = some c ∧ c.depth = p.depth ∧ c.ty = p.ty ∧
        ∀ other, commit n h p.key = some other → other = c := by
  obtain ⟨ok',t'⟩ := J1 gs ok t
  exact ⟨ok',(J2 v n deadline).mp checks,(active_preserved n xs).mpr loans,
         fun _ r => resolve (reachable ok' t' r)⟩

-- The stage rewrite is a logical view. Parent cells and parent data
-- are frame-preserved, even if they have live loans.
theorem unchanged {h : Heap} {k c n} (e : h k = some c) (le : c.depth ≤ n)
    (t : Typed h c.depth c.data) : commit n h k = some c := by
  have m : List.map (lower n) c.data.ptrs = c.data.ptrs := by
    calc
      _ = List.map id c.data.ptrs := by
        apply List.map_congr_left
        intro p hp
        have l := Nat.le_trans (t p hp).1 le
        simp [lower,Nat.min_eq_left l]
      _ = _ := by simp
  simp [commit,promote,publish,e,Nat.min_eq_left le,m]

-- Sufficient structural criterion for policy stability. Erasure retains
-- keys, type tags, source lifetimes, ownership and drop obligations.
theorem stable_of_erased (g : Policy)
    (o : ∀ v, g.ownerOK v ↔ g.ownerOK (publish 0 v))
    (d : ∀ v, g.dropOK v ↔ g.dropOK (publish 0 v)) : stable g := by
  intro n v
  have eq : publish 0 (publish n v) = publish 0 v := by
    have comp : lower 0 ∘ lower n = lower 0 := by
      funext p
      simp [lower]
    simp [publish,List.map_map,comp]
  constructor
  · intro a
    apply (o _).mpr
    rw [eq]
    exact (o _).mp a
  · intro a
    apply (d _).mpr
    rw [eq]
    exact (d _).mp a

-- Cleanup sublanguage. Row = one initialized responsibility. Keys of
-- named objects and slots are drawn from disjoint parts of the key space.
structure Row where
  key : Nat
  refs : List Nat
  viaLane : List Nat

abbrev Live := Nat → Prop
def Pending (rs : List Row) (i : Nat) : Prop := ∃ r ∈ rs, r.key = i
def SafeOrder (outer : Live) : List Row → Prop
  | [] => True
  | r :: rs =>
      ¬ outer r.key ∧ ¬ Pending rs r.key ∧
      (∀ i ∈ r.refs ++ r.viaLane, outer i ∨ Pending (r :: rs) i) ∧
      SafeOrder outer rs

def Reads (openLane : Bool) (live : Live) (r : Row) : Prop :=
  live r.key ∧ (∀ i ∈ r.refs, live i) ∧
  (∀ i ∈ r.viaLane, openLane = true ∧ live i)
def after (live : Live) (r : Row) : Live := fun i => live i ∧ i ≠ r.key

-- Runtime checker has no access to the unexecuted suffix for liveness.
def Run (live : Live) : List Row → List Row → Prop
  | r :: rs, ss => Reads true live r ∧ Run (after live r) rs ss
  | [], [] => True
  | [], r :: rs => Reads false live r ∧ Run (after live r) [] rs
termination_by ns ss => ns.length + ss.length

theorem pending_tail {outer : Live} {live : Live} {r rs}
    (ok : SafeOrder outer (r :: rs))
    (init : ∀ i, outer i ∨ Pending (r :: rs) i → live i) :
    ∀ i, outer i ∨ Pending rs i → after live r i := by
  intro i hi
  have h : live i := by
    apply init
    rcases hi with old | ⟨a,ha,e⟩
    · exact .inl old
    · exact .inr ⟨a,List.Mem.tail r ha,e⟩
  refine ⟨h,?_⟩
  intro eq
  subst i
  exact hi.elim ok.1 ok.2.1

theorem cleanup {outer : Live} {live : Live} {names slots : List Row}
    (ok : SafeOrder outer (names ++ slots))
    (closed : ∀ r ∈ slots, r.viaLane = [])
    (init : ∀ i, outer i ∨ Pending (names ++ slots) i → live i) :
    Run live names slots := by
  induction names generalizing live with
  | nil =>
    simp only [List.nil_append] at ok init
    induction slots generalizing live with
    | nil => simp [Run]
    | cons r rs ih =>
      rw [Run]
      refine ⟨⟨init _ (.inr ⟨r,.head _,rfl⟩),?_,?_⟩,ih
        (fun s hs => closed s (.tail r hs)) ok.2.2.2 (pending_tail ok init)⟩
      · intro i hi
        exact init i (ok.2.2.1 i (List.mem_append.mpr (.inl hi)))
      · simp [closed r (.head _)]
  | cons r rs ih =>
    simp only [List.cons_append] at ok init
    rw [Run]
    refine ⟨⟨init _ (.inr ⟨r,.head _,rfl⟩),?_,?_⟩,
      ih ok.2.2.2 (pending_tail ok init)⟩
    · intro i hi
      exact init i (ok.2.2.1 i (List.mem_append.mpr (.inl hi)))
    · intro i hi
      exact ⟨rfl,init i (ok.2.2.1 i (List.mem_append.mpr (.inr hi)))⟩


-- Abort rule for every non-normal exit with an arbitrary escape payload.
-- 'exactSlots' relates issued cleanup keys to all slots of the top lane.
theorem abort_exit {g n h roots} {outer live : Live} {names slots : List Row}
    (ok : WF g (n+1) h) (ty : Typed h (n+1) roots)
    (out : ∀ p ∈ roots.ptrs, p.depth ≤ n)
    (order : SafeOrder outer (names ++ slots))
    (closed : ∀ r ∈ slots, r.viaLane = [])
    (init : ∀ i, outer i ∨ Pending (names ++ slots) i → live i)
    (exactSlots : ∀ k, Pending slots k ↔ ∃ c, h k = some c ∧ c.depth = n+1) :
    Run live names slots ∧ WF g n (revoke n h) ∧
    (∀ k, Pending slots k → revoke n h k = none) ∧
    (∀ p, Reach h roots p → ¬ Pending slots p.key) := by
  obtain ⟨inv,_,survive⟩ := J3 ok ty out
  have gone : ∀ k, Pending slots k → revoke n h k = none := by
    intro k hk
    obtain ⟨c,e,d⟩ := (exactSlots k).mp hk
    simp [revoke,e,d]
  refine ⟨cleanup order closed init,inv,gone,?_⟩
  intro p r hp
  obtain ⟨c,_,ec,_⟩ := survive p r
  rw [gone _ hp] at ec
  cases ec

-- A lack of final-root compatibility cannot be hidden by dropping the
-- pointer, by a normal exit with (), or by more intermediate commits.
theorem final_fit {g n h k c} (gs : stable g) (tr : Trace g n h)
    (e : h k = some c) : Fit g c.data :=
  (trace_inv gs tr k c e).2.1

#print axioms abort_exit
#print axioms final_fit
#print axioms J1
#print axioms J2
#print axioms tag_short
#print axioms J3
#print axioms nested_cancel
#print axioms writes_preserve
#print axioms placed
#print axioms trace_inv
#print axioms no_short_store
#print axioms fresh_not_universal
#print axioms residual
#print axioms normal
#print axioms unchanged
#print axioms stable_of_erased
#print axioms cleanup
end Zil.Lanes
