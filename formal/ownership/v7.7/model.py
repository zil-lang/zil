"""Two semantics for a finite ZIL core. Run without -O, Python 3.10+."""
from itertools import product
from collections import Counter


class Violation(Exception):
    pass


def check(p, reason):
    if not p:
        raise Violation(reason)


# Targets: a,b are Node pointers with possibly equal domain parameters.
# c,e are pointers loaded from a two-element vector v at i,j.
# u is an owned vector (always distinct from v). X,Y are frozen loans.
# Access commands are (r|w|R|W, root, field); upper case opens a loan.
# ('end',) pops a loan. Tests are guards on the rest of the straight-line body.
def static(code, mutant=''):
    handles = dict(a='a', b='b', c='c', e='e', u='u')
    apart = set()
    loans = {}
    for op, *args in code:
        if op == 'ne':
            apart.add(('a','b'))
        elif op == 'ij':
            apart.add(('i','j'))
            if mutant == 'propagate-index':
                apart.add(('c','e'))
        elif op == 'redirect':
            if mutant != 'stale-guard':
                handles['b'] = handles['a']  # SSA: no new proof on the new b
        elif op == 'end':
            check(loans, 'end')
            loans.popitem()
        else:
            name, f = args
            write = op.lower() == 'w'
            chain = ()
            if name in ('X','Y'):
                check(name in loans, 'dead borrow')
                root, pre, mut, parents = loans[name]
                check(not write or mut, 'read-only')
                chain = parents + (name,)
            else:
                root, pre = handles[name], ()
            path = pre + (() if not f else tuple(f.split('.')))
            # Normalize the union before comparing prefixes.
            if 'tag' in path and mutant != 'union':
                path = path[:path.index('tag')+1]
            for k, (other, old, ow, ancestors) in loans.items():
                if k in chain:
                    continue
                if (other == 'u') != (root == 'u'):
                    continue
                if tuple(sorted((other,root))) in apart:
                    continue
                separate = False
                for x,y in zip(path,old):
                    if x != y:
                        separate = ({x,y} != {'i','j'} or ('i','j') in apart)
                        break
                if not separate:
                    check(name not in ancestors and not write and not ow, 'conflict')
            if op.isupper():
                check(len(loans) < 2, 'loan register bound')
                loans['XY'[len(loans)]] = root,path,write,chain


NODE = {'': set(range(6)), 'edges': {0}, 'dist': {1},
        'pair': {2,3}, 'pair.x': {2}, 'pair.y': {3},
        'tag.L': {4,5}, 'tag.R': {4,5}, 'tag': {4,5}}


def dynamic(code, env):
    # Supports both equal and different domains, arbitrary slot sharing.
    # A number denotes the concrete allocation; u has its own two cells.
    b,vi,vj,i,j = env
    m = dict(a=0,b=b,c=(vi,vj)[i],e=(vi,vj)[j],u=3)
    stack = []
    heap = {(s,t): 0 for s in range(4) for t in range(6)}
    for op, *args in code:
        if op == 'ne':
            if m['a'] == m['b']:
                return
        elif op == 'ij':
            if i == j:
                return
        elif op == 'redirect':
            m['b'] = m['a']
        elif op == 'end':
            check(stack, 'loan underflow')
            stack.pop()
        else:
            name, f = args
            wr = op in ('w','W')
            ancestor = -1
            if name in 'XY':
                ancestor = 'XY'.index(name)
                check(ancestor < len(stack), 'expired reference')
                addr, mut, _, base, shape = stack[ancestor]
                check(mut or not wr, 'write via ^')
                full = '.'.join(filter(None,(shape,f)))
            else:
                base, full = m[name], f
            if base == 3:
                sel = {'i':{i},'j':{j},'':{0,1}}[full]
            else:
                sel = NODE[full]
            cells = {(base,t) for t in sel}
            if ancestor >= 0:
                check(cells <= addr, 'out of range')
            # Follow actual authorizing edges, without static proofs.
            def from_loan(n, k):
                while n >= 0:
                    if n == k:
                        return True
                    n = stack[n][2]
                return False
            for k,(held,w,_,_,_) in enumerate(stack):
                if not from_loan(ancestor,k) and cells & held:
                    check(not (w or wr or (ancestor >= 0 and from_loan(k,ancestor))),
                          'collision')
            if op in ('R','W'):
                stack.append((cells, wr, ancestor, base, full))
            else:
                for c in cells:
                    heap[c] += int(wr)


# Owner fragment. g,h are independently initialized instances, z starts empty.
# A,B are non-owning handles. L is a reference derived from A. The events
# include every last use; a live handle has a future use before redefinition.
def owner_check(code, mutant=''):
    env = {'g': 0, 'h': 1}
    ptr = {'A': 0, 'B': 1}
    loan = None
    future = set()
    live = []
    for op in reversed(code):
        live.append(future.copy())
        if op[0] == 'p':
            future.discard(op[1])
        if op[0] == 'r':
            future.add(op[1])
        if op == 'borrow':
            future.add('A')
    for op, after in zip(code,reversed(live)):
        def own(x):
            check(x in env, 'moved/uninitialized')
            return env[x]
        def destroy(x):
            d = own(x)
            check(mutant == 'no-extension' or loan != d, 'derived loan active')
            check(all(ptr[u] != d for u in after), 'future use')
            del env[x]
        if op[0] == 'm':
            s,t = op[1:]
            d = own(s)
            if t in env:
                destroy(t)
            env[t] = d
            del env[s]
        elif op[0] == 'd':
            destroy(op[1])
        elif op[0] == 'p':
            ptr[op[1]] = own(op[2])
        elif op[0] == 'r':
            check(own(op[2]) == ptr[op[1]], 'wrong identity')
        elif op == 'swap':
            env['g'],env['h'] = own('h'),own('g')
        elif op == 'exchange':
            check('z' not in env, 'must bind fresh')
            env['z'],env['g'] = own('g'),own('h')
            del env['h']
        elif op == 'borrow':
            check(loan is None and ptr['A'] in env.values(), 'no permission')
            loan = ptr['A']
        elif op == 'use':
            check(loan is not None, 'no loan')
        elif op == 'end':
            check(loan is not None, 'end')
            loan = None
        else:
            raise ValueError(op)


def owner_run(code, unused):
    # Concrete records and a separate allocation table. A dead record's
    # address remains in any stale pointers, so reads can detect use-after-free.
    heap = {17: [7], 51: [13]}
    vars = {'g':17,'h':51,'z':None}
    handles = {'A':17, 'B':51}
    view = None
    def load(x):
        p = vars[x]
        check(p in heap, 'uninitialized')
        return p
    def drop(x):
        p = load(x)
        check(p != view, 'destruction with outstanding reference')
        del heap[p]
        vars[x] = None
    for op in code:
        if op.startswith('m'):
            v = load(op[1])
            if vars[op[2]] is not None:
                drop(op[2])
            vars[op[2]] = v
            vars[op[1]] = None
        elif op.startswith('d'):
            drop(op[1])
        elif op.startswith('p'):
            handles[op[1]] = load(op[2])
        elif op.startswith('r'):
            v = handles[op[1]]
            check(v in heap and v == load(op[2]), 'stale read')
            _ = heap[v][0]
        elif op == 'swap':
            vars['h'],vars['g'] = load('g'),load('h')
        elif op == 'exchange':
            old = load('g')
            vars['g'] = load('h')
            vars['h'] = None
            vars['z'] = old
        elif op == 'borrow':
            view = handles['A']
            check(view in heap, 'dangling')
        elif op == 'use':
            check(view in heap, 'dangling')
            _ = heap[view][0]
        elif op == 'end':
            view = None
        else:
            raise ValueError(op)
        addresses = [v for v in vars.values() if v is not None]
        check(len(set(addresses)) == len(addresses) == len(heap), 'lost owner')


ENVS = list(product(range(3),range(3),range(3),range(2),range(2)))
def programs():
    nodes = tuple(NODE)
    paths = list(product('ab',nodes)) + [('c','dist'),('e','dist'),
                                          ('u','i'),('u','j'),('u','')]
    for tests in [(),(('ne',),),(('ij',),),(('ne',),('redirect',)),
                  (('ne',),('ij',))]:
        for l,p,r,q in product('RW',paths,'rwRW',paths):
            yield tests + ((l,*p),(r,*q))
    for a,b,c,p,q in product('RW','RW','rw',('','pair','dist'),
                             ('','pair','pair.x','pair.y','dist')):
        # Only well-shaped projections for a whole-node or pair reborrow.
        suffixes = {'':nodes,'pair':('','x','y'),'dist':('',)}[p]
        for f,via in product(suffixes,('a','b','X')):
            if via == 'X' and q not in suffixes:
                continue
            pair = ((a,'a',p),(b,'X',f))
            yield pair + ((c,via,q),)
            yield pair + (('end',),(c,via,q))
        if q == '':
            for f in suffixes:
                yield ((a,'a',p),(b,'X',f),(c,'Y',''))


OPS = ('mgz','mzg','mgh','mhg','dg','dh','dz','swap','exchange',
       'pAg','pAh','rAg','rAh','rAz','rBh','borrow','use','end')


def sweep(codes, checker, interp, inputs, mutant=''):
    n = Counter(total=0, accepted=0, runs=0, violations=0)
    for code in codes:
        n['total'] += 1
        try:
            checker(code, mutant)
        except Violation:
            continue
        n['accepted'] += 1
        for env in inputs:
            n['runs'] += 1
            try:
                interp(code,env)
            except Violation as ex:
                n['violations'] += 1
                if mutant:
                    print('killed',mutant,code,env,str(ex))
                    return
                raise AssertionError((code,env)) from ex
    if mutant:
        raise AssertionError('surviving mutant ' + mutant)
    print(checker.__name__, dict(n))


if __name__ == '__main__':
    codes = list(programs())
    assert len(codes) == len(set(codes))
    sweep(codes,static,dynamic,ENVS)
    sweep((x for k in range(5) for x in product(OPS,repeat=k)),
          owner_check,owner_run,[None])
    for bad in ('propagate-index','stale-guard','union'):
        sweep(programs(),static,dynamic,ENVS,bad)
    sweep([('borrow','dg','use')],owner_check,owner_run,[None],'no-extension')
