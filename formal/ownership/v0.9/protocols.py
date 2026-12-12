"""Bounded observations of nested joins and recursive callback summaries."""
from itertools import product, combinations


# Grammar: join two worker closures inside a common all: @g. Each worker has a
# named destructor, a Watch slot with a borrow used only by Drop, and a result.
# Three ordered events per worker: allocate, destroy named value, finish lane.
# The borrow's source is long (survives g), mid (survives all), or worker-local
# (survives inner rollback). A !Send value must die on its creating worker.
# A result can carry a pointer to Watch in success OR error.
WORKERS = list(product(('tail','!','return-error'),('long','mid','local'),
                       ('send','bound'),('unit','ptr')))
OUTER = ('tuple','propagate','return','break','continue','unwind','cancel')
ORDERS = [tuple(int(i not in a) for i in range(6))
          for a in combinations(range(6),3)]


def previous(workers, policy, omit=''):
    transfer = policy == 'tuple' or (policy == 'propagate' and
                                      all(w[0] == 'tail' for w in workers))
    for edge,origin,mode,out in workers:
        if edge != 'tail':
            if out == 'ptr' and omit != 'escape':
                return False
        else:
            if mode == 'bound' and omit != 'send':
                return False
            if omit != 'slot' and (origin == 'local' or
                                   (transfer and origin == 'mid')):
                return False
    return True


def accepts(workers, policy, omit=''):
    # v0.9 §8.2.2 checks even a slot later revoked against the outermost g.
    # Here g is lexical, local to the parent, with neither marker promised.
    # Send is a separate transfer obligation on each actual cross-thread commit.
    for edge,origin,mode,out in workers:
        if origin != 'long' and omit != 'slot':
            return False
        if edge == 'tail' and mode == 'bound' and omit != 'send':
            return False
        if edge != 'tail' and out == 'ptr' and omit != 'escape':
            return False
    return True


def run(workers, policy, schedule):
    phase = [0,0]
    reports = [None,None]
    arena = {}
    destructors = []
    live = {'long','mid',0,1}
    def destroy(i,thread):
        source,affinity = arena.pop(i)
        assert source in live, 'dangling in Watch.Drop'
        assert affinity is None or affinity == thread, 'wrong destructor thread'
        destructors.append(i)
    for i in schedule:
        edge,origin,mode,out = workers[i]
        if phase[i] == 0:
            assert i not in arena
            arena[i] = (i if origin == 'local' else origin,
                        None if mode == 'send' else i)
        elif phase[i] == 1:
            assert i in arena and i in live  # named value still sees own slot
        else:
            assert reports[i] is None
            if edge != 'tail':
                destroy(i,i)
            reports[i] = (edge == 'tail', i if out == 'ptr' else None)
            live.remove(i)
        phase[i] += 1
    assert phase == [3,3]
    ordered = []
    for i,(ok,payload) in enumerate(reports):
        if ok:
            ordered.append(i)
        if payload is not None:
            assert payload in arena, 'dangling result'
    assert set(ordered) == set(arena)
    parent = []
    if policy == 'tuple':
        parent.extend(ordered)
    elif policy == 'propagate':
        for ok,_ in reports:
            if not ok:
                break
        else:
            parent.extend(ordered)
    if not parent:
        for i in reversed(ordered):
            destroy(i,'parent')
    live.remove('mid')  # leave the scope surrounding all
    for i in reversed(parent):
        destroy(i,'parent')
    assert not arena and sorted(destructors) == [0,1]
    return tuple(i for i in destructors if i in ordered)


def joins(checker):
    total = ok = runs = 0
    for workers,policy in product(product(WORKERS,repeat=2),OUTER):
        total += 1
        if not checker(workers,policy):
            continue
        ok += 1
        for schedule in ORDERS:
            order = run(workers,policy,schedule)
            assert order == tuple(i for i in (1,0) if workers[i][0] == 'tail')
            runs += 1
    print(checker.__name__, 'joins (programs, accepted, schedules):', total,ok,runs)
    if checker is previous:
        return
    for omit,target in [('slot','dangling in Watch.Drop'),
                        ('send','wrong destructor thread'),('escape','dangling result')]:
        for workers in product(WORKERS,repeat=2):
            if not accepts(workers,'tuple',omit):
                continue
            try:
                run(workers,'tuple',ORDERS[0])
            except AssertionError as ex:
                assert str(ex) == target
                print('killed',omit,workers,target)
                break
        else:
            raise AssertionError(omit)


# A separate finite grammar: dispatch D holds a hooks read and calls A then B.
# A and B each do one operation before optionally recursively calling D.
# hold keeps a shared log loan over that call. push ends its write before it.
ATOMS = {'skip':set(), 'push':{'Lw'}, 'hold':{'Lr'}, 'register':{'Hw'}}
CALLBACKS = list(product(ATOMS, (False,True)))


def summaries(pair):
    direct = [{'Hr'}] + [ATOMS[op] for op,_ in pair]
    calls = [(1,2)] + [(0,) if rec else () for _,rec in pair]
    table = [set() for _ in direct]
    while True:
        nxt = [eff.union(*(table[i] for i in targets))
               for eff,targets in zip(direct,calls)]
        if nxt == table:
            return table
        table = nxt


def callback_check(pair,tab):
    # log write also covers log read in the dynamic interface
    if any(not s <= {'Hr','Lw','Lr'} for s in tab[1:]):
        return False
    if 'Hw' in tab[0]:
        return False
    return all(not (op == 'hold' and rec and 'Lw' in tab[0])
               for op,rec in pair)


def interpret(pair,depth):
    readers = {'H':0,'L':0}
    def dispatch(d):
        readers['H'] += 1
        effects = {'Hr'}
        for op,rec in pair:
            if op == 'hold':
                effects.add('Lr')
                readers['L'] += 1
            elif op in ('push','register'):
                field = 'L' if op == 'push' else 'H'
                effects.add(field + 'w')
                assert readers[field] == 0, 'write during read'
            if rec and d:
                effects.update(dispatch(d-1))
            if op == 'hold':
                readers['L'] -= 1
        readers['H'] -= 1
        return effects
    return dispatch(depth)


def callbacks():
    total = ok = runs = 0
    for pair in product(CALLBACKS,repeat=2):
        total += 1
        table = summaries(pair)
        if callback_check(pair,table):
            ok += 1
            for depth in range(7):
                assert interpret(pair,depth) <= table[0]
                runs += 1
    assert callback_check((('push',True),('push',False)),
                          summaries((('push',True),('push',False))))
    print('callbacks (programs, accepted, runs):',total,ok,runs)


if __name__ == '__main__':
    if not __debug__:
        raise RuntimeError('run without -O')
    joins(previous)
    joins(accepts)
    callbacks()
