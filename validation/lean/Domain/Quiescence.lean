import Domain.Parallel

-- ZIL-0.10 async §§4–6. A ticket identifies a task within one lexical scope.
-- A task can have one outstanding access. Independent registrations use separate tickets.
namespace ZIL.Domain.Async
open Extension Parallel

inductive Reason where
  | tail | escape | failure | cancel | panic
  deriving DecidableEq

inductive Phase where
  | running | parked | sealed | done
  deriving DecidableEq

structure Job where
  phase : Phase := .running
  pending : Option Touch := none
  handle : Bool := true

structure Book where
  jobs : Nat → Option Job := fun _ => none
  closing : Option Reason := none

inductive Signal where
  | spawn (id : Nat)
  | park (id : Nat)
  | wake (id : Nat)
  | discard (id : Nat)
  | issue (e : Touch)
  | complete (e : Touch)
  | seal (id : Nat)
  | finish (id : Nat)
  | leave (why : Reason)
  | cancel
  | panic

def Book.atJob (b : Book) (j : Nat) (p : Job → Prop) :=
  ∃ w, b.jobs j = some w ∧ p w

def Book.waiting (b : Book) := ∃ j, b.atJob j (fun w => w.phase ≠ .done)

-- Cancellation can overtake a pending return only while waiting. Panic takes priority.
def Accept (b : Book) : Signal → Prop
  | .spawn j => b.closing = none ∧ b.jobs j = none
  | .park j => b.atJob j (fun w => w.phase = .running)
  | .wake j => b.atJob j (fun w => w.phase = .parked)
  | .discard j => b.atJob j (fun w => w.handle = true)
  | .issue e => b.atJob e.task (fun w => w.phase = .running ∧ w.pending = none) ∧
      (b.closing = none ∨ b.closing = some .tail ∨ b.closing = some .escape)
  | .complete e => b.atJob e.task (fun w => w.pending = some e)
  | .seal j => b.atJob j (fun w => w.phase = .running ∨ w.phase = .parked)
  | .finish j => b.atJob j (fun w => w.phase = .sealed ∧ w.pending = none)
  | .leave _ => b.closing = none
  | .cancel | .panic => b.closing ≠ none ∧ b.waiting

def Book.edit (b : Book) (j : Nat) (f : Job → Job) :=
  {b with jobs := put b.jobs j ((b.jobs j).map f)}

def tick (b : Book) : Signal → Book
  | .spawn j => {b with jobs := put b.jobs j (some {})}
  | .park j => b.edit j fun w => {w with phase := .parked}
  | .wake j => b.edit j fun w => {w with phase := .running}
  | .discard j => b.edit j fun w => {w with handle := false}
  | .issue e => b.edit e.task fun w => {w with pending := some e}
  | .complete e => b.edit e.task fun w => {w with pending := none}
  | .seal j => b.edit j fun w => {w with phase := .sealed}
  | .finish j => b.edit j fun w => {w with phase := .done}
  | .leave r => {b with closing := some r}
  | .cancel => if b.closing = some .panic then b else {b with closing := some .cancel}
  | .panic => {b with closing := some .panic}

-- The join test observes completion receipts only. It does not inspect buffers or handles.
def Joined (b : Book) (r : Reason) := b.closing = some r ∧ ∀ j w, b.jobs j = some w → w.phase = .done

def Quiet (b : Book) := (∀ j w, b.jobs j = some w → w.pending = none) ∧
  (∀ e, ¬ Accept b (.issue e)) ∧ (∀ e, ¬ Accept b (.complete e)) ∧
  (∀ j, ¬ Accept b (.wake j)) ∧ (∀ j, ¬ Accept b (.spawn j))

variable {L : Layout} {c : Ctx} {o : Dispatch} {b : Book} {z : Signal} {r : Reason}

def Consistent (L : Layout) (c : Ctx) (o : Dispatch) (b : Book) :=
  ∀ j w, b.jobs j = some w → (w.phase = .done → w.pending = none) ∧
    (∀ e, w.pending = some e → e.task = j ∧ Allowed L c o e)

def Checked (L : Layout) (c : Ctx) (o : Dispatch) : Signal → Prop
  | .issue e => Allowed L c o e
  | _ => True

private theorem edit {j : Nat} {f : Job → Job} (inv : Consistent L c o b)
    (change : ∀ w, b.jobs j = some w → ((f w).phase = .done → (f w).pending = none) ∧
      (∀ e, (f w).pending = some e → e.task = j ∧ Allowed L c o e)) :
    Consistent L c o (b.edit j f) := by
  intro k w h
  by_cases e : k = j
  · subst k
    obtain ⟨v, hv, rfl⟩ := Option.map_eq_some.mp (show (b.jobs j).map f = some w by
      simpa only [Book.edit, here] using h)
    exact change v hv
  · exact inv k w (by simpa only [Book.edit, away e] using h)

theorem tickConsistent (inv : Consistent L c o b) (ok : Accept b z) (chk : Checked L c o z) :
    Consistent L c o (tick b z) := by
  cases z with
  | spawn j =>
    intro k w h
    by_cases eq : k = j
    · subst k; simp [tick] at h; subst w; simp
    · exact inv k w (by simpa [tick, eq] using h)
  | park | wake | «seal» =>
    apply edit inv
    intro w hw
    exact ⟨by simp, (inv _ w hw).2⟩
  | discard => exact edit inv (fun w hw => inv _ w hw)
  | issue e =>
    apply edit inv
    intro w hw
    obtain ⟨⟨u, hu, status, _⟩, _⟩ := ok
    rw [hw] at hu; cases hu
    exact ⟨by simp [status], by rintro _ h; cases h; exact ⟨rfl, chk⟩⟩
  | complete => exact edit inv (by simp)
  | finish j =>
    apply edit inv
    intro w hw
    obtain ⟨u, hu, _, noneLeft⟩ := ok
    rw [hw] at hu; cases hu
    exact ⟨fun _ => noneLeft, (inv _ w hw).2⟩
  | leave | panic => exact inv
  | cancel => rw [tick]; split <;> exact inv

theorem quiescent (i : Consistent L c o b) (j : Joined b r) : Quiet b := by
  have drained := fun k w hw => (i k w hw).1 (j.2 k w hw)
  refine ⟨drained, ?_, ?_, ?_, ?_⟩
  · rintro e ⟨⟨w, hw, running, _⟩, _⟩
    exact Phase.noConfusion (running.symm.trans (j.2 _ _ hw))
  · rintro e ⟨w, hw, access⟩
    exact Option.noConfusion ((drained _ _ hw).symm.trans access)
  · rintro k ⟨w, hw, parked⟩
    exact Phase.noConfusion (parked.symm.trans (j.2 _ _ hw))
  · rintro k ⟨openNow, _⟩
    exact Option.noConfusion (openNow.symm.trans j.1)

-- The external operation can still commit after cancellation or loss of the handle.
variable {H : Host} {s u : State H} {t : Static H} {m : Mem}

def commit (s : State H) : Signal → State H
  | .complete e => act s e
  | _ => s

-- Only issue is checked statically. The scheduler is free to reorder completions.
inductive Schedule (L : Layout) (c : Ctx) (o : Dispatch) (s : State H) : Book → State H → Prop
  | start : Schedule L c o s {} s
  | step {b u z} (pre : Schedule L c o s b u) (ok : Accept b z) (chk : Checked L c o z) :
      Schedule L c o s (tick b z) (commit u z)

theorem correspondence (run : Schedule L c o s b u) :
    Consistent L c o b ∧ Interleave L c o s u := by
  induction run with
  | start => exact ⟨by simp [Consistent], .start⟩
  | @step b u z _ ok chk ih =>
    refine ⟨tickConsistent ih.1 ok chk, ?_⟩
    cases z with
    | complete e =>
      obtain ⟨w, hw, pending⟩ := ok
      exact .step ih.2 ((ih.1 _ w hw).2 e pending).2
    | _ => exact ih.2

theorem suspensionSafety (i : Match L t s m) (host : BaseSound H)
    (run : Schedule L t.ctx o s b u) :
    SafeState u (observe t.ctx) ∧ u.graph.reg = s.graph.reg ∧
    (∀ j w e, b.jobs j = some w → w.pending = some e →
       e.task = j ∧ ReadyAt u (observe t.ctx) e) ∧
    (∀ why, Joined b why → Quiet b) ∧ ∃ n, Match L t u n := by
  obtain ⟨tickets, trace⟩ := correspondence run
  obtain ⟨same, n, next⟩ := stable i trace
  refine ⟨next.safe host, same, ?_, fun _ => quiescent tickets, n, next⟩
  intro j w e hw he
  obtain ⟨key, allowed⟩ := (tickets _ _ hw).2 e he
  exact ⟨key, workerReady next allowed⟩

theorem pendingNoRace {b' : Book} {v : State H} {x y : Touch} {a : Addr}
    (i : Match L t s m) (en : o.enabled s.graph)
    (p : Schedule L t.ctx o s b u) (q : Schedule L t.ctx o s b' v)
    (one : Accept b (.complete x)) (two : Accept b' (.complete y)) (ne : x.task ≠ y.task)
    (same : x.f = y.f) (rx : u.graph.reg x.x = some a) (ry : v.graph.reg y.x = some a) :
    x.write = false ∧ y.write = false := by
  obtain ⟨_, hx, ex⟩ := one
  obtain ⟨_, hy, ey⟩ := two
  obtain ⟨px, ux⟩ := correspondence p
  obtain ⟨py, uy⟩ := correspondence q
  exact noRace i en ux uy ((px _ _ hx).2 _ ex).2 ((py _ _ hy).2 _ ey).2 ne same rx ry

-- Once a non-returning exit wins, a late completion cannot publish the pending result.
theorem noReturn {b : Book} {z : Signal} (ok : Accept b z)
    (nonTail : b.closing ≠ none ∧ b.closing ≠ some .tail) :
    (tick b z).closing ≠ none ∧ (tick b z).closing ≠ some .tail := by
  cases z with
  | leave => exact (nonTail.1 ok).elim
  | cancel => rw [tick]; split; exact nonTail; simp
  | panic => simp [tick]
  | _ => exact nonTail

-- A late handle release is administrative. There is no transition back to a live task.
theorem terminal {b : Book} {z : Signal} {r : Reason} (joined : Joined b r) (q : Quiet b)
    (ok : Accept b z) : Joined (tick b z) r ∧ ∀ {H : Extension.Host} (s : Extension.State H), commit s z = s := by
  have closed := fun j w h => joined.2 j w h
  cases z with
  | spawn j => exact (q.2.2.2.2 j ok).elim
  | wake j => exact (q.2.2.2.1 j ok).elim
  | complete e => exact (q.2.2.1 e ok).elim
  | issue e => exact (q.2.1 e ok).elim
  | leave => exact Option.noConfusion (joined.1.symm.trans ok)
  | cancel | panic =>
    obtain ⟨_, j, w, h, active⟩ := ok
    exact (active (closed j w h)).elim
  | park | «seal» | finish =>
    obtain ⟨w, hw, allowed⟩ := ok
    simp [closed _ w hw] at allowed
  | discard j =>
    refine ⟨⟨joined.1, ?_⟩, fun _ => rfl⟩
    intro k w hw
    by_cases e : k = j
    · subst k
      simp only [tick, Book.edit, here] at hw
      obtain ⟨w, h, rfl⟩ := Option.map_eq_some.mp hw
      exact closed _ w h
    · exact closed k w (by simpa [tick, Book.edit, e] using hw)

end ZIL.Domain.Async
