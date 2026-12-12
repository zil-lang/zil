### 一、ZIL 异步系统精简设计（v0.5 完整权威稿）

#### 1. 设计公理与定位
* **核心公理**：**等待方式（同步/异步）** 与 **执行拓扑（顺序 / 可选并发 / 必要并发）** 正交。业务层不分裂 `async`/`.await` 与双套标准库生态；只显性化并发关系、取消语义、借用边界与挂起敏感临界区。
* **技术路线**：无栈续体 + 稳定紧凑帧 + 按值帧游标 + 编译期三层效果模型 + 资源绑定 IO（明确放弃纤程栈、万能隐式 `Io`、任意异步 `Drop`、全语言线性类型）。
* **验收目标**（待原型实测，非纸面承诺）：吞吐达 Rust 90% 以上，冷编译 3～5 秒。

---

#### 2. 日常语言模型（7 个核心原语）
```rust
f()                         // 顺序调用，返回业务类型 T
|| expr  /  foo(x) { ... }  // 普通闭包与尾随闭包（统一承担冷计算，无独立 Op 概念）
all(f(), g())               // 同任务并发，全部 Closed 后返回元组
try_all(f(), g())           // 同任务并发，首错取消其余分支并等全部 Closed 后返回 Result
select { ... }              // 默认公平伪随机竞速（支持 select biased 与严格 timeout 子句）
spawn expr / spawn[s] expr  // 独立调度任务，归属监督域，返回 Task 句柄
for x in src { ... }        // 统一同步/异步迭代，内置所有权迭代器会话 close() -> ()
```
* **求值边界**：仅 `all`/`try_all`/`select`/`spawn` 自动冷封装操作数（`spawn expr` 整体冷封装）；普通函数参数严格立即求值。

---

#### 3. 状态机、错误通道与监督关闭
* **内部态与完成态**：`ValueReady(T)` 仅为内部态，不可交付或判胜；**`Closed`** 为唯一完成态（清理结束、子计算均 `Closed`、外部停访借用、旧通知退休），内部区分 `Completed(T) | Cancelled(origin) | Capacity`，仅成功态初始化结果槽。
* **双通道分离**：业务错误走 `Result<T, E>`；`Cancelled` 与固定池 `Capacity` 走隐式执行展开通道，普通 `all`/`try_all`/`select`/`scope`/`join()` 直接返回业务类型 `T`。`clock.timeout(d) { ... }` 返回 `TimedOut<T>`；仅 `run_in`、`block_on`、`task.join_outcome()` 物化 `ExecutionResult<T>`（原型不设任意 `catch_cancel`）。
* **监督域与统一句柄**：
  * `Task<s, T>` 仅为结果与控制句柄（`join()`、`cancel()`、`join_outcome()`）；丢弃句柄只放弃结果不取消任务，`forget` 不绕过监督（裸 `spawn` 未绑定给诊断提示）。
  * **默认归属顺序**：可调用体内，裸 `spawn` 优先归最近显式 `scope`，无则归当前可调用体隐式域（仅覆盖顶层局部，绝不跨函数继承，绝不延长内层块局部寿命）；跨调用提交须显式写 `spawn[s]`。
  * **退出顺序**：停止接纳 → 取消仍未完成的自有任务 → 等待全部 `Closed` → 执行 `defer` → 执行局部 `Drop`。每个 `defer` 为独立可调用清理体，内部裸 `spawn` 归属清理体自身隐式域（继承取消态），禁止向已关闭外层域 `spawn[outer]`。
  * **借用与回收**：编译期借用保守维持到监督域关闭（`join` 不自动缩窄）；运行期结果独立保存且通知退休后，回收不再被结果占用的执行存储。
  * **动态 `TaskSet`**（支持 `with_limit(n)`，绑定所属运行区/Arena 寿命，任务数据须覆盖运行区寿命）：`join_all(&mut self)` 独占等待当前任务 `Closed`（不主动取消、期间不接纳、之后可复用）；`close(&mut self)` 永久停止接纳、取消并排空（不可复用）；`Drop` 非阻塞发取消，运行时持续监督至排空。
* **三类关闭严格分界**：
  1. **监督关闭屏障**（`scope` 退出、`TaskSet::close()`）：不可因外部取消跳过，状态预留。
  2. **外部强制安全排空**（原子借用 I/O、借用型阻塞 FFI）：不可取消，提交前预留状态/通知/取消额度（固定池耗尽仍推进排空）；阻塞 FFI 经显式 `blocking_pool.run { ... }`，取消后仍等工作线程停访数据。
  3. **业务清理**（`defer`、`Iterator::close(&mut self) -> ()`）：正常/错误/取消均进入，取消路径默认不屏蔽取消（单条中止不跳过其他已登记清理），需有限收尾用 `shield(deadline) { ... }`（仅限取消屏蔽时长）；同步 `Drop` 严格 `nosuspend`（正常与展开路径执行，安全不依赖禁止 `forget`）；借用迭代器 `&mut it` 的 `close` 为空操作。

---

#### 4. 内存、ABI 与运行时调度
* **双轨 ABI**：Direct ABI（零异步帧，资源失败走显式返回值）vs Resumable ABI（按值寄存器传递 `FrameCursor { cur, end }` + 执行上下文，承接隐式展开通道）。地址逃逸局部变量提前落入稳定帧槽位，无逃逸标量 `Pending` 时落盘。
* **存储池与无堆模式**：物理块归 Executor/Worker 共享小粒度 slab 池；并发分支按需划取不重叠片区；顺序快路径零回收，溢出片区置 `owns_slice` 于 `Closed` 出口归还（同线程无锁、跨线程入归还队列）并滞后缓存防 hot-split。固定存储模式走 `run_in(fixed_storage) { ... }`（可选有界资源上界摘要）。
* **恢复与活性**：同 Task 单执行者 + Acquire/Release 停放握手；唤醒直达挂起续体，经 Trampoline（或 `musttail`）保证**恢复转交链** $O(1)$ 栈深（不含同步向下调用链）。标准可挂起操作内置**协作让出额度（Coop Budget）**防持续 Ready 饿死；禁止在异步工作线程内 `block_on`。

---

#### 5. 效果、临界区、线程安全与 IO
* **三层效果模型（$A_f \le U_f$）**：
  * `nosuspend` 严格表示 $U_f = 0$（合法用于 `Drop`、`nosuspend` 块与 Direct vtable 的 `nosuspend dyn Trait`）；`nosuspend module / impl` 批量设纯库默认。
  * `effects(cb, T::method)` 表达条件上界 $U_f = \bigvee U_i$（惰性适配器构造保持 `nosuspend`，效果挂在 `next`/`close`）。
  * 同包内自动推导；外部普通 `pub fn` / `trait`（含标准 `spawn`）默认 `may_suspend`。同源构建 $A_f=0$ 可乐观走 Direct ABI；开放/`dyn` 走 Resumable 协议（纯实现包薄 thunk）。
* **临界区与线程安全**：
  * `!SuspendSafe`（OS 锁守卫、TLS 借用守卫）禁止跨任意挂起点（含函数隐式关闭，报错指向退出点）；**`nosuspend { ... }` 词法块**原地保护无锁临界区与单线程防交错区。
  * 多线程执行器执行**全链路 `Send` 检查**（启动前冷捕获 + 挂起迁移态 + 跨线程交付结果）；单线程执行器（`spawn_local`）允许 `!Send` 跨挂起。
* **跨返回借用与 IO 绑定**：常见用 `[scope s](buf: &s mut [u8]) -> Task<s, T>`，长结果借用/不变嵌套保留 `[scope s, life a] ... where a: s`。IO 驱动绑定在资源句柄或构造注入字段（`Client { fs, clock }`），执行上下文严禁充当服务定位器。

---

### 二、核心场景精简实战对比：ZIL v0.5 vs Rust (1.85+ / Tokio) vs Go (1.23+)

#### 场景 1：通用惰性映射 + 同步/异步流消费（含提前退出清理）

```rust
// ZIL v0.5：一套 Iterator + 普通 for 通吃同步切片与异步游标；提前 return 自动进入 close()
nosuspend module std_iter;
pub fn map_iter<I, F, U>(src: I, f: F) -> MapIter<I, F>
where I: Iterator, F: FnMut(I::Item) -> U { MapIter { src, f } }

impl<I, F, U> Iterator for MapIter<I, F> where I: Iterator, F: FnMut(I::Item) -> U {
    type Item = U;
    effects(I::next, F::call) fn next(&mut self) -> Option<U> {
        match self.src.next() { Some(x) => Some((self.f)(x)), None => None }
    }
    effects(I::close) fn close(&mut self) { self.src.close(); }
}

// 同步临界区（Direct ABI）与异步流共用同一份 map_iter
nosuspend fn double_all(xs: &[i32]) -> Vec<i32> {
    var out = Vec::new();
    for v in map_iter(xs.iter(), |x| x * 2) { out.push(v); }
    out
}
fn first_alert(cursor: DbCursor) -> Result<Option<Alert>> {
    for item in map_iter(cursor, |r| parse_alert(r?)) {
        let a = item?;
        if a.is_critical() { return Ok(Some(a)); } // 退出自动进入 cursor.close()
    }
    Ok(None)
}
```
```rust
// Rust 1.85+：Iterator 与 Stream 依然分裂；AsyncFnMut 虽统一异步回调但调用方被迫进 async/.await
// 且异步游标无法靠 Drop 异步关闭，提前退出需手动 break + close().await
async fn map_items<T, U>(xs: &[T], mut f: impl AsyncFnMut(&T) -> U) -> Vec<U> {
    let mut out = Vec::with_capacity(xs.len());
    for x in xs { out.push(f(x).await); }
    out
}
async fn first_alert(mut cursor: DbCursor) -> Result<Option<Alert>> {
    let mut found = None;
    while let Some(row) = cursor.next().await {
        let a = parse_alert(row?)?;
        if a.is_critical() { found = Some(a); break; }
    }
    cursor.close().await;
    Ok(found)
}
```
```go
// Go 1.23+：range-over-func (iter.Seq2) 天然统一同步/异步且支持 yield 返回 false 时 defer Close
// 代价是 ctx 仍需随迭代器/回调层层传递，且错误处理无 ? 语法糖
func Map[T, U any](seq iter.Seq2[T, error], f func(T) (U, error)) iter.Seq2[U, error] {
    return func(yield func(U, error) bool) {
        for v, err := range seq {
            if err != nil { yield(*new(U), err); return }
            u, err := f(v)
            if !yield(u, err) { return }
        }
    }
}
func firstAlert(ctx context.Context, db *DB) (*Alert, error) {
    for a, err := range Map(db.QuerySeq(ctx), parseAlert) {
        if err != nil { return nil, err }
        if a.IsCritical() { return &a, nil } // yield=false 触发 QuerySeq 内 defer cursor.Close()
    }
    return nil, nil
}
```
> **评**：Go 1.23 的 `iter.Seq2` 在统一迭代上进步很大；ZIL 同时拿到了 Go 1.23 的生态统一 + Rust 的零 GC/Direct 优化 + 免 `ctx` 透传。

---

#### 场景 2：多路竞速 + 严格 3 秒超时

```rust
// ZIL v0.5：入口定绝对截止时间、判胜复核、败者 Closed 排空后才返回
pub fn fetch_fast(&self, a: &str, b: &str) -> Result<Bytes> {
    select {
        res = self.http.get(a) => res,
        res = self.http.get(b) => res,
        timeout self.clock.after(3.secs()) => Err(Error::Timeout),
    }
}
```
```rust
// Rust (Tokio)：需 async + 宏 + 显式 Instant，且丢弃败者不自动等待底层排空
pub async fn fetch_fast(&self, a: &str, b: &str) -> Result<Bytes> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    tokio::select! {
        res = self.http.get(a) => res,
        res = self.http.get(b) => res,
        _ = tokio::time::sleep_until(deadline) => Err(Error::Timeout),
    }
}
```
```go
// Go：仍需手动建 WithTimeout + channel + 2 个 goroutine（败者若不等易成后台孤儿）
func (c *Client) FetchFast(ctx context.Context, a, b string) ([]byte, error) {
    ctx, cancel := context.WithTimeout(ctx, 3*time.Second)
    defer cancel()
    ch := make(chan result, 2)
    go func() { d, err := c.http.Get(ctx, a); ch <- result{d, err} }()
    go func() { d, err := c.http.Get(ctx, b); ch <- result{d, err} }()
    select {
    case r := <-ch: return r.data, r.err
    case <-ctx.Done(): return nil, ErrTimeout
    }
}
```
> **评**：ZIL 明显最干净，比 Go 少掉整套 goroutine/channel 样板，比 Tokio 多了严格截止复核与败者排空。

---

#### 场景 3：同任务并发借用 + 失败短路

```rust
// ZIL v0.5：单任务零调度开销，首错取消另一路并等 Closed 后才归还 buf1/buf2
fn parallel_read(r1: &mut Socket, r2: &mut Socket) -> Result<(usize, usize)> {
    var buf1 = [0u8; 4096];
    var buf2 = [0u8; 4096];
    let (n1, n2) = try_all(r1.read(&mut buf1), r2.read(&mut buf2))?;
    process(&buf1[..n1], &buf2[..n2]);
    Ok((n1, n2))
}
```
```rust
// Rust (Tokio)：同样简洁高效，零 Task 分配；区别仅在 async/.await 与丢弃不自动等外部排空
async fn parallel_read(r1: &mut Socket, r2: &mut Socket) -> Result<(usize, usize)> {
    let (mut buf1, mut buf2) = ([0u8; 4096], [0u8; 4096]);
    let (n1, n2) = tokio::try_join!(r1.read(&mut buf1), r2.read(&mut buf2))?;
    process(&buf1[..n1], &buf2[..n2]);
    Ok((n1, n2))
}
```
```go
// Go (errgroup)：启动 2 个 goroutine + 闭包写外部局部变量（buf1/buf2 逃逸到堆），出错取消 ctx 并 Wait
func parallelRead(ctx context.Context, r1, r2 Reader) (int, int, error) {
    var buf1, buf2 [4096]byte
    var n1, n2 int
    g, gctx := errgroup.WithContext(ctx)
    g.Go(func() (err error) { n1, err = r1.Read(gctx, buf1[:]); return })
    g.Go(func() (err error) { n2, err = r2.Read(gctx, buf2[:]); return })
    if err := g.Wait(); err != nil { return 0, 0, err }
    process(buf1[:n1], buf2[:n2])
    return n1, n2, nil
}
```
> **评**：ZIL 与 Rust 处在同一简洁档位（ZIL 少 `async` 染色、带 `Closed` 排空），均比 Go `errgroup` 更紧凑。

---

#### 场景 4：带背压上限与优雅停机的服务器主循环

```rust
// ZIL v0.5：stop 同时覆盖 accept 与并发满额等待；defer 触发不可跳过的监督关闭屏障
fn serve(listener: TcpListener, stop: StopSignal) {
    let mut tasks = TaskSet::with_limit(10_000);
    defer { tasks.close(); }

    select {
        _ = stop.wait() => (),
        _ = {
            loop {
                match listener.accept() {
                    Ok(conn) => { tasks.spawn { handle_conn(conn) }; }
                    Err(e) => log_err(e),
                }
            }
        } => (),
    }
}
```
```rust
// Rust (Tokio)：需 Semaphore + JoinSet + 双层 select! 才能让 stop 同时打断背压与 accept
async fn serve(listener: TcpListener, stop: CancellationToken) {
    let sem = Arc::new(Semaphore::new(10_000));
    let mut set = JoinSet::new();
    loop {
        tokio::select! {
            _ = stop.cancelled() => break,
            Ok(permit) = Arc::clone(&sem).acquire_owned() => tokio::select! {
                _ = stop.cancelled() => break,
                Ok((conn, _)) = listener.accept() => {
                    set.spawn(async move { let _p = permit; handle_conn(conn).await; });
                }
            }
        }
    }
    set.shutdown().await;
}
```
```go
// Go 1.21+：用 context.AfterFunc 打断 Accept，仍需手动拼 sem channel + WaitGroup + 双处停机判断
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
        go func() { defer wg.Done(); defer func() { <-sem }(); handleConn(ctx, conn) }()
    }
}
```
> **评**：ZIL 在这个工程核心场景里**双杀现代 Rust 与现代 Go**，行数最少且无背压死锁、无连接泄漏。

---

#### 场景 5：临界区防挂起 + 跨函数借用式并行任务

```rust
// ZIL v0.5：nosuspend 块原地护航无锁临界区；[scope s] 支持跨函数返回借用型独立 Task
pub fn start_read[scope s](r: &s mut Reader, buf: &s mut [u8]) -> Task<s, Result<usize>> {
    spawn[s] r.read(buf)
}

fn run_with_critical(r: &mut Reader, state: &mut LocalState) -> Result<usize> {
    var buf = [0u8; 4096];
    let n = scope {
        let t = start_read(r, &mut buf); // 借用 buf 的独立并行任务
        nosuspend {                      // 编译器确保块内零挂起/零协作让出
            state.pending += 1;
            state.touch_tls();
        }
        t.join()?
    }; // 此处保证 t 已 Closed，之后安全读取 buf
    inspect(&buf[..n]);
    Ok(n)
}
```
* **对比 Rust**：Tokio 通用 `spawn` 要求 `'static`，无法直接写出 `start_read` 这类跨函数返回借用型 `Task`；对无锁单线程临界区也没有内建 `nosuspend { ... }` 静态检查（不过 `.await` 显式可见也能靠肉眼审）。
* **对比 Go**：写起来比 ZIL 更自由（零 `[scope s]`/`scope` 负担），但完全依赖 GC 堆逃逸，且编译期既不拦截跨挂起持锁/临界区交错，也不强制保证 goroutine 在返回前停止访问外部状态。

---

### 三、综合表现速览（ZIL v0.5 vs Rust 1.85+ vs Go 1.23+）

| 评估维度 | 相对 Rust 1.85+ (Tokio) | 相对 Go 1.23+ |
| :--- | :--- | :--- |
| **顺序业务与重构** | **明显更简**：零 `async`/`.await` 传染，普通闭包即冷计算 | **略简**：写法接近，省去 `context.Context` 层层透传 |
| **迭代器与异步流** | **明显更简**：消灭 `Iterator`/`Stream` 分裂 + 内置 `for` 自动 `close()` | **持平偏优**：和 Go 1.23 `iter.Seq2` 一样统一，多了免 `ctx` 与零 GC Direct 优化 |
| **竞速超时与服务停机** | **明显更简**：`select` 原生严格 `timeout` + `TaskSet` 消除背压双层 `select!` | **明显更简**：省掉 channel/`WaitGroup`/`AfterFunc` 胶水与孤儿风险 |
| **并发借用与跨函数任务** | **更强**：内建 `scope` 突破 `'static` 限制，`try_all` 带强排空 | **更重**：多出借用、`scope`、`[scope s]`、`!SuspendSafe` 学习成本 |
| **临界区安全护航** | **更细**：`!SuspendSafe` + `nosuspend {}` 弥补无 `.await` 的隐蔽挂起风险 | **更安全**：编译期拦截危险挂起与非法跨线程转移，Go 靠运行期与人肉检查 |
| **库作者边界成本** | **相当**：用 `nosuspend module` + `effects(...)` 换掉双套同步/异步 trait | **更重**：Go 库作者完全不写效果与地域合同 |

**最终定性**：v0.5 已经完整对齐 `async1` 的核心公理与全部三条边界，**语法表现稳稳落在“日常业务与流处理接近甚至局部优于 Go 1.23，并发组合与停机明显优于现代 Rust 与 Go，仅在无 GC 必需的借用和库契约边界付出可控代价”的理想区间**。接下来直接按验收清单构建最小原型、用数据验证 Rust 90% 与冷编译目标即可。