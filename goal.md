# ZIL 实时任务看板与功能全景（Goal）

> 当前版本：**`0.10.0`**（规范 `ZIL-0.10`） · 更新：2026-12-30
>
> - **规范与源码（`main`）**：[`_zil_design.md`](https://github.com/zil-lang/zil/blob/main/_zil_design.md) · [`spec/README.md`](https://github.com/zil-lang/zil/blob/main/spec/README.md) · [`docs/guide/supported-language.md`](https://github.com/zil-lang/zil/blob/main/docs/guide/supported-language.md) · [`validation/product-gates.json`](https://github.com/zil-lang/zil/blob/main/validation/product-gates.json)
> - **工作流与协调**：[`workflow.md`](workflow.md) · [`coordination/README.md`](coordination/README.md) · [`AGENTS.md`](AGENTS.md)
> - **历史看板归档**：`v0.9.0`/`v0.9.1`、`ZIL 2.0` 与 `G1–G10` 完整过程见 [`goal@fa9008f99`](https://github.com/zil-lang/zil/blob/fa9008f99f7f29b0b54c8222badce94d59b7d7f3/goal.md) 及 [`records/`](https://github.com/zil-lang/zil/tree/fa9008f99f7f29b0b54c8222badce94d59b7d7f3/records)

---

## 一、语言功能整体全景（`G1`–`G10`）

状态：`✅ 已就绪`｜`🔄 0.10 升级中`｜`🟠 部分实现`｜`⚪ 远期（1.0）`。

| 域 | 能力域 | 总态 | 已落地基线（`main` `0.10.0-dev`） | `0.10` 推进重点 | `1.0` 剩余差距 |
| --- | --- | --- | --- | --- | --- |
| **G1** | 基础类型、聚合、语法与模式 | ✅ 已就绪 | 10 整数 + `f32/f64`、统一 `BlockExpr`/强分号/`.{}`/`_ = expr;`、`#[must_use]`、`:lbl` 带值 `break`、显式 `.err(e)`、标量借用自动读与复合赋值、`.<T>`、`:>`、统一条件链 `?.`/`?[`/`?(`、后置 `match`/变体投影、严格一元管道、`[v; N]`/`b'...'`、`Option`/`Result` 组合子与 `zil fix`（**G1.5 / G1.6 / G1.7 已合入**） | 清理历史 Conformance 13 项遗留差异后冻结 `0.10` | 浮点字面量模式、或模式、元组展开 |
| **G2** | 泛型、Trait 与闭包协议 | ✅ 已就绪 | 名义 trait/supertrait、关联项、默认/泛型方法、定义期签名/区域来源/完整性校验、lending、高阶 `for<@a>`、`#Trait` 匿名泛型/一般不透明返回、`Fn^`/`Fn~`/`Fn` + 借用转发 + `var` 形参、`F.Output` 投影与受限跨包 Implied Bounds（**G2.5 / G2.6 / G1.7 已合入**） | 保持稳定 | 一般关联投影与任意 `Self` 常量求值 |
| **G3** | 所有权、借用与域模型 | ✅ 已就绪 | 隐式移动、`Drop`、`Linear`/`?Linear`、`T@p` + `struct @S`（原生/`: u32`/`: u16`）、`Rvalue::Reserve` 统一两阶段接收者借用（含字段精度与域别名）、并入块 `@g {}`、跨包 `with` 有效签名、`Cell<T>`、TBAA、标量域安置（`0@w`）与 `Pool<T>` 跨任务键来源与异步静止配合（**G3.6 / G1.7 已合入**） | 补充任意复合返回值 `PoolKey` 专项验证 | 更深嵌套投影与放宽 Alpha profile 静态上限 |
| **G4** | 编译期计算与元编程 | 🟠 部分实现 | `#(expr)`、`#{}` 统一块表达式、常量泛型 `#N: Type`、`#name { ... }` 语法扩展、`#spec`/`#proof` 形式化接口锚点、冻结上下文与独立 CT 核验（**G1.6 / G1.7 已合入**） | 保持稳定 | `#if`/`#for`/`#emit`/`#splice` 完整展开、`#[cfg]`、高级 CT 反射 |
| **G5** | 动态抽象与异构派发 | ✅ 已就绪 | 借入 `dyn Trait^`/`~`、`Box<dyn Trait>`（`box_new`）、无色可挂起 `dyn` 派发与实现见证核验、三层方法级 `dyn` 兼容（无 `?Sized`，**G5.4 已合入**）、一等域动态指针 `dyn Trait@p` 与统一 `ScopeAccessContract`（**G5.5 已合入**） | 保持稳定 | `dyn` 常量泛型实参、可挂起薄函数指针 |
| **G6** | 语义内核与独立安全核验 | ✅ 已就绪 | `zil-semantics` 单一规则源 + `zil-check` 独立证书/保真/CT 原定义核验；状态协议、`Replace`/`Store`/`Task`/`Cancel`、`dyn Trait@p` 域权限合同、按需分离算术证书 `ArithCert`、`serial @w {}` 闭环、一等域内存安全 Lean 4.37.1 机械化证明（`validation/lean/`，`#306` `51691fa`），以及一等形式化 v3（`#305` `5ab392d`，统一 Body-IR 证明、真实 Lean 4 互递归与超时回收、发布门 v4 与独立公开 `#model`/`#law` 对账、`#302` 隔离形式化 LSP） | 保持零误证与零误授权；含特殊函数名的旧 v4 基线需从原版重建评审 | 放宽 Alpha profile 上限（64 态/4 层路径等）、符号浮点 `%` 与可变规格 `ghost var` |
| **G7** | 外部接口、C ABI 与裸指针 | ✅ 已就绪 | `T^&`/`T~&`/`c_void`（含空指针 niche）、`trust {}`/`with trust`/`trust extern` 不可擦除调用合同、Linux SysV & Win64 MSVC C ABI、`c_with_callback`、`AsyncRegistration`（**G1.7 已合入**） | 保持零退化 | 跨线程借入捕获回调、非 x86_64 目标 ABI |
| **G8** | 无色无栈异步与并发 | ✅ 已就绪 | 自动挂起推导（含分支作用域、直接表达式回调与 THIR 动态回调）、双 ABI 稳定帧、无锁 Vyukov M:N 调度与统一 Dekker / Waker `in_flight` 回收（**G8.8 已合入**）、`Chan`、`go`/`select`/`sync`/`for` `close`、词法串行执行器 `serial @w {}`（**G8.7 已合入**）、零堆/裸机/RAM 上界、仿射 `Mutex`/原子 | ZUI 真实事件循环集成验证 | 更复杂跨模块无栈组合与泛型并发派生细节 |
| **G9** | 标准库与 ZUI | 🔄 0.10 深化 | `Vec`/`Pool`/`Cell`/UTF-8 & `Str<@a>`/`iter`（`Map<I, F>`/`Filter<I, F>`）/`cmp`（`Eq`/`Hash`/`Ord`）/`HashMap`/`HashSet`/`graph`/`buffered_io`/`fs`/`path`/`env`/`time`/异步 `net` TCP+UDP；软件 UI 核（**G9.7**）、`serial @w {}` ZUI 虚拟列表与真实窗口集成（**G9.8-A/B/C/E**）、`ui_font`/`ui_scene`（**G9.9**）与保留式 `WidgetHost` / `paint_dirty`（**G9.10 已合入**） | 保持稳定，推进 **G9.11** ZUI 上层组件与应用深化 | `G9.4–G9.6` ZUI（OS 窗口/GPU/字体/IME/应用层）、TLS/Unicode 排版 |
| **G10** | 工具链、性能与产品交付 | 🔄 0.10 深化 | Linux x86_64 & Win64 双后端（LLVM 23 + Clang）、统一多目标基建与实验性 `wasm32-unknown-unknown` 裸目标双后端（`#307` `94706b4`，`ResolvedTarget`/位宽参数化/独立快照入口封口/原子发布/成品校验）、并行分片 CI 门禁（`#308` `444e0f6`）、8 类日常应用、双平台 `v0.10.0` 发布（**G10.8**）、统一 `VerifiedProgram`/增量与形式化（**G10.11**）、`ResourceLimit`/取消（**G10.13 / G10.14**）、**G10.16** 普通 LSP（`ca04952`）与 **G10.17** 开发体验与智能编程支持（`8b673f6`） | Wasm32 维持 Experimental 待持续 CI 后评定 Tier 2；推进 **G10.11** 终签、**G10.18** ARM64、**G1.8** 与 **G9.11** | 格式化器、包生态、macOS/ARM64/WASI、`G10.6` 终态产品门（`1.0.0`） |

---

## 二、正在进行（Doing）

| 编号 | 事项 | 分支 / PR | 当前状态 | 退出条件 |
| --- | --- | --- | --- | --- |
| **G10.11** | 编译专项提速与一等形式化（基于 `v0.10.0` / `fd29a73`，冻结提速基线 `B` `0fa88bd`） | [zil-lang/zil#274](https://github.com/zil-lang/zil/pull/274) 至 [#282](https://github.com/zil-lang/zil/pull/282)、[#284](https://github.com/zil-lang/zil/pull/284)、[#285](https://github.com/zil-lang/zil/pull/285)、[#288](https://github.com/zil-lang/zil/pull/288) | 🔄 返工已合入 `main`（`076abb5` / `9853852`），待补 Windows 性能矩阵；外部 Lean 4 实测已可在 #305 共享复核 | 补齐 Windows 性能矩阵并完成终态签收 |

---

## 三、待办队列（`0.10.x` / 后续演进，沿用 `G1`–`G10` 编号）

### `v0.10.0` 之后并行演进

| 编号 | 事项 | 规划分支 | 核心范围 |
| --- | --- | --- | --- |
| **G10.18** | Linux ARM64 跨目标与 Wasm32 Tier 2 评定 | `feat/target-linux-arm64` | 复用统一多目标抽象落地 Linux ARM64 后端，持续观察 Wasm32 CI 稳定性并按分级标准评定 Tier 2；WASI 独立规划 |
| **G1.8** | `0.10.x` 查缺补漏与文档补齐 | `fix/010-conformance-and-docs` | 历史 Conformance 13 项一致性清理、复合返回值 `PoolKey` 来源专项核验、学习资料与一页纸语法速查 |
| **G9.11** | ZUI 正式组件库与应用深化 | `feat/011-zui-components` | 在 `ui_scene` + 保留式 `WidgetHost` + `serial @w {}` 之上扩充真实控件、IME/字体与端到端交互延迟优化 |

---

## 四、最近完成（Recently Done，滚动保留最近 10 项）

| 完成项 | 关联域 | PR | 提交 |
| --- | --- | --- | --- |
| CI 并行提速专项（`workspace-core` + 3 路 `zil-driver` 集成测试并行分片、测试 `opt-level=1`、`reference-and-consumer` 与 PR `research-llvm` 去重，保留全量测试与 nightly 覆盖） | G10 | [#308](https://github.com/zil-lang/zil/pull/308) | `444e0f6` |
| 统一多目标基础建设与实验性 `wasm32-unknown-unknown` 裸目标双后端（`ResolvedTarget`、32/64 位参数化、Wire v9 目标头、封口快照入口与部署绑定、`wasmparser` 独立核验、独占原子发布、三运行时 CI 门禁；维持 Experimental） | G10 | [#307](https://github.com/zil-lang/zil/pull/307) | `94706b4` |
| 一等域内存安全 Lean 4.37.1 机械化证明合入（`validation/lean/`，零 `sorry` 与公理审计）+ `research-llvm` CI 补齐 `z3`/`cvc5` 与分支清理 | G6 | [#306](https://github.com/zil-lang/zil/pull/306) | `51691fa` |
| F 线一等形式化 v3（统一 Body-IR 证明、递归类型与结构体实参映射、`result` 身份、规格 `let`、传递依赖与公开 `#model`/`#law` 发布门 v4、浮点 `fmod`、过近似裁决分层、Lean SCC 互递归与超时回收、隔离形式化 LSP；受影响旧 v4 基线需重建评审） | G6 | [#305](https://github.com/zil-lang/zil/pull/305) | `5ab392d` |
| N 线编译器数值正确性（受检算术/除余/移位、`fcmp une`、`if_convert` 非投机、`f32` 单舍入、双后端差分与 Windows UCRT `abort()` 精确陷阱矩阵+双负对照） | G2 | [#304](https://github.com/zil-lang/zil/pull/304) | `c67d4c5` |
| G10.17 开发体验与智能编程支持（E12–E16 因果诊断重构、终端渲染器、LLM `compact-json` 不可变快照契约、分层快速修复与 5 项 LSP 能力） | G10 | [#303](https://github.com/zil-lang/zil/pull/303) | `8b673f6` |
| E11 普通 LSP 与错误诊断专项独立收口（引用/安全重命名/快速修复/全家族诊断/特性隔离与并行核验修复，G10.16） | G10 | [#302](https://github.com/zil-lang/zil/pull/302) | `ca04952` |
| E10 LSP 非阻塞查询、内容一致性修复与普通 CLI 冷路径隔离 | G10 | [#300](https://github.com/zil-lang/zil/pull/300) | `daa032c` |
| Node 22/24 显式 TAP 报告格式兼容修复（`--test-reporter=tap`） | G10 | [#299](https://github.com/zil-lang/zil/pull/299) | `8b7f0b8` |
| E9 显式 LSP 双平台 CI 与 fail-closed 真实进程 `zil-lsp` 产品门 | G10 | [#296](https://github.com/zil-lang/zil/pull/296) | `3db1ad4` |

---

## 五、看板红线

1. **防退化**：子项通过不自动关闭父能力域；安全边界缺陷永远 P0 阻断；所有改动保持独立 `zil-check` 核验与正反例全链贯通。
2. **活证据优先**：日常 PR 以 Git 提交 + 自动化测试 + 绿灯 CI 证明；不向 `main` `validation/` 追加过程 JSON。
3. **禁止流水账**：`goal.md` 硬上限 **≤ 150 行 / 15 KB**（全景表原地刷新 + `Recently Done` 滚动保留最近 8–10 条单行摘要），**禁止**粘贴 CI Run URL、耗时、单测数或 ABI 流水账（详见 [`workflow.md`](workflow.md) §5）。
4. **版本切面归档**：每次小版本切换时，将旧版本流水与 `records/` 收拢为顶部单一 Git SHA 指针，同步刷新 `G1`–`G10` 全景表。
