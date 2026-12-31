# ZUI v0.5.4 回应、K2 响应列表原型与基准报告

> **基线提交**：`zil-lang/zil` `review-zui` @ `52b4cb84f0a69430e0be3aabdc7e7519e38428bf`  
> **双编译器复验基线**：  
> - 发行版：[ZIL v0.10.0](https://github.com/zil-lang/zil/releases/tag/v0.10.0)（源码 `fd29a73fab30b3db5ef5bb7c1d7c00a719c77cdc`，官方 Linux x86_64 预编译包）  
> - 主线源码：`zil-lang/zil` `main` @ `d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2`（Linux x86_64，Rust `1.100.0`，Cargo `dev` 配置，链接 `libLLVM.so.23.1` 与 Ubuntu Clang `18.1.3`）  
> - 已独立完整复跑 [`../v0.5.3/checks/verify.py`](../v0.5.3/checks/verify.py)：发行版 `56` 次原生通过 + `6` 诊断例；主线 `d1c6f78` `44` 次原生通过 + `9` 诊断例，结果与评审报告完全一致。

[新版设计稿](zui-design-v0.5.4.md) · [新版协作稿](zil-zui-collaboration.md) · [K2 完整原型](probes/zui_k2_reactive_proto.zil) · [复验脚本](run.py) · [CPU 基准脚本](bench.py) · [评审入口](../README.md)

---

## 一、对 v0.5.3 评审全部 8 项缺陷的逐条修正与反向验证

全部缺陷均已在 [`probes/zui_k2_reactive_proto.zil`](probes/zui_k2_reactive_proto.zil) 中修复并写为**直接校验用户可见内容、实例身份与交互结果**的正向断言，**同时在发行版 `fd29a73` 与主线 `d1c6f78` 的 LLVM-API / Clang × O0 / O2 共 8 组配置全通过（`EXIT=0`）**：

| v0.5.3 观测缺陷 | v0.5.4 K2 根治方案（`probes/zui_k2_reactive_proto.zil`） |
|---|---|
| **1. 主线 7 条 Pool 键归属诊断** | 采纳 `01-store.diff` 模式，用 `Store<T> { pool: Pool<T>, slots: Vec<Entry<@self.pool>> }` 统一封装所有 `Pool` 与类型化键表，彻底消除结构体内的 `Option<Key<@self.*>>` 字段；发行版与主线 `d1c6f78` 均零诊断通过。 |
| **2. 滚动 1 行却全删全建 5 行** | 取消连续首键偏移假设，改用当前存活窗口的**稳定业务键查找**（`reconcile_list_from`），天然支持单行滚动、任意重排、删除与撤销。滚动 `[0,5) -> [1,6)` 实测复用 4 行（原 `scope_slot`/`node_gen`/`hit` 不变）、仅新建 1 行、析构 1 行。 |
| **3. 同键刷新只加计数、按钮仍是旧值** | 直接检查并更新复用行内真实子节点的 `text_val`、`cursor_pos`、按钮 `label_rev`，并经真实 `Sig → Calc` 更新按钮 `badge_val` 与 `enabled`；接入真实 `parent → children` 父子遍历（`count_reachable_from` 断言精确可见节点数）。 |
| **4. 列表候选失败仍成功发布、旧行失效** | `reconcile_list_from` 分三阶段：先在阶段 1 完成全部新增行准备与发布缓冲预留（`evicted_scopes`/`rows`）；任一行或预留失败立即撤销本次所有新增候选行并返回 `false`，旧窗口内容、命中与活跃计数 100% 保留，清除故障后支持同版重试。 |
| **5. 失败候选污染存活旧树** | `attach_child` 强制核验 `child.owner_scope == parent.owner_scope`（同批次挂接），在修改旧根 `parent_slot` 之前即报 `AttachErr.CrossBatch` 拒绝，实测撤销失败候选后 `panel.root.parent_slot` 仍为 `-1`。 |
| **6. 关闭分支后焦点悬空 / 缺少 A→B 失败回滚** | 焦点改用可验证的 `FocusTarget { root_id, node_slot, node_gen }`；关闭分支或删除聚焦行时回退到经校验存活的触发节点 `trigger_focus`（否则清空）；新增存活 Branch A → 失败 Branch B 切换，断言回滚后 Branch A 仍挂载、仍聚焦、关闭按钮仍可点击。 |
| **7. 连续点击吞事件 + 回调可捕获宿主重入** | 回调仅获受限命令信箱 `CmdInbox@s`（`Ctx<@s>` 不含 `UiHost`，类型上无法捕获宿主同步重入），并叠加 `dispatch_depth` 防护；命令改为有序队列 `Vec<QueuedCmd>`，连续点击 Toggle 两次按序执行（开→关净关，`cb_fires += 2`）。 |
| **8. 异步票据可重复消费、跨根误投、测试夹具孤儿节点** | `AsyncTicket` 增加 `root_id` 与 `task_slot`，`deliver_async` 强校验根身份并一次消费（`completed = true`），重复投递与跨根误投分别拒绝；所有测试节点均在注册根作用域后创建，结束时双根均完整 `shutdown()` 归零。 |

---

## 二、对 `v0.5.3/review.md` §7 四道最小验收题的实测答复

### 验收题 1：选中行 A → 滚 1 行 → 编辑 A → 重排 → 删除 → 撤销（`zui_k2_reactive_proto.zil`）

- 选中 `biz_key = 101` 并聚焦，向下滚动 1 行：`row_builds` 仅 `+1`、`total_drops` 仅 `+1`，行 A 带着原 `scope_slot`、`node_gen` 与 `HitTarget` 移到槽 0；旧键 100 命中返回 `Revoked`，行 A 原命中仍 `Fired`。
- 编辑行 A（`text 1001 → 1055`，`cursor 2 → 4`）：直接读行内真实节点验证 `text_val == 1055`、`cursor_pos == 4`、按钮 `label_rev == 2`、派生 `badge_val == 1155`、`enabled == false`。
- 将行 A 从索引 1 重排到索引 3：`row_builds` 与 `total_drops` 均 `+0`，行 A 移到可视槽 2，实例身份、文字、光标、选中态与存活焦点全部保持。
- 删除行 A（记录 `Cmd` 撤销快照）：行 A 当场析构（`total_drops += 1`），旧命中返回 `Revoked`，焦点回退到经校验存活的 `toggle_btn`。
- 撤销删除：`committed_ver` 严格单调递增（绝不倒拨），行 A 带着 `text 1055`、`cursor 4` 与选中态恢复。

### 验收题 2：真实 `Sig → Calc → 属性` + `batch` + `KeySel` + 配对对照 `nox`

- **真实依赖图与 `batch` 合并**：在 `batch_begin/end` 内连续写 `sig_prefix = 2, 3, 4`；批内 `calc_runs` 与 `attr_publishes` 保持不变，批末 5 个在屏行 `Calc` 各重算恰 1 次（总计 `+5` 而非 `+15`），行 A 实际按钮 `badge_val` 变为 `1455`。
- **`KeySel` 精准通知与末读者释放**：从 `101` 切到 `102` 仅触发 `2` 次通知（非 5 行）；滚出 `102` 释放其最后一个读者后，再切回 `102` 仅通知在屏键 `108`（`1` 次），且真实 `live_key_readers` 严格回到 `5`、`live_dep_edges` 严格回到 `10`。
- **真 `nox` 配对对照**：在有效 `active_calc_slot = 0` 下对比：普通 `read_sig` 确实新增 `+1` 条真实 `DepEdge`（`10 → 11`），紧随其后的 `nox_read_sig_and_alloc_node` 读到实时值 `4` 且新增 `0` 条 `DepEdge`（维持 `11`），且其分配的节点归属当前作用域并在 `revoke_scope_slot` 时立即释放。

### 验收题 3：跨边界 `tent`（标量 + 列表 + 选中键）冲突与失败回滚

- **外部并发提交冲突**：`tent` 修改标量、列表与选中键后，外部并发提交把 `scalar_x` 改为 `55` 并递增 `committed_ver`；`commit_tent()` 检出版本冲突，整组草稿放弃，外部提交 `55` 完好且 `committed_ver` 不倒拨。
- **窗口失败双形态（复用 2 行后末行失败 `top=4` + 新窗口第 3 行失败 `top=6`，均在键 `108` 失败）**：`commit_tent()` 均返回 `false`，标量、选中键、`committed_ver`、旧行 `node_gen`、真实依赖边数、键读者数与旧行可点击性 100% 保持原状。
- **清故障后同版重试成功**：单次原子发布（`commit_publishes += 1`），预提交前旧行命中返回 `Revoked`。

### 验收题 4：CPU 微基准（p50/p95/p99）与 `5 → 64 → 5` 峰值回落统计

测试环境：`Intel(R) Xeon(R) Platinum 8581C CPU @ 2.10GHz`（4 vCPU）、`Linux 6.18.65 x86_64`、`O2`、10,000 行内存列表；**口径声明：仅测量纯 CPU 内核状态更新与候选提交耗时，不含布局、文本整形、GPU 编码或系统窗口事件循环，不可外推至 120 Hz 整帧或百万行端到端性能。**（复现命令：`python3 bench.py --zil "$ZIL" --label ... --opt O2`）

| 编译器 / 后端（O2） | 产物体积 | 冷构建 5 行（μs） | 预热单行滚动 p50 / p95 / p99（μs）<br>（预热 200，样本 1,000；1 建 1 删 5 访） | 单行响应 + KeySel p50 / p95 / p99（μs）<br>（预热 200，样本 1,000） | 候选失败回滚 p50 / p95 / p99（μs）<br>（预热 100，样本 500；复用 2 建 2 败第 5） |
|---|---:|---:|---:|---:|---:|
| `release fd29a73` / `llvm-api` | 56,048 B | 12.940 | 0.395 / 0.446 / 0.565 | 0.053 / 0.055 / 0.055 | 0.452 / 0.480 / 0.497 |
| `release fd29a73` / `clang` | 56,112 B | 13.554 | 0.423 / 0.648 / 0.742 | 0.067 / 0.077 / 0.096 | 0.464 / 0.781 / 0.870 |
| `main d1c6f78` / `llvm-api` | 60,144 B | 12.668 | 0.387 / 0.423 / 0.599 | 0.053 / 0.054 / 0.065 | 0.452 / 0.485 / 0.602 |
| `main d1c6f78` / `clang` | 60,200 B | 12.121 | 0.389 / 0.455 / 0.604 | 0.052 / 0.054 / 0.063 | 0.445 / 0.478 / 0.508 |

**`5 → 64 → 5` 峰值回落对照（四组完全一致）**：

| 阶段 | 活节点 `live_nodes` | 活 `Pool` 动作 | 活依赖边 `live_dep_edges` | 保留节点槽 `nodes.len()` | 保留动作槽 `slots.len()` | 保留边槽 `dep_edges.len()` |
|---|---:|---:|---:|---:|---:|---:|
| 峰值 64 行 | 199 | 65 | 128 | 214 | 70 | 138 |
| 回落 5 行 | **22** | **6** | **10** | 214（保留待复用） | 70（保留待复用） | 138（保留待复用） |

> **诚实说明**：① 回落 5 行后，活跃对象、真实 `Drop` 载荷、依赖边与键读者立即回到精确 5 行基线，再次经历 `64 → 5` 峰值时保留槽数不再增长；② 保留槽位容量不会自动归还 OS，若需在大峰值后物理收缩须另建显式 `compact()` 策略；③ `bench_maxrss_kib` 经 Python 子进程 `fork` 测得 9,472 KiB（含 Python `fork` 继承页，仅作上界参考，下一轮需真实 RSS 测量时应改用原生无中间解释器包装）。

---

## 三、对 `#311`、`empty_key.zil` 与 `Vec<T@u>.get(0)` 的拆分定性

完全赞同把三者严格拆开，不混为一谈：
1. **上游现有 `#311`**：域内安置结构体通过同级 `Vec<Key<@self.pool>>` 读回 `Pool` 键在主线 `d1c6f78` 被拒（发行版通过）。
2. **新增 `probes/empty_key.zil`（6 行缩例）**：普通局部值结构体，无域安置、无向量、无插入或读键，仅初始化 `Option<Key<@self.entries>> = Option.None()` 在主线 `d1c6f78` 报 `Pool key does not belong to this Pool instance`（`Option<i32>` 通过）。建议在 `#311` 下作为独立现象补充评论，由上游判断是否同因，暂不预先归并。
3. **`Vec<Ui@u>.get(0)` 可选读取**：不含任何 `Pool`，在发行版与主线均报 `EscapingLocalBorrow`，与 `#311` 独立成单。

---

## 四、当前仍未验证的边界与下一轮建议

- **未覆盖范围**：① 真实并发异步任务取消与 `Pool` 静止等待（当前为同步票据投递）；② ZSS 四层样式与动态配方热改合入 K2；③ `Pool.put` 真实系统 OOM 注入（主线 `runtime.rs:966-995` 仍会 `abort`，故当前仅承诺可报告业务失败、显式 `box_new`/`Vec` 预留失败与预算拒绝，回滚路径不新分配）；④ 布局、文本整形、GPU 编码与 Windows 真机。
- **建议下一步**：在保持公共 API 开放的前提下，优先确认两件事：① 以 `v0.5.4` 协作清单为准，先向 `zil-lang/zil` 提交已双版核实的窄 Bug 单（`C1`、`C2`、`C3`、`Vec<T@u>.get(0)`，以及在 `#311` 下补充 `empty_key.zil`）；② 下一轮推进 `H1`（真实宿主线程与异步取消静止）或 `E0`（`DrawList → RenderPlan → 软件参考` 渲染接缝）。
