# ZUI v0.6.1　对 `zil-types.md` 的复核结论与已提上游 Issue

> **评审基线**：`zil-lang/zil` `review-zui` @ [`7bf91e6ef70e9694d5e9c2319b2f41b6b2d872e0`](https://github.com/zil-lang/zil/tree/7bf91e6ef70e9694d5e9c2319b2f41b6b2d872e0/zui-review/v0.6.1)  
> **对照文档**：[zil-types.md](zil-types.md) · [设计正文](zui-design-v0.6.1.md) · [实施规划](zui-goal-v0.6.1.md)

## 一、核心共识与对“专有类型保留时长”的回答

1. **完全同意不引入异构数组 / 自动装箱 / 任意隐式转换**：同意 `u.inp("Ctl", .{ value: m.query, ph: "..." })`、`u.fb` / `u.fb_with`、`u.item("Event", .{ selection, key }, [...])`、`u.show` 的统一 `El<@r>` 写法，以及样例中 ZIL 错误传播 `!` 的校正。
2. **回答“是否有常用控件必须把专有类型带过父容器边界”**：
   - **通用布局容器**（`col / row / stack / split / when / fb / item`）不需要：专有参数在构造器配置记录中静态校验完毕，返回统一 `El<@r>` 即可。
   - **强结构协议容器**（`tabs`、`table` 列定义、`radio_group`、`menu`）需要**在其自身子项列表中保留专有项类型**，在父容器返回时再统一为 `El<@r>`：
     ```zil
     // 正确：tabs 只接受同构的 [Tab<@r>; N]，tabs 自身返回 El<@r>
     u.tabs("Tabs", m.active_tab, [
         u.tab("overview", "概览", u => overview_pane(u, m)),
         u.tab("diff", "差异", u => diff_pane(u, m)),
     ])

     // 应静态拒绝：任意普通 El<@r> 不能直接充当标签页项
     u.tabs("Tabs", m.active_tab, [
         u.txt("tx-mut", "误放的普通文本"), // E-TYPE-MISMATCH: expected Tab<@r>, found El<@r>
     ])
     ```
   - 这种分层**天然保持同构 `[T; N]`**（`[Tab<@r>; N]`、`[TableCol<Row>; N]`、`[MenuItem<@r>; N]`），既不破坏语言同构数组规则，又把结构错放拦在编译期。
   - 至于高频状态徽标，同意优先绑定 `tone` 或具体状态槽（如 `.tone(r => ...)`），避免每次重算整段样式字符串。

## 二、已核验并提交至 `zil-lang/zil` 的上游 Issue

以下四项均已在 `main`（`d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2`）实测复现并建单，均不阻塞 ZUI 第 1–2 步开工：

| 候选编号 | 已建 GitHub Issue | 类别与标签 | 当前决定 |
|---|---|---|---|
| **L10** | [#315](https://github.com/zil-lang/zil/issues/315) | `enhancement`, `P2`, `area/zui` | 已提单（已核实 `crates/zil-typeck/src/infer/expr.rs:1430-1456` 仅匹配 `TyData::Array`） |
| **L11** | [#316](https://github.com/zil-lang/zil/issues/316) | `enhancement`, `P2`, `area/safety` | 已提单（改进 `expected El, found El` 域失配诊断） |
| **L12** | [#317](https://github.com/zil-lang/zil/issues/317) | `enhancement`, `P2`, `area/zui` | 已提单（泛型配置记录中 `Fn^` 闭包参数推导） |
| **L1** | [#318](https://github.com/zil-lang/zil/issues/318) | `enhancement`, `P2`, `area/zui` | 已提单（编译期 `#(...)` 只读静态 UTF-8 `[u8]^`，附 `"中"` 正反例） |

- **继续暂缓（本次不提单）**：`L8`（`[T; N]^ → [T]^`）、`L9`（尾参默认值）、单输入返回域省略（等 `#316` 落地后再评估）、标准库写入式格式化（待 ZUI 第 1–2 步实操确认缺口后再提）。
- **历史已验证的 Solver Bug 草案**（[v0.5.4/zil-zui-collaboration.md](../v0.5.4/zil-zui-collaboration.md) 中的 C1/C2/C3/`Vec<Ui@u>.get(0)` 与 `#311` 评论）：待项目负责人确认是否一并批量提单。
