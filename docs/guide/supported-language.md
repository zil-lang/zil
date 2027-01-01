# ZIL 当前支持范围（`v0.10.0`）

> **状态**：`0.10.0`（规范 **`ZIL-0.10`**，在 `v0.9.1` 基线上完成统一块表达式、定稿语法与底层借用/任务/形式化接口升级）。支持环境为 Linux x86_64 与 Windows x64（Rust `1.100.0` + Clang / LLVM `23.1.4`）。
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
| **标量与基础值** | 10 种整数（`i8`..`i64`/`isize`、`u8`..`u64`/`usize`）、`f32`/`f64`、`bool`、`char`、字节字面量 `b'A'`/`b'\xFF'`；checked 默认算术 + 显式回绕（`+%`/`-%`/`*%`）；统一取反 `!x`、异或 `\|^`/`\|^=`；受检数值转换（`x:>i64` / `i64(x)` / `x \|> i64`，编译期/解释器/原生后端一致）；定长数组 `[T; N]` 与重复数组 `[v; N]`（`Copy`、单次求值）、统一索引与切片（`a[i ?? 0]`、`a[lo..=hi]^`、`a?[lo..hi]^`）、切片 `[T]^`/`[T]~`、元组；裸指针 `T^&`/`T~&`/`c_void`（含 `Option<RawPtr>` 空指针 niche） | **Post-0.10**：浮点字面量模式匹配（`float literal patterns`） |
| **控制流、聚合与错误模型** | 统一块表达式 `BlockExpr`（强分号、换行纯空白、块尾产值、`_ = expr;` / `let _ = expr;`、`#[must_use]`、`outer:` / `break :outer expr;`）；`struct`、`struct @S`（原生、`: u32`、`: u16` 紧凑域）、`enum`（无载荷优选 `E.A`、后置变体投影 `cmd.Open` / `cmd^.Open` / `cmd~.Open`）、预导入 `Some`/`None` 与 `Option<T>`（`T?`）、错误联合 `T!E`（成功在前，仅成功隐式注入，显式 `.ok`/`.err`）；完整链式处理（`!` 传播、`?.`/`?[`/`?(` 可选链含 `pair?.0`/`cb?(args)` 与规范错误去重、`??`/`??=` 空替代与写回、`a?.f = rhs`、`Option`/`T!E` 组合子 `map`/`and_then`/`map_err`/`or_else`/`ok_or_else`/`as_ref`/`as_mut`/`filter`/`ok`/`err`/`flatten`/`transpose`）、匿名 Sum `A \| B`、后缀借用/非空解构（`p^`/`p~`/`p?`）、后置 `value match { ... }`、严格一元管道 `\|>` 与确定性 `defer { ... }` | — |
| **所有权与借用** | 隐式仿射移动与确定性 `Drop`；确定性普通 `=`（永远写左侧选中位置，覆写借用目标显式 `p.* = v`）+ 标量安全借用非递归自动读与复合赋值 `p += x`；后缀共享/独占借用（`T^`/`T~`、`x^`/`x~`、`x.*`）、域参数 `<@a>`、`x@p`/`x@` 安置、`struct @S`、并入块 `@g { ... }`、线性类型 `impl Linear`、`Cell<T>`、`impl !Send`/`impl !Share`、受保护下标分离、`with self{...}` 有效签名、`StableAddr`、结构路径 TBAA 与保守 `noalias`、固定共享地址数组 `[T^a; N]`；裸地址 `.^&`/`.~&`、`trust { ... }`、`with trust` 合同（不可经函数指针/泛型/闭包/Trait/`dyn`/跨包擦除）、`trust extern` 与 `zil-check` 独立核验（完整规范见 [`spec/scope.md`](../../spec/scope.md)） | **0.10 显式未开放**：`trust impl Send/Share`；**`0.10` 扩展**：标量域安置与 `Pool<T>` 异步静止配合 |
| **泛型、Trait、闭包与动态派发** | 类型/常量/域参数泛型，表达式显式类型应用统一 `.<T>`（含 `dyn` 专门化槽 `fn pick.<i32>;`，退场 `::<T>`）；trait/supertrait、关联投影（`T.Item`）、`-> _`/`F.Output`、受限跨包 Implied Bounds；前置 `#Trait` 与一般不透明返回；统一闭包协议 `Fn^`/`Fn~`/`Fn`、闭包借用转发、局部 `var` 形参；三层方法级 `dyn` 兼容、借入 `dyn Trait^`/`dyn Trait~`、一等域动态指针 `dyn Trait@p`、`Box<dyn Trait>`（`box_new.<dyn Trait>`）与可挂起 `dyn` 派发；完整规范见 [`spec/traits.md`](../../spec/traits.md) | **Post-0.10**：`dyn` 常量泛型实参、可挂起裸函数指针 `fn(...)` |
| **容器与标准库** | `Vec<T>` / `Vec<u8>`（含 `.get()`/`.get_mut()`/`.at()`/`.at_mut()`/`.as_slice()`/`.as_mut_slice()`）、`Pool<T>` / `Key<@p>`、`Cell<T>`、`std.cmp`（`Eq`/`Ord`/`Hash`）、`std.string`、`std.utf8`、`std.int`/`std.float`、`std.iter`（`Map`/`Filter`/`LendingIterator`）、POD/owning `HashMap`/`HashSet`、`std.graph`、`std.io`/`std.buffered_io`/`std.fs`/`std.path`/`std.env`/`std.time`/`std.net` | **Post-0.10**：完整 Unicode 排版/locale、TLS |
| **并发、异步与 FFI** | 无色无栈异步、`serial @w { ... }` 词法串行执行器、`go`/`go@s`、`select`、`sync { ... }` / `with sync`、`SyncOnly`、协作取消、`for` 自动 `close`、`std.task` 原语、仿射 `Mutex<T>`/`MutexGuard`、硬件原子原语与 C FFI（普通 `extern` 要求 `trust`，完整合同允许 `trust extern`；`main` 已支持 `#[align(N)]` 结构体/堆对齐与一等 `extern "C" fn(...)` 函数指针，跨 C 结构体仅限按指针传递，按值传结构体由 `E-FFI-DECLARATION` 静态拒绝） | — |
| **编译期计算、扩展与形式化验证** | `#(expr)` / `#{ ... }` 纯编译期求值、常量泛型 `#N: Type`、`#name { ... }` 语法扩展；`[pub] #spec [assume]` / `#proof` / `#model` / `#law` 一等形式化规范与可选程序证明（`zil prove`：运行期/有界检查、Z3/cvc5 SMT + 严格 Alethe 证明复检与 Lean 4 核验后端；`trust` 不自动成公理，缺失/未知/超时/后端不可用严格报未核验；与编译器常驻的 Layer-1 独立内存安全核验 `zil-check` 以及针对一等域核心模型的 [`validation/lean/`](../../validation/lean) 机械化证明分层区分，不声称整个编译器已获形式证明） | **0.10 显式未支持**：声明级与语句级 `#if` 选支物化；**Post-0.10**：`#emit`/`#splice`/`#for` 宏展开、`#[cfg]` 条件编译 |
| **工程工具与原生交付** | `Zil.toml`、`zil check`/`build`/`run`/`test`/`prove`/`fix`/`lock`（`fix` 默认模式不变义，支持 `--from-09` 显式迁移 `::<T>`/`unsafe`/旧写法）、[`zil-lsp`](editors.md)（多文件未保存增量诊断、跳转、悬停、补全、语义引用、安全重命名、验证后快速修复与 `.zilp` 伴随文件编辑，零 `zil-prove` 依赖）、具名 AST 往返打印与独立安全核验器 `zil-check`、细粒度增量失效与域擦除泛型代码共享；Linux x86_64 与 Windows x64 原生 O0/O2 双后端；**`main` 分支新增实验性目标**：Linux x86_64 宿主上的 `wasm32-unknown-unknown` 双后端（Clang / LLVM API × O0/O2，零导入无宿主子集，`scalar-v1` / `bytes-v1`，尚未包含于已发布的 `v0.10.0` 二进制归档中） | **Post-0.10**：独立代码格式化器、集中式包注册表、WASI、Wasm32 Tier 2 评定、macOS / ARM64 发布 |

---

## 三、真实可运行示例、版本切面与产品门说明

- **8 类完整多模块日常应用**（[`examples/everyday-apps/`](../../examples/everyday-apps)）：文本统计与文件搜索、CSV 处理、JSON 解析与序列化、CLI Todo、HTTP/1.1 服务与客户端、文件批处理、图依赖分析、异步任务调度器。
- **独立安全核验与失败分类**：CLI 严格区分 `Success`、`SafeReject`（安全拒绝，不得生成产物）、`Unsupported`（未实现能力显式拒绝）、`ResourceLimit`（超配额）与 `InfraError`。
- **三类验证分层**：
  1. **常驻编译期安全核验（Layer-1 `zil-check`）**：每次 `check`/`build`/`run`/`test` 无条件运行，独立复核所有权、借用、域、`Pool<T>` 键来源、清理顺序与并发安全。
  2. **可选程序级形式化证明（Layer-2 `zil prove`）**：对标注 `#spec`/`#proof`/`#model`/`#law` 的函数按需运行 SMT（Z3/cvc5 + Alethe）或 Lean 4 核验，与普通 CLI/LSP 路径隔离。
  3. **核心语义模型机械化证明（[`validation/lean/`](../../validation/lean)）**：针对一等域核心内存安全模型的 Lean 4.37.1 机械化证明（零 `sorry`），不代表整个编译器实现已被形式化证明。
- **`main` 与已发布 `v0.10.0` 归档的区分及源码迁移提示**：已发布的 `v0.10.0` 双平台归档（`fd29a73`）通过了 Linux x86_64 与 Windows x64 全量验证与 Alpha Acceptance（Fixed Projects 21/21、Roam 42+24、8 类日常应用）；当前 `main` 在其之上已合入 `zil prove` v3、数值正确性加固、`zil-lsp`、实验性 `wasm32-unknown-unknown`、原生 `extern "C" fn(...)` 函数指针、`#[align(N)]` 对齐与 `std.fs.StagedFile`。**注意源码迁移成本**：`main` 在 Linux 与 Windows 的 `std.io.Error` 中新增了 `Unsupported` 与 `CloseAfterPublish` 两个变体，旧代码若不含通配分支 `_ =>` 穷举匹配原 10 个变体，在 native 与 win64 目标均会报 `E-MATCH-NONEXHAUSTIVE`，需显式补充处理（`Unsupported` 表示严格暂存不可用且未创建目标；`CloseAfterPublish` 表示目标已发布但关闭报错，禁止盲重试或按名盲删）；Windows `StagedFile` 若两次按句柄处置均失败仍有残片可能（需观测时显式调用 `discard()`），且 `commit()` 成功不承诺断电持久性。[`validation/product-gates.json`](../../validation/product-gates.json) 规定的正式稳定版产品门持续独立跟踪，正式稳定版将升至 `1.0.0`。
