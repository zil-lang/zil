"""v0.9 §5.1 / §8.2 / §9. Finite exit plans, custom forwarding, cancellation gaps.
Run with python3 exit_test.py. No ZIL parser or real concurrency is involved.
"""
from collections import Counter
from dataclasses import dataclass
from itertools import product

REASONS = ("ok", "unknown", "break", "continue", "none", "err", "unwind", "cancel")


@dataclass(frozen=True)
class Case:
    reason: str
    lanes: int
    tail: int
    held: tuple[str, ...]   # one potential local per lane plus the current item
    payload: bool          # independent result or returned error payload


def cases():
    # All edges cross all open lanes. A continue stays in the same for-loop.
    for why, n, r in product(REASONS, range(3), range(3)):
        names = ["item"] + [f"lane{i}" for i in range(n)]
        for mask in range(1 << len(names)):
            held = tuple(t for i, t in enumerate(names) if mask >> i & 1)
            for ret in ((False, True) if why in ("ok", "unknown", "err") else (False,)):
                yield Case(why, n, r, held, ret)


def compile_plan(c, mutant=""):
    """Static plan after moves. No automatic release on normal early exit."""
    abnormal = c.reason in ("none", "err", "unwind", "cancel")
    if mutant == "rollback_grants" and c.lanes:
        abnormal = True
    if mutant == "unknown_fails" and c.reason == "unknown":
        abnormal = True
    remainder = list(reversed(c.held))
    if c.reason != "continue":
        if mutant == "all_for_exits_normal" and abnormal:
            return None
        if mutant != "forget_iterator" or c.reason != "break":
            remainder.append("iterator")
            remainder.extend(f"tail{i}" for i in reversed(range(c.tail)))
            if mutant == "include_yielded":
                remainder.append("item")
    if remainder and not abnormal:
        return None
    actions = [("abandon", t) for t in remainder]
    if c.payload:
        if mutant == "also_abandon_result" and abnormal:
            actions.append(("abandon", "result"))
        actions.append(("transfer", "result"))
    return actions


def observe(c, plan):
    """Dynamic monitor. Pop from the concrete source and finish with exact roots."""
    inside = set(c.held)
    loop = {"iterator"} | {f"tail{i}" for i in range(c.tail)}
    live = inside | loop
    if c.payload:
        live.add("result")
    normal = c.reason in ("ok", "unknown", "break", "continue")
    survivors = loop if c.reason == "continue" else set()
    if plan is None:
        return "overreject" if not normal or not (inside | (loop - survivors)) else "reject"
    delivered = set()
    for mode, k in plan:
        if k not in live:
            return "double_or_moved"
        if mode == "abandon" and normal:
            return "bad_qualification"
        if mode == "transfer":
            delivered.add(k)
        live.remove(k)
    if delivered != ({"result"} if c.payload else set()) or live != survivors:
        return "lost"
    return "ok"


def accepts_custom(active, ops, mutant=""):
    # Symbolic outstanding child IDs. Ignore the shell's own terminal event.
    owed = set(active)
    for mode, k in ops:
        if k not in owed:
            if mutant == "permit_reuse":
                continue
            return False
        if mode == "return" and mutant != "return_is_terminal":
            continue  # handed back to the same custom body, so still owed
        owed.remove(k)
    return not owed or mutant == "permit_missing"


def custom_test():
    # Concrete children indexed 0,1,2. 'return' means transfer and immediate
    # hand-back. Only active children may be given to the custom implementation.
    counts = Counter()
    violations = Counter()
    for mask in range(8):
        active = [i for i in range(3) if mask >> i & 1]
        labels = list(product(("consume", "abandon", "return"), range(3)))
        for n in range(5):
            for ops in product(labels, repeat=n):
                terminal = Counter()
                valid = True
                for mode, k in ops:
                    if k not in active or terminal[k] != 0:
                        valid = False
                        break
                    if mode != "return":
                        terminal[k] += 1
                good = valid and terminal == Counter(active)
                assert accepts_custom(active, ops) == good, (active, ops)
                counts["accepted" if good else "rejected"] += 1
                for mutant in ("permit_missing", "permit_reuse", "return_is_terminal"):
                    if accepts_custom(active, ops, mutant) and not good:
                        violations[mutant] += 1
    assert len(violations) == 3
    print("custom", dict(counts), "mutations", dict(violations))


def gap_test():
    # Model a *hypothetical* unmasked checkpoint between completed actions.
    # An interrupted continuation can safely swap to a cancellation plan only
    # if that plan is based on the actual outstanding ownership state.
    cases_seen = replay = abandoned_result = 0
    for n in range(5):
        actions = [f"local{i}" for i in range(n)]
        for cut, has_result in product(range(n + 1), (False, True)):
            before, after = actions[:cut], actions[cut:]
            result = ["ret"] if has_result else []
            expected = Counter(actions + result)
            assert Counter(before + after + result) == expected
            cases_seen += 1
            replay += Counter(before + actions + result) != expected
            abandoned_result += Counter(before + after) != expected
    assert (cases_seen, replay, abandoned_result) == (30, 20, 15)
    print("unmasked gaps", cases_seen, "replay", replay, "lost_result", abandoned_result)


def main():
    samples = list(cases())
    base = Counter(observe(c, compile_plan(c)) for c in samples)
    assert set(base) == {"ok", "reject"}
    print("loop exits", len(samples), dict(base))
    for policy in ("rollback_grants", "unknown_fails", "all_for_exits_normal",
                   "forget_iterator", "include_yielded", "also_abandon_result"):
        changes = Counter()
        for c in samples:
            status = observe(c, compile_plan(c, policy))
            if status not in ("ok", "reject"):
                changes[status] += 1
        assert changes, policy
        print(policy, dict(changes))
    custom_test()
    gap_test()


if __name__ == "__main__":
    main()
