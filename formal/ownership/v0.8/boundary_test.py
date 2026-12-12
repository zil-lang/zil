"""Finite v0.8 transfer, cleanup, alias and capability tests (Python >=3.10)."""
from itertools import product, permutations, combinations
from collections import Counter

def test(name, inputs, rules, run, mutants):
    total = passed = 0
    kills = Counter()
    first = {}
    for x in inputs:
        total += 1
        if rules(x, ''):
            passed += 1
            assert run(x, '') == 'ok', (name, x)
        for key in mutants:
            if rules(x, key):
                error = run(x, key)
                if error != 'ok':
                    kills[key] += 1
                    first.setdefault(key, (x,error))
    assert 0 < passed < total and set(kills) == set(mutants), (name,kills)
    print(name, 'programs',total,'passed',passed,'mutants',len(kills))
    for key in mutants:
        print(' ',key,kills[key],first[key])


# A lane allocates x. B denotes the target of a second access. In a delayed
# closure invoked after handoff even a parameter typed @g may be bound to x.
def lane_check(x, mutant):
    kind, mode1, mode2, diff_field = x
    if not (mode1 or mode2) or diff_field:
        return True
    if kind in ('earlier','fresh'):
        return True
    if mutant == 'by-domain' and kind == 'later-arg':
        return True
    if mutant == 'propagate-freshness' and kind == 'via-link':
        return True
    if mutant == 'ignore-redirect' and kind == 'redirected':
        return True
    return False


def lane_run(x, mutant):
    kind, w, v, diff = x
    # Invoke the closure with every admissible second target.
    old, new, other = 4,5,6
    links = {old:new}
    choices = {'earlier':[old],'fresh':[other],'later-arg':[old,new,other],
               'via-link':[links[old]], 'redirected':[new]}
    for second in choices[kind]:
        loans = {(new,0):w}
        addr = (second,diff)
        if addr in loans and (v or loans[addr]):
            return 'conflict'
    return 'ok'


# Start with one old or new Watch. A later replacement through any route
# may shorten the lifetime of its text. The outermost destination is g.
def final_check(x, mutant):
    stage,src,outer = x
    if mutant == 'placement-only' and stage != 'place':
        return True
    if mutant == 'immediate-parent':
        return src in ('g','all')
    return src == 'g'


def final_run(x, mutant):
    stage,src,outer = x
    arena = {0:'g'}
    arena[0] = src
    live = {'lane','all','g'}
    live.remove('lane')
    if outer == 'commit':
        live.remove('all')
    return 'ok' if arena[0] in live else 'stale-read-at-drop'


# Per exit there is an outer shell, its one remaining payload and a Txn being
# passed to a consumer. Returning the Txn on error transfers it back to this scope.
# Partial automatic/custom recipes are fed to the checker as adversarial code.
def obligations(x, mutant):
    why, via, recipe, called = x
    if called == 2 and mutant != 'call-twice':
        return False
    if why in ('success','unknown','break'):
        return recipe == 'consume' and via == 'finished' or mutant == 'drop-tail'
    return recipe in ('auto','manual') or mutant == 'incomplete-custom'


def linear_run(x, mutant):
    why, via, recipe, called = x
    records = []
    def finish(i):
        records.append(i)
    for _ in range(called):
        finish('closure')
    if not called:
        finish('closure')  # transferred to a final consumer or abandoned
    if via == 'finished' or mutant == 'return-is-consume':
        finish('input')
    if why not in ('success','unknown','break'):
        if via == 'back':
            finish('input')
        finish('shell')
        if recipe in ('auto','manual'):
            finish('item')
        if recipe == 'manual' and mutant == 'auto-after-custom':
            finish('item')
    elif recipe == 'consume':
        finish('item')
        finish('shell')
    if Counter(records) != Counter(['input','item','shell','closure']):
        return 'duplicate-or-lost'
    return 'ok'


# U = user Drop, C = close permission, A/B = fields, S = slot, F = free.
# Field initialization order A then B. Explore all proposed schedules.
def order_check(x, mutant):
    order,dep = x
    p = {e:i for i,e in enumerate(order)}
    if mutant != 'U' and p['U'] > p['C']: return False
    if mutant != 'close' and p['C'] > min(p['A'],p['B']): return False
    if mutant != 'slot' and max(p['A'],p['B']) > p['S']: return False
    if mutant != 'free' and p['S'] > p['F']: return False
    if dep and mutant != 'dependency' and p['A'] > p['B']: return False
    if not dep and mutant != 'reverse' and p['A'] < p['B']: return False
    return True


def order_run(x, mutant):
    order,dep = x
    open_domain = stored = True
    live = {'A','B','S'}
    observed = ''
    for op in order:
        if not stored: return 'use-after-free'
        if op == 'U':
            if not open_domain: return 'missing-domain-right'
        elif op == 'C':
            open_domain = False
        elif op == 'F':
            if live: return 'free-live'
            stored = False
        else:
            if open_domain: return 'wrong-phase'
            if op == 'S' and len(live) > 1: return 'early-slot'
            if op == 'A' and dep and 'B' not in live: return 'stale-dependency'
            live.remove(op)
            observed += op
    return 'ok' if dep or observed == 'BAS' else 'wrong-observation'


# Hidden Cell/lock/atomic protocol. No plain store or mutable projection
# is authorized by the exception to shared stability.
def cell_check(x, mutant):
    action, loan = x
    if action == 'raw':
        return mutant == 'raw'
    return not loan or mutant == 'unprotected-inner'


def cell_run(x, mutant):
    op,live = x
    payload = [1]
    before = payload[0]
    payload[0] = 2
    if live and before != payload[0]:
        return 'changed-referent'
    if op == 'raw': return 'library-bypass'
    return 'ok'


if __name__ == '__main__':
    if not __debug__: raise RuntimeError('assertions required')
    bit = (False,True)
    test('lane',product(('earlier','fresh','later-arg','via-link','redirected'),bit,bit,bit),
         lane_check,lane_run,['by-domain','propagate-freshness','ignore-redirect'])
    test('final',product(('place','assign','via-loan','swap'),('g','all','lane'),
                         ('commit','rollback')),final_check,final_run,
         ['placement-only','immediate-parent'])
    test('linear',product(('success','unknown','break','error','none','unwind','cancel'),
                          ('finished','back'),('consume','auto','manual','skip'),range(3)),
         obligations,linear_run,['call-twice','drop-tail','incomplete-custom',
                                 'return-is-consume','auto-after-custom'])
    test('order',product(permutations('UCABSF'),bit),order_check,order_run,
         ['U','close','slot','free','dependency','reverse'])
    test('interior',product(('raw','api'),bit),cell_check,cell_run,['raw','unprotected-inner'])


def extra_probes():
    # Two local Rc owners share a hidden non-atomic count. A read then write
    # models each drop. Without Send check, all six orders can occur.
    lost = 0
    for positions in combinations(range(4),2):
        count, seen = 2, {}
        for step in range(4):
            worker = step in positions
            if worker in seen:
                count = seen[worker] - 1
            else:
                seen[worker] = count
        lost += count != 0
    assert lost == 4

    # A power of two <= 8 must divide an 8-aligned window base.
    # At offset 2*a, observing a violation depends only on the base.
    bad = 0
    for base, a in product((8,16,24,32), range(1,9)):
        aligned = (base+2*a) % a == 0
        if a & (a-1) == 0:
            assert aligned
        if not aligned:
            bad += 1
    assert bad > 0

    # Copy closed data from A to B. A stale identity fails after dropping A.
    stale = 0
    for n in range(1,5):
        for target in range(1,n+1):
            slots = {('B',offset) for offset in range(1,n+1)}
            assert ('B',target) in slots
            stale += ('A',target) not in slots
    assert stale == 10
    print('extra mutants: Rc lost decrements',lost,'bad alignments',bad,'stale identities',stale)


if __name__ == '__main__':
    extra_probes()
