"""Rule-level regression for the 54 rows of v0.9 §12. Run with Python 3.10+.
The strings in the right column of the source are read only by the test runner.
Inputs below are manually elaborated examples. See cases.md for scope.
"""
from dataclasses import dataclass, field
from pathlib import Path
from itertools import combinations
from hashlib import sha256


class Reject(Exception):
    pass


def need(fact, hint=''):
    if not fact:
        raise Reject(hint)


def verdict(run):
    try:
        return run() or '接受'
    except Reject as e:
        return '拒绝' + str(e)


# Scopes are known here. The chain ends at the outermost domain.
OUTER = dict(blk='call', call='r', it='call', closure='call', lane='g',
             local='lane', inner='blk', segment='inner', r='world', g='world', self='world')


def covers(source, target):
    while target is not None:
        if source == target:
            return True
        target = OUTER.get(target)
    return False


def infer(frames, direct=None):
    if direct:
        return direct
    for kind, result, receiver in reversed(frames):
        if kind == 'call':
            return result or receiver or 'call'
        if kind != 'block':
            return kind
    raise ValueError('missing frame')


def store(source, destination, requires_identity=False):
    fits = covers(source, destination) and (not requires_identity or source == destination)
    hint = '，提示写 `x@self`' if destination == 'self' else ''
    need(fits, hint)


def place_result(frames, destination, direct=None, exact=False):
    store(infer(frames, direct), destination, exact)


def wrap(frames, target, result_depth):
    store(infer(frames), target)
    depth = result_depth + 1
    if depth > 1:
        return '接受，提示'


@dataclass
class Ids:
    owner: dict = field(default_factory=lambda: {'g': 1})
    live: set = field(default_factory=set)

    def root(self, path):
        p = self.owner[path]
        self.live.add(('ptr', p))
        return p

    def end(self, path):
        p = self.owner[path]
        need(all(origin != p for kind, origin in self.live))
        del self.owner[path]

    def move(self, src, dst):
        if dst in self.owner:
            self.end(dst)
        self.owner[dst] = self.owner.pop(src)

    def read(self, path, p):
        need(self.owner.get(path) == p and ('ptr', p) in self.live)


def owner_case(*ops):
    state = Ids()
    h = state.root('g')
    for op in ops:
        match op:
            case 'move':
                state.move('g', 'b')
            case 'assign':
                state.owner['tmp'] = 2
                state.move('tmp', 'g')
            case 'read b' | 'read g':
                state.read(op[-1], h)
            case 'derive':
                state.live.add(('ref', h))
            case 'forget h':
                state.live.remove(('ptr', h))
            case 'end':
                state.end('g')
            case _:
                raise ValueError(op)


@dataclass(frozen=True)
class Access:
    mode: str
    path: tuple
    domain: str = 'g'
    root: str = 'Node'
    slot: str = '?'


def different(a, b, facts):
    return a != b and ((a, b) in facts or (b, a) in facts)


def apart(a, b, facts):
    # Unknown domain variables can coincide. Explicit separation is required.
    if different(a.domain, b.domain, facts) or a.root != b.root:
        return True
    if different(a.slot, b.slot, facts):
        return True
    for f, g in zip(a.path, b.path):
        if f == g:
            continue
        if f.startswith('[') and g.startswith('['):
            if different(f, g, facts):
                return True
            continue
        return True  # two different inline struct fields
    return False  # equality or prefix


def check(*events, facts=()):
    for a, b in combinations(events, 2):
        need(a.mode == b.mode == 'R' or apart(a, b, facts))


def indexed(follow, facts):
    def access(i):
        if follow:
            # Dereference restarts at the slot, with no pointer inequality fact.
            return Access('W', ('x',), slot='v' + i)
        return Access('W', (i,), root='Vec')
    check(access('[i]'), access('[j]'), facts=facts)


def method(loan, receiver, summary=None, *, default_whole=True):
    default = [(receiver, ())] if default_whole else []
    effects = default if summary is None else summary
    check(loan, *(Access(m, p, root='Self') for m, p in effects))


def contract(public, visible, fields):
    if public:
        need(set(fields) <= set(visible) | {'_'}, '，提示并入 `_`')


@dataclass(frozen=True)
class Signature:
    effects: frozenset
    accepts: frozenset
    traits: frozenset
    borrowed: frozenset = frozenset()


def compare(old, new, body):
    need(body <= new.effects)
    if old == new:
        return '下游不受影响'
    if not (new.effects <= old.effects and old.accepts <= new.accepts
            and old.traits <= new.traits and new.borrowed <= old.borrowed):
        return '破坏兼容'
    return '兼容'


# Only the traits used in these rows. The environment supplies the library facts.
AUTO = {'i32': {'Sync', 'Send'}, 'Cell': {'Send'}, 'Rc': set()}


def traits(fields, negative=()):
    return {'Sync', 'Send'}.intersection(*(AUTO[f] for f in fields)).difference(negative)


def private_change(fields1, fields2, body1, body2, *, include_sync=True):
    # The opaque private field group is read-only in both exported declarations.
    def exported(fields, body):
        need(body <= set(fields))
        visible_effect = {'_^' for _ in body}
        facts = frozenset(traits(fields.values())) - (set() if include_sync else {'Sync'})
        sig = Signature(frozenset({'_^'}), frozenset(), facts)
        need(visible_effect <= sig.effects)
        return sig, visible_effect
    old, _ = exported(fields1, body1)
    new, effect = exported(fields2, body2)
    return compare(old, new, effect)


def private_sources(old_sources, new_sources, *, include_dependencies=True):
    # Public fields a and b are independently writable unless a private loan
    # protects them. All unrelated signature components are fixed here.
    def signature(sources):
        visible = frozenset(sources) & {'a','b'} if include_dependencies else frozenset()
        return Signature(frozenset(), frozenset(), frozenset(), visible)
    return compare(signature(old_sources), signature(new_sources), set())


def place(*, owner_traits=(), value='i32', declared=(), external=(),
          base_align=64, align=4, mode='~', check_sync=True):
    need(mode == '~')
    need(set(external) <= set(declared))
    need(set(owner_traits) - (set() if check_sync else {'Sync'}) <= AUTO[value])
    need(align <= base_align)


def cross_thread(fields, owner_mode, effect, ty):
    need('Sync' in traits(fields) if owner_mode == '^' else 'Send' in traits(fields))
    need(effect == 'R' or owner_mode == '~')
    need(('Sync' if effect == 'R' else 'Send') in AUTO[ty])


def capture(kind, ty, *, check_shared=True):
    # One boundary check per transfer. Shared loan duplication is separate.
    if kind == '^':
        need(not check_shared or 'Sync' in AUTO[ty])
    else:
        need('Send' in AUTO[ty])


def shared_workers(ty, *, check_shared=True):
    for _ in range(2):
        capture('^', ty, check_shared=check_shared)


def handoff(*, slots=(), result=(), worker=True, tail=True,
            slots_checked=True, drop_checked=True, check_boundary=True):
    # Choose a parent domain with no trait demands. Rollback moves no slot.
    if worker and check_boundary:
        moved = result + (slots if tail and slots_checked else ())
        for value, cleanup in moved:
            capture('own', value)
            if drop_checked:
                capture('drop', cleanup)


def final_store(source, *, ultimate='blk', immediate='inner', check_final=True,
                updates=(), check_updates=True, blanket=False):
    # Lexical chain: call > blk > inner > segment. For L461, blk is g and
    # inner is the local block named blk. For L462, blk is the target blk.
    for index, value in enumerate((source, *updates)):
        if index and not check_updates:
            continue
        need(not blanket)
        store(value, ultimate if check_final else immediate)


def put_owner(destination, value, graph, *, check_owner=True, deep=True):
    # x -> y means x owns y. The new edge destination -> value closes a cycle
    # exactly if value already reaches destination. No other incoming edges.
    todo, seen = [value], set()
    while todo:
        x = todo.pop()
        if x in seen:
            continue
        seen.add(x)
        if deep:
            todo.extend(graph.get(x, ()))
    need(not check_owner or destination not in seen)


def factory(events, *, caller=('alloc',), input_domain=False, fresh_rights=True,
            check_demand=True, check_body=True, check_loans=True, follow_links=False):
    # In this projection publish is return from this construction, not merely
    # copying a pointer or calling another function.
    demand = {'alloc', 'R', 'W'} if input_domain else {'alloc'}
    need(not check_demand or demand <= set(caller))
    private, reads, allocated = set(), set(), set()
    for op, slot in events:
        if op == 'alloc':
            need(slot not in allocated)
            allocated.add(slot)
            private.add(slot)
        elif op == 'publish':
            private.clear()
        else:
            # A nested dereference has a concrete root and a concrete target.
            path = slot.split('->')
            target = path[-1]
            for i, step in enumerate(path):
                mode = 'W' if op == 'W' and i == len(path)-1 else 'R'
                authority = path[0] if follow_links else step
                need(not check_body or mode in demand or (fresh_rights and authority in private))
                need(not check_loans or mode != 'W' or step not in reads)
            if op == 'borrow':
                reads.add(target)


def make_call(p, r, *, loan='x', loan_domain='r', merge=True, full=False):
    # Existing n is the argument, p and r are the chosen actual domains.
    # A read via the result-domain view and the old-slot write are in distinct
    # formal buckets until substituted. Both name the same n when p == r.
    actual = {'p':p, 'r':r}
    buckets = {}
    def request(formal, effect):
        key = actual[formal] if merge else formal
        buckets.setdefault(key, []).append(effect)
    if loan:
        request(loan_domain, Access('R',(loan,),slot='n'))
    request('p', Access('W',() if full else ('x',),slot='n'))
    request('r', Access('W',(),slot='new'))
    for events in buckets.values():
        check(*events, facts={('n','new')})


def sibling(owner):
    need(owner in {'Box', 'String', 'Vec'})


def destructor(closed, reads):
    need(not set(closed).intersection(reads))


# Lane handoff checks identity and borrowing separately.
def publish(parts, parent, lane):
    for kind, origin, target in parts:
        if kind == '@':
            actual = parent if origin == lane else origin
            store(actual, target, True)
        elif kind in ('^', '~'):
            store(origin, target)
        else:
            raise ValueError(kind)


def dispatch(issued, workers, parent_alloc=False):
    need(not workers or not parent_alloc)
    used = set()
    for seg, kind in workers:
        need(seg in issued and seg not in used and kind != 'Fn')
        used.add(seg)


@dataclass
class Segment:
    name: str
    owned: list = field(default_factory=list)

    def __post_init__(self):
        self.owned.append(self.name)

    def finish(self, parent, edge, released):
        target = parent.owned if edge == 'tail' else released
        target.extend(self.owned)
        self.owned.clear()


def joined(returns, propagate, outer=True):
    root = Segment('g')
    owner = Segment('all') if outer else root
    issued = tuple(returns)
    dispatch(issued, [(i, 'FnOnce') for i in issued])
    released = []
    # Use reverse completion order, then collect in issuance order.
    reports = {}
    for i in reversed(issued):
        child = Segment(i)
        reports[i] = (child, 'tail' if returns[i] == 'ok' else 'early')
    for i in issued:
        child, edge = reports[i]
        child.finish(owner, edge, released)
    successes = [i for i in issued if returns[i] == 'ok']
    if not outer:
        # Interconnect only after every report and transfer.
        for i in issued:
            need(i in root.owned)
            publish([('@', i, 'g')], 'g', i)
        check(*(Access('W', ('next',), slot=i) for i in issued),
              facts=set(combinations(issued, 2)))
        return
    edge = 'early' if propagate and len(successes) < len(issued) else 'tail'
    owner.finish(root, edge, released)
    assert sorted(root.owned + released) == sorted(['all', 'g', *issued])
    assert all(i in released for i in issued if returns[i] != 'ok')
    if 'all' in root.owned:
        assert root.owned == ['g', 'all', *successes]
        return '交出'
    assert root.owned == ['g'] and 'all' in released
    return '撤销整块' + ''.join('，含已交给它的 ' + s + ' 分段'
                                 for s in successes if s in released)


def remove_twice():
    gen, value = 0, 'first'
    key = gen
    for n in range(2):
        if n == 1:
            value = 'second'  # exercise reuse
        if key != gen or value is None:
            result = None
        else:
            gen += 1
            result, value = value, None
        if n == 0:
            assert result == 'first'
    assert value == 'second'
    return '返回空值' if result is None else '返回值'


def obligations(ty):
    if isinstance(ty, str):
        return int(ty == 'Txn')
    return sum(obligations(arg) for arg in ty[1:])


FAILURE = {'!err', 'return err', 'none', 'cancel', 'unwind'}


def exit_path(ty, edge, *, crosses_lane=False, transferred=False, rollback_is_failure=False):
    live = 0 if transferred else obligations(ty)
    exceptional = edge in FAILURE or (crosses_lane and rollback_is_failure)
    need(not live or exceptional)
    cleanup = []
    while live:
        cleanup.append('abandon')
        live -= 1
    if cleanup:
        return '接受，调用 ' + '、'.join(f'`{c}`' for c in cleanup)


def for_exit(edge, *, count=3, transferred=False, current_consumed=True,
             break_is_failure=False, forward=True, check_iterator=True):
    # One item yielded. The residual iterator itself has linear type, even
    # when its run-time tail has no items left. The current item is separate.
    assert count >= 1
    current, remainder = {0}, set(range(1, count))
    consumed = current if current_consumed else set()
    exceptional = edge in FAILURE or (edge == 'break' and break_is_failure)
    if not exceptional:
        need(current_consumed and (transferred or not check_iterator))
        return
    abandoned = current - consumed
    if forward and not transferred:
        abandoned |= remainder
    expected = set(range(count)) - (remainder if transferred else set())
    if consumed & abandoned or (consumed | abandoned) != expected:
        return '清理遗漏'
    if abandoned & remainder:
        return '接受，放弃剩余项'
    return '接受'


def error_returns():
    results = {exit_path('Txn', e) for e in ('!err', 'return err')}
    assert len(results) == 1
    return results.pop()


CALL = [('call', None, None)]
METHOD = [('call', None, 'self')]
LOOP = [('it', None, None)]
R_EDGES = Access('R', ('edges',), slot='a')
R_ITEMS = Access('R', ('items',), root='Self')
IJ = {('[i]', '[j]')}
OLD = Signature(frozenset({'stats~', '_^'}), frozenset({'f^', 'g~'}), frozenset({'Sync'}))
NARROW = Signature(OLD.effects, frozenset({'f^'}), OLD.traits)
JOIN = {'left': 'ok', 'right': 'err'}
RING = (('alloc','a'), ('alloc','b'), ('W','a'), ('publish','a'))
SINGLE = (('alloc','a'), ('publish','a'))
OLD_WRITE = (('alloc','a'), ('W','old'))
LOCAL_RC = (('Rc', 'Rc'),)
LOST_SYNC = ({'n':'i32'}, {'n':'Cell'}, {'n'}, {'n'})



# The row keys only identify test inputs. No expected verdicts are encoded here.
CASES = {
    424: lambda: place_result(CALL, 'r', direct='r', exact=True),
    425: lambda: place_result(CALL, 'call', direct='blk'),
    426: lambda: wrap(CALL, 'blk', 1),
    427: lambda: place_result(CALL + LOOP, 'call'),
    428: lambda: store(infer(CALL + LOOP), 'call'),  # crossing the backedge
    429: lambda: place_result(METHOD + [('block', None, None)], 'self', exact=True),
    430: lambda: place_result(METHOD + LOOP, 'self', exact=True),
    431: lambda: place_result(METHOD + [('closure', None, None)], 'self', exact=True),
    432: lambda: place_result(CALL + LOOP, 'r', direct='r', exact=True),
    433: lambda: owner_case('move', 'read b'),
    434: lambda: owner_case('assign', 'read g'),
    435: lambda: owner_case('derive', 'forget h', 'end'),
    436: lambda: check(R_EDGES, Access('W', ('dist',), slot='b')),
    437: lambda: check(R_EDGES, Access('W', ('edges',), slot='b')),
    438: lambda: check(R_EDGES, Access('W', (), root='Allocator'),
                       Access('W', (), slot='new'), facts={('new', 'a')}),
    439: lambda: check(Access('R', ('[0]',), root='Vec'), Access('W', (), root='Vec')),
    440: lambda: indexed(False, IJ),
    441: lambda: indexed(True, IJ),
    442: lambda: check(Access('W', ('f',), 'p'), Access('W', ('f',), 'q')),
    443: lambda: place(external={'s'}, declared=set()),
    444: lambda: place(mode='^'),
    445: lambda: store('lane', 'g', True),
    446: lambda: publish([('@', 'lane', 'g'), ('^', 'local', 'g')], 'g', 'lane'),
    447: lambda: joined({'left': 'ok', 'right': 'ok'}, False, outer=False),
    448: lambda: joined(JOIN, False),
    449: lambda: joined(JOIN, True),
    450: lambda: method(R_ITEMS, 'W'),
    451: lambda: method(R_ITEMS, 'W', [('W', ('stats',))]),
    452: lambda: private_change({'a':'i32'}, {'a':'i32','b':'i32'}, {'a'}, {'b'}),
    453: lambda: private_change(*LOST_SYNC),
    454: lambda: factory(RING),
    455: lambda: make_call('g','g'),
    456: lambda: private_sources({'a'}, {'b'}),
    457: lambda: compare(OLD, NARROW, {'_^'}),
    458: lambda: place(owner_traits=traits(['i32']), value='Cell'),
    459: lambda: shared_workers('Cell'),
    460: lambda: handoff(slots=LOCAL_RC),
    461: lambda: final_store('inner'),
    462: lambda: final_store('call'),
    463: lambda: put_owner('g','g',{}),
    464: lambda: cross_thread(['i32'], '^', 'R', 'Cell'),
    465: remove_twice,
    466: lambda: store('compact_a', 'compact_b', True),
    467: lambda: exit_path('Txn', 'tail'),
    468: error_returns,
    469: lambda: exit_path('Txn', 'success', crosses_lane=True),
    470: lambda: for_exit('none'),
    471: lambda: for_exit('break'),
    472: lambda: exit_path(('Box', 'Txn'), 'tail'),
    473: lambda: dispatch({'s'}, [('s', 'Fn'), ('s', 'Fn')]),
    474: lambda: place(base_align=64, align=128),
    475: lambda: sibling('[u8;16]'),
    476: lambda: contract(True, {'stats'}, {'hidden'}),
    477: lambda: destructor({'g'}, {'g'}),
}

# Adjacent controls change one premise to guard against vacuous success.
CONTROLS = [
    ('接受', lambda: owner_case('forget h', 'end')),
    ('接受', lambda: check(R_EDGES, Access('W', ('edges',), slot='b'), facts={('a','b')})),
    ('拒绝', lambda: indexed(False, set())),
    ('接受', lambda: indexed(True, {('v[i]', 'v[j]')})),
    ('接受', lambda: method(R_ITEMS, 'R')),
    ('接受', lambda: place(external={'s'}, declared={'s'})),
    ('接受', lambda: place(owner_traits=traits(['Cell']), value='Cell')),
    ('拒绝', lambda: cross_thread(['i32'], '^', 'R', 'Cell')),
    ('接受', lambda: cross_thread(['i32'], '~', 'W', 'Cell')),
    ('接受', lambda: publish([('@', 'lane', 'g'), ('^','g','g')], 'g', 'lane')),
    ('接受', lambda: dispatch({'s'}, [('s','FnOnce')])),
    ('拒绝', lambda: dispatch({'s'}, [('s','FnOnce'), ('s','FnOnce')])),
    ('拒绝', lambda: dispatch({'s'}, [('s','FnOnce')], parent_alloc=True)),
    ('接受', lambda: place(base_align=64, align=64)),
    ('接受', lambda: sibling('Box')),
    ('接受', lambda: contract(True, {'stats'}, {'_'})),
    ('接受', lambda: destructor({'g'}, {'h'})),
    ('拒绝', lambda: exit_path('Txn', 'unknown')),
    ('接受', lambda: exit_path(('Box','i32'), 'tail')),
    ('破坏兼容', lambda: private_change({'a':'i32'}, {'a':'i32','b':'Cell'}, {'a'}, {'b'})),
    ('兼容', lambda: compare(NARROW, OLD, set())),
    ('拒绝', lambda: compare(OLD, OLD, {'hidden~'})),
    ('接受', lambda: place_result(METHOD + LOOP, 'self', 'self', True)),
    ('拒绝', lambda: place_result(CALL + LOOP, 'r', exact=True)),
    ('接受', lambda: store('compact_a', 'compact_a', True)),
    ('接受', lambda: wrap(CALL, 'blk', 0)),
    ('接受', lambda: check(Access('W', ('f',), 'p'), Access('W', ('f',), 'q'), facts={('p','q')})),
    ('拒绝', lambda: check(R_EDGES, Access('W', (), slot='b'))),
    ('接受，调用 `abandon`', lambda: exit_path(('Box', 'Txn'), 'cancel')),
    ('交出', lambda: joined({'left':'ok', 'right':'ok'}, True)),
]


# The original controls are kept intact above, including the ordinary-write
# interpretation's complement. The two Cell effects are tested separately.
ADJACENT = [
    ('拒绝', lambda: cross_thread(['i32'], '^', 'W', 'Cell')),
    ('下游不受影响', lambda: private_change({'n':'i32'},{'k':'i32'},{'n'},{'k'})),
    ('拒绝', lambda: factory(SINGLE, caller=())),
    ('拒绝', lambda: factory(SINGLE, input_domain=True)),
    ('拒绝', lambda: factory(RING, fresh_rights=False)),
    ('接受', lambda: factory(RING, fresh_rights=True)),
    ('拒绝', lambda: factory(OLD_WRITE, fresh_rights=True)),
    ('拒绝', lambda: factory(SINGLE+(('W','a'),), fresh_rights=True)),
    ('接受', lambda: shared_workers('i32')),
    ('接受', lambda: capture('~','Cell')),
    ('接受', lambda: handoff(slots=LOCAL_RC, tail=False)),
    ('接受', lambda: handoff(slots=LOCAL_RC, worker=False)),
    ('接受', lambda: handoff(slots=(('i32','i32'),))),
    ('拒绝', lambda: handoff(slots=(('i32','Rc'),))),
    ('拒绝', lambda: handoff(result=LOCAL_RC, tail=False)),
    ('接受', lambda: final_store('call')),
    ('拒绝', lambda: final_store('inner', immediate='segment')),
    ('接受', lambda: put_owner('g','b',{})),
    ('拒绝', lambda: put_owner('g','b',{'b':('g',)})),
    ('拒绝', lambda: put_owner('g','b',{'b':('c',), 'c':('g',)})),
]


V09 = [
    ('接受', lambda: factory(SINGLE)),
    ('接受', lambda: factory((('alloc','n'),('R','n')))),
    ('拒绝', lambda: factory((('alloc','n'),('W','n->old')))),
    ('拒绝', lambda: factory((('alloc','n'),('borrow','n'),('W','n')))),
    ('接受', lambda: make_call('g','g',loan=None)),
    ('拒绝', lambda: make_call('g','g',loan_domain='p')),
    ('接受', lambda: make_call('g','g',loan='y')),
    ('拒绝', lambda: make_call('g','g',loan='y',full=True)),
    ('接受', lambda: make_call('g','other')),
    ('拒绝', lambda: make_call('g','other',loan_domain='p')),
    ('下游不受影响', lambda: private_sources({'a'}, {'a'})),
    ('破坏兼容', lambda: private_sources(set(), {'a'})),
    ('接受', lambda: handoff(worker=False, slots=LOCAL_RC, result=LOCAL_RC)),
    ('拒绝', lambda: handoff(worker=True, slots=(), result=LOCAL_RC)),
    ('接受', lambda: final_store('call', updates=('call',))),
    ('拒绝', lambda: final_store('call', updates=('inner',))),
    ('拒绝', lambda: final_store('inner', updates=('call',))),
    ('接受', lambda: exit_path('Txn','success',crosses_lane=True,transferred=True)),
    ('接受，调用 `abandon`', lambda: exit_path('Txn','none',crosses_lane=True)),
    ('拒绝', lambda: exit_path('Txn','unknown',crosses_lane=True)),
    ('接受，放弃剩余项', lambda: for_exit('none',current_consumed=False)),
    ('接受，放弃剩余项', lambda: for_exit('cancel')),
    ('接受，放弃剩余项', lambda: for_exit('unwind')),
    ('拒绝', lambda: for_exit('unknown')),
    ('拒绝', lambda: for_exit('break',count=1)),
    ('接受', lambda: for_exit('break',transferred=True)),
    ('拒绝', lambda: for_exit('break',transferred=True,current_consumed=False)),
]


# Single fault controls. Mutants are called only with the relevant rule
# disabled. No baseline test reads the expected label from these controls.
MUTANTS = [
    ('450 no default', CASES[450], lambda: method(R_ITEMS,'W',default_whole=False)),
    ('453 omit Sync', CASES[453], lambda: private_change(*LOST_SYNC, include_sync=False)),
    ('454 skip demand', lambda: factory(SINGLE, caller=()),
     lambda: factory(SINGLE, caller=(), check_demand=False)),
    ('454 skip body', lambda: factory(OLD_WRITE),
     lambda: factory(OLD_WRITE, check_body=False)),
    ('458 omit Sync', CASES[458],
     lambda: place(owner_traits=traits(['i32']), value='Cell', check_sync=False)),
    ('459 omit Sync', CASES[459], lambda: shared_workers('Cell', check_shared=False)),
    ('460 omit drop', lambda: handoff(slots=(('i32','Rc'),)),
     lambda: handoff(slots=(('i32','Rc'),), drop_checked=False)),
    ('460 result only', CASES[460], lambda: handoff(slots=LOCAL_RC, slots_checked=False)),
    ('461 local lane', CASES[461], lambda: final_store('inner', check_final=False)),
    ('463 no writes', CASES[463], lambda: put_owner('g','g',{}, check_owner=False)),
    ('463 direct only', lambda: put_owner('g','b',{'b':('g',)}),
     lambda: put_owner('g','b',{'b':('g',)}, deep=False)),
]


# Store expected pairs for these tests, since deleting a positive rule can
# also cause erroneous rejection, and losing a cleanup action can drop a value.
V09_MUTANTS = [
    ('454 no fresh access', CASES[454], lambda: factory(RING, fresh_rights=False), '接受', '拒绝'),
    ('454 follow links', V09[2][1],
     lambda: factory((('alloc','n'),('W','n->old')), follow_links=True), '拒绝','接受'),
    ('454 no loan check', V09[3][1],
     lambda: factory((('alloc','n'),('borrow','n'),('W','n')), check_loans=False), '拒绝','接受'),
    ('455 formal buckets', CASES[455], lambda: make_call('g','g',merge=False), '拒绝','接受'),
    ('456 omit hidden loans', CASES[456],
     lambda: private_sources({'a'},{'b'},include_dependencies=False), '破坏兼容','下游不受影响'),
    ('460 skip boundary', CASES[460], lambda: handoff(slots=LOCAL_RC,check_boundary=False), '拒绝','接受'),
    ('461 ignore updates', V09[15][1],
     lambda: final_store('call',updates=('inner',),check_updates=False), '拒绝','接受'),
    ('462 ban external loans', CASES[462], lambda: final_store('call',blanket=True), '接受','拒绝'),
    ('469 rollback implies failure', CASES[469],
     lambda: exit_path('Txn','success',crosses_lane=True,rollback_is_failure=True),
     '拒绝','接受，调用 `abandon`'),
    ('470 no forwarding', CASES[470], lambda: for_exit('none',forward=False),
     '接受，放弃剩余项','清理遗漏'),
    ('471 skip iterator', CASES[471], lambda: for_exit('break',check_iterator=False), '拒绝','接受'),
    ('471 break implies failure', CASES[471], lambda: for_exit('break',break_is_failure=True),
     '拒绝','接受，放弃剩余项'),
]


def run():
    if not __debug__:
        raise RuntimeError('Run without -O')
    data = Path(__file__).with_name('zil_scope.md').read_bytes()
    assert sha256(data).hexdigest() == 'd3cf34dbb518b8ed92d2dd5caa2fa1c13d941eea74426b64bfb285bd778ad507'
    lines = data.decode().splitlines()
    start = lines.index('## 12. 判例') + 1
    end = next(i for i in range(start, len(lines)) if lines[i].startswith('## '))
    rows = [i + 1 for i in range(start, end) if lines[i].startswith('|')][2:]
    assert rows == sorted(CASES)
    failed = []
    print('行号\t类别\t程序\t规范结果\t模型结果\t核对')
    for n in rows:
        program, expected, reason = [x.strip() for x in lines[n-1].strip('|').split('|')]
        actual = verdict(CASES[n])
        if actual != expected:
            failed.append(n)
        kind = ('控制流' if n in {447,448,449} else '动态' if n == 465
                else '合同' if n in range(452,458) else '静态')
        print(n, kind, program, expected, actual, '✓' if actual == expected else '×', sep='\t')
    assert not failed, failed
    for i, (expected, f) in enumerate(CONTROLS):
        assert verdict(f) == expected, i
    for i, (expected, f) in enumerate(ADJACENT):
        assert verdict(f) == expected, i
    for i, (expected, f) in enumerate(V09):
        assert verdict(f) == expected, i
    for name, reference, mutant in MUTANTS:
        actual, weak = verdict(reference), verdict(mutant)
        assert (actual,weak) in {('破坏兼容','下游不受影响'),('拒绝','接受')}, name
        print(name, actual, weak, sep='\t')
    for name, reference, mutant, expected, altered in V09_MUTANTS:
        results = verdict(reference), verdict(mutant)
        assert results == (expected, altered) and expected != altered, (name, results)
        print(name, *results, sep='\t')
    print(f'{len(rows)} rows matched, {len(CONTROLS)+len(ADJACENT)} old controls, '
          f'{len(V09)} new controls, {len(MUTANTS)+len(V09_MUTANTS)} mutants distinguished')


if __name__ == '__main__':
    run()
