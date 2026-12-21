# ZIL 实时任务看板（Goal）

> 当前版本：**`0.10.0`**（规范 `ZIL-0.10`） · 更新：2026-12-21
>
> - **规范与源码（`main`）**：[`_zil_design.md`](https://github.com/zil-lang/zil/blob/main/_zil_design.md) · [`spec/README.md`](https://github.com/zil-lang/zil/blob/main/spec/README.md) · [`docs/guide/supported-language.md`](https://github.com/zil-lang/zil/blob/main/docs/guide/supported-language.md) · [`validation/product-gates.json`](https://github.com/zil-lang/zil/blob/main/validation/product-gates.json)
> - **工作流与协调**：[`workflow.md`](workflow.md) · [`coordination/README.md`](coordination/README.md) · [`AGENTS.md`](AGENTS.md)
> - **历史看板归档**：`v0.9.0`/`v0.9.1`、`ZIL 2.0` 与 `G1–G10` 完整历史见 [`goal@fa9008f99`](https://github.com/zil-lang/zil/blob/fa9008f99f7f29b0b54c8222badce94d59b7d7f3/goal.md) 及 [`records/`](https://github.com/zil-lang/zil/tree/fa9008f99f7f29b0b54c8222badce94d59b7d7f3/records)

---

## 一、当前里程碑目标（`ZIL-0.10`）

1. **Trait 与闭包体系统一**：前置 `#Trait`（静态输入/不透明返回）、`Fn^`/`Fn~`/`Fn`（取消 `FnMut`/`FnOnce`）、闭包借用转发 + `var` 形参、`F.Output` 投影、受限跨包 Implied Bounds、三层方法级 `dyn` 兼容（无 `?Sized`），以及后置 `value match {}` 表达式与管道修复。
2. **ZUI 并发与异构对象底座**：一等域动态指针 `dyn Trait@p`、词法串行执行器 `serial @w {}`（全交权点借用不变量 + 泛型条件域追踪）、不透明返回 `Close`/惰性异步效果传导与标准库并发策略/`Pool<T>` 静止。
3. **编译性能专项**：拆分 `global_coherence_fp` + 导出内联体隔离，验证布局/合同等价泛型共享与预算化特化。

---

## 二、正在进行（Doing）

| 编号 | 事项 | 分支 | 当前状态 | 退出条件 |
| --- | --- | --- | --- | --- |
| **0.10-Prep** | 看板瘦身、版本号升至 `0.10.0` / `ZIL-0.10`、`spec/` 碎文件收编与规范文档同步 | `docs/zil-0.10-spec-consolidation` | 🔄 待用户检查 | 看板 ≤ 10 KB、`spec/` 收编为 `1 主 + 3 专题`、全量索引/布局/计划/编译单测全绿，用户验收后再启动实质代码改动 |

---

## 三、待办队列（TODO）

### Batch 1 — 语言前端、Trait 与闭包统一

| 编号 | 事项 | 规划分支 | 核心范围 |
| --- | --- | --- | --- |
| **B1-A** | 表面语法、闭包权限与匿名泛型 | `feat/010-syntax-closures-and-anonymous-traits` | 后置 `value match {}` 表达式（`Pipeline` 左结合）；修复管道右侧调用插参（`PP03`/`PP04`）；`Fn^`/`Fn~`/`Fn`（废弃 `FnMut`/`FnOnce`）；借用转发与局部 `var` 形参；前置 `#Trait`（退场类型位 `impl Trait`）；`zil fix` 迁移与正反例全链贯通 |
| **B1-B** | 推导减负、方法级 `dyn` 与标准库刷新 | `feat/010-implied-bounds-method-dyn-and-stdlib` | `Fn~(I.Item) -> _` + `F.Output`；受限跨包 Implied Bounds（预展入 `EffectiveAdtSig`/`EffectiveFnSig`）；三层方法级 `dyn` 兼容；新增 `Eq`/`Hash`/`Ord` 并刷新 `lib/std/`（`Map<I, F>`、`PodHashSet`/`PodHashMap`） |

### Batch 2 — 域动态派发与词法串行执行器

| 编号 | 事项 | 规划分支 | 核心范围 |
| --- | --- | --- | --- |
| **B2-A** | 一等域动态指针 `dyn Trait@p` | `feat/010-dyn-trait-scope-ptr` | 双字 `{data_ptr/offset, vtable_ptr}`；域析构表与虚表职责分离；vtable 保留域权限/借用/挂起合同；禁经 `@p` 直接消费 `Fn` |
| **B2-B** | 词法串行执行器 `serial @w {}` | `feat/010-serial-scope-executor` | `serial @w {}`（支持实例域与词法域）；全交权点借用不变量与泛型/闭包/容器条件域追踪；v1 防护栏（禁返回依赖域借用、禁嵌套等待环、`go` 默认继承、`Fn^` 重入）；不透明返回 `Close`/惰性异步效果；标量域安置与标准库并发策略/`Pool<T>` 静止 |
| **B2-C** | ZUI 端到端验证与 `v0.10.0` 发版 | `feat/010-zui-e2e-and-release` | 真实 ZUI 事件循环示例 + 同语义 Rust 对照基准；双平台全门验收并签发 `v0.10.0` |

### Batch 3 — 编译性能专项

| 编号 | 事项 | 规划分支 | 核心范围 |
| --- | --- | --- | --- |
| **B3-A** | 细粒度增量失效 | `perf/010-incremental-export-isolation` | 拆分 `incremental.rs` `global_coherence_fp` 为 per-trait/per-type 粒度；隔离导出内联体与普通实现体，压降私有改动跨模块失效 |
| **B3-B** | 泛型代码共享与预算特化 | `perf/010-generic-sharing-and-spec` | 布局/合同等价泛型共享（域擦除 + 同布局共享）；预算化 quick-specialize 与 stdlib O3 / 业务 Dev 混合链接对照评测 |

### 远期（Post-0.10 / `1.0` 产品门）

| 编号 | 事项 | 说明 |
| --- | --- | --- |
| **ZUI** | 窗口、GPU 渲染、字体塑形与应用层 | 原 `G9.4–G9.6`，基于 `0.10` `dyn Trait@p` + `serial @w {}` 推进 |
| **Tooling** | LSP、格式化器与包生态 | 补齐日常开发工具链 |
| **1.0-Gate** | 终态产品门（`validation/product-gates.json`） | 原 `G10.6`，零 safe UB、Rust 性能/编译门与可重复净突破签发 `1.0.0` |

---

## 四、最近完成（Recently Done，滚动保留最近 8 项）

| 完成项 | PR | 提交 |
| --- | --- | --- |
| 宿主 `task_spawn` 无锁 Vyukov FIFO 注入器与双令牌热路径优化（`O8`） | [#250](https://github.com/zil-lang/zil/pull/250) | `f00517f` |
| 同步方法增量失效粒度优化、测试收紧与双平台 `v0.9.1` 签发（`V3-A`/`V3-B`） | [#249](https://github.com/zil-lang/zil/pull/249) | `e454eb9` |
| `SyncOnly` 待交付结果拒绝与 `TaskGroup` 并发父任务峰值收紧（`P0-N`） | [#248](https://github.com/zil-lang/zil/pull/248) | `438aa76` |
| `Cell` 借用解耦、`SyncOnly`/效果追踪补齐与回归加固（`P0-M2`） | [#247](https://github.com/zil-lang/zil/pull/247) | `2d71033` |
| 静态异步容量证明统一与异尺寸宿主 slab 上界收紧（`P0-M1`） | [#246](https://github.com/zil-lang/zil/pull/246) | `05f6c58` |
| 异步双令牌生命周期状态机统一与 `try_join` 阶段一取消修复（`P0-L3`） | [#245](https://github.com/zil-lang/zil/pull/245) | `4e76aee` |
| 异尺寸宿主分配段上界证明与容量分析收尾（`P0-L2`） | [#244](https://github.com/zil-lang/zil/pull/244) | `a83ec75` |
| 零堆显式 `TaskGroup` 物理槽绑定与静止后归还（`P0-L1`） | [#243](https://github.com/zil-lang/zil/pull/243) | `8637509` |

---

## 五、看板红线

1. **防退化**：安全边界缺陷永远 P0 阻断；所有改动保持独立 `zil-check` 核验与正反例全链贯通。
2. **活证据优先**：日常 PR 以 Git 提交 + 自动化测试 + 绿灯 CI 证明；不向 `main` `validation/` 追加过程 JSON。
3. **禁止流水账**：`goal.md` 硬上限 **≤ 150 行 / 10 KB**；`Recently Done` 仅保留最近 8–10 条单行摘要，**禁止**粘贴 CI Run URL、耗时、单测数或 ABI 流水账（详见 [`workflow.md`](workflow.md) §5）。
4. **版本切面归档**：每次小版本切换时，将旧版本完成项与 `records/` 收拢为顶部单一 Git SHA 指针。
