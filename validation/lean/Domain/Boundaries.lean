import Domain.Examples

namespace ZIL.Domain
variable {L : Layout} {c : Ctx} {m : Mem} {k : Bool → Ctx} {x y d a o : Nat} {via : Option Reg}

-- Moving the owner changes authority but leaves every address and graph edge in place.
theorem moveIdentity {n f : Nat} {w : Bool} (old : c.owner d = some o) (free : c.free n)
    (ac : Access L c x d f w (some o)) :
    Access L (c.move d n) x d f w (some n) ∧
    (¬ Access L (c.move d n) x d f w (some o)) ∧
    run m (.move d o n) = m := by
  cases ac with
  | direct _ root _ guard =>
    refine ⟨.direct n root (here _ _ _) guard, ?_, rfl⟩
    intro bad
    cases bad with
    | direct _ _ owner _ =>
      simp [Ctx.move] at owner
      subst n
      exact free d old

theorem noAuthorityFromCopy {f n : Nat} {w : Bool} (missing : c.owner d ≠ some n) :
    ¬ Access L (c.bind y (some (ptr d))) y d f w (some n) := by
  intro bad
  cases bad with
  | direct _ _ owner _ => exact missing owner

-- This covers unreachable cycles too. Reusing an address cannot revive an old edge.
theorem noResidual (i : Inv L c m) (unused : m.heap a = none) :
    (∀ x, m.reg x ≠ some a) ∧ (∀ b v f, m.heap b = some v → v.edge f ≠ some a) := by
  constructor
  · intro z r
    obtain ⟨_, _, _, h, _⟩ := reachable i (.root a r)
    simp [unused] at h
  · intro b v f h e
    obtain ⟨_, hv, _⟩ := (i.edges _ _ _ _ h e).1
    simp [unused] at hv

theorem safeReuse (i : Inv L c m) (ok : Check L c (.place d o x a) k) :
    let b := m.choose a
    At (run m (.place d o x a)).heap b d ∧
      (∀ r, m.reg r ≠ some b) ∧ (∀ z v f, m.heap z = some v → v.edge f ≠ some b) := by
  have valid := preservation i ok
  cases ok with
  | place _ _ _ _ _ _ =>
    obtain ⟨j, hj, slot⟩ := valid.roots x (ptr d) (here _ _ _)
    simp [run, Mem.alloc] at hj
    subst j
    exact ⟨slot, noResidual i (i.unused a)⟩

def Dead (c : Ctx) (d : Id) := d < c.next ∧ ¬ c.live d

theorem afterExit {p : Option Id} (i : Inv L c m) (ok : Check L c (.exit d o p) k) :
    Dead (k (taken m (.exit d o p))) d := by
  cases ok with
  | exit _ o _ cap _ _ => exact ⟨i.fresh d ⟨o, cap⟩, by simp [exit_live]⟩

theorem staysDead {op : Op} (dead : Dead c d) (ok : Check L c op k) (hit : Bool) :
    Dead (k hit) d := by
  obtain ⟨lt, closed⟩ := dead
  cases ok with
  | enter =>
    exact ⟨Nat.lt_succ_of_lt lt, by simpa [Ctx.live, Ctx.openAt, Nat.ne_of_lt lt] using closed⟩
  | move j o _ src _ =>
    have ne : d ≠ j := by rintro rfl; exact closed ⟨o, src⟩
    exact ⟨lt, by simpa [Ctx.live, Ctx.move, ne] using closed⟩
  | exit => exact ⟨lt, by simp [exit_live, closed]⟩
  | place | copy | borrow | forget | store | follow => exact ⟨lt, closed⟩

theorem noDoubleRelease (dead : Dead c d) (p : Option Id) : ¬ Check L c (.exit d o p) k := by
  intro ok
  cases ok with
  | exit _ o _ cap _ _ => exact dead.2 ⟨o, cap⟩

theorem noOlderToYounger {f j : Nat} (root : c.env x = some (ptr d))
    (target : c.env y = some (ptr j)) (lt : d < j) : ¬ Check L c (.store via x f (some y)) k := by
  intro ok
  cases ok with
  | store _ _ _ _ ac src life =>
    have h := src y rfl
    rw [target] at h
    cases ac with
    | direct _ r _ _ =>
      rw [root] at r
      simp [ptr] at h r
      exact Nat.not_le_of_lt lt (by rw [h, r]; exact life (by simp))
    | borrowed _ r _ _ =>
      rw [root] at r
      simp [ptr] at r

theorem noSkipParent {p : Id} (wrong : L.parent d ≠ some p) :
    ¬ Check L c (.exit d o (some p)) k := by
  intro ok
  cases ok with
  | exit _ _ _ _ _ safe => exact wrong safe.1

theorem noWriteThroughCopy {f : Field} (root : c.env x = some (ptr d))
    (shared : c.env y = some ⟨d, some ⟨some f, false⟩⟩) :
    ¬ Access L c x d f true via := by
  intro ac
  cases ac with
  | direct _ _ _ guard =>
    have clash := guard y _ shared _ _ rfl rfl rfl f (.inr rfl) (.inr rfl)
    exact Bool.noConfusion clash.1
  | borrowed _ h _ _ => rw [root] at h; simp [ptr] at h

-- Dropping the last-use check really would break safety: first dangling, then wrong arena.
open Examples in
theorem staleIfUnchecked :
    let c := (start.openAt 0).bind 0 (some (ptr 0))
    let dead := after [.enter 0 0, .place 0 0 0 7, .exit 0 0 none]
    let reused := run (run dead (.enter 1 1)) (.place 1 1 1 7)
    (∀ post, ¬ Check graph c (.exit 0 0 none) post) ∧
      ¬ Ready dead (.follow (some 0) 0 0 2) ∧ reused.reg 0 = some 7 ∧ At reused.heap 7 1 := by
  dsimp only
  refine ⟨?_, ?_, rfl, ⟨⟨1, fun _ => none⟩, rfl, rfl⟩⟩
  · intro post ok
    cases ok with
    | exit _ _ _ _ _ safe => exact safe 0 (ptr 0) rfl rfl
  · rintro ⟨a, v, r, h⟩
    change some 7 = some a at r
    cases r
    change none = some v at h
    contradiction

-- A lane committed into its parent is still reclaimed by a later outer rollback.
theorem nestedRollback {v : Cell} {p : Id} (h : m.heap a = some v) :
    ((m.exit v.arena (some p)).exit p none).heap a = none :=
  reclaimed (published h p)

end ZIL.Domain
