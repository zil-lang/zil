-- Lean 4.15.0, no Mathlib. Each key is an allocation identity, not an address.
import Std
namespace Zil

abbrev Path := List Nat
def Under (p q : Path) : Prop := ∃ t, q = p ++ t

-- Two ancestors of the same leaf are comparable, including the whole slot [].
theorem comparable {p q r : Path} (hp : Under p r) (hq : Under q r) :
    Under p q ∨ Under q p := by
  obtain ⟨a, ha⟩ := hp
  obtain ⟨b, hb⟩ := hq
  have e : p ++ a = q ++ b := ha.symm.trans hb
  clear ha hb
  induction p generalizing q with
  | nil => exact Or.inl ⟨q, rfl⟩
  | cons x xs ih =>
    cases q with
    | nil => exact Or.inr ⟨x :: xs, rfl⟩
    | cons y ys =>
      simp only [List.cons_append, List.cons.injEq] at e
      obtain ⟨rfl, tail⟩ := e
      rcases ih tail with ⟨t,h⟩ | ⟨t,h⟩
      · exact Or.inl ⟨t, by simp [h]⟩
      · exact Or.inr ⟨t, by simp [h]⟩

structure Desc where
  -- possible (domain,slot) pairs after instantiation and valid refinements
  roots : Nat → Nat → Prop
  types : Nat → Prop
  path : Path
  write : Bool

structure Atom where
  domain : Nat
  slot : Nat
  leaf : Path

-- Slot typing is functional. Types describe the WHOLE slot.
abbrev Typing := Nat → Nat → Nat
def Covers (H : Typing) (a : Desc) (x : Atom) : Prop :=
  a.roots x.domain x.slot ∧ a.types (H x.domain x.slot) ∧ Under a.path x.leaf

def Separate (a b : Desc) : Prop :=
  (∀ d i, a.roots d i → ¬ b.roots d i) ∨
  (∀ t, a.types t → ¬ b.types t) ∨
  (¬ Under a.path b.path ∧ ¬ Under b.path a.path)

def Allowed (a b : Desc) : Prop :=
  (a.write = false ∧ b.write = false) ∨ Separate a b

theorem fields {H : Typing} {a b : Desc} {x y : Atom}
    (ha : Covers H a x) (hb : Covers H b y) (ok : Allowed a b)
    (w : a.write = true ∨ b.write = true) : x ≠ y := by
  intro eq
  subst y
  obtain ⟨ra, ta, pa⟩ := ha
  obtain ⟨rb, tb, pb⟩ := hb
  rcases ok with ⟨e,f⟩ | excl | diff | ⟨np,nq⟩
  · simp [e,f] at w
  · exact excl _ _ ra rb
  · exact diff _ ta tb
  · exact (comparable pa pb).elim np nq

-- A scoped, unbounded event language. A use includes a last use via a
-- derived reference or a destructor. A final loan endpoint can be a use.
inductive Ev where
  | enter (d : Nat)
  | useD (d : Nat)
  | close (d : Nat)

abbrev S := Nat → Prop
def add (s : S) (d : Nat) : S := fun x => x = d ∨ s x
def del (s : S) (d : Nat) : S := fun x => x ≠ d ∧ s x
def Need (d : Nat) (es : List Ev) := Ev.useD d ∈ es ∨ Ev.close d ∈ es

-- Static: monotone allocation history; only close consults the future.
def Check (seen : S) : List Ev → Prop
  | [] => True
  | .enter d :: es => ¬ seen d ∧ Check (add seen d) es
  | .useD d :: es => seen d ∧ Check seen es
  | .close d :: es => seen d ∧ ¬ Need d es ∧ Check seen es

-- Dynamic: addressability table that deletes on close, no look-ahead.
def Runs (live : S) : List Ev → Prop
  | [] => True
  | .enter d :: es => ¬ live d ∧ Runs (add live d) es
  | .useD d :: es => live d ∧ Runs live es
  | .close d :: es => live d ∧ Runs (del live d) es

theorem later {d e es} (h : Need d es) : Need d (e :: es) :=
  h.imp (List.Mem.tail e) (List.Mem.tail e)

theorem preservation {es : List Ev} {seen live : S}
    (ok : Check seen es) (past : ∀ d, live d → seen d)
    (inv : ∀ d, seen d → Need d es → live d) : Runs live es := by
  induction es generalizing seen live with
  | nil => trivial
  | cons e es ih =>
    cases e with
    | enter d =>
      obtain ⟨fresh,rest⟩ := ok
      refine ⟨fun h => fresh (past d h), ih rest ?_ ?_⟩
      · exact fun x h => Or.imp_right (past x) h
      · intro x h n
        exact Or.imp_right (fun hx => inv x hx (later n)) h
    | useD d =>
      obtain ⟨old,rest⟩ := ok
      exact ⟨inv d old (.inl (.head _)), ih rest past
        (fun x h n => inv x h (later n))⟩
    | close d =>
      obtain ⟨old,dead,rest⟩ := ok
      refine ⟨inv d old (.inr (.head _)), ih rest ?_ ?_⟩
      · exact fun x h => past x h.2
      · intro x h n
        exact ⟨fun eq => dead (eq ▸ n), inv x h (later n)⟩

theorem no_dangling {es : List Ev} (ok : Check (fun _ => False) es) :
    Runs (fun _ => False) es :=
  preservation ok (fun _ h => h) (fun _ h _ => h)

-- Removing the close test while retaining allocation dominance fails.
example : ¬ Runs (fun _ => False) [.enter 0, .close 0, .useD 0] := by
  simp [Runs, del]

#print axioms fields
#print axioms no_dangling
end Zil

-- A second machine: ordinary typed slots, real leaf footprints, owner registers.
-- Ops are after choice of an alias valuation, SSA resolution and last-use lowering.
namespace Zil.Seq
abbrev Owner := Nat → Nat → Prop  -- domain, register
abbrev Alloc := Nat → Nat → Prop  -- domain, allocation event
def Alone (o : Owner) : Prop :=
  (∀ d x y, o d x → o d y → x = y) ∧
  (∀ d e x, o d x → o e x → d = e)
def Vacant (o : Owner) (x : Nat) := ∀ d, ¬ o d x
def bind (o : Owner) (d x : Nat) : Owner :=
  fun e y => (e = d ∧ y = x) ∨ (e ≠ d ∧ o e y)
def unbind (o : Owner) (d : Nat) : Owner := fun e y => e ≠ d ∧ o e y
def Open (o : Owner) (d : Nat) := ∃ x, o d x

theorem rebind {o : Owner} {d x} (a : Alone o) (v : Vacant o x) :
    Alone (bind o d x) := by
  constructor
  · intro e i j hi hj
    rcases hi with ⟨e1,i1⟩ | ⟨ne1,i1⟩ <;> rcases hj with ⟨e2,j1⟩ | ⟨ne2,j1⟩
    · exact i1.trans j1.symm
    · exact (ne2 e1).elim
    · exact (ne1 e2).elim
    · exact a.1 _ _ _ i1 j1
  · intro e f y hi hj
    rcases hi with ⟨e1,i1⟩ | ⟨_,i1⟩ <;> rcases hj with ⟨e2,j1⟩ | ⟨_,j1⟩
    · exact e1.trans e2.symm
    · exact (v f (i1 ▸ j1)).elim
    · exact (v e (j1 ▸ i1)).elim
    · exact a.2 _ _ _ i1 j1

theorem moved {o : Owner} {d x y} (a : Alone o) (src : o d x)
    (dst : Vacant o y) : bind o d y d y ∧ Vacant (bind o d y) x := by
  refine ⟨.inl ⟨rfl,rfl⟩, ?_⟩
  intro e h
  rcases h with ⟨_,eq⟩ | ⟨ne,h⟩
  · exact dst d (eq ▸ src)
  · exact ne (a.2 _ _ _ h src)

structure Region where
  d : Nat
  k : Nat
  path : Path
  w : Bool

def Hits (r : Region) (x : Atom) :=
  x.domain = r.d ∧ x.slot = r.k ∧ Under r.path x.leaf

structure Cert where
  view : Desc
  real : Region

def Valid (H : Typing) (c : Cert) :=
  c.view.roots c.real.d c.real.k ∧ c.view.types (H c.real.d c.real.k) ∧
  Under c.view.path c.real.path ∧ c.view.write = c.real.w

def NoClash (a b : Region) :=
  ∀ x, Hits a x → Hits b x → ¬ (a.w = true ∨ b.w = true)

theorem project {H c x} (h : Valid H c) (hit : Hits c.real x) : Covers H c.view x := by
  obtain ⟨hr,ht,⟨p,hp⟩,_⟩ := h
  obtain ⟨hd,hk,q,hq⟩ := hit
  refine ⟨by rw [hd,hk]; exact hr, by rw [hd,hk]; exact ht, p ++ q, ?_⟩
  rw [hq,hp,List.append_assoc]

theorem noClash {H a b} (ha : Valid H a) (hb : Valid H b)
    (ok : Allowed a.view b.view) : NoClash a.real b.real := by
  intro x hx hy w
  exact fields (project ha hx) (project hb hy) ok
    (by rw [ha.2.2.2, hb.2.2.2]; exact w) rfl

-- Whole-slot schema H is fixed per allocation, including zero-size objects.
structure Meta where
  own : Owner
  alloc : Alloc

structure Context where
  meta : Meta
  born : S
  loans : List Cert

structure Machine where
  meta : Meta
  live : S
  held : List Region
  data : Atom → Nat

inductive Op where
  | enter (d x : Nat)
  | move (d x y : Nat)
  | place (d x k : Nat)
  | access (x : Nat) (keep : Bool) (c : Cert)
  | useTop (write : Bool)
  | release
  | close (d x : Nat)

def change (m : Meta) : Op → Meta
  | .enter d x | .move d _ x => {m with own := bind m.own d x}
  | .close d _ => {m with own := unbind m.own d}
  | .place d _ k => {m with alloc := fun e j => (e = d ∧ j = k) ∨ m.alloc e j}
  | _ => m

def after (s : Context) (op : Op) : Context :=
  ⟨change s.meta op, match op with
    | .enter d _ => add s.born d
    | _ => s.born, match op with
    | .access _ true c => c :: s.loans
    | .release => s.loans.tail
    | _ => s.loans⟩

noncomputable def edit (f : Atom → Nat) (r : Region) (w : Bool) (a : Atom) : Nat := by
  classical
  exact if w = true ∧ Hits r a then f a + 1 else f a

noncomputable def exec (m : Machine) (op : Op) : Machine :=
  ⟨change m.meta op, match op with
    | .enter d _ => add m.live d
    | .close d _ => del m.live d
    | _ => m.live, match op with
    | .access _ true c => c.real :: m.held
    | .release => m.held.tail
    | _ => m.held, match op, m.held with
    | .access _ false c, _ => edit m.data c.real c.real.w
    | .useTop w, r :: _ => edit m.data r w
    | _, _ => m.data⟩

def Permit (H : Typing) (s : Context) : Op → Prop
  | .enter d x => ¬ s.born d ∧ Vacant s.meta.own x
  | .move d x y => s.meta.own d x ∧ Vacant s.meta.own y
  | .place d x k => s.meta.own d x ∧ ¬ s.meta.alloc d k
  | .access x _ c => s.meta.own c.real.d x ∧ s.meta.alloc c.real.d c.real.k ∧
      Valid H c ∧ ∀ b ∈ s.loans, Allowed c.view b.view
  | .useTop w => ∃ c cs, s.loans = c :: cs ∧ (w = true → c.view.write = true)
  | .release => s.loans ≠ []
  | .close d x => s.meta.own d x ∧ ∀ c ∈ s.loans, c.real.d ≠ d

-- No view, type-set, history or prefix separation proof in this monitor.
def Ready (m : Machine) : Op → Prop
  | .enter d x => ¬ m.live d ∧ Vacant m.meta.own x
  | .move d x y => m.live d ∧ m.meta.own d x ∧ Vacant m.meta.own y
  | .place d x k => m.live d ∧ m.meta.own d x ∧ ¬ m.meta.alloc d k
  | .access x _ c => m.live c.real.d ∧ m.meta.own c.real.d x ∧
      m.meta.alloc c.real.d c.real.k ∧ ∀ b ∈ m.held, NoClash c.real b
  | .useTop w => ∃ r rs, m.held = r :: rs ∧ m.live r.d ∧ m.meta.alloc r.d r.k ∧
      (w = true → r.w = true) ∧ ∀ b ∈ rs, NoClash r b
  | .release => m.held ≠ []
  | .close d x => m.live d ∧ m.meta.own d x ∧ ∀ r ∈ m.held, r.d ≠ d

structure Rel (H : Typing) (s : Context) (m : Machine) : Prop where
  meta : m.meta = s.meta
  held : m.held = s.loans.map Cert.real
  owned : Alone s.meta.own
  existsD : ∀ d, m.live d ↔ Open s.meta.own d
  past : ∀ d, m.live d → s.born d
  loans : ∀ c ∈ s.loans, Valid H c ∧ m.live c.real.d ∧ s.meta.alloc c.real.d c.real.k
  sep : s.loans.Pairwise (fun a b => Allowed a.view b.view)

theorem guard {H s m op} (i : Rel H s m) (p : Permit H s op) : Ready m op := by
  have live : ∀ {d x}, s.meta.own d x → m.live d :=
    fun {d x} h => (i.existsD d).mpr ⟨x,h⟩
  cases op <;> simp only [Ready,i.meta,i.held] <;> simp only [Permit] at p
  · exact ⟨fun h => p.1 (i.past _ h),p.2⟩
  · exact ⟨live p.1,p⟩
  · exact ⟨live p.1,p⟩
  · refine ⟨live p.1,p.1,p.2.1,?_⟩
    intro r hr
    obtain ⟨b,hb,rfl⟩ := List.mem_map.mp hr
    exact noClash p.2.2.1 (i.loans b hb).1 (p.2.2.2 b hb)
  · obtain ⟨c,cs,h,w⟩ := p
    have sep := i.sep
    rw [h,List.pairwise_cons] at sep
    obtain ⟨v,l,a⟩ := i.loans c (by simp [h])
    refine ⟨c.real,cs.map Cert.real,by simp [h],l,a,?_,?_⟩
    · rw [← v.2.2.2]; exact w
    · intro r hr
      obtain ⟨b,hb,rfl⟩ := List.mem_map.mp hr
      exact noClash v (i.loans b (by simp [h,hb])).1 (sep.1 _ hb)
  · simpa using p
  · refine ⟨live p.1,p.1,?_⟩
    intro r hr
    obtain ⟨c,hc,rfl⟩ := List.mem_map.mp hr
    exact p.2 c hc

theorem maintain {H s m op} (i : Rel H s m) (p : Permit H s op) :
    Rel H (after s op) (exec m op) := by
  have live : ∀ {d x}, s.meta.own d x → m.live d :=
    fun {d x} h => (i.existsD d).mpr ⟨x,h⟩
  have meta : (exec m op).meta = (after s op).meta := by
    change change m.meta op = change s.meta op
    rw [i.meta]
  have held : (exec m op).held = (after s op).loans.map Cert.real := by
    cases op <;> simp [exec, after, i.held, List.map_tail] <;> split <;> simp
  refine ⟨meta,held,?_,?_,?_,?_,?_⟩
  · cases op <;> simp only [Permit] at p
    · exact rebind i.owned p.2
    · exact rebind i.owned p.2
    · exact i.owned
    · exact i.owned
    · exact i.owned
    · exact i.owned
    · exact ⟨fun _ _ _ h k => i.owned.1 _ _ _ h.2 k.2,
             fun _ _ _ h k => i.owned.2 _ _ _ h.2 k.2⟩
  · intro d
    cases op with
    | enter e x =>
      by_cases eq : d = e
      · subst d; exact ⟨fun _ => ⟨x,.inl ⟨rfl,rfl⟩⟩, fun _ => .inl rfl⟩
      · simpa [after,exec,change,bind,Open,add,eq] using i.existsD d
    | move e x y =>
      by_cases eq : d = e
      · subst d; exact ⟨fun _ => ⟨y,.inl ⟨rfl,rfl⟩⟩, fun _ => live p.1⟩
      · simpa [after,exec,change,bind,Open,eq] using i.existsD d
    | close e x =>
      exact ⟨fun h => (i.existsD d |>.mp h.2).elim fun y hy => ⟨y,h.1,hy⟩,
        fun ⟨y,ne,o⟩ => ⟨ne,live o⟩⟩
    | _ => exact i.existsD d
  · intro d h
    cases op with
    | enter _ _ => exact Or.imp_right (i.past d) h
    | close _ _ => exact i.past d h.2
    | _ => exact i.past d h
  · intro c hc
    cases op with
    | enter _ _ =>
      obtain ⟨v,l,a⟩ := i.loans c hc
      exact ⟨v,.inr l,a⟩
    | close _ _ =>
      obtain ⟨v,l,a⟩ := i.loans c hc
      exact ⟨v,⟨p.2 c hc,l⟩,a⟩
    | place _ _ _ =>
      obtain ⟨v,l,a⟩ := i.loans c hc
      exact ⟨v,l,.inr a⟩
    | access x keep r =>
      cases keep with
      | false => exact i.loans c hc
      | true =>
        rcases List.mem_cons.mp hc with h | h
        · subst c; exact ⟨p.2.2.1,live p.1,p.2.1⟩
        · exact i.loans c h
    | release => exact i.loans c (List.mem_of_mem_tail hc)
    | _ => exact i.loans c hc
  · cases op with
    | access x keep r =>
      cases keep with
      | false => exact i.sep
      | true => exact List.pairwise_cons.mpr ⟨p.2.2.2,i.sep⟩
    | release => exact i.sep.tail
    | _ => exact i.sep

def Checked (H : Typing) (s : Context) : List Op → Prop
  | [] => True
  | op :: rest => Permit H s op ∧ Checked H (after s op) rest

structure Config where
  code : List Op
  mach : Machine

inductive Step : Config → Config → Prop
  | run {m op rest} : Ready m op → Step ⟨op :: rest,m⟩ ⟨rest,exec m op⟩

def Typed (H : Typing) (q : Config) := ∃ s, Rel H s q.mach ∧ Checked H s q.code

theorem progress {H q} (h : Typed H q) :
    q.code = [] ∨ ∃ r, Step q r := by
  obtain ⟨code,m⟩ := q
  cases code with
  | nil => exact .inl rfl
  | cons op rest =>
    obtain ⟨s,i,h⟩ := h
    exact .inr ⟨_,.run (guard i h.1)⟩

theorem preservation {H q r} (h : Typed H q) (step : Step q r) : Typed H r := by
  cases step with
  | run =>
    obtain ⟨s,i,h⟩ := h
    exact ⟨_,maintain i h.1,h.2⟩

def blank : Meta := ⟨fun _ _ => False,fun _ _ => False⟩
def start : Context := ⟨blank,fun _ => False,[]⟩
def empty : Machine := ⟨blank,fun _ => False,[],fun _ => 0⟩

inductive Star : Config → Config → Prop
  | refl {q} : Star q q
  | next {q r t} : Star q r → Step r t → Star q t

theorem safety {H code q} (ok : Checked H start code)
    (run : Star ⟨code,empty⟩ q) : Typed H q ∧ (q.code = [] ∨ ∃ r, Step q r) := by
  have init : Rel H start empty := by
    constructor <;> simp [start,empty,blank,Alone,Open]
  have advance {u v} (steps : Star u v) : Typed H u → Typed H v := by
    induction steps with
    | refl => exact id
    | next _ s ih => exact fun t => preservation (ih t) s
  have ht := advance run ⟨start,init,ok⟩
  exact ⟨ht,progress ht⟩

#print axioms moved
#print axioms progress
#print axioms preservation
#print axioms safety
end Zil.Seq

namespace Zil.Seq

-- The static CFG can loop. All outgoing edges must work in every admitted case.
-- An empty successor list denotes a final instruction address.
abbrev Graph := Nat → List (Op × Nat)
abbrev At := Nat → Context → Prop
def Verified (H : Typing) (g : Graph) (atPC : At) :=
  atPC 0 start ∧ ∀ pc s, atPC pc s → ∀ op pc', (op,pc') ∈ g pc →
    Permit H s op ∧ atPC pc' (after s op)
def Good (H : Typing) (a : At) (pc : Nat) (m : Machine) :=
  ∃ s, a pc s ∧ Rel H s m

theorem cfg_start {H g a} (h : Verified H g a) : Good H a 0 empty := by
  refine ⟨start,h.1,?_⟩
  constructor <;> simp [start,empty,blank,Alone,Open]

theorem cfg_step {H g a pc m} (h : Verified H g a) (i : Good H a pc m)
    {op next} (e : (op,next) ∈ g pc) : Ready m op ∧ Good H a next (exec m op) := by
  obtain ⟨s,b,r⟩ := i
  obtain ⟨p,n⟩ := h.2 pc s b op next e
  exact ⟨guard r p,after s op,n,maintain r p⟩

-- A child region may be narrower or read-only. The parent is suspended on it.
def Child (r p : Region) :=
  r.d = p.d ∧ r.k = p.k ∧ Under p.path r.path ∧ (r.w = true → p.w = true)

theorem reborrow {r p b} (h : Child r p) (old : NoClash p b) : NoClash r b := by
  intro x hx hb wr
  obtain ⟨d,k,⟨u,hu⟩,w⟩ := h
  obtain ⟨dx,kx,t,ht⟩ := hx
  exact old x ⟨dx.trans d,kx.trans k,u ++ t, by rw [ht,hu,List.append_assoc]⟩
    hb (wr.imp_left w)

-- One nonempty trace uses a loan after the *owner* has moved, and writes a
-- sibling without any slot-inequality assumption.
def field (f : Nat) (w : Bool) : Cert :=
  ⟨⟨fun _ _ => True,fun _ => True,[f],w⟩,⟨0,0,[f],w⟩⟩
def sample : List Op :=
  [.enter 0 0, .place 0 0 0, .access 0 true (field 0 false),
   .move 0 0 1, .access 1 false (field 1 true), .useTop false,
   .release, .close 0 1]

theorem sample_ok (H : Typing) : Checked H start sample := by
  simp [sample,Checked, Permit, start, blank, after, change, bind, Vacant,
        Valid, field, Allowed, Separate, Under, add]

-- This defines the interface still needed to transport the result from a
-- *source* semantics. It does not assert that any particular lowering meets it.
structure Source (X : Type) where
  init : X
  final : X → Prop
  step : X → X → Prop
  error : X → Prop

def LoweringOK {X} (src : Source X) (g : Graph)
    (rep : X → Nat → Machine → Prop) :=
  rep src.init 0 empty ∧
  ∀ x pc m, rep x pc m →
    (∀ op next, (op,next) ∈ g pc → Ready m op) →
    ¬ src.error x ∧ (src.final x ∨ ∃ y, src.step x y) ∧
    ∀ y, src.step x y → ∃ op next, (op,next) ∈ g pc ∧ rep y next (exec m op)

theorem source_step {X} {src : Source X} {H g a rep x}
    (checks : Verified H g a) (adequate : LoweringOK src g rep)
    (typed : ∃ pc m, rep x pc m ∧ Good H a pc m) :
    ¬ src.error x ∧ (src.final x ∨ ∃ y, src.step x y) ∧
    ∀ y, src.step x y → ∃ pc m, rep y pc m ∧ Good H a pc m := by
  obtain ⟨pc,m,r,i⟩ := typed
  obtain ⟨safe,prog,sim⟩ := adequate.2 x pc m r (fun _ _ e => (cfg_step checks i e).1)
  refine ⟨safe,prog,?_⟩
  intro y step
  obtain ⟨op,n,edge,repr⟩ := sim y step
  exact ⟨n,_,repr,(cfg_step checks i edge).2⟩
#print axioms cfg_step
#print axioms reborrow
#print axioms source_step
end Zil.Seq
