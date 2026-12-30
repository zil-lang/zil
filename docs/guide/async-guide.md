# ZIL 无色异步与任务示例指南

> 本指南对应 [`spec/async.md`](../../spec/async.md)（§1–§13）的示例、Rust/Go 对照与目标说明（非规范性指南）。
>
> - 本页底部的「可运行验收示例」为完整源码（```` ```zil ````），由 CI 在 `O0` / `O2` 下自动编译、验证并执行。
> - §13 中的对照片段为省略外围业务类型定义的概念示例（```` ```zil-snippet ````），聚焦异步与任务边界写法对比。

---

## 13. 示例与 Rust、Go 对照

前八例保留常规用法；网络、数据库与设备示例展示接口形态，实际编译与执行回归见 `crates/zil-driver/tests/` 中异步与任务域原生测试。部署及容量见 §13.9 起。

### 13.1 同任务并发读取

```zil-snippet
fn read_both(r1: Socket~, r2: Socket~) -> (usize, usize)!IoError {
    var a = [0u8; 4096];
    var b = [0u8; 4096];
    let (m, n) = try_join(() => r1.read(a~), () => r2.read(b~))!;
    process(a[..m]^, b[..n]^);
    return (m, n);
}
```

```rust
let (m, n) = tokio::try_join!(r1.read(&mut a), r2.read(&mut b))?;
process(&a[..m], &b[..n]);
```

**结论。** 两者都能在同一任务借用两个缓冲区，Rust 的核心调用更短。Go 的 `errgroup.WithContext` 可等待两项，读取实现须响应取消。普通 `io.Reader.Read` 没有上下文参数。

### 13.2 竞速、超时与消息

```zil-snippet
fn fetch_fast(c: Client^, a: Str, b: Str) -> Bytes!HttpError {
    let end = now() + secs(3);
    return select {
        _ = sleep_until(end) => .err(HttpError.Timeout),
        r = c.get(a) => r,
        r = c.get(b) => r,
    };
}
```

```rust
let end = tokio::time::Instant::now() + Duration::from_secs(3);
tokio::select! {
    biased;
    _ = tokio::time::sleep_until(end) => Err(HttpError::Timeout),
    r = c.get(a) => r,
    r = c.get(b) => r,
}
```

**结论。** 任一结果都能胜出，包括错误。Tokio 可指定轮询顺序，但分支表达式的构造和首次轮询有别。Go 的 `select` 直接支持通道。三个版本都不能靠取消撤回已经送达的请求。

### 13.3 游标与提前返回

```zil-snippet
fn first_alert(rows: Cursor) -> Alert?!DbError {
    for r in rows {
        let a = parse_alert(r!)!;
        if a.critical { return Option.Some(a); }
    }
    return Option.None;
}
```

```rust
let out = async {
    while let Some(r) = rows.next().await {
        let a = parse_alert(r?)?;
        if a.critical { return Ok(Some(a)); }
    }
    Ok(None)
}.await;
rows.close().await;
out
```

**结论。** 假定游标须显式完成一次可挂起且无业务错误的关闭，ZIL 在自然结束、成功早返和传播错误时共用一条规则。Go 的 range-over-func 可在生产者内 `defer` 关闭。三者仍需定义异常中止时的资源状态。

### 13.4 有限并发与停机

```zil-snippet
fn serve(ln: TcpListener~, stop: Signal^) -> ()!IoError {
    let limit = Limit(10_000);
    loop {
        select {
            _ = stop.wait() => break,
            (p, accepted) = (limit.take(), ln.accept()) => {
                let conn = accepted!;
                go handle(p, conn);
            },
        }
    }
    return ();
}
```

`handle` 在内部处理连接错误。许可随任务清理归还。等待接入时停机，已取得的许可也要归还。正常停机等待存量连接。接入错误按失败出口取消存量。若接入可先在内核完成，落选时须关闭或移交已经接受的连接。

**结论。** Rust 可用 `Semaphore` 与 `JoinSet`，Go 可用通道与 `WaitGroup`。Rust 的 `TaskTracker.wait()` 只等待，单独使用不能实现失败时取消。ZIL 自动覆盖两种出口。长寿命服务器须回收已结束任务的记录，不能按累计连接数增长。

### 13.5 让借用任务真正并行

```zil-snippet
fn load(r: Reader~, idx: Index~) -> Data!IoError {
    var buf = [0u8; 65536];
    let t = go r.read(buf~);
    idx.rebuild();
    let n = t.wait()!;
    return decode(buf[..n]^);
}
```

把启动逻辑封装后可写 `let t = start_read(r, buf~)`，见 `spec/async.md §4.2`。只有工作线程和实际转交条件允许时才会并行。

```rust
let n = std::thread::scope(|s| {
    let t = s.spawn(|| rt.block_on(r.read(&mut buf)));
    idx.rebuild();
    t.join().unwrap()
})?;
decode(&buf[..n])
```

**结论。** Rust 可在同步外层使用作用域线程，让工作线程驱动异步读取。此处假定运行时可从该线程进入，读取与重建无相互依赖。Tokio 的 `join!` 可借栈上数据，同一任务内交替推进。普通 `spawn` 要求 `'static`。ZIL 把可借用、可在线程池并行和可挂起等待放在同一个调用接口上。

### 13.6 临界区

```zil-snippet
fn enter(s: Stats^) {
    sync {
        let n = s.inflight.get() + 1;
        s.inflight.set(n);
        s.peak.set(max(s.peak.get(), n));
    };
}

fn lookup(c: OsMutex<Cache>^, k: Key) -> Val {
    let g = c.lock();
    if let v? = g.get(k^) { return v.clone(); }
    drop(g);
    return fetch(k);
}
```

**结论。** 首例假定同线程共享 `Cell` 且没有同步重入。第二例即使自动固定，持 OS 锁守卫跨 `fetch` 仍报错。Tokio 的 `spawn` 在单线程运行时也要求 `Send`，`spawn_local` 可接受该守卫跨挂起。

### 13.7 递归

```zil-snippet
fn size(p: Path^) -> u64!IoError {
    let m = meta(p)!;
    if !m.is_dir { return m.len; }
    var total: u64 = 0;
    for e in read_dir(p)! { total += size(e!.path^)!; }
    return total;
}
```

**结论。** Rust 的直接递归 `async fn` 需要间接层，常写 `Box::pin(size(&path)).await?`，也可改用显式工作表。Go 可直接递归。ZIL 省去手写间接层，深度仍消耗存储。比较时统一遍历次序、符号链接策略和同时打开的目录数。

### 13.8 并行任务按完成次序处理

```zil-snippet
fn batch(jobs: Vec<Job>) -> ()!JobError {
    let set = TaskSet.new();
    for j in jobs { set.add(go run(j)); }
    while let r? = set.next() { record(r!); }
    return ();
}
```

这里 `set` 的操作通过内部同步管理队列，`run` 返回 `Item!JobError`，`record` 接受完成顺序。任务属于 batch，`r!` 会越过这个域。要限制在途数量且及时发现错误，先派发固定数量的任务，每取回一项再补一项。先派发全批可能延迟观察错误。

**结论。** 与 Rust 的 `JoinSet::join_next` 对照。若要等到取消清理完成，Rust 错误路径须显式排空或 `shutdown().await`。ZIL 在离域时等待。普通 `go` 循环没有自动背压。

### 13.9 同一函数，两种部署

```zil-snippet
fn sample(rx: Receiver~, stats: Stats~) -> u32!IoError {
    var buf = [0u8; 128];
    let t = go rx.read(buf~);
    stats.update();
    let n = t.wait()!;
    return checksum(buf[..n]^);
}
```

| 部署 | 生成策略 |
|---|---|
| 常规服务器 | 使用已有执行器及其任务分配路径，不传入容量参数 |
| 单核裸机，至多一个 sample 同时执行，只有这里派发该子任务 | 根任务与这一个子任务各有足额稳定存储，执行器用静态就绪位 |
| 多处并发调用 | 核验实例数和共享存储上限。不能把每个调用点只派发一次误算为全局只有一个任务 |

子任务借用父帧中的 buf。若其地址对驱动可见，排空前不能复用。统计更新和读取无需并行就能得到正确结果。单核上是否重叠，取决于实际调度与设备何时启动。

**结论。** 三种部署共用同一源码。全程序零堆仍要核验 `read`、`update`、驱动及其依赖。

### 13.10 容量不足时保留输入

```zil-snippet
fn serve(rx: Inbox~) {
    while let job? = rx.recv() {
        if let start? = task.try_reserve(handle) {
            drop(start(job));
        } else {
            reject(job);
        }
    }
}
```

`handle` 和 `reject` 都按值接管一个 Job，`handle` 自行处理业务错误。`drop` 只放弃结果，任务归 serve。Job 能移入任务，不能借用本轮临时值。若 Job 为线性类型，两条路径都须接管其责任。

**结论。** 满载分支没有移出 job，无需从失败闭包中拆还原值。先取得需要等待的输入，再尝试预留。服务必须给任务和驱动留下调度机会。

### 13.11 只有一个启动位置

```zil-snippet
for x in xs {
    let t = go compute(x);
    record(t.wait());
}
```

假设没有竞争者，且每项内部不再使用这一组。每轮正常继续前已归还，所需上限为一。若不需要独立任务，直接写 `record(compute(x))` 更简单。

改成 `for x in xs { go compute(x); }` 后，所有任务可同时在途，丢弃句柄不提供上限。即使每个任务都没有挂起点，也不能假设它在下一次启动前必已执行。

```text
一个位置    预留 → 派发 → 请求取消 → 驱动和子任务停止 → 清理 → 归还
允许再取      否     否       否              否        否      是
```

若任务在取消生效前已完成并交出结果，按该结果的实际去向结清。超时、接收取消请求、归还业务许可都不能代替最后一步。

**对照。** Rust 的 Embassy 可以为入口静态配置任务池。ZIL 希望沿用普通词法域借用和同一个 `go`。静态任务存储本身已有成熟先例。

---

## 14. 可运行验收示例（CI 自动执行）

下面是一段完整的结构化并发程序：子任务直接借用调用栈上的切片片段，父任务等待完成后继续读写，无需 `'static` 或 `Arc`：

```zil
fn partial_sum(xs: [i64]^) -> i64 {
    var acc: i64 = 0;
    var i: i64 = 0;
    while i < xs.len() {
        acc = acc + xs[i];
        i = i + 1;
    }
    return acc;
}

pub fn main() -> i32 {
    let data: [i64; 6] = [10, 20, 30, 40, 50, 60];
    let left = go { partial_sum(data[0..3]^) };
    let right = go { partial_sum(data[3..6]^) };
    let total = left.wait() + right.wait();
    if total != 210 {
        return 1;
    }
    return 0;
}
```

---

## 15. 四项目标

| 目标 | 可检验的主张 | 验收 |
|---|---|---|
| 性能 | 直接调用、叶帧恢复与稳定分段可减少部分成本 | 相同取消与清理合同下测吞吐、尾延迟、帧高水位、固定比例、长期任务记录数 |
| 安全 | 任务域强制结束，守卫检查独立于执行器 | 反例、独立验证、丢唤醒与取消故障注入、真实后端静止证明 |
| 语法 | 跨线程借用任务和可挂起迭代关闭有局部优势 | 对照同等并行、提前退出及失败清理的必要代码与接口改动 |
| 编译 | 推导免去逐层书写，成本仍须测量 | 递归、泛型回调、分支宽度与库签名变更的冷构建和增量重查 |

**宿主路径验收。** 用同一份普通程序、相同布局与后端选项，对照加入固定存储支持前后的有效签名、任务头大小、启动与恢复指令、分配及原子操作。检查未使用的策略是否从产物中消失。再测冷编译、吞吐和尾延迟。不能以单个包装函数的汇编等价代替整体验收。

**零堆验收。** 审计目标依赖和链接映像，验证实际 RAM 上限。故障注入覆盖最后一个空位、发布前失败、首次运行前取消、延迟回调、结果无人领取、满载排空和旧票据。指令模拟之外仍需真实中断、设备访问及栈高水位验证。

Rust 的 `.await` 在纯文本中可见，Go 的调度能缓解部分长计算占用线程的问题。ZIL 的取舍是推导挂起、显式启动、按域等完。性能、安全和编译速度以实现后的验证为准。
