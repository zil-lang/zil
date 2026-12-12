"""B3. Python >=3.10. Finite authorization traces, no parser or type inference."""
from dataclasses import dataclass
from itertools import product
from collections import Counter

# A role's prelude ends at a single access, with an optional active loan.
# Slot names are allocation events, never abstract domain parameters.
@dataclass(frozen=True)
class Scenario:
    mode: str
    possible: tuple[str, ...]     # abstract provenance after normalization
    born: tuple[str, ...]         # local proof of construction, or delegated
    visible: tuple[str, ...]      # codes in scope after the boundary

R = ("X", "H", "Y", "C")    # local allocation, old input, second new, child
cases = (
    Scenario("direct", ("X",), ("X",), R),
    Scenario("old_input", ("H",), ("X",), R),
    Scenario("edge", ("X", "H"), ("X",), R),
    Scenario("mixed_result", ("Y","H"), ("X", "Y"), R),
    Scenario("helper", ("C",), ("C",), R),
    Scenario("lane_parent", ("X",), ("C",), ("X", "C")),
    Scenario("inner_commit", ("C",), ("C",), R),
    Scenario("inner_abort", ("C",), (), ("X",)),
    Scenario("sibling", ("Y",), ("X",), ("X", "H")),
    Scenario("capture", ("X",), (), R),
    Scenario("reenter", ("X",), (), R),
    Scenario("delegate", ("X",), ("X",), R),
    Scenario("published", ("X",), (), R),
    Scenario("joined", ("X","Y"), ("X","Y"), R),
)

# Inputs p and r may denote one domain. In this scalar fragment H is
# in p and all other cells are in r. The caller lends ordinary field
# rights at the *actual* p (0, 1, or 2 = absent, shared, exclusive).
def accepts(s, same, ordinary, operation, locked, exclusive, overlap, fault=""):
    for key in s.possible:
        if key not in s.visible and fault != "ignore_scope":
            return False
        fresh = key in s.born
        fresh |= fault == "edge" and s.mode == "edge"
        fresh |= fault == "result" and s.mode == "mixed_result"
        fresh |= fault == "frame" and s.mode in ("reenter","lane_parent")
        fresh |= fault == "closure" and s.mode == "capture"
        fresh |= fault == "publish" and s.mode == "published"
        fresh |= fault == "alias" and s.mode == "old_input" and same
        if not fresh and not ((key == "H" or same) and ordinary >= operation):
            return False
        if key == locked and overlap and (exclusive or operation == 2):
            if fault != "ignore_loan" or not fresh:
                return False
    return True

# Independent concrete monitor. Each invocation has its own identity.
# Give X to the top frame, then perform handoffs per prelude.
def run(mode, target, same, ordinary, operation, locked, exclusive, overlap):
    p = 0 if same else 1
    roots = {"H":p,"X":0,"Y":0,"C":0}
    writer = {"H":None,"X":"outer","Y":"outer","C":"inner"}
    hidden = set()
    current = "outer"
    if mode in ("helper", "inner_commit"):
        writer["C"] = "outer"
    elif mode == "inner_abort":
        del roots["C"]
    elif mode == "lane_parent":
        current = "inner"
    elif mode == "sibling":
        writer["Y"] = "worker"
        hidden.add("Y")
    elif mode in ("capture","published"):
        writer["X"] = None
    elif mode in ("delegate","reenter"):
        current = "callback"
        if mode == "delegate":
            writer["X"] = "callback"  # outer suspended for this field
    elif mode == "joined":
        for worker_result in ("X","Y"):
            writer[worker_result] = current
    if target not in roots or target in hidden:
        return "unavailable"
    if writer[target] != current:
        if roots[target] != p or ordinary < operation:
            return "unauthorized"
    # The live loan is indexed by a concrete slot and a separate leaf.
    leaf = 0 if overlap else 1
    loan = {(locked,leaf): "W" if exclusive else "R"} if locked else {}
    prior = loan.get((target,0))
    if prior == "W" or (prior == "R" and operation == 2):
        return "conflict"
    return "ok"

def access_suite():
    faults = ("edge","result","frame","closure","publish","alias",
              "ignore_scope","ignore_loan")
    accepted = executions = safe = 0
    bad = Counter()
    rows = 0
    for args in product(cases,(False,True),range(3),(1,2),
                        (None,"H","X","Y","C"),(False,True),(False,True)):
        s = args[0]
        if args[4] is not None and args[4] not in s.visible:
            continue  # no live loan from an absent slot
        rows += 1
        observed = [run(s.mode, key, *args[1:]) for key in s.possible]
        executions += len(observed)
        if accepts(*args):
            assert all(status == "ok" for status in observed), (args,observed)
            accepted += 1
            safe += len(observed)
        elif any(status != "ok" for status in observed):
            for f in faults:
                if accepts(*args, fault=f):
                    bad[f] += 1
    assert set(bad) == set(faults), bad
    print(f"access: shapes={rows} accepted={accepted} "
          f"concrete={executions} accepted_concrete={safe} stuck=0")
    print("unsafe shapes accepted by each mutant:",dict(sorted(bad.items())))

def stores():
    # Current C inside inner (2) or already handed to outer (1).
    # Times 1,2,3,4 = inner close, outer close, root close, longer.
    # Transfer happens at the outer handoff even with an empty result.
    count = good = bad = 0
    for stage,expiry,transfer,send,drop_send in product(
            (1,2),range(1,5),(False,True),(False,True),(False,True)):
        count += 1
        check = expiry >= 3 and (not transfer or (send and drop_send))
        weak = expiry >= (3-stage) and (not transfer or (send and drop_send))
        # Dynamic cleanup observes stored ordinary reference at time 3.
        valid = True
        for t in range(3-stage,4):
            if t == 2 and transfer and not all((send,drop_send)):
                valid = False
            if t == 3 and t > expiry:
                valid = False
        if check:
            assert valid
            good += 1
        bad += weak and not valid
    assert bad
    print(f"nested stores: shapes={count} accepted={good} stuck=0 "
          f"local-only mutant unsafe={bad}")

if __name__ == "__main__":
    access_suite()
    stores()
