# ZIL 所有权、借用与域模型示例指南

> 本指南对应 [`spec/scope.md`](../../spec/scope.md)（§1–§13）的示例与对照说明（非规范性指南）。
>
> - §14 中的「可运行验收示例」为完整源码（```` ```zil ```` / ```` ```zil-reject ````），由 CI 在 `O0` / `O2` 下自动编译、验证并执行。
> - §13 中的对照片段为省略外围类型定义的概念片段（```` ```zil-snippet ````），聚焦与 Rust 在所有权、域指针和布局模型上的结构差异。

---

## 13. 示例与 Rust 对照

### 13.1 双向链表（按键删除）

```zil-snippet
struct Node { val: i32, prev: Node@?, next: Node@? }
struct @List { head: Node@?, tail: Node@?, spare: Node@?, live: Pool<Node@> }

impl List {
    fn push_back(self~, v: i32) -> Key<@self.live> {
        let n = if let s? = self.spare {
            self.spare = s.next;
            s.val = v;
            s.prev = self.tail;
            s.next = Option.None;
            s
        } else {
            Node { val: v, prev: self.tail, next: Option.None }@
        };
        if let t? = self.tail { t.next = Option.Some(n); } else { self.head = Option.Some(n); }
        self.tail = Option.Some(n);
        return self.live.put(n);
    }

    fn remove(self~, k: Key<@self.live>) -> i32? {
        let n = self.live.remove(k)!;
        if let p? = n.prev { p.next = n.next; } else { self.head = n.next; }
        if let q? = n.next { q.prev = n.prev; } else { self.tail = n.prev; }
        n.next = self.spare;
        self.spare = Option.Some(n);
        return Option.Some(n.val);
    }
}
```

节点在活动链与空闲链之间移动，外部只持有键；先使键失效再摘链，旧键删不到复用后的节点。只在内部操作时不需要 `live`。

```rust
new_key_type! { struct Id; }
struct Node { val: i32, prev: Option<Id>, next: Option<Id> }
struct List { nodes: SlotMap<Id, Node>, head: Option<Id>, tail: Option<Id> }

impl List {
    fn push_back(&mut self, v: i32) -> Id {
        let n = self.nodes.insert(Node { val: v, prev: self.tail, next: None });
        match self.tail { Some(t) => self.nodes[t].next = Some(n), None => self.head = Some(n) }
        self.tail = Some(n);
        n
    }
    fn remove(&mut self, k: Id) -> Option<i32> {
        let n = self.nodes.remove(k)?;
        match n.prev { Some(p) => self.nodes[p].next = n.next, None => self.head = n.next }
        match n.next { Some(q) => self.nodes[q].prev = n.prev, None => self.tail = n.prev }
        Some(n.val)
    }
}
```

| | Rust | ZIL |
|---|---|---|
| 沿链访问 | 每跳校验槽号与代际 | 直接解引用，只在入口校验键 |
| 身份 | 同一键类型可在不同 `SlotMap` 间混用 | `Key<@self.live>` 绑定实例 |
| 代码量 | 更短，空闲表由库管理 | 手写空闲链 |

**结论：** 性能与身份小幅优势，语法略逊。

### 13.2 本轮与跨轮

```zil-snippet
fn serve(reqs: [Request]^) {
    for r in reqs {
        let ast = parse(r.body^);        // parse 返回 Ast@，本轮析构并复用内存
        respond(ast);
    }
}

batch: {
    var roots: Vec<Node@batch> = Vec.<Node@batch>.new();
    for x in xs {
        let a: Node@batch = ring();
        a.v = x;
        roots.push(a);
    }
    process(roots^);
}
```

```rust
fn serve(reqs: &[Request]) {
    let mut bump = Bump::new();
    for r in reqs {
        let ast = parse(&bump, &r.body);   // fn parse<'b>(b: &'b Bump, s: &str) -> &'b Ast<'b>
        respond(ast);
        bump.reset();
    }
}

struct Node<'b> { v: Cell<i32>, next: Cell<Option<&'b Node<'b>>> }

fn ring<'b>(b: &'b Bump) -> &'b Node<'b> {
    let a: &Node = b.alloc(Node { v: Cell::new(1), next: Cell::new(None) });
    let c: &Node = b.alloc(Node { v: Cell::new(2), next: Cell::new(Some(a)) });
    a.next.set(Some(c));
    a
}

let bump = Bump::new();
let mut roots: Vec<&Node> = Vec::new();
for &x in xs { let a = ring(&bump); a.v.set(x); roots.push(a); }
process(&roots);
```

| | Rust | ZIL |
|---|---|---|
| arena | 手动创建，相关签名传 `&'b Bump` 与 `'b` | 无语法 |
| 每轮释放 | 手动 `reset()` | 自动 |
| 环 | 字段改为 `Cell` | 普通字段 |
| 析构 | bumpalo 默认不运行 `Drop` | 运行 |

**结论：明显优势。**

### 13.3 侵入式多链表

```zil-snippet
struct Task { run_next: Task@?, wait_next: Task@?, }
struct @Sched { run: Task@?, wait: Task@?, }

impl Sched {
    fn block(self~, t: Task@) {
        self.unlink_run(t);
        t.wait_next = self.wait;
        self.wait = Option.Some(t);
    }
}
```

```rust
struct Task { run_next: Option<TaskId>, wait_next: Option<TaskId> }
struct Sched { tasks: Vec<Task>, run: Option<TaskId>, wait: Option<TaskId> }

impl Sched {
    fn block(&mut self, t: TaskId) {
        self.unlink_run(t);
        self.tasks[t.0].wait_next = self.wait;
        self.wait = Some(t);
    }
}
```

`intrusive-collections` 内部用 unsafe，要写 `intrusive_adapter!`，节点须放在 `Box` 或 `Rc` 中。

**结论：小幅优势。** 无越界检查，身份带类型。

### 13.4 多图互连（`World` 作为值）

```zil-snippet
struct Node { edges: Vec<Node@>, }
struct Graph { roots: Vec<Node@>, }
struct @World { a: Graph, b: Graph, }

impl World {
    fn bridge(self~, x: Node@, y: Node@) {
        x.edges.push(y);
        y.edges.push(x);
    }

    fn move_to_b(self~, n: Node@) {
        self.a.roots.retain(r => r != n);
        self.b.roots.push(n);
    }
}
```

```rust
struct World { edges: Vec<Vec<usize>>, a: Vec<usize>, b: Vec<usize> }

impl World {
    fn bridge(&mut self, x: usize, y: usize) {
        self.edges[x].push(y);
        self.edges[y].push(x);
    }
    fn move_to_b(&mut self, n: usize) {
        self.a.retain(|&i| i != n);
        self.b.push(n);
    }
}
```

| | Rust（下标） | ZIL |
|---|---|---|
| 可移动、可返回 | 可 | 可 |
| 节点 | 字段按数组拆开或集中到 `Vec<Node>` | 普通结构，直接链接 |
| 访问 | 越界检查 | 直接解引用 |
| 身份 | 下标可跨 World 混用 | 绑定域 |

引用式写法（GhostCell、`Rc<RefCell>`）要么装不进可返回的结构，要么付引用计数与运行时借用标志。

**结论：小幅优势。**

### 13.5 请求引用配置

```zil-snippet
fn handle(conf: Config^, req: Request) {
    if let root? = conf.root {
        let top = ReqNode { cfg: root, parent: Option.None }@;
        process(req, top);
    }
}
```

```rust
struct ReqNode<'a> { cfg: &'a CfgNode, parent: Option<&'a ReqNode<'a>> }

fn handle(conf: &Config, req: Request) {
    if let Some(root) = &conf.root {
        let top = ReqNode { cfg: root, parent: None };
        process(req, &top);
    }
}
```

**结论：持平。** Rust 靠协变把两个寿命合为一个 `'a`。

### 13.6 遍历、修改与增长

```zil-snippet
struct Edge { to: Node@, w: i64, label: String, }
struct Node { dist: i64, edges: Vec<Edge>, inbox: Vec<(Node@, usize)>, }

fn relax(n: Node@) {
    for e in n.edges^ {
        e.to.dist = min(e.to.dist, n.dist + e.w);
    }
}

fn expand(n: Node@) {
    for e in n.edges^ {
        let fresh = Node.empty()@n;
        e.to.inbox.push((fresh, e.label.len()));
    }
}
```

- `relax` 逐边重读距离，自环可以改变下一条边的输入。
- `expand` 保留 `edges^`，在同一域安置节点，写目标的 `inbox`。允许自环和重边。
- 未证目标不同时写 `edges` 拒绝。去掉 `@n` 中的 `n` 也拒绝，因为新节点将属于本轮。

```rust
struct Edge { to: usize, w: i64, label: String }
#[derive(Default)]
struct Node { dist: i64, edges: Vec<Edge>, inbox: Vec<(usize, usize)> }

fn relax(g: &mut [Node], u: usize) {
    for e in &g[u].edges {
        g[e.to].dist = g[e.to].dist.min(g[u].dist + e.w);  // 切片的内建索引按字段区分，可编译
    }
}

fn expand(g: &mut Vec<Node>, u: usize) {
    g.reserve(g[u].edges.len());
    for i in 0..g[u].edges.len() {
        let fresh = g.len();
        g.push(Node::default());
        let ns = g.as_mut_slice();          // 每次增长后重新取切片、重新索引边
        let e = &ns[u].edges[i];
        ns[e.to].inbox.push((fresh, e.label.len()));
    }
}
```

引用式写法须把字段改为 `Cell`/`RefCell`，冲突在运行时检查。

Rust 下标版 `relax` 能编译，仅限于直接索引裸切片：参数换成 `&mut Vec<Node>`，或把更新抽成接收整个节点或整个图的辅助函数（`update(&mut g[v], d)`、`update(g, v, d)`），都报 E0502；辅助函数只能接收单个字段（`&mut g[v].dist`）。ZIL 中 `update(e.to, d)` 按摘要只写 `dist`，与 `edges^` 不冲突。

| | Rust（下标） | ZIL |
|---|---|---|
| `relax` | 裸切片上可边读边写其他字段；抽辅助函数受限；每次下标做越界检查 | 无此限制，无越界检查 |
| `expand` | 每轮增长后重新索引当前边，带越界检查 | 保留边的迭代器，直接安置并链接 |
| 节点身份 | 下标，节点随 `Vec` 扩容搬动 | 域指针，地址稳定 |

**结论：** `relax` 小幅优势；`expand` 小幅到中等优势，来自迭代器保持、稳定布局和直接链接，而非 Rust 无法表达。

### 13.7 固定容量 LRU

```zil-snippet
struct Entry { key: u32, val: Val, prev: Entry@?, next: Entry@?, }
struct @Lru { cap: usize, map: HashMap<u32, Entry@>, head: Entry@?, tail: Entry@?, }

impl Lru {
    fn get(self~, k: u32) -> Val^self? {
        let e: Entry@ = self.map.get(k^)!;
        self.touch(e);
        return Option.Some(e.val^);
    }

    fn put(self~, k: u32, v: Val) {
        if self.cap == 0 { return; }
        if let e? = self.map.get(k^) {
            e.val = v;
            self.touch(e);
        } else if self.map.len() < self.cap {
            let e = Entry { key: k, val: v, prev: Option.None, next: Option.None }@;
            self.map.insert(k, e);
            self.touch(e);
        } else if let t? = self.tail {
            self.map.remove(t.key^);
            t.key = k;
            t.val = v;
            self.map.insert(k, t);
            self.touch(t);
        }
    }
}
```

`touch` 把项移到表头。满额时改写尾项，最多安置 `cap` 个槽。分支沿用函数体的默认域，`Entry{…}@` 安置到 self。

```rust
struct Entry { key: u32, val: Val, prev: Option<usize>, next: Option<usize> }
struct Lru { cap: usize, map: HashMap<u32, usize>, ents: Vec<Entry>, head: Option<usize>, tail: Option<usize> }

impl Lru {
    fn get(&mut self, k: u32) -> Option<&Val> {
        let i = *self.map.get(&k)?;
        self.touch(i);
        Some(&self.ents[i].val)
    }
    fn put(&mut self, k: u32, v: Val) {
        if self.cap == 0 { return }
        if let Some(&i) = self.map.get(&k) {
            self.ents[i].val = v;
            self.touch(i);
        } else if self.ents.len() < self.cap {
            self.ents.push(Entry { key: k, val: v, prev: None, next: None });
            let i = self.ents.len() - 1;
            self.map.insert(k, i);
            self.touch(i);
        } else if let Some(t) = self.tail {
            let old = std::mem::replace(&mut self.ents[t].key, k);
            self.map.remove(&old);
            self.ents[t].val = v;
            self.map.insert(k, t);
            self.touch(t);
        }
    }
}
```

常用的 `lru` crate 为了性能，内部用裸指针和 unsafe。

**结论：** 相对安全的下标版，小幅优势；相对 `lru` crate，性能相当且不用 unsafe。

### 13.8 存储回调与同步重入

```zil-snippet
struct Bus {
    hooks: Vec<Box<dyn Fn^(u8) -> () with @b~>>,   // 闭包类型各异，显式装箱
    log: Vec<String>,
}

fn wire(b: Bus@) {
    b.hooks.push(box_new.<dyn Fn^(u8) -> ()>(d => {
        b.log.push(format("enter{}", d));
        if d > 0 { dispatch(b, d - 1); }
    }));
    b.hooks.push(box_new.<dyn Fn^(u8) -> ()>(d => { b.log.push(format("exit{}", d)); }));
}

fn dispatch(b: Bus@, d: u8) {
    for h in b.hooks^ { h(d); }
}
```

```rust
struct Bus { hooks: Vec<Box<dyn Fn(&Bus, u8)>>, log: RefCell<Vec<String>> }

fn wire(b: &mut Bus) {
    b.hooks.push(Box::new(|b, d| {
        b.log.borrow_mut().push(format!("enter{d}"));
        if d > 0 { dispatch(b, d - 1) }
    }));
    b.hooks.push(Box::new(|b, d| b.log.borrow_mut().push(format!("exit{d}"))));
}

fn dispatch(b: &Bus, d: u8) { for h in &b.hooks { h(b, d) } }
```

Rust 也可以把注册表与日志拆成两个值，回调签名改为 `Fn(&Hooks, &mut Vec<String>, u8)`，从而去掉 `RefCell`。

| | Rust | ZIL |
|---|---|---|
| 回调访问总线 | 不能捕获，改签名传上下文 | 捕获域指针，调用时借权 |
| `log` | `RefCell`，或拆开结构 | 普通字段 |
| 分发中注册 | 编译期拒绝 | 编译期拒绝 |

**结论：小幅优势。**

### 13.9 借用字段与自引用

```zil-snippet
struct Parser { src: Str, pos: usize, }

impl Parser {
    fn word(self~) -> Str? {
        let rest = self.src[self.pos..].trim_start();
        let w = rest.split_whitespace().next()!;
        self.pos = self.src.len() - rest.len() + w.len();
        return Option.Some(w);
    }
}

struct Doc { text: Box<Str>, words: Vec<Str>, }

fn parse(text: Box<Str>) -> Doc {
    var d = Doc { text, words: Vec.<Str>.new() };
    for w in d.text.split_whitespace() { d.words.push(w); }
    return d;
}
```

- `Doc` 可整体移动，因为 `Box<Str>: StableAddr`（`spec/scope.md §6.1`）。依赖存续期间，来源不得改写、替换、移出或拆散。
- 先析构 words，后析构 text。

```rust
struct Parser<'s> { src: &'s str, pos: usize }
impl<'s> Parser<'s> {
    fn word(&mut self) -> Option<&'s str> { /* 同上 */ }
}

type Words<'a> = Vec<&'a str>;
self_cell!(struct Doc { owner: Box<str>, #[covariant] dependent: Words, });

fn parse(text: Box<str>) -> Doc {
    Doc::new(text, |t| t.split_whitespace().collect())
}
```

Rust 不用宏时可存 `Vec<Range<usize>>`，每次使用再切片。

**结论：** Parser 持平，Rust 只多声明一个 `'s`。Doc 中等优势：Rust 要么用宏库（访问器、闭包构造、不能直接改字段），要么放弃借用、改存区间。

### 13.10 同时修改两个对象

```zil-snippet
swap(a.name, b.name);
if a != b { merge(a.items~, b.items~); }
if i != j { transfer(v[i]~, v[j]~); }
```

```rust
// a、b 可能是同一对象：Rust 不能同时取得 &mut a.name 与 &mut b.name
if let Ok([x, y]) = v.get_disjoint_mut([i, j]) {
    std::mem::swap(&mut x.name, &mut y.name);
    transfer(x, y);
}
```

**结论：** 下标场景持平；对可能相同的两个对象做交换，小幅优势。

### 13.11 字段并行

```zil-snippet
let root = g.root;
let a = go sum_weights(root);
let b = go reset_marks(root);
let total = a.wait();
b.wait();
```

两者共享读边表，前者读权重，后者写标记。若前者也读标记则拒绝。

```rust
struct Graph { weights: Vec<i64>, marks: Vec<bool>, edges: Vec<Vec<usize>> }
std::thread::scope(|s| {
    let (e, w, m) = (&g.edges, &g.weights, &mut g.marks);
    s.spawn(move || sum_weights(e, w));
    s.spawn(move || reset_marks(e, m));
});
```

Rust 用 `rayon::join` 写法相同。

**结论：中等优势。** Rust 要么把节点数组拆成按字段的数组，要么从每个节点拆出字段借用、另建临时引用表，要么把标记改为原子类型；ZIL 保持节点布局，由字段摘要证明分离。

### 13.12 并行构造后互连

```zil-snippet
struct @Graph { nodes: Vec<Node@>, }

fn build(g: Graph~, a: Part^, b: Part^) {   // g~ 提供安置权，拆成两个互斥子段随任务转交
    let l = go { @g { load(a) } };          // load 返回 Vec<Node@>
    let r = go { @g { load(b) } };
    let (xs, ys) = (l.wait(), r.wait());    // 子段归还，xs、ys 已是 Vec<Node@g>
    link(xs^, ys^);
    g.nodes.extend(xs);
    g.nodes.extend(ys);
}
```

```rust
let (xs, ys) = rayon::join(|| load(a), || load(b));   // 各自 Vec<Node>，边为局部下标
let off = xs.len() as u32;
let mut nodes = xs;
nodes.extend(ys.into_iter().map(|mut n| { for e in &mut n.edges { *e += off } n }));
link(&mut nodes, off);
```

Rust 也可以预先划分下标段，或在下标中留一位标明来源段，从而免去逐边重编号；代价是要先知道各部分大小、多一遍计数，或每次访问多一步解码。改成每个线程一个 arena、用引用组图也不行：跨线程返回 `&Node` 要求 `Node: Sync`，而后续互连所需的 `Cell`/`RefCell` 都不是 `Sync`。

**结论：中等优势。** ZIL 不需预知大小，保持带类型的指针，拼接为 O(1)，不搬节点。分段领取、任务等待、`link` 与 `extend` 两边都要付出，须分开计量；需要整体成败时按 §8.2 套外层并入块。

### 13.13 紧凑图

```zil-snippet
struct Node { val: i64, prev: Node@?, next: Node@?, }   // 普通域 24 字节，紧凑域 16 字节
struct @Graph: u32 { head: Node@?, }

fn sum(g: Graph^) -> i64 {
    var s: i64 = 0;
    var cur = g.head;
    while let n? = cur { s += n.val; cur = n.next; }
    return s;
}
```

```rust
#[derive(Clone, Copy)] struct NodeId(NonZeroU32);       // Option<NodeId> 才是 4 字节
struct Node { val: i64, prev: Option<NodeId>, next: Option<NodeId> }   // 16 字节
struct Graph { nodes: Vec<Node>, head: Option<NodeId> }

fn sum(g: &Graph) -> i64 {
    let (mut s, mut cur) = (0, g.head);
    while let Some(id) = cur {
        let n = &g.nodes[id.0.get() as usize - 1];
        s += n.val;
        cur = n.next;
    }
    s
}
```

| | Rust | ZIL |
|---|---|---|
| 节点大小 | 16 字节（手工 `NonZeroU32` 编码） | 16 字节，类型不变 |
| 访问 | 越界检查，手工减一 | 基址 + 偏移 |
| 身份 | 下标可以跨图混用 | 域指针绑定域 |
| 增长 | `Vec` 扩容搬动全部节点 | 地址段按需提交，不搬动 |
| 容量 | 按元素计数 | 按字节窗口计数 |

**结论：中等优势。** 节点大小相同；总内存须另计 ZIL 的地址窗口、已提交页与分段，以及 Rust `Vec` 的扩容余量。同一 `Node` 定义在普通域与紧凑域间通用。

### 13.14 必须提交的事务

```zil-snippet
impl Linear for Txn {
    fn abandon(self) { self.conn.rollback(); }
}

fn transfer(db: Db~, a: Acct, b: Acct) -> ()!DbError {
    let tx = db.begin()!;
    tx.debit(a, 10)!;          // 失败时传播，tx 走 abandon
    tx.credit(b, 10)!;
    tx.commit()!;              // 漏写此行则编译错误
    return ();
}
```

```rust
fn transfer(db: &mut Connection, a: Acct, b: Acct) -> rusqlite::Result<()> {
    let tx = db.transaction()?;
    debit(&tx, a, 10)?;
    credit(&tx, b, 10)?;
    tx.commit()               // 漏写此行：编译通过，Drop 时静默回滚
}
```

**结论：明显优势。** Rust 只有可丢弃类型，`#[must_use]` 只对未使用的返回值给出警告。`commit(self)` 失败时由其实现负责回滚；线性检查保证不遗漏，不保证提交成功。

---

## 14. 可运行验收示例（CI 自动执行）

### 14.1 自包含环状图 + 紧凑域 + `Pool<T>` / `Key<@p>`

```zil
struct Node {
    val: i64,
    next: Node@?,
}

struct @Ring: u32 {
    head: Node@?,
}

fn build_ring() -> Ring {
    var r = Ring { head: Option.None };
    let a = Node { val: 10, next: Option.None }@r;
    let b = Node { val: 32, next: Option.Some(a) }@r;
    a.next = Option.Some(b);
    r.head = Option.Some(a);
    return r;
}

pub fn main() -> i32 {
    let ring = build_ring();
    var sum: i64 = 0;
    ring.head match {
        Option.Some(a) => {
            sum = sum + a.val;
            a.next match {
                Option.Some(b) => { sum = sum + b.val; }
                Option.None() => { return 1; }
            };
        }
        Option.None() => { return 2; }
    };

    var pool = Pool.<i64>.new();
    let k = pool.put(sum);
    let got = pool.remove(k) match {
        Option.Some(v) => v,
        Option.None() => 0,
    };
    if got != 42 {
        return 3;
    }
    return 0;
}
```

### 14.2 跨池混用 `Key<@p>` 在编译期被独立核验器拒绝

```zil-reject
// expect-diag: E-SAFETY-SOLVE
pub fn main() -> i32 {
    var p1 = Pool.<i64>.new();
    var p2 = Pool.<i64>.new();
    let k1 = p1.put(10);
    p2.get(k1) match {
        Option.Some(v) => { return i32(v.*); }
        Option.None() => { return 0; }
    };
}
```

---

## 15. 四项目标

以下是设计层面的判断，须由编译器实现与基准测试验证。

| 目标 | 相对 Rust | 依据 | 验收方式 |
|---|---|---|---|
| 性能 | 突破 | 环状结构无引用计数、无运行时借用标志、无下标越界检查；迭代域自动复用内存；紧凑域 4 字节指针且不搬动；并入块 O(1) 拼接；按字段的 TBAA | 同工作量、同清理与错误合同下的吞吐、峰值内存、尾延迟 |
| 安全 | 突破 | 安全律与 Rust 借用规则同构，并把悬垂归入其中；图、回调、自引用不再需要 unsafe 或 `RefCell`；字段级冲突在编译期发现；可恢复分配；线性类型保证协议完成 | 完整实现、反例集、形式化论证与独立验证 |
| 语法 | 图、arena、自引用场景突破；普通代码持平 | 三种指针、一条安全律；具体代码没有生命周期参数，抽象代码只有域参数一种；默认域隐式；可移动的图容器无需额外语法 | 固定对照任务，比较代码量与演进时需改动的接口和调用点 |
| 编译 | 持平，跨包增量占优 | 过程内检查加递归分量摘要；域身份与权限擦除，只有寻址表示参与特化（d 个维度至多 `3^d` 种组合，只实例化实际用到的）；跨包以有效签名为准，库的函数体与私有字段修改只要不改变推导事实，就不触发下游借用重查 | 冷检查、构建、私有修改、跨包修改与不同布局组合的实测 |

Rust 持平或更好的地方：单一来源的短寿命借用两边相同；切片上的下标图同样能边遍历边改其他字段；`SlotMap` 这类库把空闲表管理得更省代码；下标数据与地址无关，可以直接序列化——ZIL 用紧凑域或下标也能做到。ZIL 多一个“域指针”的概念，但默认的域是隐式的，只在跨域、循环中跨轮安置、并行构造和紧凑布局时需要显式书写。
