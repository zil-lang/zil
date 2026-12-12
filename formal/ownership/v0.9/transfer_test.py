"""Exhaust all transfer shapes × cleanup traces. Python 3.10+, standard library.

Bits encode independent evidence for Send (1) and Sync (2). A static checker
produces missing-rule sets. A separate interpreter uses hostile realizations
of missing traits, ownership events and a cleanup monitor. No ZIL parser.
"""
from itertools import product
from typing import NamedTuple


class Edge(NamedTuple):
    site: str
    mode: str
    value: int
    dest: int = 0


class Exit(NamedTuple):
    cause: str
    stack: str
    raise_at: int
    request_at: int


def edges():
    for s, m, t in product(("capture", "arg", "ok", "err", "resume", "cancel-frame",
                            "writeback"), ("own", "mut", "ref"), range(4)):
        yield Edge(s, m, t)
    for s, modes in (("field", ("ref", "mut")), ("whole", ("ref", "own"))):
        for m, t in product(modes, range(4)):
            yield Edge(s, m, t)
    # swap-L and swap-R are the two checks of a swap, projected separately.
    for s, t, d in product(("place", "write", "replace", "swap-L", "swap-R",
                             "copy", "lane", "publish", "nested", "revoke"),
                            range(4), range(4)):
        yield Edge(s, "store", t, d)
    # Expose just the disposal obligation, independent of any returned handle.
    for s, t in product(("drop-token", "return-token"), range(4)):
        yield Edge(s, "dispose", t)
    for stable, valid in product(range(2), repeat=2):
        yield Edge("pause", "hold", stable, valid)


def exits():
    # Each stack is the actual list after already-transferred values are removed.
    for why in ("normal", "error", "unwind", "cancel"):
        stacks = ("DD",) if why == "normal" else ("DD", "AD", "DA", "AA")
        for order, exc, cancel in product(stacks, (0, 1, 2), (0, 1, 2)):
            yield Exit(why, order, exc, cancel)


def check(e):
    """Independent static obligations. Removing ONE name disables one check."""
    missing = set()
    if e.mode == "store":
        for bit, trait in [(1, "Send"), (2, "Sync")]:
            if e.dest & bit and not e.value & bit:
                missing.add(e.site + "-" + trait)
        if e.site in {"publish", "nested"} and not e.value & 1:
            missing.add(e.site + "-transfer")
    elif e.mode == "hold":
        if not e.value:
            missing.add("pin")
        if not e.dest:
            missing.add("retain")
    else:
        required = 2 if e.mode == "ref" else 1
        if not e.value & required:
            missing.add(e.site + "-" + e.mode)
    return missing


def interpret(e):
    """Execute a boundary. Return a detected bad event, or None.

    The hostile payload contains a thread-affine resource when bit 1 is absent
    and an unsynchronised shared counter when bit 2 is absent. Markers describe
    semantic test doubles, not all possible implementations of a negative trait.
    """
    owner = "parent"
    only_here = e.value in (0, 2)
    unsynced = e.value in (0, 1)

    def use(thread, shared=False):
        if shared:
            # Two aliases both perform load, add and store without synchronization.
            if unsynced:
                return "parallel-counter-writes"
        elif only_here and thread != owner:
            return "foreign-dispose-or-exclusive-use"
        return None

    if e.site == "pause":
        addr = 100
        saved = addr
        if not e.value:
            addr += 1
        if saved != addr:
            return "stale-address"
        if not e.dest:
            return "revoked-loan"
        return None
    if e.mode != "store":
        if e.site in {"ok", "err", "writeback", "drop-token", "return-token"}:
            owner = "worker"
        other = "worker" if owner == "parent" else "parent"
        return use(other, e.mode == "ref")

    if e.site in {"publish", "nested", "revoke"}:
        owner = "worker"
    if e.site == "revoke":
        # No publication, so there is no later parent access to exploit.
        return use("worker")
    if e.site in {"publish", "nested"}:
        bad = use("parent")
        if bad:
            return bad
    # Continue with all operations the receiving domain advertises.
    if e.dest in (2, 3):
        bad = use("reader", shared=True)
        if bad:
            return bad
    if e.dest in (1, 3):
        return use("third")
    return None


RUNTIME = ("early-return", "off-point", "skip-point", "mask", "raise-D", "raise-A")


def execute(x, fault=None):
    """Legacy traces use probes in A only. New probes cover all four phases."""
    trace = ["child-running"]
    if x.cause == "cancel":
        trace.append("request")
        if fault == "off-point":
            trace.append("cancel")
        trace.append("point")
        if fault not in ("skip-point", "off-point"):
            trace.append("cancel")
    if fault == "early-return":
        trace.append("release")
    trace.append("joined")
    if fault != "early-return":
        trace.append("release")
    for n, action in enumerate(x.stack, 1):
        trace.append("enter-" + action)
        if x.request_at == n:
            trace.append("request")
            if action == "A":
                trace.append("point")
                if fault == "mask":
                    trace.append("cancel")
                    break
        if x.raise_at == n:
            trace.append("raise")
            if fault == "raise-" + action:
                trace.append("propagate")
                break
            trace.append("abort")
            return trace
        trace.append("finish")
    trace.append("done")
    return trace


def monitor(x, trace):
    """Reference protocol over observed events. Does not call execute/check."""
    joined = released = cancelled = False
    active = None
    completed = 0
    for i, event in enumerate(trace):
        if event == "release":
            if not joined:
                return "child-live"
            released = True
        elif event == "joined":
            joined = True
        elif event == "cancel":
            if active == "A":
                return "interrupted-abandon"
            if trace[i - 1] != "point":
                return "outside-point"
            cancelled = True
        elif event.startswith("enter-"):
            if x.cause == "cancel" and not cancelled:
                return "missing-cancel-entry"
            if active or not released or completed >= len(x.stack):
                return "bad-entry"
            active = event[-1]
            if active != x.stack[completed]:
                return "wrong-order"
        elif event == "raise":
            if not active or trace[i + 1:] != ["abort"]:
                return "unwind-escaped-" + str(active)
            return "abort"
        elif event == "finish":
            if not active:
                return "double-cleanup"
            completed += 1
            active = None
        elif event == "done":
            if active or completed != len(x.stack) or i + 1 != len(trace):
                return "unpaid"
            return "done"
        elif event not in ("point", "request", "child-running"):
            return "bad-event"
    return "missing-end"


def main():
    cases, ends = list(edges()), list(exits())
    profiles = [(e, check(e), interpret(e)) for e in cases]
    static_faults = sorted(set().union(*(m for _, m, _ in profiles)))
    stats = {}
    for fault in [None] + static_faults + list(RUNTIME):
        # A single composite program executes one edge and then one cleanup.
        # Cache the independent suffix to avoid regenerating identical traces.
        suffixes = [(x, monitor(x, execute(x, fault))) for x in ends]
        accepted = done = abort = bad = 0
        witness = None
        for e, misses, first in profiles:
            if misses and misses != {fault}:
                continue
            for x, last in suffixes:
                accepted += 1
                outcome = first or last
                if outcome == "done":
                    done += 1
                elif outcome == "abort":
                    abort += 1
                else:
                    bad += 1
                    if not witness:
                        witness = (e, x, outcome)
        stats[fault] = bad
        print(f"{fault or 'base'} accepted={accepted} done={done} abort={abort}"
              f" bad={bad} first={witness}")
    print(f"edges={len(cases)} exits={len(ends)} product={len(cases)*len(ends)}"
          f" mutants={len(stats)-1} survived={[k for k,v in stats.items() if k and not v]}")
    assert stats[None] == 0
    assert {k for k, v in stats.items() if k and not v} == {
        "revoke-Send", "revoke-Sync", "publish-Send", "nested-Send"}


def probe_survivors():
    # Exhaust the same 16 (type,destination) combinations per segment kind.
    for site in ("publish","nested"):
        sample = [e for e in edges() if e.site == site]
        a,b = site+"-Send",site+"-transfer"
        assert all(b in check(e) for e in sample if a in check(e))
        both = [e for e in sample if check(e) == {a,b}]
        assert both and all(interpret(e) == "foreign-dispose-or-exclusive-use" for e in both)
        print(site,"only after both guards removed:",len(both))
    for trait in ("Send","Sync"):
        admitted = [e for e in edges() if check(e) == {"revoke-"+trait}]
        assert admitted and all(interpret(e) is None for e in admitted)
        # Changing an *input* to permit publication tests reachability, not
        # another kill of the original mutant on the rollback-only path.
        unsafe = [e for e in admitted if interpret(e._replace(site="publish"))]
        assert unsafe
        print(trait,"local-only relaxations",len(admitted),
              "with an unsafe publication continuation",len(unsafe))


# v0.9 probes. D = Drop, A = abandon, W = rollback, T = return delivery.
# The checked component masks by depth. The independent observer tracks
# obligations by name, without reading that implementation's mask state.
PHASES = "DAWT"


def protected(outer, inner, request, unwind, fault):
    depth = 0
    trace = []
    for step, op in enumerate(("enter", "nested", "resume"), 1):
        action = inner if step == 2 else outer
        if step != 3:
            trace.append(("enter", action))
            if fault != "omit-mask-" + action:
                depth += 1
        if request == step:
            trace.append(("request", action))
            if depth == 0:
                trace.append(("cancel", action))
                return trace
        if unwind == step:
            trace.append(("raise", action))
            trace.append(("escape" if fault == "omit-abort-" + action else "abort", action))
            return trace
        if step != 1:
            trace.append(("commit", action))
            if fault != "omit-mask-" + action:
                depth -= 1
            if step == 2 and fault == "clear-outer":
                depth = 0
    return trace


def observe(trace):
    pending = []
    for i, (event, tag) in enumerate(trace):
        if event == "enter":
            pending.append(tag)
        elif event == "commit":
            if not pending or pending.pop() != tag:
                return "bad"
        elif event == "cancel" and pending:
            return "bad"
        elif event == "raise":
            return "abort" if pending and trace[i+1:] == [("abort", tag)] else "bad"
        elif event != "request":
            return "bad"
    return "bad" if pending else "done"


def probe_phases():
    tests = list(product(PHASES, PHASES, range(4), range(4)))
    faults = ["omit-mask-" + x for x in PHASES] + ["omit-abort-" + x for x in PHASES]
    for fault in [None, *faults, "clear-outer"]:
        counts = dict.fromkeys(("bad", "abort", "done"), 0)
        first = None
        for case in tests:
            result = observe(protected(*case, fault))
            counts[result] += 1
            if result == "bad" and first is None:
                first = case
        print("v0.9 phases", fault, counts, "first", first)
        assert bool(counts["bad"]) == (fault is not None)
        if not fault:
            assert counts == {"done":64, "abort":192, "bad":0}


def probe_interior():
    # Borrow of a mutable interior versus independent header versus owned copy.
    channels = ("return", "container", "callback", "closure")
    tests = list(product(channels, ("interior", "header", "copy"), (False, True)))
    for omit in (None, *channels):
        accepted = bad = 0
        for path, target, write in tests:
            if path != omit and target == "interior":
                continue
            accepted += 1
            # Returned alias is observed on either side of a library write.
            cell, header = [0], [1]
            alias = {"interior":cell, "header":header, "copy":cell[:]}[target]
            delivered = {"return":lambda: alias,
                         "container":lambda: [alias][0],
                         "callback":lambda: (lambda r:r)(alias),
                         "closure":lambda: (lambda: alias)()}[path]()
            before = delivered[0]
            if write:
                cell[0] += 1
            bad += before != delivered[0]
        print("v0.9 interior", omit, "accepted", accepted, "bad", bad)
        assert (accepted,bad) == ((18,1) if omit else (16,0))


if __name__ == "__main__":
    main()
    probe_survivors()
    probe_phases()
    probe_interior()
