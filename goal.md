# ZIL 实时任务看板与功能全景（Goal）

> 当前版本：**`0.10.0`**（规范 `ZIL-0.10`） · 更新：2026-12-21
>
> - **规范与源码（`main`）**：[`_zil_design.md`](https://github.com/zil-lang/zil/blob/main/_zil_design.md) · [`spec/README.md`](https://github.com/zil-lang/zil/blob/main/spec/README.md) · [`docs/guide/supported-language.md`](https://github.com/zil-lang/zil/blob/main/docs/guide/supported-language.md) · [`validation/product-gates.json`](https://github.com/zil-lang/zil/blob/main/validation/product-gates.json)
> - **工作流与协调**：[`workflow.md`](workflow.md) · [`coordination/README.md`](coordination/README.md) · [`AGENTS.md`](AGENTS.md)
> - **历史看板归档**：`v0.9.0`/`v0.9.1`、`ZIL 2.0` 与 `G1–G10` 完整过程见 [`goal@fa9008f99`](https://github.com/zil-lang/zil/blob/fa9008f99f7f29b0b54c8222badce94d59b7d7f3/goal.md) 及 [`records/`](https://github.com/zil-lang/zil/tree/fa9008f99f7f29b0b54c8222badce94d59b7d7f3/records)

---

## 一、语言功能整体全景（`G1`–`G10`）

状态：`✅ 已就绪`｜`🔄 0.10 升级中`｜`🟠 部分实现`｜`⚪ 远期（1.0）`。

| 域 | 能力域 | 总态 | 已落地基线（`v0.9.1`） | `0.10` 推进重点 | `1.0` 剩余差距 |
| --- | --- | --- | --- | --- | --- |
| **G1** | 基础类型、聚合、语法与模式 | 🔄 0.10 升级 | 10 整数 + `f32/f64`、后缀 `^`/`~`/`@`/`!`、`?.`/`??`/`??=`、`.ok`/`.err`、匿名 Sum、解构模式、`defer`、具名 AST 与 `zil fix` | 后置 `value match {}` 表达式 + 管道 `PP03`/`PP04` 修复（**G1.5**） | 浮点字面量模式、或模式/带标签 `break` |
| **G2** | 泛型、Trait 与闭包协议 | 🔄 0.10 升级 | 名义 trait/supertrait、关联项、默认/泛型方法、定义期检查、lending、高阶 `for<@a>`、闭包含 `Fn`/`FnMut`/`FnOnce` | `#Trait`、`Fn^`/`Fn~`/`Fn`、借用转发 + `var`（**G2.5**）；`F.Output`、跨包 Implied Bounds（**G2.6**） | 一般关联投影与任意 `Self` 常量求值 |
| **G3** | 所有权、借用与域模型 | 🔄 0.10 升级 | 隐式移动、`Drop`、`Linear`/`?Linear`、`T@p` + `struct @S`（原生/`: u32`/`: u16`）、并入块 `@g {}`、跨包 `with` 有效签名、`Cell<T>`、TBAA | 标量域安置（`0@w`）与 `Pool<T>` 异步静止配合（**G3.6**） | 更深嵌套投影与放宽 Alpha profile 静态上限 |
| **G4** | 编译期计算与元编程 | 🟠 部分实现 | `#(expr)`、`#{ yield }`、常量泛型 `#N: Type`、`#name { ... }` 语法扩展、冻结上下文与独立 CT 核验 | 保持稳定（`#` 前缀与 `#Trait` 无歧义共存） | `#if`/`#for`/`#emit`/`#splice` 完整展开、`#[cfg]`、高级 CT 反射 |
| **G5** | 动态抽象与异构派发 | 🔄 0.10 升级 | 借入 `dyn Trait^`/`~`、`Box<dyn Trait>`（`box_new`）、非染色可挂起 `dyn` 派发与实现见证核验 | 三层方法级 `dyn` 兼容（无 `?Sized`，**G5.4**）、一等域动态指针 `dyn Trait@p`（**G5.5**） | `dyn` 常量泛型实参、可挂起薄函数指针 |
| **G6** | 语义内核与独立安全核验 | ✅ 已就绪 | `zil-semantics` 单一规则源 + `zil-check` 独立证书/保真/CT 原定义核验；状态协议、`Replace`/`Store`/`Task`/`Cancel` 联合语义闭环 | 补齐 `dyn Trait@p`（**G6.4**）与 `serial @w {}` 全交权点借用/泛型条件域固定核验（**G6.5**） | 放宽 Alpha profile 上限（64 态/4 层路径等） |
| **G7** | 外部接口、C ABI 与裸指针 | ✅ 已就绪 | `T^&`/`T~&`/`c_void`（含空指针 niche）、`unsafe` 深度核验、Linux SysV & Win64 MSVC C ABI、`c_with_callback`、`AsyncRegistration` | 保持零退化 | 跨线程借入捕获回调、非 x86_64 目标 ABI |
| **G8** | 非染色无栈异步与并发 | 🔄 0.10 升级 | 自动挂起推导、双 ABI 稳定帧、无锁 Vyukov M:N 调度与 `Chan`、`go`/`select`/`sync`/`for` `close`、零堆/裸机/RAM 上界、仿射 `Mutex`/原子 | 词法串行执行器 `serial @w {}`、不透明返回 `Close` 与惰性异步效果（**G8.7**） | 更复杂跨模块无栈组合与泛型并发派生细节 |
| **G9** | 标准库与 ZUI | 🟠 部分实现 | `Vec`/`Pool`/`Cell`/UTF-8 & `Str<@a>`/`iter`/`HashMap`/`HashSet`/`graph`/`buffered_io`/`fs`/`path`/`env`/`time`/异步 `net` TCP+UDP；软件 UI 核 | `Eq`/`Hash`/`Ord` 与容器刷新（**G9.7**）、事件并发策略、ZUI 端到端示例与 Rust 对照（**G9.8**） | `G9.4–G9.6` ZUI（OS 窗口/GPU/字体/IME/应用层）、TLS/Unicode 排版 |
| **G10** | 工具链、性能与产品交付 | 🔄 0.10 性能 | Linux x86_64 & Win64 双后端（LLVM 23 + Clang）、8 类日常应用、常驻/语义/对象缓存、双平台 `v0.9.1` 发布、异步与编译吞吐基线 | `v0.10.0` 发版（**G10.8**）、细粒度增量失效拆分（**G10.9**）、布局/合同等价泛型共享与预算特化（**G10.10**） | LSP/格式化器/包生态、macOS/ARM64、`G10.6` 终态产品门（`1.0.0`） |

---

## 二、正在进行（Doing）

| 编号 | 事项 | 分支 / PR | 当前状态 | 退出条件 |
| --- | --- | --- | --- | --- |
| **G1–G10（0.10 规范）** | 版本号升至 `0.10.0` / `ZIL-0.10`、`spec/` 碎文件收编（`1 主 + 3 专题`）与文档同步 | `docs/zil-0.10-spec-consolidation` · [#251](https://github.com/zil-lang/zil/pull/251) | ✅ PR CI 全绿，待合入 `main` | 保持文档/索引/布局/跨平台 CI 全绿并合入 `main` |
| **G1.5 / G2.5** | 表面语法、闭包权限与匿名泛型（后置 `match`、管道修复、`Fn^`/`Fn~`/`Fn`、借用转发 + `var`、`#Trait`） | `feat/010-syntax-closures-and-anonymous-traits` · [#252](https://github.com/zil-lang/zil/pull/252) | 🟡 PR 已开（基于 #251），本地全门通过，等待 CI | 前端/类型/独立核验/双后端、`zil fix --from-09`、全仓迁移与正反例测试全链贯通并通过全门 CI |

---

## 三、待办队列（`0.10` 路线，沿用 `G1`–`G10` 编号）

### 第一阶段 — 语言前端、Trait、闭包与标准库

| 编号 | 事项 | 规划分支 | 核心范围 |
| --- | --- | --- | --- |
| **G2.6 / G5.4 / G9.7** | 推导减负、方法级 `dyn` 与标准库刷新 | `feat/010-implied-bounds-method-dyn-and-stdlib` | `Fn~(I.Item) -> _` + `F.Output`、受限跨包 Implied Bounds（**G2.6**）；三层方法级 `dyn` 兼容（**G5.4**）；新增 `Eq`/`Hash`/`Ord` 并刷新 `lib/std/`（`Map<I, F>`、`PodHashSet`/`PodHashMap`，**G9.7**） |

### 第二阶段 — 域动态派发、词法串行执行器与 `v0.10.0` 发版

| 编号 | 事项 | 规划分支 | 核心范围 |
| --- | --- | --- | --- |
| **G5.5 / G6.4** | 一等域动态指针 `dyn Trait@p` | `feat/010-dyn-trait-scope-ptr` | 双字 `{data_ptr/offset, vtable_ptr}`；域析构表与虚表职责分离；vtable 保留域权限/借用/挂起合同；禁经 `@p` 直接消费 `Fn` |
| **G3.6 / G6.5 / G8.7** | 词法串行执行器 `serial @w {}` | `feat/010-serial-scope-executor` | `serial @w {}`（实例域与词法域）；全交权点借用不变量与泛型/闭包/容器条件域追踪；v1 防护栏（禁返依赖域借用、禁嵌套等待环、`go` 默认继承、`Fn^` 重入）；不透明返回 `Close`/惰性异步效果；标量域安置与标准库并发策略/`Pool<T>` 静止 |
| **G9.8 / G10.8** | ZUI 端到端验证与 `v0.10.0` 发版 | `feat/010-zui-e2e-and-release` | 真实 ZUI 事件循环示例 + 同语义 Rust 对照基准；双平台全门验收并签发 `v0.10.0` |

### 第三阶段 — 编译性能专项

| 编号 | 事项 | 规划分支 | 核心范围 |
| --- | --- | --- | --- |
| **G10.9** | 细粒度增量失效 | `perf/010-incremental-export-isolation` | 拆分 `incremental.rs` `global_coherence_fp` 为 per-trait/per-type 粒度；隔离导出内联体与普通实现体，压降私有改动跨模块失效 |
| **G10.10** | 泛型代码共享与预算特化 | `perf/010-generic-sharing-and-spec` | 布局/合同等价泛型共享（域擦除 + 同布局共享）；预算化 quick-specialize 与 stdlib O3 / 业务 Dev 混合链接对照评测 |

---

## 四、最近完成（Recently Done，滚动保留最近 8 项）

| 完成项 | 关联域 | PR | 提交 |
| --- | --- | --- | --- |
| 宿主 `task_spawn` 无锁 Vyukov FIFO 注入器与双令牌热路径优化（`O8`） | G8 / G10 | [#250](https://github.com/zil-lang/zil/pull/250) | `f00517f` |
| 同步方法增量失效粒度优化、测试收紧与双平台 `v0.9.1` 签发（`V3-A`/`V3-B`） | G10 | [#249](https://github.com/zil-lang/zil/pull/249) | `e454eb9` |
| `SyncOnly` 待交付结果拒绝与 `TaskGroup` 并发父任务峰值收紧（`P0-N`） | G6 / G8 | [#248](https://github.com/zil-lang/zil/pull/248) | `438aa76` |
| `Cell` 借用解耦、`SyncOnly`/效果追踪补齐与回归加固（`P0-M2`） | G3 / G8 | [#247](https://github.com/zil-lang/zil/pull/247) | `2d71033` |
| 静态异步容量证明统一与异尺寸宿主 slab 上界收紧（`P0-M1`） | G8 | [#246](https://github.com/zil-lang/zil/pull/246) | `05f6c58` |
| 异步双令牌生命周期状态机统一与 `try_join` 阶段一取消修复（`P0-L3`） | G8 | [#245](https://github.com/zil-lang/zil/pull/245) | `4e76aee` |
| 异尺寸宿主分配段上界证明与容量分析收尾（`P0-L2`） | G8 | [#244](https://github.com/zil-lang/zil/pull/244) | `a83ec75` |
| 零堆显式 `TaskGroup` 物理槽绑定与静止后归还（`P0-L1`） | G8 | [#243](https://github.com/zil-lang/zil/pull/243) | `8637509` |

---

## 五、看板红线

1. **防退化**：子项通过不自动关闭父能力域；安全边界缺陷永远 P0 阻断；所有改动保持独立 `zil-check` 核验与正反例全链贯通。
2. **活证据优先**：日常 PR 以 Git 提交 + 自动化测试 + 绿灯 CI 证明；不向 `main` `validation/` 追加过程 JSON。
3. **禁止流水账**：`goal.md` 硬上限 **≤ 150 行 / 15 KB**（全景表原地刷新 + `Recently Done` 滚动保留最近 8–10 条单行摘要），**禁止**粘贴 CI Run URL、耗时、单测数或 ABI 流水账（详见 [`workflow.md`](workflow.md) §5）。
4. **版本切面归档**：每次小版本切换时，将旧版本流水与 `records/` 收拢为顶部单一 Git SHA 指针，同步刷新 `G1`–`G10` 全景表。
