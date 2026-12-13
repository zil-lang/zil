# ZIL 所有权、借用与域模型（终态设计 v0.13）

示例按小节独立，省略无关定义。Rust 对照取当前最好的安全写法（stable Rust 与常用库）。

---

## 1. 概览

- **域就是作用域（scope）**：`{}`、函数、循环、单次迭代、语句、闭包、结构实例。值归域所有，离域时析构。
- **三种指针**：`T^` 共享借用，`T~` 独占借用，`T@p` 域指针。裸指针 `T^&`、`T~&` 只供 unsafe 与外部接口（§4.4）。
- **一条安全律**：读期间不变，写期间独占（§4）。
- **按需付费**（§3.2）：域指针不带引用计数、运行时借用标志、锁或代际检查；分配与索引照常检查。
- **接口以签名为准**：包内按函数体推导访问摘要；跨包只认有效签名（§7.3）。

---

## 2. 符号

前缀表示值运算，后缀表示指针、投影或控制。类型写法与表达式一致：若 `x: T`，则 `x^: T^`。

### 2.1 类型

| 类型 | 含义 |
|---|---|
| `T` | 拥有值（own） |
| `T^`、`T^p` | 共享借用；p 为来源 |
| `T~`、`T~p` | 独占借用 |
| `T@`、`T@p` | 域指针：指向域 p 中的 T |
| `T?` | 可选 |
| `T!E` | 错误联合：成功为 T，失败为 E |
| `[T; N]`、`[T]^` | 数组、共享切片 |
| `T^&`、`T~&` | 裸指针：只读、可读写；仅在 unsafe 中解引用（§4.4） |

- 裸 `T` 在任何位置都是 own：参数 `x: T` 与接收者 `self` 按值取得，非 `Copy` 时移入。
- 后缀从左到右组合：`T@?` 是可选域指针，`T?@` 是装有可选值的槽。`!` 在类型中结合最松，两侧可为联合类型：`T?!E` 是可选值或错误 E。
- 表达式 `x!` 剥去最外一层：`T!E` 得 T，`T?` 得 T，`T?!E` 得 `T?`。

### 2.2 `@` 的两种位置

**`@name` 指称一个域；写在类型或值之后读作“在该域”。** 省略 name 时的规则见 §6.2。

| 写法 | 含义 |
|---|---|
| `x@`、`x@p` | 把 x 安置到域 p，得到 `T@p` |
| `T@`、`T@p` | 域 p 中的 T |
| `struct @S { … }` | S 的每个实例是一个域 |
| `struct @S: u32 { … }` | 紧凑域：域指针为 32 位偏移 |
| `<@s>` | 域参数 |
| `@p^`、`@p~`、`@p{…}` | 域 p 的权限 |
| `name: { … }`、`name: for …` | 标签，同时命名该域，可写 `x@name` |
| `@g { … }`、`name: @g { … }` | 并入块：在 g 的存储中独立构造，成功后交给 g |

### 2.3 表达式与模式

| 形式 | 含义 |
|---|---|
| `!x`、`-x` | 取反（布尔为逻辑非，整数为按位取反）、取负 |
| `x^`、`x~` | 借用 |
| `x.*` | 解引用 |
| `x.^&`、`x.~&` | 取裸地址（§4.4） |
| `x!` | 传播错误或空值：只做早退，从不 panic |
| `x?.f`、`x ?? d` | 可选链、回退（§2.6） |
| `\|^`、`#name { … }` | 异或、语法扩展（`^`、`@` 已用于指针） |
| 模式 `t?` | 匹配非空并绑定载荷 |
| 模式 `t^`、`t~` | 绑定为对匹配位置的借用 |

- 模式可组合：`if let t^? = opt` 借用可选值的载荷。`Some`、`None` 仍可用作一般的枚举构造与模式。
- `a?.f = rhs` 只求值一次 a；为空时跳过右侧与写入。非空分支按普通赋值检查，汇合时合并移动状态。
- 强制解包用 `unwrap()`、`expect()`，不占用符号。
- `swap(a, b)`、`replace(p, v)`、`take(p)` 是内建的位置操作，实参写位置本身，不写 `~`。`swap` 的两个位置各求值一次并保持有效，在每次执行时须相同（此时不做任何事）或不相交，可按分支分别证明，然后一次完成交换；`take` 要求类型有默认值，原位置写回默认值。

### 2.4 自动转换

- 先精确匹配。期望 `T?` 而给出 `T` 时提升一层；嵌套可选有歧义时写 `Some` 或 `None`。
- 期望 `T` 而给出 `T^`，且 `T: Copy` 时自动读出；超过阈值的大对象给出提示。
- 以上两种转换不参与重载选择。
- 字段访问与方法调用自动解引用。`h^`、`h~` 借目标还是借指针变量见 §7.1。
- 类型在自身定义中省略参数时沿用相同参数，可写 `Self`。

### 2.5 具名节点

符号只是解析器表层的缩写。检查器、诊断与工具只认具名节点，换语法不改语义。

| 写法 | 节点 |
|---|---|
| `T^p`、`T~p` | `Ref{T, unique: 否/是, source: p}` |
| `T@p` | `ScopePtr{T, scope: p}` |
| `T?`、`T!E` | `Optional{T}`、`ErrorUnion{ok: T, err: E}` |
| `x^`、`x~`、`x.*` | `Borrow{x, unique: 否/是}`、`Deref{x}` |
| `x@p` | `Place{x, scope: p}` |
| `T^&`、`T~&` | `RawPtr{T, write: 否/是}` |
| `x.^&`、`x.~&` | `AddrOf{x, write: 否/是}` |
| `x!` | `Propagate{x}` |
| `x?.f`、`x?.m(a)`、`x?[i]` | `OptionalChain{x, postfix}` |
| `x ?? d`、`x ?? e => d`、`a ??= v` | `Coalesce{x, bind: 无/e, else: d}`、`CoalesceAssign{a, v}` |
| `!x`、`-x` | `Not{x}`、`Neg{x}` |
| `struct @S`、`struct @S: u32` | `ScopeStruct{S, addr: native/u32/u16}` |
| `<@s>` | `ScopeParam{s}` |
| `@p^`、`@p~`、`@p{…}` | `Access{p, read/write/fields}` |
| `@g { … }` | `Merge{g, body}` |
| `with …` | `Contract{…}` |
| `a \|^ b`、`a \|^= b` | `Xor{a, b}`、`XorAssign{a, b}` |
| `go`、`select`、`sync` | 见异步设计 §2 |

- 词法按最长匹配：`!=`、`??`、`??=`、`?.`、`?[`、`.*`、`.^&`、`.~&` 各为一个记号。
- 实现中解析器先产生上表节点，其后各阶段只按节点工作；源码写法、格式化与 `zil fix` 迁移都由同一张写法与节点对照表驱动。

### 2.6 空值与错误的链式处理

`T?` 与 `T!E` 统称可失败值。以下操作都作用于最外一层。

| 写法 | 含义 |
|---|---|
| `x!` | 失败则带着空值或错误从最近的函数或闭包早退，成功得载荷 |
| `x?.f`、`x?.m(a)`、`x?[i]` | 可选链：失败则跳过其后整条后缀链 |
| `x ?? d` | 失败则求值 d |
| `x ?? e => d` | 同上，并把错误绑定为 e |
| `a ??= v` | a 为空时求值 v 并写入 |

- **传播。** 函数返回类型须容纳该失败：`T?` 要求返回可选值（`U?` 或 `U?!F`）；`T!E` 要求返回 `U!F`，E 为 F 或 F 联合中的成员时自动注入，如在返回 `U!(IoError | ParseError)` 的函数中传播 `T!IoError`。其他转换写 `x.map_err(f)!`，不做隐式转换。
- **链的范围。** `?.` 短路其后整个后缀序列。链中的 `!`、调用与下标作用于当时的元素，且只在未短路时执行：`a?.b()!.c` 中 a 为空则结果为空且不调用 b，否则 b 的错误照常早退。
- **结果展平。** 链的结果是末端值加上链中出现的失败层，不叠层：只有空值得 `R?`，只有错误得 `R!(E1 | E2 …)`，两者都有得 `R?!(E1 | E2 …)`。`?.` 作用于 `T!E` 时错误原样带出。
- **回退。** `??` 右结合，d 惰性求值。d 可为 T，结果为 T；d 也可失败，结果仍可失败，故 `a ?? b ?? 0` 逐个回退。d 可为 `return`、`break`、`continue`、`panic(…)` 等不返回的表达式：`let v = m.get(k) ?? continue`。
- **错误绑定。** `x ?? e => d` 只用于 `T!E`：`let cfg = load(p) ?? e => { log(e); Config.default() }`。以闭包作默认值时加括号 `x ?? (e => …)`；在 `match`、`select` 的分支头内使用绑定形式也须加括号。
- **写回。** `a ??= v` 只用于 `T?` 位置，a 只求值一次；`a?.f = rhs` 见 §2.3。
- **优先级。** 后缀高于前缀，`!ok()!` 即 `!(ok()!)`。`??` 低于算术、移位、位运算与范围，高于比较与逻辑：`a ?? 0 + 1` 即 `a ?? (0 + 1)`，`a ?? 0 == n` 即 `(a ?? 0) == n`。
- 强制取值只用 `unwrap()`、`expect()`。

---

## 3. 域

### 3.1 种类与显式使用

| 域 | 结束点 | 显式命名 |
|---|---|---|
| 程序、线程、任务 | 相应实体退出 | — |
| 函数 | 返回 | — |
| 块、循环 | 退出 | 标签 `name:` |
| 迭代 | 本轮结束，含 `continue` | — |
| 语句 | 语句结束，管理临时值 | — |
| 闭包环境 | 闭包值销毁 | — |
| 结构实例 | 实例销毁 | `struct @S` |

- 每个结构、数组、容器实例本来就是其内联内容的域，字段和元素随实例析构，无需 `@`。
- `struct @S` 另外让实例拥有一块地址稳定的槽存储，可被域指针指向。实例可以移动、返回，不可复制，移动不搬动槽。
- 普通结构不拥有槽存储，只带隐式域参数：`struct Node { next: Node@? }` 即 `Node<@r> { next: Node<@r>@r? }`。r 在构造处绑定为外部的域，实例不得活过 r；移动普通结构不改绑 r。

```zil
struct @List { head: Node@? }        // 节点属于每个 List 实例，List 可移动、返回
struct View  { head: Node@? }        // 节点属于构造处的外部域，View 不得离开该域
```

### 3.2 运行时开销

- 域是编译期概念。不安置 `@` 对象的作用域没有任何额外字节或指令。
- 数量有界、且槽不越过本栈帧时用帧内槽。可返回的域、调用方提供的结果域和紧凑域按最终存储安置。
- 数量无界时，该域才获得分段存储：bump 分配，域结束时整体释放。迭代域每轮复用分段，只缓存有上限的空闲空间。
- `struct @S` 的实例多一个分段头。
- 实现可以改变物理存储，但不得改变身份、可见析构顺序或分配失败行为。

### 3.3 紧凑域

- `struct @S: u32` 使用固定基址，地址窗口至多 4 GiB；支持虚拟内存时先保留、按需提交。`u16` 至多 64 KiB，从共享池中划分，适合大量小实例。创建实例时可给出容量上限；取不到稳定基址则构造失败。
- `T@p` 的表示只由目标域 p 决定：普通域为原生指针，紧凑域为非零偏移，`T@p?` 以 0 表示空。跨域字段按其目标域解码。
- 安置时先对齐，再用加宽算术检查完整范围：窗口大小为 C、偏移为 o 时，须有 `0 < o < C` 且 `max(size, 1) <= C - o`。偏移只由本域的安置产生，解引用为“基址 + 偏移”，无需边界检查。容量耗尽属于分配失败。
- 一个域只有一个基址，随该域的权限传递；并入块从这段窗口领取分段。基址至少按页对齐，`u16` 至少按 64 字节（对齐均为 2 的幂），对齐要求更高的类型不能安置进紧凑域。紧凑域与等容量的普通域在分配均成功时行为相同。
- 寻址表示（原生、32 位、16 位）是布局属性，按实际用到的组合特化（§11）；动态接口须固定表示或携带布局信息。
- 只含域内偏移、无外借、无资源析构的闭合数据可整体按字节复制，视为在新身份下按原偏移整批安置。从外部字节载入须由库校验边界、对齐、有效值与全部链接。

### 3.4 身份

- 每次进入一个作用域都产生新身份，重用内存不延续身份。
- 两个独立构造的域不同。不同的域参数可以绑定到同一个域，因此函数体不得根据参数名推断两者分离；依赖分离的调用须在实参处验证。
- 移动 `struct @S` 的实例时身份随行：`let b = g` 与 `b = g` 都把身份转给 b，g 失效；后者先销毁 b 的旧值。整体替换使原路径失效，`replace` 交回的旧实例仍保留身份，只有销毁才终止身份。
- 分支汇合处身份不一致时视为未知，不得与旧域指针混用权限。

---

## 4. 指针与安全律

### 4.1 三种指针

| 指针 | 携带 | 复制 |
|---|---|---|
| `T^` | 共享读权 | 可 |
| `T~` | 独占读写权 | 不可，可重借 |
| `T@p` | 只有位置，访问时从 p 借权 | 可 |

定长目标的借用与原生域指针占一个机器字；切片、动态接口带元数据；紧凑域指针按指定宽度存储。借用指针自带权限，域指针把权限留在域中，所以可以任意复制并组成环。

### 4.2 安全律

**读期间不变，写期间独占。**

1. `T^` 存活期间，目标不被改变。改变包括写入、可能搬动地址的结构修改（push、扩容、变体切换）、移出和析构。
2. `T~` 存活期间，只有它访问目标。
3. `T@p` 存活期间，域 p 不结束。经它的每次访问是瞬时的 `^` 或 `~`，同受 1、2 约束；从中取出的借用把对 p 的依赖延续到借用结束。

- 离开作用域的析构也是一种改变，因此悬垂不是单独的规则：借用活过目标所在的作用域，就是在读期间发生了改变。
- 内部可变类型（`Cell`、原子、锁）经其库接口在共享借用下改变内容，是规则 1 的唯一例外；库不得向外交出可变区内部的借用。跨线程安全由 `Send`/`Share` 保证（§9）。
- “存活”指到最后一次使用为止，包括派生借用和可能观察该值的析构。把指针藏进闭包、容器或返回值不截断依赖。
- 目标按位置计：结构的不同字段互不影响，父位置包含子位置，枚举按整体；经域指针的访问按 `(域, 类型, 字段路径)` 计。

### 4.3 证明不相交

| 依据 | 能证明 |
|---|---|
| 同一结构的不同字段 | 互不覆盖 |
| 内建判断 `a != b`（同域类型的域指针） | 两个目标不同 |
| 内建判断 `i != j`（下标） | 同一数组、切片或 `Vec` 的两个元素不同 |
| 安置 | 新槽与此前已有的槽都不同 |

- 证明在依据被改写前有效。越界检查保留。多个写借用须两两不相交。
- 经过域指针要重新定位：`a != b` 不推出 `a.next != b.next`，`v[i]` 与 `v[j]` 可以装同一个域指针。
- 重载比较、自定义索引、值相等均不证明身份。

### 4.4 裸指针

裸指针供 unsafe 代码与外部接口使用，不属于三种安全指针。检查器不追踪其来源与权限。

| 写法 | 含义 |
|---|---|
| `T^&` | 只读裸指针 |
| `T~&` | 可读写裸指针 |
| `x.^&`、`x.~&` | 取位置 x 的地址 |
| `p.*` | 解引用，须在 `unsafe` 中 |

- **取址安全。** 取址不建立借用，不延长也不结束任何借用与域依赖。`x.~&` 要求 x 此刻可写（`var` 绑定，或经 `~`、写权限到达）。`x.^&` 取变量 x 本身的地址；取借用目标的地址写 `r.*.^&`。
- **转换。** `T~&` 自动转为 `T^&`；期望裸指针时，`T^`、`T~` 分别自动转为 `T^&`、`T~&`。`T^&` 转为 `T~&` 须 unsafe，经它写入只读来源是未定义行为。
- **表示。** 可复制，非空；可空写 `T^&?`，以 0 表示空。默认既非 `Send` 也非 `Share`，封装类型以 `unsafe impl` 自行声明。
- **解引用义务。** 由 unsafe 代码保证目标有效、对齐、已初始化，且访问期间满足 §4.2。经 `T^&` 写入是编译错误。从 `p.*` 取得 `^`、`~` 借用时，其来源与存活期由 unsafe 代码负责成立。
- **运算。** `p.addr()` 与 `==` 安全；偏移 `p.add(n)` 等为 unsafe 方法。
- **别名。** 经裸指针的访问不使用 §11.1 的域别名信息与 noalias，仍须遵守 §11.1 的类型稳定要求。
- **外部接口。** 外部函数的指针参数写 `T^&`、`T~&`，不透明指针写 `c_void~&`。

---

## 5. 所有权

- 值归域所有，离域时析构尚未转出的值。移动同时转交处置权和析构责任。`Copy` 类型不含独占借用、需析构的资源或线性值。
- `x@p` 把 x 移入 p 的新槽，返回域指针。域指针只指向整槽：`x.f@` 安置字段的值，不取内联字段的地址。
- 安置及一切写入槽的操作（字段写、`swap`、`replace`）都按目的地核验值中外借的来源、所有者关系、析构需求与跨线程性：外借须覆盖目的域，可移动的域还不得收纳其类型未声明的外借；`Send` 的域只收纳 `Send` 的值，`Share` 的域只收纳 `Share` 的值。`struct @S` 的 `Send`、`Share` 按字段自动推导，需要单线程域（存放 `Rc`、`Cell`）时写 `impl !Share for S` 或 `impl !Send for S`。词法域不跨线程移动，其槽的共享按 §9 逐次访问检查。
- 域的所有者不得直接或间接位于自己的槽中。
- 丢弃域指针、断链、覆盖都不释放槽。域结束前，语言不单删也不复用槽；需要复用时见 §8.3。
- `x@` 分配失败即终止。可恢复分配用 `try_place(p, x)`，类型为 `T@p!AllocError<T>`，失败时错误携回原值。
- 已交给既有域的值不随本次调用失败而撤销。

### 5.1 线性类型

- 实现 `Linear` 的类型不可丢弃：正常出口前必须移入某个消费它的函数。义务随移动转入字段、枚举、元组、返回值和闭包；捕获线性值的闭包至多调用一次，自身也是线性的。覆盖、丢弃、`forget` 都不能解除义务。
- 失败出口——返回类型为 `T!E` 或 `T?` 且编译期确定返回错误或空值，不论写 `!` 还是手写 `return`——以及展开和取消，对仍持有的线性值各调用一次 `Linear::abandon(self)`。返回值的变体不能确定时，或返回其他类型时，按正常出口检查。出口类别只由实际出口决定，越过并入块或循环不改变类别。
- 消费函数接管清理：失败时自行清理，或把值放在错误中交回（如 `()!TxError<Txn>`）；交回即转交，义务回到调用方。`abandon` 是终结操作，不得挂起或再放弃同一值；取消与展开见 §9。
- 线性值不能用 `@` 安置。泛型参数默认排除线性类型，写 `T: ?Linear` 才接受。以线性类型实例化的类型自身是线性的，如 `Box<Txn>`、`Vec<Txn>`、`Txn!E`：正常出口须由消费函数逐个移出载荷（如 `into_iter`），失败出口的 `abandon` 转发给其中仍存活的每个载荷。结构、枚举和元组的转发自动生成；内部自管存储的类型（`Box`、`Vec`）须由库实现转发，未实现则不得声明 `?Linear`；自定义了 `abandon` 的类型不再自动转发，须对仍存活的每个线性载荷恰好消费或放弃一次。迭代器定义了 `close(self)` 时，`for` 在离开循环的每条控制流路径（自然结束、`break`、`return`、`!`、越过它的 `continue`）上调用它作为消费函数，展开与取消不调用（异步设计 §8）。未定义 `close` 的线性迭代器，正常提前退出后剩余的迭代器按正常出口检查；失败出口、展开和取消放弃它，由它转发给剩余项。

---

## 6. 来源与省略

### 6.1 借用来源

**来源由接口决定，借用区间由使用决定。** 来源可以是位置路径，也可以是域参数。具体代码写路径，抽象代码写域参数。

| 用途 | 写法 |
|---|---|
| 重借接收者 | `fn next(self~) -> Item^self?` |
| 借用输入文本 | `fn word(self~) -> str^self.src?` |
| 任选一个输入 | `fn pick(a: T^, b: T^) -> T^(a, b)` |
| 返回多个来源 | `-> Pair from(x: a, y: b)` |
| 高阶调用 | `Fn(T^) -> T^` |
| 兄弟字段借用 | `struct Doc { text: Box<str>, words: Vec<str^text> }` |
| 向容器写入借用 | `fn push<@s>(v: Vec<str^s>~, w: str^s)` |
| 抽象来源 | `trait Lexer<@s> { fn word(self~) -> str^s? }` |

- 省略时先取借用接收者，否则取唯一借用输入。仍有歧义时须标明。
- `^self.src` 沿借用字段取得原来源。若字段拥有数据，则同时保护数据和维持地址有效的路径。
- 兄弟字段借用要求被借字段的类型实现 `unsafe trait StableAddr`：移动所有者不搬动所借目标，且共享借用期间目标地址不变。标准库为 `Box<T>`、`Vec<T>`、`String` 实现；内联存储（含短字符串优化）的类型不得实现。依赖字段只接受出自同一实例来源字段的借用。
- 同一个域参数，在 `T@s` 中表示身份，不可替换为别的域；在 `T^s`、`T~s` 中表示借用须覆盖 s。只出现在借用位置时，s 只约束区间，不要求存在可安置的域。两种位置共用 s 时，先固定身份，再检查借用。
- 共享借用可缩短；独占借用所指的可写类型不变：`Vec<str^long>~` 不能当作 `Vec<str^short>~`。

### 6.2 省略的 `@`

**分支沿用，循环重置，调用重新定域。** 每个块照常清理自己的命名值；这里只决定裸 `@` 安置到哪里。

| 位置 | 默认域 |
|---|---|
| `struct @S` 的字段、实例方法签名 | 实例自己 |
| 普通结构的字段 | 实例携带的域参数 |
| 函数签名 | 未封装的裸 `@` 共用一个参数，与接收者及输入携带的域统一；无输入绑定的结果由调用方提供 |
| 函数或闭包的调用体 | 依次取：唯一未封装的结果域、`struct @S` 的 `self~` 方法的实例、本次调用 |
| `if`、`match`、普通块、带标签的块 | 沿用外层 |
| `for` 的迭代源 | 整个循环 |
| `while` 的条件与循环体，`for`、`loop` 的循环体 | 本轮 |
| 并入块的块体 | 该并入块 |

“未封装”指签名中可见的域，包括元组、可选值和容器内域指针所用的域；藏在某个 `struct @S` 类型内部的不算。

1. **先统一已有身份。** 绑定到同一域参数的输入、已有指针、接收者和显式目标必须一致。
2. **再取直接目标。** `x@p`、本次绑定的类型标注 `let a: T@p = …`、`struct @S` 的字段初始化、直接 `return` 给出目标。普通赋值、普通实参和后续使用都不反推目标；已有身份不得改绑。
3. **其余取最近的默认边界。** 闭包每次调用重新定域，不因定义在 `self~` 方法内而继承其安置权。`while` 每次判断条件前进入新一轮，条件为假时也清理本轮。
4. **改变目标。** 写 `x@p`，p 可为标签（更小的域）、`struct @S` 实例（如 `self`）、具名域参数（如 `fn build<@r>() -> Node@r`）或已有域指针 h（与 h 同域）。类型实参中的域名可以是稳定的字段路径，如 `Key<@self.live>`。选中域不产生权限。本轮安置的域指针被带出循环时报错，并提示应写的目标。
5. `f()@p` 安置的是 f 返回的值；若返回值本身是域指针，结果多一层指针，编译器给出提示。要让工厂在 p 中构造，写 `let a: Node@p = ring()`。

```zil
struct Node { v: i32, next: Node@? }

fn ring() -> Node@ {
    let a = Node { v: 1, next: None }@
    let b = Node { v: 2, next: a }@
    a.next = b
    return a
}

fn chain<@r>(n: i32) -> Node@r? {
    var head: Node@r? = None
    for i in 0..n { head = Node { v: i, next: head }@r }   // 省略 r 则属于本轮，带出循环时报错
    return head
}

struct @Graph { root: Node@ }
fn graph() -> Graph { return Graph { root: ring() } }
```

- 同一默认域中的 `let a = ring()` 与 `let b = ring()` 同域，可以互连。
- `return ring()` 直接传递结果域，不扫描可达对象，不搬图。
- `graph()` 先建实例的域，再在其中构造环。`Graph { root: a }` 拒绝，因为 a 已属另一域。

---

## 7. 域指针的访问与权限

### 7.1 访问

设 `h: T@p`。

| 操作 | 作用位置 |
|---|---|
| `h.f`、`h.f = x` | 瞬时读、写目标字段 |
| `h.f^`、`h.f~` | 借用目标字段 |
| `h^`、`h~` 传给类型已定的 `T^`、`T~` 形参 | 借整个目标，等价于 `h.*^`、`h.*~` |
| `h^`、`h~`，其他情况 | 借存放域指针的变量 |
| `h.*^`、`h.*~` | 显式借整个目标 |

- 形参类型靠本次实参推导时，不猜目标。借指针变量只需变量的权限，借目标另需域的权限。已形成的 `T@p~` 不自动转成 `T~`。
- 借用指针变量用于改写指针本身，如游标 `fn advance(cur: Node@?~)`。
- 任何借用（含经域指针取得的）都不能移出目标或把槽移空。非 `Copy` 字段用借用、`swap`、`replace`、`take` 或显式复制。
- 安置只写分配状态及新槽，不改变已有槽，因此可以与已有借用共存。同一域的安置互斥，并行构造用并入块。

### 7.2 权限从哪里来

- 词法域的权限由其中运行的代码持有。`struct @S` 实例的权限随对实例的借用而来：`g^` 读，`g~` 读写并可安置。并行构造只拆分安置权（§8.2）。
- 安置得到的新槽，本次调用可以读写：该权限只覆盖本次新槽，受借用规则约束，不沿其中的指针扩展；传给被调函数时按普通借用重借，被调函数或回调所需的域权限不能由它代替。调用只在结果中以 p 为身份的函数（§7.3），结果中 p 的槽也是本次新槽。访问已有的槽另需权限；不同的域参数可能绑定同一身份，调用处按实际身份合并各项需求。
- 调用时按需借出，返回时归还；仍由返回值持有的借用按来源延续。权限不会因复制域指针、跨函数、包装闭包或比较成功而增加：闭包捕获域指针只存位置，调用时借权；捕获借用则从捕获时起算。

### 7.3 合同

| 合同 | 允许 |
|---|---|
| `with @p^` | 读 p |
| `with @p~` | 读写 p、在 p 安置 |
| `with @p{T.f~, T.g^, @}` | 写 f、读 g、在 p 安置 |
| `with self{stats~, items^}` | 只借接收者的这些字段 |
| `with self{stats~, _^}` | 写 stats，读该项导出范围内不可见的全部字段 |

- **包内**：函数和闭包按函数体推导摘要，包括字段级访问、安置、失效、身份与分离前提、返回来源、逃逸和回调需求。摘要区分直接安置与只在并入块中领取分段；只有后者可以并行。
- **跨包**：只认有效签名，即显式签名加下游检查可查询的推导事实：`Send`、`Share`、`Linear`、`Copy`、`StableAddr`、可否按字节复制、是否需要析构、对齐、类型与域参数的变型、被不可见字段借用的公开字段及借用模式（共享或独占）、是否可能挂起、域参数是否承载任务（异步设计 §3.2、§4.1）。下游不查询其他事实；大小与布局只影响代码生成。导出项省略合同时，借用接收者按整个接收者计，域需求按身份位置判定：输入中以身份出现的每个未封装的域按完整的 `@p~` 计；只在结果中以身份出现的域（输入中可作借用来源）由调用方提供安置权及 §7.2 的新槽权限，来源覆盖另验；只作借用来源的域不索取域权限。导出类型的隐式析构按同一默认计，可在其 `Drop` 上写 `with` 收窄，该合同约束完整的清理效果（`Drop` 本身、字段与载荷的析构及其中的回调）。要对外承诺字段级分离，写 `with`；其中只能列出在该项的导出范围内可见的字段，其余合写为 `_`，`_` 只以该项自身的可见性为准，不随调用方变化（`pub fn` 的 `_` 即全部非 `pub` 字段）。函数体超出写出的合同即报错。工具可把推导结果写回源码，由作者决定是否作为承诺。跨包合同不细分“只领取分段”，需要并行时由调用方开并入块。修改库的函数体或私有字段，只要有效签名不变，下游既不会编译失败，也无需重查借用；推导事实的变化由工具报告为签名变化。
- **兼容。** 修改签名中的合同时，旧调用须仍然合法：不得索取更多权限、要求更强的分离前提、更长的输入借用，不得扩大返回来源、逃逸与失效范围；回调参数方向相反，不得收窄所接受回调的权限上限。字段改为 `pub` 后，`_` 不再覆盖它，须在 `with` 中显式列出，权限集合不变即兼容。工具据此报告破坏性变更。
- 无函数体的接口、动态回调和外部函数须声明所需的域权限，省略表示不需要；其借用接收者按整体计。无体的 ZIL 接口默认可能挂起，外部函数不得挂起，`with sync` 收窄。每个实现、装箱与转换都须核验满足所绑定的合同；外部函数的声明是可信边界，由作者负责。
- 嵌套函数类型中的 `with @…` 绑定外层的默认域。

### 7.4 方法

| 声明 | 含义 |
|---|---|
| `fn cost(self^)` | 只读 |
| `fn lower(self~, d: i64)` | 可修改 |
| `fn link(self@)` | 接收域指针 |
| `fn finish(self)` | 消费接收者 |

- `self^`、`self~` 声明上限，实际借用的字段由摘要确定。表达式 `self~` 一经取址就借整个对象。
- 接收者只求值一次。从左至右求实参，进入方法时才激活写借用；实参不得使接收者失效，也不得留下与方法写入冲突的借用。

---

## 8. 多结构与多域

**域回答“谁和谁一起析构”，结构回答“谁连着谁”。**

| 需求 | 写法 |
|---|---|
| 多个结构互连、一起析构 | `struct @World { a: Graph, b: Graph }`，Graph 为普通结构 |
| 短命结构引用长命结构 | `struct Req<@g> { cfg: CfgNode@g }` |
| 图独立移动或销毁 | `struct @Graph { root: Node@ }` |
| 并行构造后互连 | `@g { … }` |
| 长寿命、频繁增删 | 内部空闲链复用槽；对外身份用 `Pool` 键 |

### 8.1 跨域

```zil
struct ReqNode<@g> { cfg: CfgNode@g, parent: Self@? }

fn attach<@g>(r: ReqNode<@g>@, c: CfgNode@g) { r.cfg = c }
```

- 内层可以指向外层，外层不得指向内层。需要互连时在共同的域中构造，或用并入块。

### 8.2 并入块

**存储预先属于 g；正常到达块尾才交给直接父域，只交出经过核验的结果。**

1. `@g { … }` 开一个块域，记为 lane；需要在块内指名时写 `lane: @g { … }`。进入需要 g 的安置权，`g^` 不够。
2. 块内新槽取自本段，类型为 `T@lane`。紧凑域的分段取自 g 的地址窗口，偏移从一开始就相对 g 的基址。块内可以引用 g 的旧槽（`T@g`），g 的旧槽不能保存 `T@lane`。和普通块一样，带 lane 的值不能离开块，唯一出口是块的结果。块内安置及对本段槽的写入按最终存储（最外层并入块的目标域）核验外借、析构需求与跨线程性，因为这些槽终归该域，不论是否出现在结果中。lane 与 g 不作为不同的域：块内不得依据两者不同证明分离。
3. **交出。** 正常到达块尾时，本段新槽、已接管的子段和按值返回的结果交给直接父域。结果中身份位置的 `T@lane` 视为父域身份；借用位置的 `T^lane`、`T~lane` 必须由实际来源证明覆盖父域，否则拒绝。容器按元素类型静态核验，不扫描对象；捕获 lane 的闭包和抽象类型不能证明时拒绝。
4. **撤销。** 提前 `return`、`!` 的失败分支、越过块的 `break`/`continue`、展开和取消，撤销沿途所有未完成的并入块：先析构块内的命名值（线性值按 §5.1 的出口类别处理，撤销本身不赋予放弃资格），此时 lane 的权限仍有效；再关闭 lane，析构新槽，把分段放回 g 的空闲分段表——紧凑域中其他分段可能已占用更高偏移，不回退游标。可以传出不依赖被撤销槽的值；已在外部发生的写入与 I/O 不回滚。
5. **只按控制流决定。** 正常到达块尾时，`None`、错误值和含错误的元组都只是数据，照常交出。需要失败时撤销，就在块内用 `!` 传播；`!` 的早退目标仍是最近的函数或闭包。
6. **并行。** 父作用域在派发前把安置权拆成互斥的子段，按发放次序为每个子段预留登记位置。子段安置权是独占的：不能复制或逃出父作用域；捕获它的闭包只能独占调用，不能作为可共享调用的 `Fn` 被并发重入。所有子任务结束前，父域不做普通安置。子任务交出的槽随段跨线程转交，其值与析构责任须为 `Send`。并行用 `go` 派发（异步设计 §5），子段安置权随任务转交，`wait` 或任务域结束后归还。清理顺序见 §9，存储实现见 §11。

需要整体成败时，把并行的块套进一个外层并入块（`load` 返回 `Vec<Node@>!E`）：

```zil
let (xs, ys) = all: @g {
    let l = go { @all { load(a)! } }     // 任务默认属于并入块 all
    let r = go { @all { load(b)! } }
    (l.wait()!, r.wait()!)
}
```

- 某个 `load` 失败时，`!` 越过其内层块并撤销该段，任务返回错误。
- `l.wait()!` 或 `r.wait()!` 失败即越过 all：先取消并等待另一任务，再撤销已交给 all 的分段。两边都成功时，外层块正常结束，整体交给 g。

### 8.3 槽复用与外部身份

- 长寿命结构在内部用空闲链复用槽：摘下的槽只由一个内部链表接管，复用时整体改写。复用后旧的裸域指针指向新内容，是逻辑陈旧而非内存错误，因此可复制的域指针不能当作可退回的凭据。
- 需要对外发放可失效的身份时用 `Pool<T>`。每个实例有独立身份，规则同 `struct @S`（§3.4）。`put` 返回 `Key<@p>`；`get`、`get_mut`、`remove` 校验槽号与代际，借用期间不得移除该槽。`remove` 先使键失效再交出值，重复删除返回空值，代际耗尽的槽退役。

---

## 9. 检查细则

- **出口。** 安全律在所有出口检查，包括循环回边、错误传播、取消和异常展开。带着本轮域指针进入下一轮，等于本轮域结束时仍有存活的域指针。
- **重借。** 重借期间暂停原指针中相交的部分。
- **失效。** 改写根、下标或容器结构，使依赖它的路径事实失效。
- **析构顺序。** 先运行 `struct @S` 实例的 `Drop`，此时仍有权限；随后关闭域权限，拆除字段并清理槽，存储最后释放。关闭后，任何析构都不得经域指针访问该域。次序约束按优先级：阶段最高；其次是借用依赖，先清理借用方，无法排序则拒绝；其余按初始化完成的逆序，分段按拼接的逆序，并行子段按发放的逆序。并行子任务各自撤销时的现场清理之间没有全局次序。纯域指针构成的环不形成析构依赖。
- **清理。** 从开始清理到返回值交付完成（含注销原根、登记接收根），整个退出过程屏蔽取消，其中唯一允许的挂起是等待域内任务（异步设计 §5）。`Drop`、`abandon` 内新发生的展开使进程终止；正在传播的展开照常执行清理。
- **初始化。** 读取与借用要求路径已确定初始化。只清理已完成的值。每项析构责任恰好履行一次，或显式转出。
- **并发。** 无先行关系的访问视为可能重叠。跨线程边界（捕获、参数、返回值与错误载荷、交出的分段、在其他线程恢复的挂起帧或执行的清理）按实际转交的内容检查：转交拥有值、独占借用或槽的析构责任要求 `Send`，转交共享借用要求目标 `Share`。经域指针跨线程共享读 `(p, T, f)` 要求 `T.f: Share`，跨线程交出写权要求 `T.f: Send`；跨线程共享或移动整个 `struct @S` 要求 S 为 `Share` 或 `Send`，§5 的安置规则保证域内的值与之相符。不相交的字段可以并行借出。任务只属于词法域，域退出前结束（异步设计 §5）。
- **挂起。** 跨挂起点保留的借用须地址稳定、权限持续有效。取消是协作式的，只在取消点生效，不保证完成时限；取消时先结束子任务，再按依赖析构。挂起点、取消与线程固定见异步设计。

---

## 10. 健全性条件

| 条件 | 要求 |
|---|---|
| 身份 | 只有在 p 安置才产生新的 `T@p`，身份不可伪造 |
| 存储 | 已发布的槽始终装有有效的 T，地址稳定 |
| 权限 | 每次经域指针访问，都须从同一域取得相容的权限；派生借用持续保护域存在 |
| 失效 | 覆盖、变体切换、扩容、移动及析构均核验派生链 |
| 并入 | 分段互斥，发布前不可从外部观察；块内安置与写入按最终存储核验，lane 与 g 不作分离依据；正常到达块尾才逐层交给直接父域；结果只改写身份位置，借用位置按实际来源核验 |
| 跨线程 | 转交的值、借用与槽的析构责任满足 `Send`/`Share` |
| 紧凑 | 偏移只由本域安置产生，一个域只有一个基址，范围、对齐与表示匹配 |
| 线性 | 每个出口上，线性值恰好被消费、转交（含交回）或按失败规则放弃一次 |
| 任务 | 任务只属于词法域并在其退出前结束；挂起、取消与跨线程条件见异步设计 §11 |

证明策略：域指针访问翻译为按字段拆分的 GhostCell 与稳定 arena，域指针的存活翻译为对域存在性的共享借用。域实例移动、并入块、析构顺序、按摘要的重入、取消和并发另需独立引理。

---

## 11. 编译器与代码生成

- **位置。** 局部位置按路径追踪。经域指针的访问汇总为 `(域, 类型, 字段路径)`。只有已证明唯一的目标才可强更新。
- **身份。** `struct @S` 的局部变量在流敏感环境中携带编译期身份 ρ，按 §3.4 转移；ρ 失效时其上的事实一并失效。
- **区间。** 函数内按控制流求存活区间。不按未来用途选择安置的域，不遍历运行时对象图。
- **摘要。** 在递归分量内传播增量。路径无法细分时扩大到父位置；不能证明相容则拒绝。
- **增量。** 包内摘要进入包内接口指纹，指纹不变则停止传播；跨包见 §7.3。泛型实例化、内联与代码生成另计。
- **擦除与特化。** 域身份、来源、静态权限全部擦除，不参与单态化。寻址表示每个维度至多三种，d 个维度至多 `3^d` 种组合；只实例化实际用到的组合，等价代码共享。
- **诊断。** 冲突时指出借用处、冲突操作和最后使用处；跨调用时指出引入冲突的字段；安置域不够长时给出应写的目标；合同变更列出新增的需求及调用路径。默认域为 `self` 或结果域、而安置的域指针既不存入长寿命位置也不返回时，提示改用标签，避免长寿命实例积累临时对象。编辑器显示省略的域和推导出的摘要。
- **布局。** 原生域指针非空，`T@?` 用空值编码。零大小对象也要区分槽地址。字段偏移、元素步长与调用约定按实际表示计算。
- **存储。** bump 分配，热路径不用原子操作。并入块使用独立的 bump 指针。并行子段交出或撤销时只写自己预留的登记位置（分段链、析构表、退回的空闲分段）；父作用域在全部子任务结束后按发放次序拼接，交出路径无需原子操作。只有子任务中途领取新分段时，才需对共享的分段来源（紧凑域的地址窗口游标）做原子操作。只有带析构逻辑的槽登记析构。

### 11.1 别名信息

- **类型稳定。** 域槽保持声明的类型。unsafe 代码也不得把活跃的 T 当作不相容的 U 读写；允许经已定义的表示操作复制字节、初始化存储或取得合法子对象。
- **TBAA。** 按基类型、访问类型、内联包含关系和布局偏移生成 struct-path 标签，核验完整访问范围。经重借进入子结构后，同一字段仍可由外层路径访问：`set(h.pair~)` 内对 `Inner.x` 的写，必须与调用方的 `Outer.pair.x` 保持可别名。不得为“槽”另设与类型节点分离的根，路径拼写不同本身不证明互斥。
- **退回。** 枚举的重叠载荷、字节访问、类型擦除和外部代码不能证明分离时，使用共同别名类或省略标注。含内部可变或原子类型的位置，不因 `^` 标注只读或不变加载。
- **noalias。** 只在地址范围和存活区间均已证明时标注。域参数可能相同，不提供 noalias；域的不同只在静态独立构造时使用。按字段摘要借用的方法，不得把整个接收者标为 noalias，因为调用方可能同时借着其他字段。

---

## 12. 判例

| 程序 | 结果 | 依据 |
|---|---|---|
| `return ring()` | 接受 | 调用方提供域 |
| `blk: { let a: Node@blk = ring() }`，块外使用 a | 拒绝 | blk 结束 |
| `let a = ring()@blk` | 接受，提示 | 安置的是返回的指针值，多一层 |
| 普通函数中，本轮的 `x@` 放入跨轮保留的表 | 拒绝 | 回边 |
| `while` 条件使用上一轮的 `x@` | 拒绝 | 条件前已开始新一轮 |
| `struct @S` 的 `self~` 方法、无独立结果域，`if` 分支中 `x@` 存入 `self` 的字段 | 接受 | 分支沿用函数体，默认 `self` |
| `struct @S` 方法的循环中 `x@` 存入 `self` 的字段 | 拒绝，提示写 `x@self` | 循环体默认本轮 |
| `self~` 方法内的闭包中 `x@` 存入 `self` 的字段 | 拒绝，提示写 `x@self` | 闭包每次调用重新定域 |
| 工厂在循环中写 `x@r` 串成链表返回 | 接受 | 具名结果域 |
| `h = g.root` 后把 g 移到 b，经 b 访问 h | 接受 | 身份随行 |
| `g = graph()` 后使用旧的根 | 拒绝 | 旧域已析构 |
| `h.f^` 存活而 h 已用完，销毁其域 | 拒绝 | 依赖随借用延续 |
| `a.edges^` 存活时 `b.dist = d` | 接受 | 字段不同，允许 a 与 b 相同 |
| `a.edges^` 存活时 `b.edges.clear()`，未证不同 | 拒绝 | 读期间改变 |
| 遍历 `n.edges^` 时 `Node.empty()@n` | 接受 | 安置不改变已有槽 |
| 持有 `v[0]^` 时 `v.push(x)` | 拒绝 | 可能搬动地址 |
| `i != j` 时写 `v[i]~`、`v[j]~` | 接受 | 内建下标判断 |
| 同一条件下写 `v[i].x~`、`v[j].x~`，元素为域指针 | 拒绝 | 目标可能相同 |
| `fn f<@a, @b>` 体内同时写 `x.f~`、`y.f~` | 拒绝 | 域参数可能相同 |
| 把含 `str^s` 的值安置进可返回的 `struct @S`，类型未声明 s | 拒绝 | 隐藏外借 |
| 只持有 `g^` 时进入 `@g { … }` | 拒绝 | 需要安置权 |
| 并入块内把 `T@lane` 存入 g 的槽 | 拒绝 | 类型不符 |
| 并入块交出 `Tag<@lane>`，其 `text: str^lane` 借自块内局部值 | 拒绝 | 借用位置不能随身份改写 |
| 两个并入块并行构造，交出后互连 | 接受 | §8.2 |
| 外层并入块以 `(ok, err)` 元组正常到达块尾 | 交出 | 只由控制流决定，元组是数据 |
| 外层并入块尾 `(left!, right!)`，right 失败 | 撤销整块，含已交给它的 left 分段 | §8.2 |
| 跨包调用未写合同的导出 `self~` 方法，同时借着接收者的其他字段 | 拒绝 | 按整个接收者计 |
| 导出方法写 `with self{stats~}`，调用时借着 `items` | 接受 | 签名承诺 |
| 库作者修改函数体或私有字段，有效签名不变 | 下游不受影响 | §7.3 |
| 私有字段 `n: i32` 改为 `Cell<i32>`，S 失去 `Share` | 破坏兼容 | 推导事实属于有效签名 |
| 导出 `pub fn ring() -> Node@` | 接受 | 结果域只需安置权，新槽可读写 |
| `fn make<@p, @r>(h: N@p) -> N@r` 写 `h.x`；调用时 p、r 为同一域，且借着 `n.x^` 传入 n | 拒绝 | 已有槽另需权限，按实际身份合并 |
| `pub fn make<@r>(s: i32^r) -> N@r`，调用方只提供 g 的安置权，k 覆盖 g | 接受 | r 在输入中只作来源 |
| `parent<@r>() -> N@r` 中 `let a: N@r = child()` 后写 `a.x`，child 只在结果中以 r 为身份 | 接受 | 结果是本次新槽 |
| `choose<@p>(h: N@p, b) -> N@p` 的结果在 `a.x^` 存活时被写入，a 已传给 h | 拒绝 | 结果可能是旧槽 |
| 闭包写新槽 `n.x`，经要求 `@r{N.x~}` 的动态回调调用，同时借着 `n.x^` | 拒绝 | 新槽权限不代替域权限 |
| 私有字段 `words: Vec<str^a>` 改为 `Vec<str^b>`，a、b 为公开字段 | 破坏兼容 | 被借的公开字段属于有效签名 |
| 私有字段 `v: Vec<i32^a>` 改为 `Vec<i32~a>` | 破坏兼容 | 借用模式属于有效签名 |
| `Outer` 的 `Drop` 写 `with @p^`，其字段 `Inner` 的析构写 `p` | 拒绝 | 析构合同覆盖完整清理 |
| 新版本收窄所接受回调的权限上限 | 破坏兼容 | 回调逆变 |
| 把 `Cell<i32>` 安置进满足 `Share` 的 `struct @S` | 拒绝 | `Share` 域只收 `Share` 值 |
| 共享借用 `Cell` 字段 `h.c^` 后捕获进两个线程 | 拒绝 | 共享借用跨线程要求 `Share` |
| 跨线程子任务的并入块安置非 `Send` 值后正常结束，结果为 `()` | 拒绝 | 交出的槽随段跨线程 |
| `g: { blk: { let x = 1; @g { let h = (x^)@; () } } }` | 拒绝 | x 不覆盖最终存储 g |
| `let x = 1` 后 `blk: { @blk { let h = (x^)@; () } }` | 接受 | x 覆盖最终存储 blk |
| h 位于 g 的槽中，执行 `h.f = g` | 拒绝 | 所有者不得位于自己的槽中 |
| 两个线程共享 `g^`，经域指针写 `Cell` 字段 | 拒绝 | 共享读要求 `Share` |
| 对失效键再次 `Pool::remove` | 返回空值 | §8.3 |
| 一个紧凑域的域指针存入另一个紧凑域的同类型字段 | 拒绝 | 域身份不同 |
| 线性值在正常路径上未消费就离域 | 拒绝 | §5.1 |
| 线性值经 `!` 或手写错误返回离开 | 接受，调用 `abandon` | §5.1 |
| 并入块内 `let t = begin()`（`Txn`）后成功 `return ()`，t 未消费 | 拒绝 | 撤销不赋予放弃资格 |
| 并入块内 `let t = begin()` 后 `return t`，t 不依赖被撤销的槽 | 接受 | 责任随返回值转交 |
| `for` 消费 `Vec<Txn>` 时 `return None` | 接受，放弃剩余项 | 失败出口 |
| `for` 消费 `Vec<Txn>` 时 `break`，之后未消费迭代器 | 拒绝 | 正常提前退出 |
| `Box<Txn>` 在正常路径上未消费就离域 | 拒绝 | 实例化后自身线性 |
| 捕获子段安置权的闭包以 `Fn` 交给两个线程 | 拒绝 | 子段安置权独占 |
| 把对齐要求超过基址对齐的类型安置进紧凑域 | 拒绝 | §3.3 |
| `struct S { buf: [u8; 16], v: Vec<u8^buf> }` | 拒绝 | 内联数组不是 `StableAddr` |
| `pub fn` 的 `with` 中显式列出非 `pub` 字段 | 拒绝，提示并入 `_` | `_` 只以该项自身的可见性为准 |
| 析构经域指针读取已关闭的域 | 拒绝 | §9 |
| 并入块 all 内 `let l = go { @all { … } }`，另一任务的结果以 `!` 越过 all | 先取消并等待 l，再撤销 all | 任务默认属于并入块 |
| `let t = go { @g { … } }` 后、`t.wait()` 前在 g 中普通安置 | 拒绝 | 子段安置权尚未归还 |
| 迭代器定义了 `close`，`for` 中以 `!` 早退 | 先调用 `close` 再传播 | §5.1 |
| 经 `T^&` 写 `p.* = v` | 拒绝 | 只读裸指针 |
| 在 `unsafe` 外解引用裸指针 | 拒绝 | §4.4 |
| `let x = 1` 后取 `x.~&` | 拒绝 | 位置不可写 |
| 取得 `x.^&` 后写 x，之后不再解引用该指针 | 接受 | 取址不建立借用 |
| 返回 `U!E` 的函数中对 `T?` 写 `x!` | 拒绝，提示 `x.ok_or(e)!` | 失败层不符 |
| 返回 `U!(A \| B)` 的函数中对 `T!A` 写 `x!` | 接受 | 注入联合成员 |
| `a?.b()!.c`，a 为空 | 结果为空，不调用 b | 链整体短路 |
| 对 `T?` 写 `x ?? e => d` | 拒绝 | 只有错误可绑定 |
| `let v = m.get(k) ?? continue` | 接受 | d 不返回 |

---

## 13. 示例与 Rust 对照

### 13.1 双向链表（按键删除）

```zil
struct Node { val: i32, prev: Node@?, next: Node@? }
struct @List { head: Node@?, tail: Node@?, spare: Node@?, live: Pool<Node@> }

impl List {
    fn push_back(self~, v: i32) -> Key<@self.live> {
        let n = if let s? = self.spare {
            self.spare = s.next
            s.val = v
            s.prev = self.tail
            s.next = None
            s
        } else {
            Node { val: v, prev: self.tail, next: None }@
        }
        if let t? = self.tail { t.next = n } else { self.head = n }
        self.tail = n
        return self.live.put(n)
    }

    fn remove(self~, k: Key<@self.live>) -> i32? {
        let n = self.live.remove(k)!
        if let p? = n.prev { p.next = n.next } else { self.head = n.next }
        if let q? = n.next { q.prev = n.prev } else { self.tail = n.prev }
        n.next = self.spare
        self.spare = n
        return n.val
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

```zil
fn serve(reqs: [Request]^) {
    for r in reqs {
        let ast = parse(r.body^)         // parse 返回 Ast@，本轮析构并复用内存
        respond(ast)
    }
}

batch: {
    var roots: Vec<Node@batch> = []
    for x in xs {
        let a: Node@batch = ring()
        a.v = x
        roots.push(a)
    }
    process(roots^)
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

```zil
struct Task { run_next: Task@?, wait_next: Task@? }
struct @Sched { run: Task@?, wait: Task@? }

impl Sched {
    fn block(self~, t: Task@) {
        self.unlink_run(t)
        t.wait_next = self.wait
        self.wait = t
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

```zil
struct Node { edges: Vec<Node@> }
struct Graph { roots: Vec<Node@> }
struct @World { a: Graph, b: Graph }

impl World {
    fn bridge(self~, x: Node@, y: Node@) {
        x.edges.push(y)
        y.edges.push(x)
    }

    fn move_to_b(self~, n: Node@) {
        self.a.roots.retain(r => r != n)
        self.b.roots.push(n)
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

```zil
fn handle(conf: Config^, req: Request) {
    if let root? = conf.root {
        let top = ReqNode { cfg: root, parent: None }@
        process(req, top)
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

```zil
struct Edge { to: Node@, w: i64, label: String }
struct Node { dist: i64, edges: Vec<Edge>, inbox: Vec<(Node@, usize)> }

fn relax(n: Node@) {
    for e in n.edges^ {
        e.to.dist = min(e.to.dist, n.dist + e.w)
    }
}

fn expand(n: Node@) {
    for e in n.edges^ {
        let fresh = Node.empty()@n
        e.to.inbox.push((fresh, e.label.len()))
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

```zil
struct Entry { key: u32, val: Val, prev: Entry@?, next: Entry@? }
struct @Lru { cap: usize, map: HashMap<u32, Entry@>, head: Entry@?, tail: Entry@? }

impl Lru {
    fn get(self~, k: u32) -> Val^self? {
        let e: Entry@ = self.map.get(k^)!
        self.touch(e)
        return e.val^
    }

    fn put(self~, k: u32, v: Val) {
        if self.cap == 0 { return }
        if let e? = self.map.get(k^) {
            e.val = v
            self.touch(e)
        } else if self.map.len() < self.cap {
            let e = Entry { key: k, val: v, prev: None, next: None }@
            self.map.insert(k, e)
            self.touch(e)
        } else if let t? = self.tail {
            self.map.remove(t.key^)
            t.key = k
            t.val = v
            self.map.insert(k, t)
            self.touch(t)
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

```zil
struct Bus {
    hooks: Vec<Box<dyn Fn(u8) with @{Bus.hooks^, Bus.log~}>>,   // 闭包类型各异，显式装箱
    log: Vec<String>
}

fn wire(b: Bus@) {
    b.hooks.push(Box.new(d => {
        b.log.push(format("enter{}", d))
        if d > 0 { dispatch(b, d - 1) }
    }))
    b.hooks.push(Box.new(d => b.log.push(format("exit{}", d))))
}

fn dispatch(b: Bus@, d: u8) {
    for h in b.hooks^ { h(d) }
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

```zil
struct Parser { src: str^, pos: usize }

impl Parser {
    fn word(self~) -> str^self.src? {
        let rest = self.src[self.pos..].trim_start()
        let w = rest.split_whitespace().next()!
        self.pos = self.src.len() - rest.len() + w.len()
        return w
    }
}

struct Doc { text: Box<str>, words: Vec<str^text> }

fn parse(text: Box<str>) -> Doc {
    var d = Doc { text, words: [] }
    for w in d.text.split_whitespace() { d.words.push(w) }
    return d
}
```

- `Doc` 可整体移动，因为 `Box<str>: StableAddr`（§6.1）。依赖存续期间，来源不得改写、替换、移出或拆散。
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

```zil
swap(a.name, b.name)
if a != b { merge(a.items~, b.items~) }
if i != j { transfer(v[i]~, v[j]~) }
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

```zil
let root = g.root
let a = go sum_weights(root)
let b = go reset_marks(root)
let total = a.wait()
b.wait()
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

```zil
struct @Graph { nodes: Vec<Node@> }

fn build(g: Graph~, a: Part^, b: Part^) {   // g~ 提供安置权，拆成两个互斥子段随任务转交
    let l = go { @g { load(a) } }        // load 返回 Vec<Node@>
    let r = go { @g { load(b) } }
    let (xs, ys) = (l.wait(), r.wait())  // 子段归还，xs、ys 已是 Vec<Node@g>
    link(xs^, ys^)
    g.nodes.extend(xs)
    g.nodes.extend(ys)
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

```zil
struct Node { val: i64, prev: Node@?, next: Node@? }   // 普通域 24 字节，紧凑域 16 字节
struct @Graph: u32 { head: Node@? }

fn sum(g: Graph^) -> i64 {
    var s = 0
    var cur = g.head
    while let n? = cur { s += n.val; cur = n.next }
    return s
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

```zil
impl Linear for Txn {
    fn abandon(self) { self.conn.rollback() }
}

fn transfer(db: Db~, a: Acct, b: Acct) -> ()!DbError {
    let tx = db.begin()!
    tx.debit(a, 10)!          // 失败时传播，tx 走 abandon
    tx.credit(b, 10)!
    tx.commit()!              // 漏写此行则编译错误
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

## 14. 四项目标

以下是设计层面的判断，须由编译器实现与基准测试验证。

| 目标 | 相对 Rust | 依据 | 验收方式 |
|---|---|---|---|
| 性能 | 突破 | 环状结构无引用计数、无运行时借用标志、无下标越界检查；迭代域自动复用内存；紧凑域 4 字节指针且不搬动；并入块 O(1) 拼接；按字段的 TBAA | 同工作量、同清理与错误合同下的吞吐、峰值内存、尾延迟 |
| 安全 | 突破 | 安全律与 Rust 借用规则同构，并把悬垂归入其中；图、回调、自引用不再需要 unsafe 或 `RefCell`；字段级冲突在编译期发现；可恢复分配；线性类型保证协议完成 | 完整实现、反例集、形式化论证与独立验证 |
| 语法 | 图、arena、自引用场景突破；普通代码持平 | 三种指针、一条安全律；具体代码没有生命周期参数，抽象代码只有域参数一种；默认域隐式；可移动的图容器无需额外语法 | 固定对照任务，比较代码量与演进时需改动的接口和调用点 |
| 编译 | 持平，跨包增量占优 | 过程内检查加递归分量摘要；域身份与权限擦除，只有寻址表示参与特化（d 个维度至多 `3^d` 种组合，只实例化实际用到的）；跨包以有效签名为准，库的函数体与私有字段修改只要不改变推导事实，就不触发下游借用重查 | 冷检查、构建、私有修改、跨包修改与不同布局组合的实测 |

Rust 持平或更好的地方：单一来源的短寿命借用两边相同；切片上的下标图同样能边遍历边改其他字段；`SlotMap` 这类库把空闲表管理得更省代码；下标数据与地址无关，可以直接序列化——ZIL 用紧凑域或下标也能做到。ZIL 多一个“域指针”的概念，但默认的域是隐式的，只在跨域、循环中跨轮安置、并行构造和紧凑布局时需要显式书写。
