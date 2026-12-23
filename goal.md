# ZIL 实时任务看板与功能全景（Goal）

> 当前版本：**`0.10.0`**（规范 `ZIL-0.10`） · 更新：2026-12-23
>
> - **规范与源码（`main`）**：[`_zil_design.md`](https://github.com/zil-lang/zil/blob/main/_zil_design.md) · [`spec/README.md`](https://github.com/zil-lang/zil/blob/main/spec/README.md) · [`docs/guide/supported-language.md`](https://github.com/zil-lang/zil/blob/main/docs/guide/supported-language.md) · [`validation/product-gates.json`](https://github.com/zil-lang/zil/blob/main/validation/product-gates.json)
> - **工作流与协调**：[`workflow.md`](workflow.md) · [`coordination/README.md`](coordination/README.md) · [`AGENTS.md`](AGENTS.md)
> - **历史看板归档**：`v0.9.0`/`v0.9.1`、`ZIL 2.0` 与 `G1–G10` 完整过程见 [`goal@fa9008f99`](https://github.com/zil-lang/zil/blob/fa9008f99f7f29b0b54c8222badce94d59b7d7f3/goal.md) 及 [`records/`](https://github.com/zil-lang/zil/tree/fa9008f99f7f29b0b54c8222badce94d59b7d7f3/records)

---

## 一、语言功能整体全景（`G1`–`G10`）

状态：`✅ 已就绪`｜`🔄 0.10 升级中`｜`🟠 部分实现`｜`⚪ 远期（1.0）`。

| 域 | 能力域 | 总态 | 已落地基线（`main` `0.10.0-dev`） | `0.10` 推进重点 | `1.0` 剩余差距 |
| --- | --- | --- | --- | --- | --- |
| **G1** | 基础类型、聚合、语法与模式 | ✅ 已就绪 | 10 整数 + `f32/f64`、后缀 `^`/`~`/`@`/`!`、`?.`/`??`/`??=`、`.ok`/`.err`、匿名 Sum、解构模式、`defer`、具名 AST、后置 `value match {}` 表达式、严格一元管道与 `zil fix --from-09`（**G1.5 已合入**） | 保持稳定（元组展开 `PP07`/`PP08` 延期单列） | 浮点字面量模式、或模式/带标签 `break`、元组展开 |
| **G2** | 泛型、Trait 与闭包协议 | ✅ 已就绪 | 名义 trait/supertrait、关联项、默认/泛型方法、定义期检查、lending、高阶 `for<@a>`、`#Trait` 匿名泛型/一般不透明返回、`Fn^`/`Fn~`/`Fn` + 借用转发 + `var` 形参、`F.Output` 投影与受限跨包 Implied Bounds（**G2.5 / G2.6 已合入**） | 保持稳定 | 一般关联投影与任意 `Self` 常量求值 |
| **G3** | 所有权、借用与域模型 | ✅ 已就绪 | 隐式移动、`Drop`、`Linear`/`?Linear`、`T@p` + `struct @S`（原生/`: u32`/`: u16`）、并入块 `@g {}`、跨包 `with` 有效签名、`Cell<T>`、TBAA、标量域安置（`0@w`）与 `Pool<T>` 异步静止配合（**G3.6 已合入**） | 保持稳定 | 更深嵌套投影与放宽 Alpha profile 静态上限 |
| **G4** | 编译期计算与元编程 | 🟠 部分实现 | `#(expr)`、`#{ yield }`、常量泛型 `#N: Type`、`#name { ... }` 语法扩展、冻结上下文与独立 CT 核验 | 保持稳定（`#` 前缀与 `#Trait` 无歧义共存） | `#if`/`#for`/`#emit`/`#splice` 完整展开、`#[cfg]`、高级 CT 反射 |
| **G5** | 动态抽象与异构派发 | ✅ 已就绪 | 借入 `dyn Trait^`/`~`、`Box<dyn Trait>`（`box_new`）、非染色可挂起 `dyn` 派发与实现见证核验、三层方法级 `dyn` 兼容（无 `?Sized`，**G5.4 已合入**）、一等域动态指针 `dyn Trait@p` 与统一 `ScopeAccessContract`（**G5.5 已合入**） | 保持稳定 | `dyn` 常量泛型实参、可挂起薄函数指针 |
| **G6** | 语义内核与独立安全核验 | ✅ 已就绪 | `zil-semantics` 单一规则源 + `zil-check` 独立证书/保真/CT 原定义核验；状态协议、`Replace`/`Store`/`Task`/`Cancel`、`dyn Trait@p` 域权限合同与 `serial @w {}` 全交权点借用/THIR 清理展开闭环（**G6.4 / G6.5 已合入**） | 保持稳定 | 放宽 Alpha profile 上限（64 态/4 层路径等） |
| **G7** | 外部接口、C ABI 与裸指针 | ✅ 已就绪 | `T^&`/`T~&`/`c_void`（含空指针 niche）、`unsafe` 深度核验、Linux SysV & Win64 MSVC C ABI、`c_with_callback`、`AsyncRegistration` | 保持零退化 | 跨线程借入捕获回调、非 x86_64 目标 ABI |
| **G8** | 非染色无栈异步与并发 | ✅ 已就绪 | 自动挂起推导（含分支作用域、直接表达式回调与 THIR 动态回调）、双 ABI 稳定帧、无锁 Vyukov M:N 调度与统一 Dekker 回收、`Chan`、`go`/`select`/`sync`/`for` `close`、词法串行执行器 `serial @w {}`（**G8.7 已合入**）、零堆/裸机/RAM 上界、仿射 `Mutex`/原子 | ZUI 真实事件循环集成验证 | 更复杂跨模块无栈组合与泛型并发派生细节 |
| **G9** | 标准库与 ZUI | 🔄 0.10 深化 | `Vec`/`Pool`/`Cell`/UTF-8 & `Str<@a>`/`iter`（`Map<I, F>`/`Filter<I, F>`）/`cmp`（`Eq`/`Hash`/`Ord`）/`HashMap`/`HashSet`/`graph`/`buffered_io`/`fs`/`path`/`env`/`time`/异步 `net` TCP+UDP；软件 UI 核（**G9.7**）、`serial @w {}` ZUI 虚拟列表（**G9.8-A**）、ZUI 标准组件基础设施（**G9.8-B**）与四组 Rust 对照基准（**G9.8-C / P 已合入**） | E 线真实窗口集成（`#264`）与正式 ZUI 架构基础层（`#266`）合入收口 | `G9.4–G9.6` ZUI（OS 窗口/GPU/字体/IME/应用层）、TLS/Unicode 排版 |
| **G10** | 工具链、性能与产品交付 | 🔄 0.10 性能 | Linux x86_64 & Win64 双后端（LLVM 23 + Clang）、8 类日常应用、常驻/语义/对象缓存、`domain_borrow_deps` 优化（**G10.9-D**）、精确 `!range` / `Vec` 溢出检查与调度快路径（**G10.9-P 已合入**）、双平台 `v0.9.1` 发布 | 细粒度增量失效（`#267`）、`v0.10.0` 联合验收（含 `Alpha Acceptance`）与发版（**G10.8**）、泛型共享（**G10.10**） | LSP/格式化器/包生态、macOS/ARM64、`G10.6` 终态产品门（`1.0.0`） |

---

## 二、正在进行（Doing）

| 编号 | 事项 | 分支 / PR | 当前状态 | 退出条件 |
| --- | --- | --- | --- | --- |
| **G9.8-E** | ZUI 真实窗口联合集成（行数据绑定+串行坐标统一） | `feat/010-zui-e2e-integration` · [#264](https://github.com/zil-lang/zil/pull/264) | 🟢 双平台 4/4 CI 全绿（`d6c5b7d`），待终审合入 | 指针坐标迁入 `serial @w {}` 消除缩放异步竞态、纯 `600×360` 延迟采样隔离 |
| **G9.9** | 正式 ZUI 架构基础层（字形图集+脏矩形+场景原语） | `feat/010-zui-architecture` · [#266](https://github.com/zil-lang/zil/pull/266) | 🟢 双平台 4/4 CI 全绿（`ab9d6e6`），待验收合入 | `std.ui_font` 5×7 ASCII 字形图集、`std.ui_raster` 脏矩形裁剪绘制、`std.ui_scene`（`DirtyTracker`/`ZOrderCache`/`Theme`/`Utf8TextBuffer`） |
| **G10.9** | 细粒度增量失效（按 trait/type 分桶与私有体隔离） | `perf/010-incremental-export-isolation` · [#267](https://github.com/zil-lang/zil/pull/267) | 🟢 双平台 4/4 CI 全绿（`7518398`），待验收合入 | `CoherenceIndex` 按 trait/type/blanket 分桶、体效果摘要统一哈希、私有实现体隔离与正反例缓存失效回归 |

---

## 三、待办队列（`0.10` 路线，沿用 `G1`–`G10` 编号）

### 第二阶段 — `v0.10.0` 联合验收与正式发版

| 编号 | 事项 | 规划分支 | 核心范围 |
| --- | --- | --- | --- |
| **G10.8** | `v0.10.0` 里程碑验收与正式发布 | `release/0.10.0` | `#264`/`#266`/`#267` 合入后冻结提交执行 Linux + Windows 联合验证、`Alpha Acceptance`（Fixed Projects 21/21、Roam 42+24）与冻结基准重采样，签发双平台 `v0.10.0` |

### 第三阶段 — 编译性能与正式 ZUI 深化

| 编号 | 事项 | 规划分支 | 核心范围 |
| --- | --- | --- | --- |
| **G10.10** | 泛型代码共享与预算特化 | `perf/010-generic-sharing-and-spec` | 布局/合同等价泛型共享（域擦除 + 同布局共享）；预算化 quick-specialize 与 stdlib O3 / 业务 Dev 混合链接对照评测 |
| **G9.10** | 正式 ZUI 组件树接入与脏矩形实战 | `feat/010-zui-retained-host` | 将 `ZOrderCache`/`DirtyTracker`/`Theme`/`Utf8TextBuffer` 接入 `WidgetHost` 与应用层模板 |

---

## 四、最近完成（Recently Done，滚动保留最近 8 项）

| 完成项 | 关联域 | PR | 提交 |
| --- | --- | --- | --- |
| 性能专项：精确 `[0, i64::MIN)` `!range`、`Vec` 溢出检查、调度快路径与持久化 Rust 四组对照（`G10.9-P`） | G10 / G8 | [#265](https://github.com/zil-lang/zil/pull/265) | `0b54f53` |
| ZUI 基础设施：Flex/滚动布局、绘制/命中 Z 序与裁剪统一、焦点环与 4 标准组件（`G9.8-B`） | G9 | [#263](https://github.com/zil-lang/zil/pull/263) | `99f27bb` |
| 旧 ZIL / 串行域 ZIL / Rust 三组同负载对照基准（逐样本全量校验 + 原始 JSON，`G9.8-C`） | G9 / G10 | [#260](https://github.com/zil-lang/zil/pull/260) | `558071a` |
| `domain_borrow_deps` / `extract_effective_signature` 优化（跨提交 256 位指纹 0 差异）与 `!` 真错误 `defer` 回归（`G10.9-D`） | G6 / G10 | [#261](https://github.com/zil-lang/zil/pull/261) | `55cde3d` |
| ZUI 状态管理与异步搜索接入 `serial @w {}`（原子 36→0、`Cell` 8→0、`GetMessageW` 置于域外，`G9.8-A`） | G9 / G8 | [#262](https://github.com/zil-lang/zil/pull/262) | `eab4c43` |
| 词法串行执行器 `serial @w {}`、THIR `domain_borrow_deps`（含全路径清理展开）与无界域来源核验（`G3.6`/`G6.5`/`G8.7`） | G3 / G6 / G8 | [#259](https://github.com/zil-lang/zil/pull/259) | `72846ea` |
| ZUI 虚拟列表异步搜索应用（无头 + Win32 真实窗口飞行中取消实证、`print.rs` `Fn^`/`Fn~` 回环修复，`G9.8`） | G9 / G1 | [#258](https://github.com/zil-lang/zil/pull/258) | `57a5e6f` |
| 一等域动态指针 `dyn Trait@p`、动态可调用对象与统一 `ScopeAccessContract`（`G5.5`/`G6.4`） | G5 / G6 / G8 | [#255](https://github.com/zil-lang/zil/pull/255) | `688e055` |

---

## 五、看板红线

1. **防退化**：子项通过不自动关闭父能力域；安全边界缺陷永远 P0 阻断；所有改动保持独立 `zil-check` 核验与正反例全链贯通。
2. **活证据优先**：日常 PR 以 Git 提交 + 自动化测试 + 绿灯 CI 证明；不向 `main` `validation/` 追加过程 JSON。
3. **禁止流水账**：`goal.md` 硬上限 **≤ 150 行 / 15 KB**（全景表原地刷新 + `Recently Done` 滚动保留最近 8–10 条单行摘要），**禁止**粘贴 CI Run URL、耗时、单测数或 ABI 流水账（详见 [`workflow.md`](workflow.md) §5）。
4. **版本切面归档**：每次小版本切换时，将旧版本流水与 `records/` 收拢为顶部单一 Git SHA 指针，同步刷新 `G1`–`G10` 全景表。
