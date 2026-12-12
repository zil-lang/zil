"""Finite v0.8 rule projections, Python 3.10+. No ZIL parsing or host ABI claims."""
from itertools import product
from collections import Counter

B = (False, True)


def audit(group, cases, check, monitor, mutants):
    # The monitor sees a concrete witness, including unobserved aliases.
    counts, first = Counter(), {}
    for case in cases:
        if check(case, ""):
            assert monitor(case), (group, case)
            counts["accept"] += 1
        else:
            counts["reject"] += 1
        for m in mutants:
            if check(case, m) and not monitor(case):
                counts[m] += 1
                first.setdefault(m, case)
    assert counts["accept"] and counts["reject"]
    assert set(first) == set(mutants)
    print(group, "accept", counts["accept"], "reject", counts["reject"])
    for m in mutants:
        print(" ", m, counts[m], "first", first[m])


def alloc(c, size, a):
    # Fresh empty window, compact offset at first positive aligned byte.
    return a < c and max(1, size) <= c - a


def a_check(case, m):
    c, size, a, o, dst = case
    return ((o > 0 or m == "zero") and o < c
            and (o % a == 0 or m == "alignment")
            and (max(1, size) <= c - o or m == "range")
            and (dst == o or m == "rebase-copy"))


def a_run(case):
    c, size, a, offset, dst = case
    window = set(range(1, c))
    # Install a root link equal to 'offset', copy its byte unchanged.
    occupied = set(range(offset, offset + max(1, size)))
    return occupied <= window and (8 + offset) % a == 0 and {dst: "T"}.get(offset) == "T"


def paired(case, m):
    c, x, y = case
    return m == "equal-capacity-only" or (alloc(c, x, 1) and c >= y)


def paired_run(case):
    c, x, y = case
    # Ordinary model has c bytes usable, starts at its own non-null address.
    return (len(range(1, c)) >= max(1, x)) == (len(range(c)) >= y)


def s_check(case, m):
    source, generation, route = case
    return ((source == 0 or m == "foreign" or (route == "swap" and m == "skip-swap"))
            and (generation == 1 or m == "stale"))


def s_run(case):
    source, generation, _ = case
    # Destination retains (0,1). Close all other instances and old allocations.
    heap = {(i, j): "text" for i, j in product(range(2), repeat=2)}
    for addr in list(heap):
        if addr != (0, 1):
            del heap[addr]
    return heap.get((source, generation)) == "text"


def k_cases():
    for kind in ("read", "borrow"):
        for init in B:
            yield kind, init
    for bit in B:
        yield "copy", bit    # contains exclusive loan
        yield "copy-drop", bit
        yield "copy-linear", bit
        yield "move", bit    # through a reborrow of a slot or owned local
        yield "take", bit    # default produced
        yield "replace", bit  # locator survived evaluation
    for kind in ("same", "apart", "partial", "unknown-same-or-apart"):
        yield "swap", kind


def k_check(case, m):
    op, arg = case
    if op in ("read", "borrow"):
        return arg or m == "uninit-" + op
    if op in ("copy", "copy-drop", "copy-linear", "move"):
        return not arg or m == op
    if op in ("take", "replace"):
        return arg or m == op
    return arg != "partial" or m == "overlap"


def k_run(case):
    op, arg = case
    if op in ("read", "borrow"):
        memory = {"p": 1} if arg else {}
        return memory.get("p") is not None
    if op.startswith("copy"):
        # A single exclusive right, drop or consumption obligation would be duplicated.
        rights = [int(arg)] * 2
        return sum(rights) <= 1
    if op == "move":
        mem = {"slot": 1, "local": 2}
        mem.pop("slot" if arg else "local")
        return "slot" in mem
    if op == "take":
        mem = [1]
        mem[0] = 0 if arg else None
        return mem[0] is not None
    if op == "replace":
        # Stale index into a vector cleared by RHS.
        mem = [1] if arg else []
        return 0 < len(mem)
    # Abstract footprint model. 'partial' is an adversarial footprint pair,
    # independent of whether the source offers two such places of equal type.
    choices = {"same": [0], "apart": [2], "partial": [1],
               "unknown-same-or-apart": [0, 2]}
    for i in choices[arg]:
        mem = list(range(4))
        old = mem[:]
        mem[:2], mem[i:i+2] = old[i:i+2], old[:2]
        if sorted(mem) != old:
            return False
    return True


def fit(vec, m):
    return all(v or m == label for v, label in zip(vec, FIT))


FIT = ("origin", "owner", "cleanup", "send", "sync")


def f_check(case, m):
    op, left, right = case
    if m == "place-only" and op != "place":
        return True
    if m == "direct-only" and op == "through-loan":
        return True
    return fit(left, m) and (op != "swap" or m == "one-way" or fit(right, m))


def f_run(case):
    op, left, right = case
    for origin, owner, cleanup, send, sync in ([left, right] if op == "swap" else [left]):
        # Adversarial continuations, one per obligation. Abstract slot values.
        live = {"declared"}
        if ("declared" if origin else "short") not in live:
            return False
        graph = {"g": "slot", "slot": "independent" if owner else "g"}
        x, seen = "g", set()
        while x in graph:
            if x in seen:
                return False
            seen.add(x)
            x = graph[x]
        closed = {"g"}
        if closed & (set() if cleanup else {"g"}):
            return False
        if not send or not sync:
            return False  # model assumes transfer followed by sharing
    return True


def run():
    audit("A.window", product(range(1, 9), range(10), [1, 2, 4], range(9), range(9)),
          a_check, a_run, ["zero", "alignment", "range", "rebase-copy"])
    audit("A.pair", product(range(1, 9), repeat=3),
          paired, paired_run, ["equal-capacity-only"])
    audit("S-B", product(range(2), range(2), ["push", "swap", "call"]),
          s_check, s_run, ["foreign", "skip-swap", "stale"])
    audit("K1/K4", k_cases(), k_check, k_run,
          ["uninit-read", "uninit-borrow", "copy", "copy-drop", "copy-linear", "move", "take", "replace", "overlap"])
    vals = list(product(B, repeat=5))
    ops = ("place", "field", "replace", "take", "through-loan", "swap")
    combos = ((op, left, right) for op in ops for left in vals
              for right in (vals if op == "swap" else [None]))
    audit("K3", combos, f_check, f_run, [*FIT, "place-only", "one-way", "direct-only"])
    # Safe broadenings have witnesses that the stronger reading excludes.
    assert alloc(3, 1, 1) and 4 >= 1  # capacities 3 and 4, one unit each
    assert not s_check((1, 1, "push"), "")
    external = {(1, 1): "text"}
    temp = [(1, 1)]
    assert external[temp.pop()] == "text"
    external.clear()
    assert not temp
    assert k_run(("swap", "unknown-same-or-apart"))
    # Fit for an encapsulated, non-transferred domain. The short referent
    # is alive through cleanup, and local values remain in one thread.
    assert not f_check(("field", (False, True, True, True, True), None), "")
    stack = ["external", "domain"]
    assert stack.pop() == "domain" and "external" in stack


if __name__ == "__main__":
    run()
