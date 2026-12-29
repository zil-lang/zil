import Domain.Safety

-- Mirrors the successful bump branch of __zil_compact_arena_alloc and the u16/u32 narrowing.
-- No assumption that the rounding addition did not wrap. OS reservation and the validity
-- of the common base are separate obligations. Alignment is stated as a cleared bit mask.
namespace ZIL.Domain.Compact
abbrev Word := BitVec 64

structure Request where
  cur : Word
  cap : Word
  size : Word
  align : Word

def mask (r : Request) : Word := (if r.align ≤ 1 then 1 else r.align) - 1
def offset (r : Request) : Word := (r.cur + mask r) &&& ~~~(mask r)
def extent (r : Request) : Word := if r.size = 0 then 1 else r.size

def Hit (r : Request) : Prop :=
  0 < offset r ∧ r.cur ≤ offset r ∧ offset r < r.cap ∧ extent r ≤ r.cap - offset r

structure Fits (r : Request) (width : Nat) : Prop where
  nonzero : 0 < (offset r).toNat
  aligned : offset r &&& mask r = 0
  fresh : r.cur.toNat ≤ (offset r).toNat
  inside : (offset r).toNat + max r.size.toNat 1 ≤ r.cap.toNat
  cursor : (offset r + extent r).toNat = (offset r).toNat + max r.size.toNat 1
  lossless : ((offset r).setWidth width).setWidth 64 = offset r

theorem extentNat (r : Request) : (extent r).toNat = max r.size.toNat 1 := by
  by_cases e : r.size = 0
  · simp [extent, e]
  · have ne : r.size.toNat ≠ 0 := fun h => e (BitVec.toNat_eq.mpr h)
    rw [extent, ite_eq_right e, Nat.max_eq_left (Nat.pos_of_ne_zero ne)]

theorem compactSafety {r : Request} {width : Nat} (ok : Hit r)
    (capacity : r.cap.toNat ≤ 2^width) : Fits r width := by
  obtain ⟨pos, fresh, lt, fit⟩ := ok
  have sub := BitVec.toNat_sub_of_le (BitVec.le_def.mpr (Nat.le_of_lt (BitVec.lt_def.mp lt)))
  rw [BitVec.le_def, sub, extentNat] at fit
  have bound := BitVec.lt_def.mp lt
  have inside : (offset r).toNat + max r.size.toNat 1 ≤ r.cap.toNat := by omega
  refine ⟨BitVec.lt_def.mp pos, ?_, BitVec.le_def.mp fresh, inside, ?_, ?_⟩
  · rw [offset, BitVec.and_assoc, BitVec.not_and_self]
    exact BitVec.and_zero
  · rw [BitVec.toNat_add, extentNat, Nat.mod_eq_of_lt (Nat.lt_of_le_of_lt inside r.cap.isLt)]
  · apply BitVec.toNat_eq.mpr
    rw [BitVec.toNat_setWidth, BitVec.toNat_setWidth, Nat.mod_eq_of_lt (Nat.lt_of_lt_of_le bound capacity),
        Nat.mod_eq_of_lt (offset r).isLt]

theorem disjoint {first second : Request} {width : Nat}
    (a : Fits first width) (b : Fits second width)
    (next : second.cur = offset first + extent first) :
    (offset first).toNat + max first.size.toNat 1 ≤ (offset second).toNat := by
  rw [← a.cursor, ← next]
  exact b.fresh

-- A refinement obligation binds actual allocation requests to abstract addresses.
-- Given that binding, an arbitrary reachable field byte is within the target window.
theorem reachableByte {L : Layout} {c : Ctx} {m : Mem} {x a : Nat}
    (i : Inv L c m) (path : Reach m x a) (req : Addr → Request) (width : Id → Nat)
    (realized : ∀ k v, m.heap k = some v →
      Hit (req k) ∧ (req k).cap.toNat ≤ 2 ^ width v.arena)
    (byte : Nat) (inObject : byte < (req a).size.toNat) :
    (offset (req a)).toNat + byte < (req a).cap.toNat := by
  obtain ⟨_, v, _, hv, _⟩ := reachable i path
  obtain ⟨hit, cap⟩ := realized _ _ hv
  have range := (compactSafety hit cap).inside
  omega

end ZIL.Domain.Compact
