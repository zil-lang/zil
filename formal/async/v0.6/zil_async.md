# ZIL 异步与任务（终态设计 v0.6）

与《所有权、借用与域模型 v0.11》（下称域模型）共用术语：域即作用域（scope）。示例按小节独立，省略无关定义。Rust 对照取 tokio 1.x，Go 对照取 1.23+；对照代码未经编译验证。

---

## 1. 概览

- **调用即等待**：没有 `async`/`await`。函数是否挂起由编译器推导，调用写法不变，同一套库同时服务同步与异步代码。
- **显式启动**：`go f(x)` 把调用放进新任务并返回句柄。任务属于一个词法域，域退出前任务必然结束。
- **无栈**：可挂起函数编译为状态机，帧放在任务存储中，地址不变；跨挂起点的借用照常有效，没有 `Pin`。
- **三个构造**：语言只增加 `go`、`select`、`nosuspend`。通道、计时、限流、超时都在标准库。
- **取消**：协作式，只在挂起点生效，沿任务树向下传播，清理完成才算结束。

---

## 2. 符号

| 写法 | 具名节点 | 含义 |
|---|---|---|
| `go f(a)`、`go { … }` | `Go{scope: 默认, body}` | 在新任务中运行调用或块，得到 `Task<@s, T>` |
| `go@s f(a)`、`go@s { … }` | `Go{scope: s, body}` | 任务属于域 s |
| `select { p = e => h, … }` | `Select{arms}` | 并发推进各分支，取最先完成者 |
| `nosuspend { … }` | `NoSuspend{block}` | 块内不得有挂起点 |
| `with nosuspend` | `Contract{nosuspend}` | 函数或函数类型承诺不挂起 |

- 符号只是解析器表层对具名节点的缩写；检查器、诊断与工具只认节点，换语法不改语义。
- `go` 后紧跟的 `@name` 总是任务域。以并入块为任务体时写 `go { @g { … } }`。

---

## 3. 挂起

### 3.1 挂起点

- 挂起只发生在调用中：标准库原语（I/O、计时、通道、`wait`、`yield_now`）及直接或间接调用它们的函数。运算符、字段访问、析构不挂起。
- 每个挂起点都是取消点（§6）和迁移点（§4.3）。原语已就绪时可以不挂起直接返回，但仍检查取消。
- 每段代码都在某个任务中运行。`main` 是根任务；`thread.start(f)` 新建的线程以固定在该线程的根任务运行 f，挂起时阻塞该线程。因此不需要 `block_on`。

### 3.2 可能挂起

“可能挂起”是语言唯一可见的效果，属于函数的推导事实。

- **包内**：按函数体与调用图推导，递归分量一起求解。
- **跨包**：属于有效签名（域模型 §7.3）。不挂起改为可能挂起是破坏性变更，反之兼容。
- **泛型**：按实际实参的事实单态化。`map(xs, f)` 在 f 不挂起时整体不挂起。
- **无函数体的 ZIL 接口**（trait 方法、`dyn`、函数指针、`Fn` 类型）默认可能挂起。写 `with nosuspend` 收窄，每个实现、装箱与转换处核验。
- **外部函数**与传给外部代码的回调不得挂起。会阻塞的外部调用用 `blocking`（§9）。
- **禁区**：`Drop`、`abandon`、`nosuspend` 块、`with nosuspend` 函数、外部回调、退出过程（域任务等待除外，§5）。在其中调用可能挂起的函数即报错，诊断给出挂起链。

### 3.3 跨挂起点的值

- 帧不移动，跨挂起点的借用照常有效。
- 实现 `NoSuspend` 的类型（OS 锁守卫、线程局部借用）的值不得跨挂起点存活。诊断指出持有处与挂起点。
- `nosuspend { … }` 保证块内不与同线程的其他任务交错，用来保护跨多条语句的不变量。跨线程仍靠 `Send`/`Sync`。
- 因为挂起点在源码中不可见，`nosuspend` 把“这里不会被打断”从注释变为编译期检查。

---

## 4. 任务

### 4.1 启动

- `go f(a, b)` 先在当前任务中按序求值 f 与实参，再在新任务中执行调用。`go { … }` 按闭包规则捕获。
- 每个任务属于一个域，称为任务域。默认的任务域按下表确定，写 `go@s` 改变：

| 位置 | 默认任务域 |
|---|---|
| 函数或闭包的调用体 | 该调用体 |
| `if`、`match`、普通块、循环、迭代 | 沿用外层 |
| 并入块的块体 | 该并入块 |

- **分支与循环沿用，调用与并入块重新定域。** 循环中的 `go` 因此并发运行，函数返回前全部结束。
- s 可以是标签、绑定到词法域的域参数，或省略。捕获与实参中的借用须覆盖任务域。任务域内声明的命名值可以借给其中的任务，因为域退出时先等待任务，再析构命名值（§5）。
- 任务只属于词法域：函数、闭包调用体、块、循环、迭代、并入块。`struct @S` 实例不能承载任务，因为实例可以被泄漏，而析构不能挂起。
- 域参数承载任务时，调用处须把它绑定到词法域。“域参数是否承载任务”属于有效签名。

### 4.2 句柄

`go` 返回 `Task<@s, T>`，s 为任务域，T 为结果类型。句柄不可复制，不得离开 s。

| 操作 | 作用 |
|---|---|
| `t.wait() -> T` | 等待完成并取得结果；子任务 panic 时在此处重新抛出 |
| `t.cancel() -> T?` | 取消并等待结束；若已先完成，返回结果 |
| 丢弃句柄 | 放弃结果；任务照常运行，由 s 等待 |

- 任务持有的借用存活到 `wait` 或 `cancel` 返回；句柄被丢弃时，这些借用延续到 s 结束。
- 业务错误是普通结果，`t.wait()!` 照常传播。
- `wait` 不会观察到取消。能取消某个任务的只有它的句柄（`cancel` 已消耗句柄）和它的域（此时等待方也在被取消的范围内，§6）。

### 4.3 线程

- 执行器在多个工作线程上运行任务，任务可以在挂起点迁移。同一时刻一个任务只在一个线程上运行，交接时带获取/释放同步。
- **迁移条件**：帧中跨挂起点存活的值满足域模型 §9 的跨线程条件（拥有值与独占借用要求 `Send`，共享借用要求目标 `Sync`）。
- **自动固定**：条件不满足时，任务在这些值存活期间固定在当前线程。编译器在相应区间插入固定计数，因此不需要 `spawn_local`。
- **任务之间转交**的内容（启动时的捕获与实参、结果、句柄）不满足跨线程条件时，子任务在父任务的当前线程启动，双方在转交存续期间都固定在该线程。
- 当 `T: Send` 时，`Task<@s, T>` 为 `Send`。

### 4.4 结束与 panic

- 任务完成时立即归还执行存储；结果保留到 `wait` 或句柄丢弃。
- 任务 panic 时，先在任务内展开清理，再把 panic 存入句柄，`wait` 时重新抛出。句柄已丢弃的，由任务域在退出时重新抛出；有多个时取启动最早的，其余附在其中。
- panic 采用展开还是终止，是运行时配置。`Drop`、`abandon` 内新发生的展开使进程终止（域模型 §9）。

---

## 5. 域与等待

**域退出前，其任务必然结束。** 出口类别按域模型 §5.1 确定。

| 出口 | 对尚未结束的任务 |
|---|---|
| 正常：到达块尾、`return`、`break`、`continue` | 等待 |
| 失败：`!` 早退，或编译期确定返回错误或空值 | 取消并等待 |
| 展开、取消 | 取消并等待 |

- 等待发生在退出过程中、析构命名值之前，是退出过程中唯一允许的挂起。
- 退出过程屏蔽取消（域模型 §9）。父任务在等待时被取消，不会中断等待，取消会转给尚未结束的子任务。
- **错误短路**不需要专门原语：在块内写 `t.wait()!`，一个任务失败即离开块，其余任务被取消。
- **嵌套**：子任务中的 `go` 默认属于子任务的调用体，子任务完成前会等待它们。整棵任务树严格嵌套。
- **并行构造**：`go { @g { … } }` 让任务独占 g 的一个子段（域模型 §8.2）；在 `wait` 或域结束之前，父作用域不在 g 中做普通安置。

---

## 6. 取消

- **来源**：
  - `t.cancel()`；
  - 任务域的失败、展开或取消出口；
  - `select` 的落选分支；
  - 父任务被取消时，传给其域中的任务。

  取消沿任务树向下传播，不向上传播。
- **生效**：只在挂起点生效。被取消的任务在当前或下一个挂起点不再返回，转入取消出口，按域模型的出口规则清理：
  - 线性值调用 `abandon`；
  - 撤销未完成的并入块；
  - 域内任务取消并等待；
  - 析构命名值。

  没有挂起点的计算循环可以调用 `yield_now()` 提供取消点。
- **屏蔽**：整个退出过程屏蔽取消。`nosuspend` 块与不挂起的函数本来就没有取消点。
- **不可捕获**：取消出口一直传到任务边界，任务以“已取消”结束。
- **原语的取消安全**：可取消原语须二选一，要么完成，要么无副作用地取消（通道不丢消息，计时器注销）。借用缓冲区的 I/O 要等外部不再访问缓冲区，才从取消中返回（例如等待 io_uring 的取消确认）。
- **优雅停机不用取消**：传入停止信号，让任务在正常路径上收尾，收尾过程可以挂起。取消出口只做同步清理。

---

## 7. select

```zil
select {
    r = c.get(a) => r,
    r = c.get(b) => r,
    _ = sleep(secs(3)) => HttpError.Timeout,
}
```

- 每个分支写作 `模式 = 表达式 => 处理`，模式不可失配。select 的值是胜出分支处理部分的值。
- **执行方式**：各分支表达式在当前任务内并发推进，交替运行，共享当前线程，不并行。因此分支不要求 `Send`，可以借用当前帧，但各分支的借用须两两相容。
- **胜负**：
  - 按源码次序启动分支；分支未挂起即完成时直接胜出，后续分支不再启动。
  - 之后同一批被唤醒的分支按源码次序恢复，最先完成的分支胜出。
  - 源码次序就是同时就绪时的优先级。循环中需要公平时，轮换分支次序或使用通道的公平接收。
- **落选**：胜者确定后，其余分支在当前挂起点取消，按取消出口清理完毕，然后才运行胜者的处理部分。处理部分在 select 所在的域中运行，可以 `break`、`return` 或 `!`。
- **超时**就是一个 `sleep` 分支，计时从 select 开始。`timeout(d, f) -> T?` 是库函数。

---

## 8. 迭代

- 只有一个 `Iterator`：`next(self~) -> Item?`，是否挂起按实现推导。同步集合与异步游标共用适配器和 `for`。
- 迭代器可以定义 `close(self)`。`for` 在离开循环的每条控制流路径上调用它，包括自然结束、`break`、`return`、`!` 和越过它的 `continue`。`close` 可以挂起，是迭代器的消费函数；展开与取消时不调用，迭代器按普通值析构或放弃。
- 借用迭代 `for x in it~` 不调用 `close`，迭代器留给原持有者。
- 线性迭代器未定义 `close` 时，按域模型 §5.1 检查。

---

## 9. 标准库原语

以下都是库，不是语言构造。

| 原语 | 作用 |
|---|---|
| `sleep(d)`、`sleep_until(t)` | 计时挂起 |
| `yield_now()` | 让出并检查取消 |
| `Chan<T>(n)` | 有界通道：`send` 在满时挂起，`recv() -> T?` 在关闭且为空时返回空 |
| `Limit(n)` | 计数许可：`take()` 挂起直到取得 `Permit`，`Permit` 析构即归还 |
| `Signal` | 一次性通知：`fire()`、`wait()`，用于停机 |
| `TaskSet<@s, T>` | 动态句柄集：`add(t)`，`next() -> T?` 按完成次序取结果，`cancel_all()` |
| `try_join(f, g)` | 并发运行两段，按时间先后，首个错误即取消另一段 |
| `timeout(d, f) -> T?` | 用 select 实现 |
| `blocking(f) -> T` | 在阻塞线程池运行不挂起的 f；被取消时仍等 f 结束 |
| `task.Mutex<T>` | 守卫可以跨挂起点；OS 锁的守卫是 `NoSuspend` |

- I/O 驱动在资源创建时绑定（默认取当前执行器的驱动），之后随资源走。测试替身经构造参数注入。
- 执行器由程序入口配置，库代码不传递上下文对象。

---

## 10. 编译器与运行时

- **ABI**：
  - 不可能挂起的函数用直接 ABI，与普通函数相同，在工作线程栈上运行。
  - 可能挂起的函数用可恢复 ABI，多传一个帧游标。未挂起时按普通返回，只多一次标志判断。
- **帧**：
  - 每个可挂起函数的帧布局静态确定，只保存跨挂起点存活的值。
  - 静态调用的被调帧嵌入调用方帧，不同调用点共用重叠区。没有递归和动态调用的任务，一次分配全部帧。
  - 递归与动态调用在任务存储中按栈序 bump 分配帧段，返回时退回，不需要手写间接层。
- **任务存储**：来自执行器的分段池，任务完成即归还。同线程归还无锁，跨线程归还走队列。任务分配失败使进程终止，同 `x@`。
- **恢复**：唤醒直接跳到最内层挂起的帧，返回时直接跳回调用方续体（用 musttail 或蹦床），恢复为 O(1)，不从根重新轮询。
- **调度**：
  - 工作窃取；固定计数非零的任务不被窃取。
  - 标准原语内置协作预算，持续就绪的任务定期让出。
  - 不做抢占：长时间计算的任务应使用 `blocking` 或 `yield_now()`。
- **select**：各分支的帧是当前帧的子区，胜负与取消在当前任务内完成，不创建任务。
- **取消**：任务头有一个取消标志，挂起点检查一次加载。
- **擦除**：任务域与固定状态不参与单态化；“可能挂起”随泛型实参一同特化。

---

## 11. 健全性条件

| 条件 | 要求 |
|---|---|
| 结构化 | 任务只属于词法域，域退出前任务结束。词法域不可泄漏，所以借用栈上数据的任务不会悬垂 |
| 帧 | 帧在任务存储中不移动，任务结束后才回收 |
| 借用 | 交给任务的借用覆盖任务域，存活到 `wait`/`cancel` 返回或域结束 |
| 禁区 | `Drop`、`abandon`、`nosuspend`、外部回调与退出过程（域任务等待除外）中没有挂起点；`NoSuspend` 值不跨挂起点 |
| 取消 | 只在挂起点生效；原语要么完成、要么无副作用地取消；借用缓冲区的 I/O 在外部停止访问后才返回 |
| 跨线程 | 迁移时帧中存活值满足跨线程条件，否则固定；任务间转交同理；同一任务单执行者，交接带获取/释放 |
| select | 胜负确定后，落选分支清理完毕才运行处理部分 |
| 效果 | “可能挂起”的推导覆盖全部调用；无体接口默认可能挂起，收窄须核验 |

**证明策略**：

- 把任务视为任务域内的并发子计算，对任务域存在性的共享借用覆盖任务全程。
- 挂起点视为帧上的访问点，取消视为挂起点上的额外出口。
- 另需独立引理：退出等待与取消屏蔽的交互、固定计数的正确性、select 的落选清理。

---

## 12. 判例

| 程序 | 结果 | 依据 |
|---|---|---|
| `for x in xs { go handle(x) }` | 接受，并发运行，函数返回前全部结束 | 循环沿用调用体 |
| 迭代内 `let buf = …` 后 `go use(buf^)` | 拒绝，提示移入或在迭代内加标签 | 借用不覆盖任务域 |
| `it: { … go@it use(buf^) }`，buf 在 it 内声明 | 接受，每轮结束等待本轮任务 | 命名值在等待后析构 |
| `let t = go fill(b~)`，`t.wait()` 后读 b | 接受 | `wait` 结束借用 |
| 丢弃 `go fill(b~)` 的句柄后读 b | 拒绝 | 借用延续到域结束 |
| `t1.wait()!` 失败 | 取消同域其余任务并等待，再析构命名值 | 失败出口 |
| 正常 `return` 时仍有任务在运行 | 等待后返回 | 正常出口 |
| `t.cancel()` 后再 `t.wait()` | 拒绝 | 句柄已消耗 |
| 把句柄存入字段并带出任务域 | 拒绝 | 句柄不得离开 s |
| `go@self f()`，self 为 `struct @S` | 拒绝 | 实例不承载任务 |
| `start<@s>() -> Task<@s, T>`，调用方把 s 绑定到 `struct @S` 实例 | 拒绝 | 须绑定词法域 |
| `go @g { … }`，g 为 `struct @S` 实例 | 拒绝，提示写 `go { @g { … } }` | `go@name` 总是任务域 |
| 闭包内 `go f()` | 接受，闭包返回前等待 | 调用重新定域 |
| `Drop` 中调用可能挂起的函数 | 拒绝 | 禁区 |
| `nosuspend` 中调用未写 `with nosuspend` 的 `dyn Fn` | 拒绝 | 无体接口默认可能挂起 |
| 外部回调中调用可能挂起的函数 | 拒绝 | 禁区 |
| OS 锁守卫存活时调用 `fetch()` | 拒绝 | `NoSuspend` |
| 帧中的 `Rc` 跨挂起点存活 | 接受，该区间固定在当前线程 | 自动固定 |
| 把 `Cell` 字段的共享借用交给子任务 | 接受，父子固定在同一线程直到借用结束 | 转交不满足 `Sync` |
| `Task<@s, Rc<T>>` 的句柄跨挂起点存活 | 接受，持有方与子任务同线程固定 | 句柄非 `Send` |
| 库把函数从不挂起改为可能挂起 | 破坏兼容 | 有效签名 |
| select 两个分支同时写 `x~` | 拒绝 | 分支并发推进 |
| select 第一个分支未挂起即完成 | 第一个分支胜出，后续分支不启动 | 源码次序 |
| select 中落选的 `recv` | 消息不丢 | 原语取消安全 |
| 被取消的任务正在 `nosuspend` 块中 | 块后的首个挂起点生效 | 只在挂起点生效 |
| 父任务在退出等待中被取消 | 继续等待，取消转给子任务 | 退出屏蔽 |
| 任务 panic，句柄已丢弃 | 任务域退出时重新抛出 | §4.4 |
| `for r in cursor` 中 `break` 或 `!` | 先调用 `cursor.close()` | §8 |
| 展开越过 `for` | 不调用 `close`，按普通值析构 | §8 |

---

## 13. 示例与 Rust、Go 对照

### 13.1 并发读取，失败短路

```zil
fn read_both(r1: Socket~, r2: Socket~) -> IoError!(usize, usize) {
    var b1 = [0u8; 4096]
    var b2 = [0u8; 4096]
    let t1 = go r1.read(b1~)
    let t2 = go r2.read(b2~)
    let n1 = t1.wait()!          // 失败：取消 t2，等它结束，再析构 b1、b2
    let n2 = t2.wait()!
    process(b1[..n1]^, b2[..n2]^)
    return (n1, n2)
}
// 需要按时间先后短路：let (n1, n2) = try_join(() => r1.read(b1~), () => r2.read(b2~))!
```

```rust
async fn read_both(r1: &mut TcpStream, r2: &mut TcpStream) -> io::Result<(usize, usize)> {
    let (mut b1, mut b2) = ([0u8; 4096], [0u8; 4096]);
    let (n1, n2) = tokio::try_join!(r1.read(&mut b1), r2.read(&mut b2))?;
    process(&b1[..n1], &b2[..n2]);
    Ok((n1, n2))
}
```

```go
func readBoth(ctx context.Context, r1, r2 Reader) (int, int, error) {
    var b1, b2 [4096]byte
    var n1, n2 int
    g, gctx := errgroup.WithContext(ctx)
    g.Go(func() (err error) { n1, err = r1.Read(gctx, b1[:]); return })
    g.Go(func() (err error) { n2, err = r2.Read(gctx, b2[:]); return })
    if err := g.Wait(); err != nil { return 0, 0, err }
    process(b1[:n1], b2[:n2])
    return n1, n2, nil
}
```

| | Rust | Go | ZIL |
|---|---|---|---|
| 染色 | `async`/`.await` | 无 | 无 |
| 执行 | 同一任务内轮询，不并行，无分配 | 两个 goroutine，缓冲区逃逸到堆 | 两个任务，池分配，可并行 |
| 失败后 | 丢弃另一个 future | 取消 ctx 并等待 | 取消并等待，借用随后结束 |

**结论：** 相对 Rust 持平，ZIL 少染色但多两次任务创建；相对 Go 小幅优势。

### 13.2 竞速与超时

```zil
fn fetch_fast(c: Client^, a: str^, b: str^) -> HttpError!Bytes {
    return select {
        r = c.get(a) => r,
        r = c.get(b) => r,
        _ = sleep(secs(3)) => HttpError.Timeout,
    }
}
```

```rust
async fn fetch_fast(c: &Client, a: &str, b: &str) -> Result<Bytes, HttpError> {
    tokio::select! {
        r = c.get(a) => r,
        r = c.get(b) => r,
        _ = tokio::time::sleep(Duration::from_secs(3)) => Err(HttpError::Timeout),
    }
}
```

```go
func (c *Client) FetchFast(ctx context.Context, a, b string) ([]byte, error) {
    ctx, cancel := context.WithTimeout(ctx, 3*time.Second)
    defer cancel()
    ch := make(chan result, 2)
    go func() { d, err := c.Get(ctx, a); ch <- result{d, err} }()
    go func() { d, err := c.Get(ctx, b); ch <- result{d, err} }()
    select {
    case r := <-ch: return r.data, r.err
    case <-ctx.Done(): return nil, ErrTimeout
    }
}
```

- Rust 同步丢弃落选的 future，落选者已派生的任务会脱离；ZIL 的落选分支走取消出口，连同其子任务清理完毕后才返回。
- 同时就绪时，tokio 默认随机，ZIL 按源码次序。

**结论：** 相对 Rust 持平；相对 Go 明显优势，Go 需要 goroutine、channel 与 ctx 胶水，落选的 goroutine 不受等待。

### 13.3 异步游标与提前退出

```zil
fn first_alert(rows: Cursor) -> DbError!Alert? {   // Cursor: Iterator<Item = DbError!Row>，定义了 close
    for r in rows {
        let a = parse_alert(r!)!
        if a.critical { return a }                 // 离开循环前调用 rows.close()，! 早退同样调用
    }
    return None
}
```

```rust
async fn first_alert(mut rows: Cursor) -> Result<Option<Alert>, DbError> {
    let res = async {
        while let Some(r) = rows.next().await {     // Stream 与 Iterator 是两套接口
            let a = parse_alert(r?)?;
            if a.critical { return Ok(Some(a)); }
        }
        Ok(None)
    }.await;
    rows.close().await;                             // Drop 不能 await，须手动关闭
    res
}
```

```go
func firstAlert(ctx context.Context, db *DB) (*Alert, error) {
    for row, err := range db.QuerySeq(ctx) {        // 提前退出时 yield 返回 false，QuerySeq 内 defer 关闭游标
        if err != nil { return nil, err }
        a, err := parseAlert(row)
        if err != nil { return nil, err }
        if a.Critical { return &a, nil }
    }
    return nil, nil
}
```

**结论：** 相对 Rust 明显优势，一套 `Iterator` 加自动 `close`；相对 Go 持平，Go 1.23 的 range-over-func 同样统一，但要传递 ctx。

### 13.4 带背压与停机的服务器

```zil
fn serve(ln: TcpListener~, stop: Signal^) {
    let limit = Limit(10_000)
    loop {
        select {
            _ = stop.wait() => break,
            (p, c) = (limit.take(), ln.accept()) => go handle(p, c),   // 许可随任务结束归还
        }
    }
}   // break 正常离开：等待全部连接处理完；serve 被取消则取消全部连接并等待
```

```rust
async fn serve(ln: TcpListener, stop: CancellationToken) {
    let limit = Arc::new(Semaphore::new(10_000));
    let tracker = TaskTracker::new();
    loop {
        let (permit, conn) = tokio::select! {
            _ = stop.cancelled() => break,
            r = async { (limit.clone().acquire_owned().await.unwrap(), ln.accept().await) } => r,
        };
        tracker.spawn(handle(permit, conn));        // 'static：许可与连接须为拥有值
    }
    tracker.close();
    tracker.wait().await;
}
```

```go
func serve(ctx context.Context, ln net.Listener) {
    stop := context.AfterFunc(ctx, func() { _ = ln.Close() })
    defer stop()
    sem := make(chan struct{}, 10_000)
    var wg sync.WaitGroup
    defer wg.Wait()
    for {
        select {
        case <-ctx.Done(): return
        case sem <- struct{}{}:
        }
        conn, err := ln.Accept()
        if err != nil { <-sem; if ctx.Err() != nil { return }; continue }
        wg.Add(1)
        go func() { defer wg.Done(); defer func() { <-sem }(); handle(conn) }()
    }
}
```

**结论：** 相对 Rust 小幅优势，省去 `Arc`、跟踪器的关闭与等待和 `'static`；相对 Go 明显优势，省去信号量 channel、`WaitGroup` 与两处停机判断。

### 13.5 跨函数的借用任务

```zil
fn start_read<@s>(r: Reader~s, buf: [u8]~s) -> Task<@s, IoError!usize> {
    return go@s r.read(buf)
}

fn load(r: Reader~, idx: Index~) -> IoError!Data {
    var buf = [0u8; 65536]
    let t = start_read(r, buf~)      // s 绑定为本函数体
    idx.rebuild()                    // 与读取并行，可在其他线程
    let n = t.wait()!
    return decode(buf[..n]^)
}
```

```rust
async fn load(r: &mut Reader, idx: &mut Index) -> io::Result<Data> {
    let mut buf = vec![0u8; 65536];
    let (n, ()) = tokio::join!(r.read(&mut buf), idx.rebuild());   // 同一任务内交替，不并行
    Ok(decode(&buf[..n?]))
}
```

```go
func load(r io.Reader, idx *Index) (Data, error) {
    buf := make([]byte, 65536)
    type res struct{ n int; err error }
    ch := make(chan res, 1)
    go func() { n, err := r.Read(buf); ch <- res{n, err} }()
    idx.Rebuild()
    x := <-ch
    if x.err != nil { return Data{}, x.err }
    return decode(buf[:x.n]), nil
}
```

- Rust 的 `tokio::spawn` 要求 `'static`。由于 future 可以被泄漏，借用式的作用域异步任务在 Rust 中无法安全提供。ZIL 的任务属于不可泄漏的词法域，借用任务可以真正并行。
- Go 写法自由，但编译期不保证 goroutine 在返回前停止访问 buf。

**结论：** 相对 Rust 中等优势（借用任务可并行）；相对 Go 小幅优势（结构化，有静态保证）。

### 13.6 临界区与锁守卫

```zil
struct Stats { inflight: Cell<u32>, peak: Cell<u32> }   // 共享它的任务自动固定在同一线程

fn enter(s: Stats^) {
    nosuspend {                        // 以后有人在此加入挂起调用即编译错误
        let n = s.inflight.get() + 1
        s.inflight.set(n)
        s.peak.set(max(s.peak.get(), n))
    }
}

fn lookup(c: OsMutex<Cache>^, k: Key) -> Val {
    let g = c.lock()                   // OS 锁守卫：NoSuspend
    if let v? = g.get(k^) { return v.clone() }
    drop(g)                            // 删去此行则下一行拒绝：守卫跨挂起点
    return fetch(k)
}
```

- Rust 的 `.await` 可见，肉眼即可审查。持 `std::sync::MutexGuard` 跨 `.await` 只在多线程 `spawn` 中因 `!Send` 被拒绝，`LocalSet` 中仅有 clippy 警告；共享 `Cell` 需要 `Rc` 与 `LocalSet`。
- Go 依赖运行期与竞态检测器。

**结论：** 相对 Rust 小幅优势，检查不依赖执行器种类；相对 Go 明显优势。

### 13.7 递归挂起

```zil
fn size(p: Path^) -> IoError!u64 {
    let m = meta(p)!
    if !m.is_dir { return m.len }
    var total = 0
    for e in read_dir(p)! { total += size(e!.path^)! }
    return total
}
```

```rust
async fn size(p: &Path) -> io::Result<u64> {
    let m = tokio::fs::metadata(p).await?;
    if !m.is_dir() { return Ok(m.len()); }
    let mut total = 0;
    let mut rd = tokio::fs::read_dir(p).await?;
    while let Some(e) = rd.next_entry().await? {
        total += Box::pin(size(&e.path())).await?;   // 递归 async 须手动装箱，每层一次堆分配
    }
    Ok(total)
}
```

```go
func size(p string) (int64, error) {
    fi, err := os.Stat(p)
    if err != nil { return 0, err }
    if !fi.IsDir() { return fi.Size(), nil }
    es, err := os.ReadDir(p)
    if err != nil { return 0, err }
    var total int64
    for _, e := range es {
        n, err := size(filepath.Join(p, e.Name()))
        if err != nil { return 0, err }
        total += n
    }
    return total, nil
}
```

**结论：** 相对 Rust 小幅优势，递归帧在任务存储中按栈序分配，不需要装箱；相对 Go 持平。

---

## 14. 四项目标

以下是设计层面的判断，须由编译器实现与基准测试验证。

| 目标 | 相对 Rust | 相对 Go | 依据 | 验收方式 |
|---|---|---|---|---|
| 性能 | 持平到小幅占优 | 明显占优 | O(1) 恢复，不从根重新轮询；静态调用帧嵌套、一次分配；递归帧不装箱；不挂起的函数零开销；无 GC、无可增长栈。代价：`dyn` 默认走可恢复 ABI，`go` 有任务创建 | 同工作量的吞吐、尾延迟、每任务内存、上下文切换开销 |
| 安全 | 突破 | 突破 | 借用式任务结构化且健全；任务不会成为孤儿；`NoSuspend` 与 `nosuspend` 在任何执行器下都静态检查；借用缓冲区 I/O 的取消安全由原语合同保证；数据竞争在编译期拒绝 | 反例集、形式化论证、取消与停机的故障注入 |
| 语法 | 突破 | 持平 | 无 `async`/`.await`、`Pin`、`'static`、`Box::pin`、`Arc` 胶水；一套 `Iterator`；`go` 与 Go 同形但带结构化等待；比 Go 多借用与域参数，少 ctx 传递 | 固定对照任务，比较代码量与改动面 |
| 编译 | 持平 | 落后 | 只多一项推导事实（可能挂起），按调用图一次求解；无 async 状态机的嵌套类型膨胀；Go 编译器更快 | 冷构建与增量构建实测 |

Rust 持平或更好的地方：`.await` 让挂起点在源码中可见；`join!`/`select!` 在同一任务内组合，无需创建任务；生态成熟。Go 更好的地方：抢占式调度，长计算不会占住工作线程；编译更快；没有借用标注。ZIL 只在跨函数借用任务（`<@s>`）、显式任务域和 `with nosuspend` 时需要额外书写。
