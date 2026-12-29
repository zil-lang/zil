import Domain.Checker
import Domain.Client

namespace ZIL.Domain.Decision
open Backend

def graphSchema : Schema := ⟨0, fun i _ => i, fun _ => none, id⟩
def laneSchema : Schema := ⟨2, Examples.lanes.dst, Examples.lanes.parent, Examples.lanes.bank⟩

-- The alias is moved from a disjoint field to the very field held by a live reader.
def conflict := Examples.ring.set 9 (.store (some 9) 2 0 (some 1))
def staleOwner := Examples.ring.set 7 (.borrow 0 3 0 Examples.readFirst)
def skipParent := Examples.nested.set 7 (.exit 2 2 (some 0))

-- Only the non-null branch would retain register 1. The empty initial cell takes
-- the null branch at runtime, so checking just the executed path would miss this.
def mayEscape : List Op :=
  [.enter 0 0, .place 0 0 0 7, .follow (some 0) 0 0 1, .forget 0, .exit 0 0 none]

theorem graphBuild : build graphSchema Examples.ring = some (Examples.ring.map lower) := by
  decide +kernel

theorem laneBuild : build laneSchema Examples.nested = some (Examples.nested.map lower) := by
  decide +kernel

theorem rejected :
    build graphSchema conflict = none ∧ build graphSchema staleOwner = none ∧
    build laneSchema skipParent = none ∧ build graphSchema mayEscape = none ∧
    build graphSchema [.enter 0 0, .place 0 0 0 7, .exit 0 0 none] = none := by
  decide +kernel

open Extension in
theorem ringCompiledSafe {past pc s}
    (execution : Runs (machine Client.localHost (Examples.ring.map lower)) past pc s) :
    Extension.Safe (machine Client.localHost (Examples.ring.map lower)) pc s
      (audit (liftCode Client.localHost Examples.ring) past) :=
  compilerSafety Client.localSound graphBuild execution

end ZIL.Domain.Decision
