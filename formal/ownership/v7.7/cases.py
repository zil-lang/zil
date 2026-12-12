"""Rule-level regression for the 42 rows of v7.7 §12. Run with Python 3.10+.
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
             local='lane', r='world', g='world', self='world')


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


def method(loan, receiver, summary=None):
    effects = [(receiver, ())] if summary is None else summary
    check(loan, *(Access(m, p, root='Self') for m, p in effects))


def contract(public, visible, fields):
    if public:
        need(set(fields) <= set(visible) | {'_'}, '，提示并入 `_`')


@dataclass(frozen=True)
class Signature:
    effects: frozenset
    accepts: frozenset
    traits: frozenset


def compare(old, new, body):
    need(body <= new.effects)
    if old == new:
        return '下游不受影响'
    if not (new.effects <= old.effects and old.accepts <= new.accepts
            and old.traits <= new.traits):
        return '破坏兼容'
    return '兼容'


# Only the traits used in these rows. The environment supplies the library facts.
AUTO = {'i32': {'Sync', 'Send'}, 'Cell': {'Send'}, 'Rc': set()}


def traits(fields, negative=()):
    return {'Sync', 'Send'}.intersection(*(AUTO[f] for f in fields)).difference(negative)


def private_change(fields1, fields2, body1, body2):
    # The opaque private field group is read-only in both exported declarations.
    def exported(fields, body):
        need(body <= set(fields))
        visible_effect = {'_^' for _ in body}
        sig = Signature(frozenset({'_^'}), frozenset(), frozenset(traits(fields.values())))
        need(visible_effect <= sig.effects)
        return sig, visible_effect
    old, _ = exported(fields1, body1)
    new, effect = exported(fields2, body2)
    return compare(old, new, effect)


def place(*, owner_traits=(), value='i32', declared=(), external=(),
          base_align=64, align=4, mode='~'):
    need(mode == '~')
    need(set(external) <= set(declared))
    need(set(owner_traits) <= AUTO[value])
    need(align <= base_align)


def cross_thread(fields, owner_mode, effect, ty):
    need('Sync' in traits(fields) if owner_mode == '^' else 'Send' in traits(fields))
    need(effect == 'R' or owner_mode == '~')
    need(('Sync' if effect == 'R' else 'Send') in AUTO[ty])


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


def exit_path(ty, edge):
    live = obligations(ty)
    exceptional = edge in {'!err', 'return err', 'none', 'cancel', 'unwind'}
    need(not live or exceptional)
    cleanup = []
    while live:
        cleanup.append('abandon')
        live -= 1
    if cleanup:
        return '接受，调用 ' + '、'.join(f'`{c}`' for c in cleanup)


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


# The row keys only identify test inputs. No expected verdicts are encoded here.
CASES = {
    420: lambda: place_result(CALL, 'r', direct='r', exact=True),
    421: lambda: place_result(CALL, 'call', direct='blk'),
    422: lambda: wrap(CALL, 'blk', 1),
    423: lambda: place_result(CALL + LOOP, 'call'),
    424: lambda: store(infer(CALL + LOOP), 'call'),  # crossing the backedge
    425: lambda: place_result(METHOD + [('block', None, None)], 'self', exact=True),
    426: lambda: place_result(METHOD + LOOP, 'self', exact=True),
    427: lambda: place_result(METHOD + [('closure', None, None)], 'self', exact=True),
    428: lambda: place_result(CALL + LOOP, 'r', direct='r', exact=True),
    429: lambda: owner_case('move', 'read b'),
    430: lambda: owner_case('assign', 'read g'),
    431: lambda: owner_case('derive', 'forget h', 'end'),
    432: lambda: check(R_EDGES, Access('W', ('dist',), slot='b')),
    433: lambda: check(R_EDGES, Access('W', ('edges',), slot='b')),
    434: lambda: check(R_EDGES, Access('W', (), root='Allocator'),
                       Access('W', (), slot='new'), facts={('new', 'a')}),
    435: lambda: check(Access('R', ('[0]',), root='Vec'), Access('W', (), root='Vec')),
    436: lambda: indexed(False, IJ),
    437: lambda: indexed(True, IJ),
    438: lambda: check(Access('W', ('f',), 'p'), Access('W', ('f',), 'q')),
    439: lambda: place(external={'s'}, declared=set()),
    440: lambda: place(mode='^'),
    441: lambda: store('lane', 'g', True),
    442: lambda: publish([('@', 'lane', 'g'), ('^', 'local', 'g')], 'g', 'lane'),
    443: lambda: joined({'left': 'ok', 'right': 'ok'}, False, outer=False),
    444: lambda: joined(JOIN, False),
    445: lambda: joined(JOIN, True),
    446: lambda: method(R_ITEMS, 'W'),
    447: lambda: method(R_ITEMS, 'W', [('W', ('stats',))]),
    448: lambda: private_change({'a':'i32'}, {'a':'i32','b':'i32'}, {'a'}, {'b'}),
    449: lambda: compare(OLD, NARROW, {'_^'}),
    450: lambda: place(owner_traits=traits(['i32']), value='Cell'),
    451: lambda: cross_thread(['i32'], '^', 'W', 'Cell'),
    452: remove_twice,
    453: lambda: store('compact_a', 'compact_b', True),
    454: lambda: exit_path('Txn', 'tail'),
    455: error_returns,
    456: lambda: exit_path(('Box', 'Txn'), 'tail'),
    457: lambda: dispatch({'s'}, [('s', 'Fn'), ('s', 'Fn')]),
    458: lambda: place(base_align=64, align=128),
    459: lambda: sibling('[u8;16]'),
    460: lambda: contract(True, {'stats'}, {'hidden'}),
    461: lambda: destructor({'g'}, {'g'}),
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


def run():
    if not __debug__:
        raise RuntimeError('Run without -O')
    data = Path(__file__).with_name('zil_scope.md').read_bytes()
    assert sha256(data).hexdigest() == '566fc94b4de3f971729680b13130a7b8277479e17bd7cec4e5e72265c89daabf'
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
        kind = ('控制流' if n in {443,444,445} else '动态' if n == 452
                else '合同' if n in {448,449} else '静态')
        print(n, kind, program, expected, actual, '✓' if actual == expected else '×', sep='\t')
    assert not failed, failed
    for i, (expected, f) in enumerate(CONTROLS):
        assert verdict(f) == expected, i
    print(f'{len(rows)} rows matched, {len(CONTROLS)} controls passed')


if __name__ == '__main__':
    run()
