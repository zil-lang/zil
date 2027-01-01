# ZIL 实时任务看板与功能全景（Goal）

> 当前版本：**`0.10.0`**（规范 `ZIL-0.10`） · 更新：2027-01-01
>
> - **规范与源码（`main`）**：[`_zil_design.md`](https://github.com/zil-lang/zil/blob/main/_zil_design.md) · [`spec/README.md`](https://github.com/zil-lang/zil/blob/main/spec/README.md) · [`docs/guide/supported-language.md`](https://github.com/zil-lang/zil/blob/main/docs/guide/supported-language.md) · [`validation/product-gates.json`](https://github.com/zil-lang/zil/blob/main/validation/product-gates.json)
> - **工作流与协调**：[`workflow.md`](workflow.md) · [`coordination/README.md`](coordination/README.md) · [`AGENTS.md`](AGENTS.md) · [**GitHub Issues（P0–P3 长期缺陷池）**](https://github.com/zil-lang/zil/issues)
> - **历史看板归档**：`v0.9.0`/`v0.9.1`、`ZIL 2.0` 与 `G1–G10` 完整过程见 [`goal@fa9008f99`](https://github.com/zil-lang/zil/blob/fa9008f99f7f29b0b54c8222badce94d59b7d7f3/goal.md) 及 [`records/`](https://github.com/zil-lang/zil/tree/fa9008f99f7f29b0b54c8222badce94d59b7d7f3/records)

---

## 一、语言功能整体全景（`G1`–`G10`）

状态：`✅ 已就绪`｜`🔄 0.10 升级中`｜`🟠 部分实现`｜`⚪ 远期（1.0）`。

| 域 | 能力域 | 总态 | 已落地基线（`main` `0.10.0-dev`） | `0.10` 推进重点 | `1.0` 剩余差距 |
| --- | --- | --- | --- | --- | --- |
| **G1** | 基础类型、聚合、语法与模式 | ✅ 已就绪 | 10 整数 + `f32/f64`、统一 `BlockExpr`/强分号/`.{}`/`_ = expr;`、`#[must_use]`、`:lbl` 带值 `break`、显式 `.err(e)`、标量借用自动读与复合赋值、`.<T>`、`:>`、统一条件链 `?.`/`?[`/`?(`、后置 `match`/变体投影、严格一元管道、元组实参展开（接收者优先求值）、`[v; N]`/`b'...'`、`Option`/`Result` 组合子、常量泛型数组与泛型配置记录双向推导（`#328` `1800dde`）、匿名联合域参数化（`#329` `a16c56b`）、跨包规范模块身份与同源类型统一（`#336` `642460d`）、历史 Conformance 13 项一致性收口（`#310` `4884017`）与 `zil fix` | 保持 `0.10` 冻结，随真实应用反馈按 P0–P3 演进 | 浮点字面量模式、或模式 |
| **G2** | 泛型、Trait 与闭包协议 | ✅ 已就绪 | 名义 trait/supertrait、关联项、默认/泛型方法、定义期签名/区域来源/完整性校验、lending、高阶 `for<@a>`、`#Trait` 匿名泛型/一般不透明返回、`Fn^`/`Fn~`/`Fn` + 借用转发 + `var` 形参、`F.Output` 投影、受限跨包 Implied Bounds、泛型记录 `Fn*` 上下文参数推导（`#328` `1800dde`）与高阶闭包返回域指针区域保持（`#330` `61a8972`） | 保持稳定 | 一般关联投影与任意 `Self` 常量求值 |
| **G3** | 所有权、借用与域模型 | ✅ 已就绪 | 隐式移动、`Drop`、`Linear`/`?Linear`、`T@p` + `struct @S`（原生/`: u32`/`: u16`）、`Rvalue::Reserve` 统一两阶段接收者借用（含字段精度与域别名）、并入块 `@g {}`、跨包 `with` 有效签名、`Cell<T>`、TBAA、标量域安置（`0@w`）、复合 `PoolKey` & `@self.<pool>` 显式绑定、域内结构 `Vec`/内嵌池退域回收与 `Option::None`/借用域指针投影/复合闭包域修复（`#326` `6fe2410`、`#331` `0382206`） | 保持稳定，随 ZUI 反馈按 P0–P3 演进 | 更深嵌套投影与放宽 Alpha profile 静态上限 |
| **G4** | 编译期计算与元编程 | 🟠 部分实现 | `#(expr)`、`#{}` 统一块表达式、常量泛型 `#N: Type`、`#name { ... }` 语法扩展、`#spec`/`#proof` 形式化接口锚点、冻结上下文、只读静态 UTF-8 字节切片编译期求值（`#325` `82d95f2`）与独立 CT 核验 | 保持稳定 | `#if`/`#for`/`#emit`/`#splice` 完整展开、`#[cfg]`、高级 CT 反射 |
| **G5** | 动态抽象与异构派发 | ✅ 已就绪 | 借入 `dyn Trait^`/`~`、`Box<dyn Trait>`（`box_new`）、无色可挂起 `dyn` 派发与实现见证核验、三层方法级 `dyn` 兼容（无 `?Sized`，**G5.4 已合入**）、一等域动态指针 `dyn Trait@p` 与统一 `ScopeAccessContract`（**G5.5 已合入**） | 保持稳定 | `dyn` 常量泛型实参、可挂起薄函数指针 |
| **G6** | 语义内核与独立安全核验 | ✅ 已就绪 | `zil-semantics` 单一规则源 + `zil-check` 独立证书/保真/CT 原定义核验；`FieldDef.self_pool_field`、`field_ptr_scopes`/`empty_containers`、内嵌池作用域关闭、直调/闭包 `PoolKey` 跨池核验（`#326` `6fe2410`、`#329` `a16c56b`、`#331` `0382206`）、fail-closed 跨包导入保真校验（`#336` `642460d`）、状态协议、`dyn Trait@p` 域权限合同、按需 `ArithCert`、`serial @w {}`、一等域内存安全 Lean 4.37.1 机械化证明（`#306` `51691fa`、`#314` `d1c6f78`）及一等形式化 v3（`#305` `5ab392d`） | 保持零误证与零误授权；含特殊函数名的旧 v4 基线需从原版重建评审 | 放宽 Alpha profile 上限（64 态/4 层路径等）、符号浮点 `%` 与可变规格 `ghost var` |
| **G7** | 外部接口、C ABI 与裸指针 | ✅ 已就绪 | `T^&`/`T~&`/`c_void`（含空指针 niche）、`trust {}`/`with trust`/`trust extern` 不可擦除调用合同、Linux SysV & Win64 MSVC C ABI、一等 `extern "C" fn(...)` 函数指针与窄整型扩展（`#345` `7285e66`）、`#[align(N)]` 结构体/堆对齐与尾填充（`#346` `16cb3d3`）、`c_with_callback`、`AsyncRegistration`（**G1.7 已合入**） | 保持零退化，支持 ZUI GPU/Vulkan 真实消费 | 跨线程借入捕获回调、非 x86_64 目标 ABI |
| **G8** | 无色无栈异步与并发 | ✅ 已就绪 | 自动挂起推导（含分支作用域、直接表达式回调与 THIR 动态回调）、双 ABI 稳定帧、无锁 Vyukov M:N 调度与统一 Dekker / Waker `in_flight` 回收（**G8.8 已合入**）、`Chan`、`go`/`select`/`sync`/`for` `close`、词法串行执行器 `serial @w {}`（**G8.7 已合入**）、零堆/裸机/RAM 上界、仿射 `Mutex`/原子 | ZUI 真实事件循环集成验证 | 更复杂跨模块无栈组合与泛型并发派生细节 |
| **G9** | 标准库与 ZUI | 🔄 0.10 主线 | `Vec`/`Pool`/`Cell`/UTF-8 & `Str<@a>`/`iter`（`Map<I, F>`/`Filter<I, F>`）/`cmp`（`Eq`/`Hash`/`Ord`）/`HashMap`/`HashSet`/`graph`/`buffered_io`/`fs`（含双平台原子独占 `io.create_new`、`File.close`、`StagedFile` 匿名暂存与 `CloseAfterPublish`/`Unsupported` `#340` `816dcd7`、`#342` `2cd1cfc`、`#347` `69f6bdc`）/`path`/`env`/`time`/异步 `net` TCP+UDP；软件 UI 核（**G9.7**）、`serial @w {}` ZUI 虚拟列表与真实窗口集成（**G9.8-A/B/C/E**）、`ui_font`/`ui_scene`（**G9.9**）与保留式 `WidgetHost` / `paint_dirty`（**G9.10 已合入**） | **G9.11 进行中**：以真实 ZUI 架构、布局、渲染、事件与组件开发驱动语言持续完善（80% 主线） | `G9.4–G9.6` ZUI（OS 窗口/GPU/字体/IME/应用层）、TLS/Unicode 排版 |
| **G10** | 工具链、性能与产品交付 | 🔄 0.10 深化 | Linux x86_64 & Win64 双后端（LLVM 23 + Clang）、统一多目标基建与实验性 `wasm32-unknown-unknown`（`#307` `94706b4`）、并行分片 CI 门禁（`#308` `444e0f6`）、Windows x64 交错配对性能验证与 ZUI 编辑延迟/RSS 回收（`#309` `75159a2`、`#332` `211335e`）、`zil test` `#[test]` 发现与独立测试退出语义（`#335` `7428096`、`#338` `13c7834`）、12 卡片速查与离线可打印 A4 HTML（`#310` `4884017`、`#319` `c0d923f`）、域冲突诊断与来源标签（`#327` `b17b4b0`）、**G10.16** 普通 LSP 与 **G10.17** 开发体验 | Wasm32 维持 Experimental；持续承接 ZUI 上游反馈；后续推进 **G10.18** ARM64 | 格式化器、包生态、macOS/ARM64/WASI、`G10.6` 终态产品门（`1.0.0`） |

---

## 二、正在进行（Doing）

| 编号 | 事项 | 分支 / PR / Issue | 当前状态 | 退出条件 |
| --- | --- | --- | --- | --- |
| **G9.11** | 真实搜索响应与取消及 GPU/Vulkan C-ABI 消费，按 [合入规则](workflow.md#merge-gate) 决定是否采用 ZIL 能力 | [独立 ZUI](https://github.com/zil-lang/zui) · [三方交接](https://github.com/zil-lang/zil/tree/review-zui/zui-review/handoff) | GM ① 推进 ZUI 整改与独立 GPU 消费验证；GM ② 已交付 `#345`/`#346`/`#347`/`#348` 并保持对接 | 同负载下证明降低尾延迟或消除真实风险与手工样板且无关键退化才采用，否则保留原方案 |
| **P0–P3 并行池** | 语言正确性、性能与文档持续完善（副线 20%） | [GitHub Issues](https://github.com/zil-lang/zil/issues)（当前 1 项开放：[#341](https://github.com/zil-lang/zil/issues/341)） | ✅ `#342`/`#345`/`#346`/`#347`/`#348` 已合入 `main`；`#341` 保留开放跟踪 Windows 边界与断电持久性 | 按 P0–P3 分级动态响应并保持全量 CI 绿灯 |

---

## 三、待办队列（`0.10.x` / 后续演进，沿用 `G1`–`G10` 编号）

### `v0.10.0` 之后并行演进

| 编号 | 事项 | 规划分支 | 核心范围 |
| --- | --- | --- | --- |
| **G10.18** | Linux ARM64 跨目标与 Wasm32 Tier 2 评定 | `feat/target-linux-arm64` | 复用统一多目标抽象落地 Linux ARM64 后端，持续观察 Wasm32 CI 稳定性并按分级标准评定 Tier 2；WASI 独立规划 |

---

## 四、最近完成（Recently Done，滚动保留最近 10 项）

| 完成项 | 关联域 | PR | 提交 |
| --- | --- | --- | --- |
| 固化 GPU 64B 实例/11 项 Vulkan 结构体 C11 `_Static_assert` 与 `extern "C" fn` 分发表回归及 `io.Error` 迁移说明（`Refs #341`） | G7 / G10 | [#348](https://github.com/zil-lang/zil/pull/348) | `ec37271` |
| 标准库 `std.fs.StagedFile` 跨平台内核所有权暂存（Linux `O_PATH`+`O_TMPFILE`+`linkat`、Win32 独占句柄、`Unsupported`/`CloseAfterPublish`、`Refs #341`） | G9 | [#347](https://github.com/zil-lang/zil/pull/347) | `69f6bdc` |
| `#[align(N)]` 结构体存储对齐、堆对齐分配、异步 RAM 预算与 `--no-heap` 零堆回归（关闭 `#344`） | G7 / G8 | [#346](https://github.com/zil-lang/zil/pull/346) | `16cb3d3` |
| 一等 `extern "C" fn(...)` 间接函数指针调用与窄整型 C ABI 扩展属性（关闭 `#343`） | G7 | [#345](https://github.com/zil-lang/zil/pull/345) | `7285e66` |
| 受检 `std.io.File.close()` 与权限可控 `std.fs.write_bytes_new_mode`（无路径盲删，`Refs #341`） | G9 | [#342](https://github.com/zil-lang/zil/pull/342) | `2cd1cfc` |
| 标准库双平台原子独占建新 `std.io.create_new` / `std.fs.write_bytes_new` 与 `io.Error.AlreadyExists`（关闭 `#339`） | G9 | [#340](https://github.com/zil-lang/zil/pull/340) | `816dcd7` |
| 修复 `ordinary-application` 旧 0.9 `Vec.push` 语法并纳入 `zil test` 常驻 CI 回归守护（关闭 `#337`） | G10 | [#338](https://github.com/zil-lang/zil/pull/338) | `13c7834` |
| 跨包规范模块身份去重、显式导入边贯通 `zil-typeck` 与 `zil-check::fidelity` 独立 1:1 校验（关闭 `#334`） | G1 / G6 / G10 | [#336](https://github.com/zil-lang/zil/pull/336) | `642460d` |
| `zil test` `#[test]` 发现去重、独立测试入口退出码规则与对象缓存隔离（关闭 `#333`） | G10 | [#335](https://github.com/zil-lang/zil/pull/335) | `7428096` |
| Windows x64 ZUI 增量编辑性能与常驻 RSS 回收（关闭 `#312`） | G10 | [#332](https://github.com/zil-lang/zil/pull/332) | `211335e` |

---

## 五、看板红线

1. **防退化与缺陷分级**：子项通过不自动关闭父能力域；按 GitHub Issues `P0`（阻塞相关合入/发布）、`P1`（建 Issue 并行解决）、`P2`/`P3`（随版本演进）分级治理；所有改动保持独立 `zil-check` 核验与正反例全链贯通。
2. **活证据优先**：日常 PR 以 Git 提交 + 自动化测试 + 绿灯 CI 证明；不向 `main` `validation/` 追加过程 JSON。
3. **禁止流水账**：`goal.md` 硬上限 **≤ 150 行 / 15 KB**（全景表原地刷新 + `Recently Done` 滚动保留最近 8–10 条单行摘要），**禁止**粘贴 CI Run URL、耗时、单测数或 ABI 流水账（详见 [`workflow.md`](workflow.md) §5）。
4. **版本切面归档**：每次小版本切换时，将旧版本流水与 `records/` 收拢为顶部单一 Git SHA 指针，同步刷新 `G1`–`G10` 全景表。
