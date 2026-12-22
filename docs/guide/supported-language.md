# ZIL 当前支持范围（开发预览）

> **状态**：`0.10.0-dev`（规范 **`ZIL-0.10`**，基线能力继承自 `v0.9.1`）。支持环境为 Linux x86_64 与 Windows x64（Rust `1.100.0` + Clang / LLVM `23.1.4`）。
>
> - **新手入门**：先看 [快速开始](quickstart.md) 与 [语言导览](language-tour.md)
> - **标准库 API**：[`stdlib-reference.md`](stdlib-reference.md)
> - **语言权威规范**：[`_zil_design.md`](../../_zil_design.md)（`ZIL-0.10`）及三份专题规范（[`spec/traits.md`](../../spec/traits.md) / [`spec/scope.md`](../../spec/scope.md) / [`spec/async.md`](../../spec/async.md)）
> - **量化产品门与验收资产**：[`validation/README.md`](../../validation/README.md) 与 [`validation/product-gates.json`](../../validation/product-gates.json)

---

## 一、快速试跑

### 方式 A：使用预构建归档包（无需 Rust 或源码树）

- **Linux x86_64**（需系统 `clang` 链接器与 `libzstd1`/`libxml2`/`zlib1g`）：

```sh
sha256sum -c SHA256SUMS.txt
tar -xzf zil-v0.10.0-linux-x86_64.tar.gz
./zil-v0.10.0-linux-x86_64/bin/zil version
./zil-v0.10.0-linux-x86_64/bin/zil build zil-v0.10.0-linux-x86_64/examples/everyday-apps/json-processor -o ./json-processor --opt O2
```

- **Windows x64**（内置 `zil.exe` 与 `LLVM-C.dll`，需系统 `clang.exe` 与 Windows SDK/MSVC UCRT 导入库）：

```powershell
.\zil-v0.10.0-windows-x86_64\bin\zil.exe version
.\zil-v0.10.0-windows-x86_64\bin\zil.exe build .\zil-v0.10.0-windows-x86_64\examples\everyday-apps\json-processor -o .\json-processor.exe --opt O2
```

### 方式 B：从源码构建

详见 [构建与工具链](build.md)。简要命令：

```sh
cargo build --locked --no-default-features -p zil-cli
./target/debug/zil check examples/mainline/stream/main.zil --json
./target/debug/zil run examples/mainline/draft_foundations/main.zil --entry main
```

---

## 二、当前已支持的语言与标准库能力

> **诚实边界说明**：规范已冻结至 `ZIL-0.10`，右列如实区分“当前编译器正在落地的 `0.10` 规范项”与“Post-0.10 / 远期项”；未实现能力一律显式返回 `Unsupported` 或语法拒绝，绝不静默降级。

| 能力域 | 当前可用能力（已通过双后端验收） | 待落地项（`0.10` 实施队列 / Post-0.10） |
| --- | --- | --- |
| **标量与基础值** | 10 种整数（`i8`..`i64`/`isize`、`u8`..`u64`/`usize`）、`f32`/`f64`、`bool`、`char`；checked 默认算术 + 显式回绕（`+%`/`-%`/`*%`）；统一取反 `!x`、异或 `\|^`/`\|^=`；显式检查转换（`u8(x)`..`f64(x)`）；定长数组 `[T; N]`、切片 `[T]^`/`[T]~`、元组；裸指针 `T^&`/`T~&`/`c_void`（含 `Option<RawPtr>` 空指针 niche） | **Post-0.10**：浮点字面量模式匹配（`float literal patterns`） |
| **控制流、聚合与错误模型** | `struct`、`struct @S`（原生、`: u32`、`: u16` 紧凑域）、`enum`、`Option<T>`（`T?`）、错误联合 `T!E`（成功在前，显式 `.ok`/`.err`）；完整链式处理（`!` 传播含联合错误自动注入、`?.`/`?[` 可选链、`??`/`??=` 空替代与写回、`a?.f = rhs`）、匿名 Sum `A \| B`、具名/位置/后缀借用/非空解构（`p^`/`p~`/`p?`）、后置 `value match { ... }` 表达式（`Pipeline` 左结合、臂 `ValueBlock` 尾值与确定性析构、退场前置 `match`）、严格一元管道 `\|>`（右侧调用返回一元可调用对象，不自动插参，对齐 `PP03`/`PP04`）与确定性 `defer { ... }` | — |
| **所有权与借用** | 隐式仿射移动与确定性 `Drop`（支持 `struct` + `impl<@p> Drop` 与 `with @p^` 全清理合同、域槽位 LIFO 析构）；后缀共享/独占借用（`T^`/`T~`、`x^`/`x~`、`x.*`）与域参数 `<@a>`；流敏感域身份、`x@p`/`x@` 安置与可失败安置 `try_place(target, v)`、`struct @S`（原生分段存储与 `: u32`/`: u16` 紧凑偏移、`Option<T@>` 零值 niche、对齐检查 `E-COMPACT-ALIGN`）及受控省略 `@`；并入块 `@g { ... }` 与具名嵌套并入块 `lane: @g { ... }`（交出提升、早退/传播/撤销 LIFO 回滚与独立核验）；线性类型 `impl Linear`（`fn abandon(self)`、泛型 `?Linear` 放宽、结构化失败路径自动转发、`for` 迭代器 `std.iter.Close` 与非正常路径拒绝）；内部可变 `Cell<T>`（零开销单线程可变、`!Share`）与负向并发标记 `impl !Send`/`impl !Share`；内建位置操作 `swap(a, b)`、`replace(p, v)`、`take(p)`；受保护下标分离（`i != j` / `i < j` 证 `v[i]~` 与 `v[j]~` 不相交）；包内 SCC 接收者字段摘要、跨包 `with self{...}` / `_` 可见性边界、有效签名提取与兼容规则；`StableAddr` 兄弟字段借用校验；§11.1 结构路径 TBAA 与保守 `noalias` 别名代码生成；多输入借用返回、泛型 trait 与容器 lending；固定共享地址数组 `[T^a; N]`；裸地址 `.^&`/`.~&`（不建立借用）与 `unsafe` 独立核验（完整规范见 [`spec/scope.md`](../../spec/scope.md)） | **`0.10` 待落地**：标量域安置（`let count = 0@w`）与 `Pool<T>` 异步静止配合 |
| **泛型、Trait、闭包与动态派发** | 类型/常量/域参数泛型（含跨原生/紧凑域的 `<@s>` 多态与 `?Linear` 放宽约束）、trait/supertrait、关联类型/常量投影（`T.Item`）、默认/泛型方法、定义期义务检查；前置 `#Trait` 匿名静态泛型输入（支持 `#Trait^`/`~`、`(#A + B)^`、`#Fn~(...)`）与一般不透明静态返回（`-> #Trait`、`-> (#A + B)`、`-> #Iterator<Item = T>` 自动保留 `for` 循环 `Close`，退场类型位 `impl Trait`）；统一闭包协议 `Fn^`/`Fn~`/`Fn`（退场 `FnMut`/`FnOnce`）、闭包借用转发（`F^: Fn^`、`F~: Fn^ \| Fn~`，不转发消费型 `Fn`，支持多级转发）、被调方局部 `var` 形参（不进入 ABI/增量导出指纹，拒绝 `var self`）与函数指针自动满足 `Fn^`；借入 `(dyn Trait<@a>)^`/`(dyn Trait<@a>)~` 与拥有动态存储 `Box<dyn Trait[, Context<@a>]>`（`box_new` 构造）；非染色可挂起 `dyn Trait` 派发（无体槽默认可恢复 `(start, poll, drop)`，`with sync` 槽保持零帧直接 ABI，同步实现零堆适配，可挂起实现按次分配并即时释放调用帧，兼容跨包有效签名与独立 `zil-check` 核验）；完整规范见 [`spec/traits.md`](../../spec/traits.md) | **`0.10` 待落地**：`-> _`/`F.Output`、受限跨包 Implied Bounds、三层方法级 `dyn` 兼容、一等域动态指针 `dyn Trait@p`；**Post-0.10**：`dyn` 常量泛型实参、可挂起裸函数指针 `fn(...)` |
| **容器与标准库** | `Vec<T>` / `Vec<u8>`（含 `.at()`/`.at_mut()`/`.as_slice()`/`.as_mut_slice()`）、`Pool<T>` / `Key<@p>`（代际槽位池与静态跨实例键校验）、`Cell<T>`（单线程内部可变）、`std.string`（UTF-8 与零拷贝 `Str<@a>`）、`std.utf8`、`std.int`/`std.float`、`std.iter`（统一 `Option<Self.Item>` 顺序迭代、`SliceIter`、惰性闭包 `Map`/`Filter` 与 `LendingIterator`）、POD/owning `HashMap`/`HashSet`、`std.graph`（受检票据图）、`std.io`/`std.buffered_io`（统一 `BufSource` 内存/文件/网络缓冲读协议）/ `std.fs`/`std.path`/`std.env`/`std.time`/`std.net`（Linux epoll 与 Windows Winsock2 非阻塞异步 TCP/UDP 及 `NetBufReader`） | **`0.10` 待落地**：标准值协议 `Eq`/`Hash`/`Ord`、容器刷新与事件并发策略组合子；**Post-0.10**：完整 Unicode 排版/locale、TLS |
| **并发、异步与 FFI** | 非染色无栈异步（挂起自动推导、直接/可恢复双 ABI、稳定帧与自动固定、唤醒驱动 M:N 固定线程池协程执行器与无锁 Vyukov FIFO 注入器、定时器最小堆、可复用有界 `blocking(...)` 阻塞池、`go`/`go@s` 任务与 `Task<@s, T>`、`select` 竞速、`sync { ... }` / `with sync`、`SyncOnly` 跨挂起点检查、协作取消与任务域退出自动静止、`for` 自动 `close`、`task.try_reserve` 预留启动与有界任务组 `TaskGroup`（`task.Group`，静止时精确归还槽位）、三项独立裸机/零堆/可失败容量构建核验与静态 RAM 上界报告 `--bare-metal`/`--with-blocking-pool`/`--no-heap`/`--fallible-capacity`/`--default-task-capacity`/`--ram-budget`/`--async-capacity-report`、`std.task` 唤醒驱动异步原语 `Signal`/`Limit`/`Chan`/`TaskSet`/`task.Mutex`/`sleep*`/`timeout*`/`try_join`，完整规范见 [`spec/async.md`](../../spec/async.md) 与 [`async-guide.md`](async-guide.md)）；仿射 `Mutex<T>`/`MutexGuard`、`AtomicI32`/`I64`/`U64`/`Usize` 与有序原子/强 CAS、保留能力 trait `Send`/`Share`/`Linear`/`StableAddr`/`SyncOnly`（含 `impl !Send`/`impl !Share`）；C FFI（标量/裸指针 `T^&`/`T~&`/`c_void~&`/空指针 niche/静态回调与同步 `c_with_callback`） | **`0.10` 待落地**：词法串行执行器 `serial @w { ... }`（全交权点借用不变量 + 泛型条件域固定）与不透明返回 `Close` 有效签名合同 |
| **编译期计算与扩展** | `#(expr)` / `#{ ... }` 纯编译期求值、常量泛型 `#N: Type` 与 `#name { ... }` 语法扩展 | **Post-0.10**：`#emit`/`#splice`/`#if`/`#for` 宏展开、`#[cfg]` 条件编译、运行期 `Type` 值 |
| **工程工具与原生交付** | `Zil.toml` 清单与路径依赖、`zil check`/`build`/`run`/`test`/`fix`（含 `zil fix --from-09` 显式 0.9 → 0.10 迁移）、具名 AST 往返打印与独立安全核验器 `zil-check`、语义缓存与对象缓存、Linux x86_64 与 Windows x64 原生 O0/O2 代码生成 | **`0.10` 性能专项**：细粒度增量失效拆分与布局/合同等价泛型共享；**Post-0.10**：LSP/格式化器、集中式包注册表、macOS / ARM64 发布、GPU/IME/ZUI |

---

## 三、真实可运行示例与产品门说明

- **8 类完整多模块日常应用**（[`examples/everyday-apps/`](../../examples/everyday-apps)）：文本统计与文件搜索、CSV 处理、JSON 解析与序列化、CLI Todo、HTTP/1.1 服务与客户端、文件批处理、图依赖分析、异步任务调度器。
- **独立安全核验与失败分类**：CLI 严格区分 `Success`、`SafeReject`（安全拒绝，不得生成产物）、`Unsupported`（未实现能力显式拒绝）、`ResourceLimit`（超配额）与 `InfraError`。
- **产品验收声明**：`v0.9.1` 基线已通过全套语言能力族、8 类日常应用、10,000 并发无栈异步与 Rust 对照基准校验；`0.10.0` 当前处于规范收编冻结与分批落地阶段；[`validation/product-gates.json`](../../validation/product-gates.json) 规定的正式稳定版产品门持续独立跟踪，正式稳定版将升至 `1.0.0`。
