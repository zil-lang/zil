"""Bounded checks for §7.3. Python 3.10+, no ZIL parser. Run without -O."""
from itertools import product
from dataclasses import dataclass, fields, replace

@dataclass(frozen=True)
class Api:
    send: bool = True
    sync: bool = True
    linear: bool = False
    needs_drop: bool = False
    stable_addr: bool = True
    alignment: int = 64
    byte_copy: bool = True
    copy: bool = True
    variance: tuple = ('invariant',)
    protected: tuple = ()
    # These two are clauses of explicit contracts (or their normalized defaults).
    # They are not additional inferred facts.
    escapes: tuple = ()
    drop_access: tuple = ()
    private_name: str = 'old'

def signature(api, ignore=''):
    return tuple(getattr(api,f.name) for f in fields(api)
                 if f.name not in (ignore, 'private_name'))

def signatures():
    a = Api()
    assert signature(a) == signature(replace(a, private_name='new'))
    changes = dict(send=False,sync=False,linear=True,needs_drop=True,
                   stable_addr=False,alignment=128,byte_copy=False,copy=False,
                   variance=('covariant',),protected=('a',),
                   escapes=('v',),drop_access=('N.x',))
    # Coordinates of the interface, not necessarily independently realizable types.
    for k,x in changes.items():
        b = replace(a, **{k:x})
        assert signature(a) != signature(b)
        assert signature(a,k) == signature(b,k)
    return len(changes)

# Public bodies with omitted contracts. p may denote the same runtime domain as r.
# handles = unencapsulated @p occurrences, sources = interval-only names,
# owners = self-bound identities whose authority follows owner mode.
def occurrences(ty):
    if not ty: return set(),set(),set()
    k,*args = ty
    if k == 'ptr': return {args[0]},set(),set()
    if k == 'src': return set(),{args[0]},set()
    if k == 'owner':
        # The instance's self identity is sealed. The remaining arguments,
        # if any, are independently visible external parameters.
        h,s,o = occurrences(tuple(['tuple'] + args[1:]))
        return h,s,o | {args[0]}
    h,s,o = set(),set(),set()
    for child in args:  # tuple, vector, optional, etc.
        hh,ss,oo = occurrences(child)
        h |= hh
        s |= ss
        o |= oo
    return h,s,o

def defaults(param, result, body=True):
    if not body: return {}
    i,_,_ = occurrences(param)
    r,_,_ = occurrences(result)
    return {**dict.fromkeys(r-i,'place'),**dict.fromkeys(i,'full')}

def interface_examples():
    p,r = ('ptr','p'),('ptr','r')
    assert defaults((),r) == {'r':'place'}
    assert defaults(('tuple',('vec',('opt',p)),('src','s')),r) == {
        'p':'full','r':'place'}
    assert defaults(('owner','self'),('owner','returned')) == {}
    assert defaults(('src','s'),('src','t')) == {}
    assert defaults(p,p) == {'p':'full'}
    assert defaults(p,r,False) == {}
    assert defaults(('owner','self',p),r) == {'p':'full','r':'place'}
    assert defaults(('src','s'),('ptr','s')) == {'s':'place'}
    assert defaults(('tuple',p,('src','p')),()) == {'p':'full'}
    assert defaults((),('src','r')) == {}
    assert defaults((),('owner','self')) == {}
    # Interface binding checks at implementation, boxing and conversion.
    for site in ('impl','box','convert'):
        def fits(need,limit,skip=''):
            return site == skip or need <= limit
        assert fits({'hooks^'}, {'hooks^','log~'})
        assert not fits({'log~'},set())
        assert fits({'log~'},set(),site)

# A new node b stores a pointer a or h in its link. "choice" denotes either.
# "saved" means a derived read loan of a is kept through the final write.
CASES = list(product(('a','h','choice'), (False,True), ('a','h','link'),
                     (False,True), ('none','read','full'), (False,True)))
def check(case, omit=''):
    link,same,target,saved,grant,old_read = case
    # Explicitly narrow @p in some cases, full represents the omitted default.
    # r always has placement. A p grant is a separate permission.
    if same and grant=='full' and old_read and omit!='join':
        return False
    nodes = {'a':{'new'}, 'h':{'old'},
             'link':{'a':{'new'},'h':{'old'},'choice':{'new','old'}}[link]}
    may = nodes[target]
    if omit=='follow' and target=='link':
        may = {'new'}
    if 'old' in may and grant!='full' and omit!='ambient':
        return False
    if 'new' in may and saved and omit!='loan':
        return False
    return True

def execute(case,branch):
    link,same,target,saved,grant,old_read = case
    # Concrete locations are (arena,slot), independently resolved at run time.
    h = (0 if same else 1,0)
    a,b = (0,1),(0,2)
    mem = {h:None,a:None,b:a if link=='a' or (link=='choice' and branch) else h}
    addr = dict(a=a,h=h,link=mem[b])[target]
    if addr==h and grant!='full': return 'unauthorized'
    if addr==(0,0) and old_read: return 'old-conflict'
    if addr==a and saved: return 'derived-conflict'
    mem[addr] = a
    return 'ok'

def factories():
    def violations(omit=''):
        return [(case,branch,execute(case,branch)) for case in CASES
                if check(case,omit) for branch in (False,True)
                if execute(case,branch)!='ok']
    assert not violations()
    mutants = {}
    for k in ('join','follow','ambient','loan'):
        errors = violations(k)
        assert errors
        mutants[k] = len(errors)
    # Two-phase ring with a fresh link, including caller's read of a distinct old slot.
    assert check(('a',True,'a',False,'none',True))
    # v0.9 §7.2 gives local access to the fresh slot. The former
    # place-only mutant rejects the last write. §12 #32 aliases p and r.
    assert not check(('a',True,'h',False,'full',True))
    assert check(('a',True,'h',False,'full',True), 'join')
    assert not {'place','write-new'} <= {'place'}
    return len(CASES),2*sum(map(check,CASES)),mutants

def escapes():
    for dest in ('container','closure','error','slot'):
        for actual,limit,live in product((0,1,2),repeat=3):
            # 0 ends with call, 1 with caller, 2 with surrounding scope.
            if actual <= limit <= live:
                assert actual <= live, dest
            if actual==2 and limit==live==0:
                assert actual>live  # omit body vs advertised bound
            if actual==limit==2 and live==0:
                assert actual>live  # omit caller check
    return 4*27

if __name__ == '__main__':
    if not __debug__: raise SystemExit('assertions required')
    interface_examples()
    print('changed signature coordinates:', signatures())
    print('factory programs, accepted concrete runs, mutant violations:', factories())
    print('escape combinations:', escapes())


def private_source():
    # Static client compiled using the old private dependency. A seven-fact
    # cache hit reuses it. The new body still typechecks in isolation.
    fields = ('a', 'b')
    total = accepted = unsafe_reuse = v09_unsafe = 0
    for before, after, update in product(fields, repeat=3):
        total += 1
        def check(source):
            return update != source
        def run():
            boxes = {'a': 41, 'b': 42}
            slice_pointer = boxes[after]
            boxes[update] = 43
            return slice_pointer in boxes.values()
        if check(before):
            accepted += 1
            if not run():
                unsafe_reuse += 1
                assert before != after
        old = Api(protected=(before,))
        new = Api(protected=(after,))
        if signature(old)==signature(new) and check(before) and not run():
            v09_unsafe += 1
        if check(after):  # precise dependency is available after invalidation
            assert run()
        assert not all(check(possible) for possible in fields)  # unknown private dependency
    assert (total, accepted, unsafe_reuse) == (8, 4, 2)
    assert v09_unsafe == 0
    return total, accepted, unsafe_reuse, v09_unsafe


if __name__ == '__main__':
    print('Doc (programs, cached accepts, stale without/with protected set):', private_source())

def hidden_mode():
    # A single public Box, protected by a privately held sibling loan.
    # X is the conditional interpretation admitting exclusive siblings.
    total = precise = conservative = stale = 0
    for before,after,client in product(('R','X'),repeat=3):
        total += 1
        def allowed(mode):
            return mode == client == 'R'
        def dynamic():
            writers = (after=='X') + (client=='X')
            return writers == 0
        # A presence-only interface protects the entire public field
        # against all accesses. All cases here contain such an access.
        if all(allowed(m) for m in ('R','X')):
            conservative += 1
            assert dynamic()
        if before == after and allowed(before):
            precise += 1
            assert dynamic()
        if allowed(before) and not dynamic():
            stale += 1
    assert (total,precise,conservative,stale)==(8,1,0,1)
    return total,precise,conservative,stale


def drops():
    # old loans and actual destructor need on x,y; 0 none, 1 read, 2 write.
    # No allocator conflicts, one arena. Full default additionally covers placement.
    patterns = list(product(range(3),repeat=2))
    total = precise = default = unsafe_empty = 0
    for held,body in product(patterns,repeat=2):
        total += 1
        def permits(bound):
            return all(max(a,b)<2 or min(a,b)==0 for a,b in zip(held,bound))
        def run():
            return not any((h==2 and a>0) or (h>0 and a==2)
                           for h,a in zip(held,body))
        if permits((2,2)):
            default += 1
            assert run()
        if permits(body):
            precise += 1
            assert run()
        if permits((0,0)) and not run(): unsafe_empty += 1
        # Interface refinement must validate the complete cleanup: both
        # explicit Drop and any implicit field and slot destructors.
        for bound in patterns:
            if all(a<=b for a,b in zip(body,bound)) and permits(bound):
                assert run()
    assert (total,precise,default,unsafe_empty)==(81,36,9,45)
    return total,precise,default,unsafe_empty


if __name__ == '__main__':
    print('hidden mode (total, precise reuse, conservative reuse, stale mutant):',
          hidden_mode())
    print('Drop (total, precise, default, unsafe empty mutant):', drops())
