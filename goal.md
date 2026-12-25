# ZIL 实时任务看板与功能全景（Goal）

> 当前版本：**`0.10.0`**（规范 `ZIL-0.10`） · 更新：2026-12-25
>
> - **规范与源码（`main`）**：[`_zil_design.md`](https://github.com/zil-lang/zil/blob/main/_zil_design.md) · [`spec/README.md`](https://github.com/zil-lang/zil/blob/main/spec/README.md) · [`docs/guide/supported-language.md`](https://github.com/zil-lang/zil/blob/main/docs/guide/supported-language.md) · [`validation/product-gates.json`](https://github.com/zil-lang/zil/blob/main/validation/product-gates.json)
> - **工作流与协调**：[`workflow.md`](workflow.md) · [`coordination/README.md`](coordination/README.md) · [`AGENTS.md`](AGENTS.md)
> - **历史看板归档**：`v0.9.0`/`v0.9.1`、`ZIL 2.0` 与 `G1–G10` 完整过程见 [`goal@fa9008f99`](https://github.com/zil-lang/zil/blob/fa9008f99f7f29b0b54c8222badce94d59b7d7f3/goal.md) 及 [`records/`](https://github.com/zil-lang/zil/tree/fa9008f99f7f29b0b54c8222badce94d59b7d7f3/records)

---

## 一、语言功能整体全景（`G1`–`G10`）

状态：`✅ 已就绪`｜`🔄 0.10 升级中`｜`🟠 部分实现`｜`⚪ 远期（1.0）`。

| 域 | 能力域 | 总态 | 已落地基线（`main` `0.10.0-dev`） | `0.10` 推进重点 | `1.0` 剩余差距 |
| --- | --- | --- | --- | --- | --- |
| **G1** | 基础类型、聚合、语法与模式 | 🔄 0.10 收口 | 10 整数 + `f32/f64`、后缀 `^`/`~`/`@`/`!`、`?.`/`??`/`??=`、`.ok`/`.err`、匿名 Sum、解构模式、`defer`、具名 AST、后置 `value match {}` 表达式、严格一元管道与 `zil fix --from-09`（**G1.5 已合入**） | **G1.6**：统一块表达式 `BlockExpr`、强分号与空白无关文法、`.{}` 上下文记录、`_ = expr;` 显式弃值、`#[must_use]`、`()` 单位类型、显式 `.err(e)`、`:lbl` 与带值 `break` | 浮点字面量模式、或模式、元组展开 |
| **G2** | 泛型、Trait 与闭包协议 | ✅ 已就绪 | 名义 trait/supertrait、关联项、默认/泛型方法、定义期检查、lending、高阶 `for<@a>`、`#Trait` 匿名泛型/一般不透明返回、`Fn^`/`Fn~`/`Fn` + 借用转发 + `var` 形参、`F.Output` 投影与受限跨包 Implied Bounds（**G2.5 / G2.6 已合入**） | 保持稳定 | 一般关联投影与任意 `Self` 常量求值 |
| **G3** | 所有权、借用与域模型 | ✅ 已就绪 | 隐式移动、`Drop`、`Linear`/`?Linear`、`T@p` + `struct @S`（原生/`: u32`/`: u16`）、并入块 `@g {}`、跨包 `with` 有效签名、`Cell<T>`、TBAA、标量域安置（`0@w`）与 `Pool<T>` 异步静止配合（**G3.6 已合入**） | 保持稳定 | 更深嵌套投影与放宽 Alpha profile 静态上限 |
| **G4** | 编译期计算与元编程 | 🟠 部分实现 | `#(expr)`、`#{ yield }`、常量泛型 `#N: Type`、`#name { ... }` 语法扩展、冻结上下文与独立 CT 核验 | 随 **G1.6** 统一 `#{}` 为 `BlockExpr`（取消 `yield`） | `#if`/`#for`/`#emit`/`#splice` 完整展开、`#[cfg]`、高级 CT 反射 |
| **G5** | 动态抽象与异构派发 | ✅ 已就绪 | 借入 `dyn Trait^`/`~`、`Box<dyn Trait>`（`box_new`）、无色可挂起 `dyn` 派发与实现见证核验、三层方法级 `dyn` 兼容（无 `?Sized`，**G5.4 已合入**）、一等域动态指针 `dyn Trait@p` 与统一 `ScopeAccessContract`（**G5.5 已合入**） | 保持稳定 | `dyn` 常量泛型实参、可挂起薄函数指针 |
| **G6** | 语义内核与独立安全核验 | ✅ 已就绪 | `zil-semantics` 单一规则源 + `zil-check` 独立证书/保真/CT 原定义核验；状态协议、`Replace`/`Store`/`Task`/`Cancel`、`dyn Trait@p` 域权限合同与 `serial @w {}` 全交权点借用/THIR 清理展开闭环（**G6.4 / G6.5 已合入**） | 保持稳定 | 放宽 Alpha profile 上限（64 态/4 层路径等） |
| **G7** | 外部接口、C ABI 与裸指针 | ✅ 已就绪 | `T^&`/`T~&`/`c_void`（含空指针 niche）、`unsafe` 深度核验、Linux SysV & Win64 MSVC C ABI、`c_with_callback`、`AsyncRegistration` | 保持零退化 | 跨线程借入捕获回调、非 x86_64 目标 ABI |
| **G8** | 无色无栈异步与并发 | ✅ 已就绪 | 自动挂起推导（含分支作用域、直接表达式回调与 THIR 动态回调）、双 ABI 稳定帧、无锁 Vyukov M:N 调度与统一 Dekker / Waker `in_flight` 回收（**G8.8 已合入**）、`Chan`、`go`/`select`/`sync`/`for` `close`、词法串行执行器 `serial @w {}`（**G8.7 已合入**）、零堆/裸机/RAM 上界、仿射 `Mutex`/原子 | ZUI 真实事件循环集成验证 | 更复杂跨模块无栈组合与泛型并发派生细节 |
| **G9** | 标准库与 ZUI | 🔄 0.10 深化 | `Vec`/`Pool`/`Cell`/UTF-8 & `Str<@a>`/`iter`（`Map<I, F>`/`Filter<I, F>`）/`cmp`（`Eq`/`Hash`/`Ord`）/`HashMap`/`HashSet`/`graph`/`buffered_io`/`fs`/`path`/`env`/`time`/异步 `net` TCP+UDP；软件 UI 核（**G9.7**）、`serial @w {}` ZUI 虚拟列表与真实窗口集成（**G9.8-A/B/C/E**）、`ui_font`/`ui_scene`（**G9.9**）与保留式 `WidgetHost` / `paint_dirty`（**G9.10 已合入**） | 保持稳定，待 `v0.10.0` 发版后继续 ZUI 上层组件与应用深化 | `G9.4–G9.6` ZUI（OS 窗口/GPU/字体/IME/应用层）、TLS/Unicode 排版 |
| **G10** | 工具链、性能与产品交付 | 🔄 0.10 性能 | Linux x86_64 & Win64 双后端（LLVM 23 + Clang）、8 类日常应用、常驻/语义/对象缓存、`domain_borrow_deps`（**G10.9-D**）、精确 `!range`/调度快路径（**G10.9-P**）、细粒度增量失效与 SCC 记忆化（**G10.9**）、域擦除泛型代码共享与 CFG 域来源数据流（**G10.10 已合入**）、双平台 `v0.9.1` 发布 | 待 **G1.6** 合入后切 `release/0.10.0`，执行双平台联合验证、`Alpha Acceptance`、四组基准重采样与 `v0.10.0` 正式发版（**G10.8**） | LSP/格式化器/包生态、macOS/ARM64、`G10.6` 终态产品门（`1.0.0`） |

---

## 二、正在进行（Doing）

| 编号 | 事项 | 分支 / PR | 当前状态 | 退出条件 |
| --- | --- | --- | --- | --- |
| **G1.6** | 统一块表达式、强分号、显式 `.err(e)`、`_ = expr;` 弃值、`#[must_use]` 与带值 `:lbl` `break`（含 Fixed Projects / Roam 收口） | [`#271`](https://github.com/zil-lang/zil/pull/271)（`d3a68ea`） | 🟢 复验返工收口且双平台 CI 绿灯，待审合入 | 规范/语法/解析/类型/核验/双后端/夹具与 Roam 模板全链贯通，双平台 CI 绿灯 |
| **G1.7** | `0.10` 语法定稿与完整实施（赋值/标量借用穿透、`.<T>`、`:>`、链式与变体投影、`[v; N]`/`b'...'`、组合子、`trust`/`with trust`/`trust extern`、`#spec`/`#proof` 接口锚点、无色异步术语统一） | [`#272`](https://github.com/zil-lang/zil/pull/272)（`23d2f77`） | 🟢 与 `#271` 零冲突合入并收敛四项底层编译器机制（`Rvalue::Reserve` 统一两阶段接收者借用、`go` 只读重借提升与 `Pool` 等待恢复、结构化类型树规范摘要、定义期 Trait 实现签名一致性校验），双平台 CI 与 Alpha Acceptance 绿灯，待审合入 | 独立于 `#271` 逐项交付，不自动合入或发版，双平台 CI 与 Alpha Acceptance 绿灯 |
| **G10.8** | `v0.10.0` 里程碑联合验收与正式发版 | 待 `#271`/`#272` 合入后切 `release/0.10.0` | ⏸️ 等待 `#271`/`#272` 评审合入 `main` | 双平台全量联合 CI、Alpha Acceptance 与性能重采样全部实测通过，签发双平台 `v0.10.0` |

---

## 三、待办队列（`0.10` 路线，沿用 `G1`–`G10` 编号）

### 下一阶段 — `v0.10.0` 发版后并行演进

| 编号 | 事项 | 规划分支 | 核心范围 |
| --- | --- | --- | --- |
| **G9.11** | ZUI 正式组件库与应用深化 | `feat/011-zui-components` | 在 `ui_scene` + 保留式 `WidgetHost` + `serial @w {}` 之上扩充真实控件、IME/字体与端到端交互延迟优化 |

---

## 四、最近完成（Recently Done，滚动保留最近 8 项）

| 完成项 | 关联域 | PR | 提交 |
| --- | --- | --- | --- |
| 域擦除泛型代码共享、统一 CFG 域来源数据流（`break`/`continue`/`defer`）与 TBAA 别名加固（`G10.10`） | G10 / G3 | [#269](https://github.com/zil-lang/zil/pull/269) | `10a2e85` |
| 异步运行时 Waker `in_flight` pin/quiesce 协议、`WaitNode` 摘链后发布与双生命周期 BFS 模型（`G8.8`） | G8 / G6 | [#270](https://github.com/zil-lang/zil/pull/270) | `fd6eeb2` |
| 细粒度增量失效：按 trait/type/blanket 分桶、私有方法遮蔽、数值后缀与 Tarjan SCC 记忆化（`G10.9`） | G10 / G6 | [#267](https://github.com/zil-lang/zil/pull/267) | `85c4c71` |
| 保留式 ZUI：`WidgetHost` 稳定 Z 序、`paint_dirty` 直接索引 $O(N)$ 绘制、`Utf8TextBuffer` 与公平计时（`G9.10`） | G9 | [#268](https://github.com/zil-lang/zil/pull/268) | `70f83a4` |
| 正式 ZUI 架构基础层：`ui_font` 5×7 字形图集、`ui_raster` 脏矩形绘制、`ui_scene` `i64` 边界原语（`G9.9`） | G9 | [#266](https://github.com/zil-lang/zil/pull/266) | `dbdc490` |
| ZUI 真实窗口联合集成：`ListViewWidget` 真实行绑定、串行域坐标统一与 `600×360` 采样隔离（`G9.8-E`） | G9 / G8 | [#264](https://github.com/zil-lang/zil/pull/264) | `d078009` |
| 性能专项：精确 `[0, i64::MIN)` `!range`、`Vec` 溢出检查、调度快路径与持久化 Rust 四组对照（`G10.9-P`） | G10 / G8 | [#265](https://github.com/zil-lang/zil/pull/265) | `0b54f53` |
| ZUI 基础设施：Flex/滚动布局、绘制/命中 Z 序与裁剪统一、焦点环与 4 标准组件（`G9.8-B`） | G9 | [#263](https://github.com/zil-lang/zil/pull/263) | `99f27bb` |

---

## 五、看板红线

1. **防退化**：子项通过不自动关闭父能力域；安全边界缺陷永远 P0 阻断；所有改动保持独立 `zil-check` 核验与正反例全链贯通。
2. **活证据优先**：日常 PR 以 Git 提交 + 自动化测试 + 绿灯 CI 证明；不向 `main` `validation/` 追加过程 JSON。
3. **禁止流水账**：`goal.md` 硬上限 **≤ 150 行 / 15 KB**（全景表原地刷新 + `Recently Done` 滚动保留最近 8–10 条单行摘要），**禁止**粘贴 CI Run URL、耗时、单测数或 ABI 流水账（详见 [`workflow.md`](workflow.md) §5）。
4. **版本切面归档**：每次小版本切换时，将旧版本流水与 `records/` 收拢为顶部单一 Git SHA 指针，同步刷新 `G1`–`G10` 全景表。
