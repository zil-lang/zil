"""Python 3.10+. Exhaustive finite lemma checks, independent of the ZIL frontend."""
from itertools import product
from collections import deque


def compact():
    # next positive candidate; mathematical arithmetic vs a set of legal starts
    total = success = 0
    for c in range(1, 17):
        for cur, size, align in product(range(c + 1), range(18), (1, 2, 4, 8, 16)):
            total += 1
            base = 24  # 8-aligned
            legal = [i for i in range(1, c)
                     if i >= cur and align <= 8 and (base + i) % align == 0
                     and i + max(1, size) <= c]
            start = (max(cur, 1) + align - 1) & -align
            found = (start if align <= 8 and 0 < start < c
                     and max(size, 1) <= c - start else None)
            assert found == next(iter(legal), None)
            if found is not None:
                success += 1
                assert 0 < found < 16
                assert base + found + max(size, 1) <= base + c
    return total, success


def graphs():
    # 1..4 nodes at all distinct offsets of the fixed prefix, including cycles.
    total = 0
    for n in range(1, 5):
        for links in product(range(n + 1), repeat=n + 1):
            native = [None] + [object() for _ in range(n)]
            ptrs = [native[k] for k in links]  # root followed by next pointers
            image = bytearray(links)
            copy = bytearray(image)
            for base, data in [(16, image), (48, copy)]:
                decode = [None if not x else base + x for x in data]
                for i, j in product(range(n+1), repeat=2):
                    assert (decode[i] == decode[j]) == (ptrs[i] is ptrs[j])
                for i, p in enumerate(ptrs):
                    if p is not None:
                        assert native[data[decode[i] - base]] is ptrs[native.index(p)]
                    else:
                        assert decode[i] is None
            total += 1
    return total


def keys():
    # Two pool identities, two slots each, generations 0,1. Slot state encoded
    # as 0=free0,1=live0,2=free1,3=live1,4=retired.
    # issued keys remain in the environment forever. 'dead' is a ghost set.
    initial = ((0,) * 4, frozenset())
    q, seen = deque([initial]), {initial}
    steps = 0
    while q:
        st, dead = q.popleft()
        for dest, src, slot, gen in product(range(2), repeat=4):
            key = (src, slot, gen)
            i = dest * 2 + slot
            ok = src == dest and st[i] == 2 * gen + 1
            if key in dead or src != dest:
                assert not ok  # checks both get and get_mut
            if ok:  # successful remove
                nxt = (st[:i] + (st[i]+1,) + st[i+1:], dead | {key})
            elif src == dest and st[i] == 2 * gen:  # put here
                assert key not in dead
                nxt = (st[:i] + (st[i]+1,) + st[i+1:], dead)
            else:
                # Failed lookup/remove and successful reads are stutters.
                continue
            steps += 1
            if nxt not in seen:
                seen.add(nxt)
                q.append(nxt)
    assert len(seen) == 5**4
    return len(seen), steps


def optional():
    # Two unrelated non-Copy locals. Explicit moves and total initializations.
    runs = 0
    for init in range(4):
        for n in range(5):
            for body in product(range(4), repeat=n):
                after = init
                for op in body:
                    bit = 1 << (op % 2)
                    if op < 2 and not after & bit:
                        break
                    after = after | bit if op >= 2 else after & ~bit
                else:
                    join = init & after
                    for present in (False, True):
                        live = {j for j in range(2) if (1 << j) & init}
                        if present:
                            for op in body:
                                if op < 2:
                                    live.remove(op)
                                else:
                                    live.add(op % 2)
                        assert all(j in live for j in range(2) if join & (1 << j))
                        runs += 1
    return runs


if __name__ == "__main__":
    print("compact (inputs, successful):", compact())
    print("graph images:", graphs())
    print("pool (reachable states, changing transitions):", keys())
    print("optional (accepted branch runs):", optional())
