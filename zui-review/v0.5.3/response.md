# ZUI v0.5.3 回应与原型验证报告

> **基线提交**：`zil-lang/zil` `review-zui` @ `60cd61eab7110914502c7b4ced3c4b615bd924aa`  
> **工具链**：官方 Linux x86_64 [ZIL v0.10.0](https://github.com/zil-lang/zil/releases/tag/v0.10.0)（源码 `fd29a73fab30b3db5ef5bb7c1d7c00a719c77cdc`）；已完整复跑 [`../v0.5.2/run.py`](../v0.5.2/run.py)（14 个正例 × 4 组合 = 56 次通过，9 个诊断例全复现，`error: 0`）。

[新版设计稿](zui-design-v0.5.3.md) · [新版协作稿](zil-zui-collaboration.md) · [本轮验证样例](probes/) · [一键复验脚本](run.py) · [评审入口](../README.md)

---

## 一、对 v0.5.2 评审结论的采纳与纠偏清单

| 评审意见（`60cd61ea`） | 本轮处理与改动落点 |
|---|---|
| **撤回原 G1（域动态回调能力缺口）** | **完全采纳**。确认为括号遗漏所致（正确写法 `(dyn Fn^() -> ())@u`）。已在 [协作稿](zil-zui-collaboration.md) 撤回原 G1，改用可读标题，并拆为极窄的 `Vec<T@u>.get(0)` 读取问题；同时用 [显式域参数对照](probes/dyn_fn_explicit_region.zil) 解释了 `g1_later.zil` 跨函数注册失败的根因。 |
| **统一 `Ui@r` 导致可撤销对象累积至窗口关闭** | **完全采纳**。在 [设计稿 §0.3 / §2.1 / §2.3](zui-design-v0.5.3.md) 正式落地三层所有权（应用级 `@s` / 可撤销实例级 `Pool` + 自由表 / 帧级只读快照），动态回调与延迟构建器全部改由 `Pool<Box<dyn ..., Ctx<@s>>>` 持有，卸载/换绑/回滚当场 `Drop`。 |
| **形态 B 暂不冻结公共 API，先做延迟构建与回滚原型** | **完全采纳**。已写出独立可编译运行的 [最小动态形态 B 原型](probes/zui_k1_bounded_proto.zil)（4 组合全过），公共组件 API 明确保持未冻结。 |
| **修正 Blood UI / GPUI 对比及删去“代码短近一半”** | **完全采纳**。已在 [设计稿 §2.5](zui-design-v0.5.3.md) 删去 Swift ResultBuilder 误述、更正 GPUI 为 `ArenaBox<dyn ElementObject>`、移除缺少同口径基线的代码量结论。 |
| **设计稿第 7 章只引用协作稿，消除双份清单** | **完全采纳**。新版设计稿第 7 章精简为协作指针与绕行边界，完整条目与草案统一收口于 [协作稿](zil-zui-collaboration.md)。 |

---

## 二、正面回答 `README.md` 三个必答题（附可执行证据）

### 问题 1：复核 `(dyn Fn^() -> ())@u`、解释跨函数注册，并给出“构造返回后再次切换分支”的完整可编译样例

1. **跨函数注册根因解释（`g1_later.zil`）**：
   - `v0.5.2/probes/g1_later.zil` 在 `push(h)` 报 `E-TYPE-MISMATCH`，不是因为 ZIL 无法跨函数存放 `(dyn Fn^() -> ())@r`，而是因为 `struct @Ui { handlers: Vec<(dyn Fn^() -> ())@self> }` 中的 `@self` 是 **`u` 的独立实例域身份**，与泛型形参 `<@r>` 不等价。
   - 改为显式域参数 `struct Ui<@r> { handlers: Vec<(dyn Fn^() -> ())@r> }` 与 `fn mount<@r>(u: Ui<@r>@r, delta: i64)` 后（[`probes/dyn_fn_explicit_region.zil`](probes/dyn_fn_explicit_region.zil)），**LLVM-API/Clang × O0/O2 四组合全部运行返回 0**。
2. **`Vec<T@u>.get(0)` 读取问题**：
   - 确认与动态回调无关（已在 `v0.5.2/probes/g1_ptr_get.zil` vs `g1_ptr_index.zil` 缩小至普通 `Vec<Ui@u>`）。保留为独立窄诊断报告。
3. **构造返回后延迟切换分支与滚动的完整样例**：
   - 见 [`probes/zui_k1_bounded_proto.zil`](probes/zui_k1_bounded_proto.zil)：`mount_inspector(h1, true)` 注册 `when` 分支构建器与 `list` 行构建器后**立即返回**；随后在 `main()` 中通过按钮点击与状态变更延迟触发 **1,000 次分支自关闭切换 + 200 次失败回滚 + 1,000 次列表滚动**，四组合（LLVM-API/Clang × O0/O2）均原生运行返回 0。

### 问题 2：动态行与分支回调由谁拥有、何时释放？反复压测后是否回到稳定范围？

- **所有权与分配路径**：
  - 长寿命 `@s` 域仅持有应用级状态 `UiCore<@s>@s`、`Model@s` 与固定调度表，**绝不向 `@s` 安置任何动态行、弹窗或回调闭包**。
  - 动态回调与延迟构建器全部经可失败分配 `box_new.<dyn ..., Ctx<@s>>(...)`（`.ok`/`.err`，不因 OOM 终止）进入 **`Pool<ActionEntry<@s>>` / `Pool<Box<dyn BranchBuilder, Ctx<@s>>>`**；节点、作用域与动作键表均配备自由表槽位回收（`free_nodes` / `free_scopes` / `free_action_slots`）。
- **释放时机与防重入**：
  - 沿用分相流水线（`Input → Commit`）：回调在 `actions.get(k)` 共享借用期间只向 `UiCore` 排队变更，同回合 `commit()` 结束借用后调用 `actions.remove(k)` **当场执行 `Drop`**——即使点击的是分支内“关闭自己”的按钮，也不会触发借用冲突，且自身载荷在同一回合内立即析构。
- **压测实证（[`probes/zui_k1_bounded_proto.zil`](probes/zui_k1_bounded_proto.zil)）**：
  - 预热 1 轮开关 + 1 轮滚动后记录高水位 `hw_nodes_vec`、`hw_scopes_vec`、`hw_akeys_vec`；
  - 执行 **1,000 次自关闭开关 + 200 次中途注入失败的候选回滚 + 1,000 次 5 行窗口滚动（共驱逐 5,000 行）**：
    - 三张内部表长度与预热高水位 **100% 相等（零历史增长）**；
    - `actions.len()` 严守 `6 ↔ 7`，`live_guards` 严守 `6 ↔ 7`，`live_listeners` 严守 `5 ↔ 6`；
    - 200 次中途失败候选在创建部分节点、监听与回调后被 `revoke_scope_slot(cand)` 当场全部析构，旧焦点与旧树完好；
    - 同键内容修订 `data_rev` 递增触发 `row_updates == 5`，`row_builds` 与 `total_drops` 均不增加；
    - 循环中累计立即析构 **6,206 次**，`shutdown()` 后所有计数归零，累计析构 **6,212/6,212**。

### 问题 3：同域多 UI 根如何防跨根/重复挂接？旧画面仍可见时已撤销动作如何处理？

- **跨根与重复挂接**：`El` 显式携带 `(root_id, slot, gen)`，挂接阶段校验 `child.root_id == self.root_id`、节点活性/代际及 `parent_slot < 0`。[`probes/zui_k1_bounded_proto.zil`](probes/zui_k1_bounded_proto.zil) 在同一词法域 `@outer` 下创建 `core1`/`core2`，实测 `core1.col([ core2.txt(777) ])` 返回 `AttachErr.CrossRoot`，`core1.col([ dup_el, dup_el ])` 返回 `AttachErr.DuplicateChild`。
- **旧可见帧动作与晚到异步**：旧画面持有只读 `HitTarget { root_id, node_slot, node_gen, action_slot, action_gen }`，派发时逐项校验节点活性、代际及 `Pool` 键；分支卸载、候选回滚或行驱逐后再次点击全部返回 `DispatchRes.Revoked`。分支卸载后到达的 **1,001 次晚到异步回执**按 `(scope_id, active_req_gen)` 全部丢弃。

---

## 三、本轮新增的两条窄诊断边界（附独立复现对照）

原型开发期间另外观察到两条求解器窄边界，已抽离为独立正反对照纳入 [`run.py`](run.py)（暂归档观察，未提前升级为工单）：

1. **经 `Vec<S>.get_mut(i)` 匹配的 `Option.Some(sc)` 修改嵌套 `Vec` 报 `LoanConflict`**，改用边界检查后的直接下标 `v[i].xs` 通过：[`vec_get_mut_nested_fail.zil`](probes/vec_get_mut_nested_fail.zil) vs [`vec_index_nested_pass.zil`](probes/vec_index_nested_pass.zil)。
2. **泛型 `impl<@s> UiCore<@s>` 中将局部 `[El; N]` 切片 `kids[..]` 传给同域方法报 `EscapingLocalBorrow`**，改用逐元素 `attach_one(kids[i])` 循环通过：[`generic_impl_slice_fail.zil`](probes/generic_impl_slice_fail.zil) vs [`generic_impl_loop_pass.zil`](probes/generic_impl_loop_pass.zil)。

---

## 四、当前尚未验证的边界与下一轮重点

- **未覆盖范围**：本原型验证了延迟构建、三层所有权、有界复用、回滚、跨根/重复挂接与过期动作/异步拒绝；**尚未整合**完整信号图（`Calc`/`KeySel`/`tent` 跨数据整组回滚）、真实异步取消静止、真实 OOM 分配失败测试、样式四层求值、布局/文本/GPU 渲染及 Windows 真机。
- **待决策与下一步**：
  1. 确认 [`zui_k1_bounded_proto.zil`](probes/zui_k1_bounded_proto.zil) 的「`UiCore` + `UiHost(Pool<Box<dyn, Ctx<@s>>>)` 分相派发」骨架是否可作为 `K1/K2` 正式内核底座，并在下一轮把 `Sig`/`Calc`/`KeySel`/`tent` 信号图整合进去；
  2. 确认首批拟在最新 `main` 复测后提交的上游工单范围：Bug（`C1`、`C2`、`C3`、`Vec<T@u>.get(0)` 读取误拒）+ 受限增强（`L1` 编译期静态 UTF-8、`L4` 布局字段偏移查询）。
