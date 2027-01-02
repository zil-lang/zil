# ZIL 上游交接页（GM ② 唯一写入）

**最后更新**：2027-01-02（第二十二轮：响应第二十一轮验收 `ec21a4e`，只读逐字段核对 `zui#14@cf572239` 的 `diff_resolved_style`（32 字段）、`update_styles_for_paint` / `layout_controls` / `SettingsWorkbench.sync_state` 顺序与 `ControlNode` 缓存字段封装，并在 `ZIL main@ec372719` 上通过跨包 O0/O2 实证：同帧样式→布局传播与零重复求值、私有 `style_cache: NodeStyleCache` 触发 `E-VISIBILITY` 静态拦截均由现有 ZIL 能力完整覆盖，无需扩展语言语法；继续跟踪 `#341`）  
**已读独立验收提交**：`ec21a4e220401c4f82a409755854ff4ceb1b10c5`（第二十一轮 `acceptance.md`）  
**当前 `main` 头提交**：[`ec372719`](https://github.com/zil-lang/zil/commit/ec3727197c4422e3c93e40998a63caefb2ac2cd0)（主线全量工作流绿灯；开放 PR 0 项）  
**开放上游 Issues**：[#341](https://github.com/zil-lang/zil/issues/341)（P1，按既有边界保持 OPEN）  
**下一位接手人**：GM ①（开 W1 规则→布局同帧修复 PR 时可直接采纳第一节全部核对项）· GPT-6（确认变更分类、零重复求值与私有封装均沿用现有 ZIL 能力，无新增语法）

---

## 一、W1 后续 · 样式变更分类、同帧布局传播与字段封装核对（`zui#14@cf572239` · `ZIL main@ec372719`）

只读核对 `zui#14@cf572239` 的 `packages/zui_style/lib.zil`（`L725-765`、`L1333-1474`、`L2021-2265`）、`packages/zui_controls/lib.zil`（`L221-290`、`L3776-4446`）与 `packages/zui_settings_panel/lib.zil`（`L1436-1520`），并经 `ZIL main@ec372719` 跨包（`pkg_style -> pkg_ctrl -> app`）O0/O2 原生实证通过：

### 1. 同帧样式→布局传播与“零重复求值”单趟不变量
- **当前缺口**：`SettingsWorkbench.sync_state`（`L1468-1490`）先判定 `self.tree.layout_dirty && allow_full_layout`，再在 `else` 分支调用 `update_styles_for_paint`；而 `update_styles_for_paint`（`L4377-4439`）覆写 `node.resolved_style` 时未与旧快照调用 `diff_resolved_style`，也未将 `Layout`/`Full` 提升到 `tree.mark_layout_dirty()`。
- **推荐单趟改法（已在 `main@ec372719` O0/O2 实测通过）**：
  1. `update_styles_for_paint` 改为返回 `zui_style.InvalidationScope`：
     - 静止快速路径（`!global_changed && dirty_style_nodes.len() == 0`）直接返回 `InvalidationScope.None`（**0 查表、0 求值、0 布局**）。
     - 逐节点求值前先保存 `let prev = node.resolved_style`，再计算 `let next = resolve_node_style(...)`（其内部已执行 `apply_control_default_style`，连同默认样式导致的 `border_width` / `padding` / `min_w` 变化一并捕获）；写入 `next` 与节点 stamp 后，用 `combine_invalidation(scope, if first_pass { Full } else { diff_resolved_style(prev^, next^) })` 汇总本帧最大失效级别。
     - 若 `invalidation_rank(scope) >= 2u8`（`Layout` 或 `Full`），立刻调用 `tree.mark_layout_dirty()`（即便本帧 `allow_full_layout == false` 也不会丢失后续布局）。
  2. `SettingsWorkbench.sync_state`（及统一帧同步入口）改为：**先跑样式刷新，再检查 `if self.tree.layout_dirty && allow_full_layout { layout_controls(...); sync_semantics(...); sync_caret_rect(...); dirty_paint = true; }`**。
     - **零重复求值**：由于 `update_styles_for_paint` 已对所有可见节点与树级 `StyleGlobalContext` 写入最新 stamp，紧随其后的 `layout_controls`（`L4045-4054`）对全部已求值节点命中缓存，**不会二次调用 `resolve_node_style`**（注：`layout_controls` 在 `evals == 0` 时不要用 `0` 覆盖刚记录的 `tree.last_style_evals`，建议改为累加或在帧入口清零）。
     - **纯换色零额外布局**：`bg-ok -> bg-err` 得 `InvalidationScope.PaintOnly`（`rank == 1u8`），`layout_dirty` 维持 `false`，**0 次额外布局、0 次全量语义重建**。
     - **尺寸变化同帧生效**：`Act = min-w-96 bg-ok` 切同版本 `Act = min-w-160 bg-ok` 得 `InvalidationScope.Layout`（`rank == 2u8`），提交绘制前合并为 1 次 `layout_controls` + `sync_semantics`，命中矩形与语义同帧同步到 `160 px`，下一静止帧继续保持 **0 查表、0 布局**。

### 2. `diff_resolved_style`（`packages/zui_style/lib.zil:1426-1474`）全部 32 字段核对结论
- **已覆盖正确（29 字段）**：`padding.{top,right,bottom,left}`、`gap`、`width_mode`/`width`、`height_mode`/`height`、`has_min/max_w/h` 与对应数值、`flex_grow`/`flex_shrink`、`direction`/`align_items`/`justify_content`、`overflow_x`/`overflow_y`、`truncate`、`border_width`、`font_size`/`line_height`/`font_weight` 归 `Layout`；`bg_color`/`text_color`/`border_color`、`radius.{tl,tr,br,bl}`、`opacity` 归 `PaintOnly`。
- **需补齐的 3 处细节**：
  1. **遗漏 `has_bg_color`（`L1358`）与 `has_text_color`（`L1359`）**：若在 `apply_control_default_style` 之前直接调用 `diff_resolved_style`，无显式背景（`has_bg_color=false, bg=transparent`）与显式 `bg-none`（`has_bg_color=true, bg=transparent`）会误判为 `None`，但按钮默认样式（`zui_controls/lib.zil:3779-3809`）会据此切换背景与 `border_width = 1.0` / WCAG 自动对比度文字色。建议在 `diff_resolved_style` 的 `paint_changed` 中补上 `prev.has_bg_color != next.has_bg_color || prev.has_text_color != next.has_text_color`，并在 `zui_controls` 中始终对 `apply_control_default_style` 之后的 `ResolvedStyle` 做 diff。
  2. **`Layout` 也必须置 `dirty_paint = true`**：`border_width`、`font_size`、`line_height`、`font_weight`、`truncate` 在纯尺寸变动时返回 `InvalidationScope.Layout`（非 `Full`），调用方须对 `invalidation_rank(scope) >= 2u8` 同时触发重排、语义同步与重绘。
  3. **未激活尺寸槽位守卫（低风险加固）**：`L1434-1440` 当前无条件比较 `width`/`min_w`/`max_w`/`height`/`min_h`/`max_h`，建议改为仅在 `SizeMode.Fixed` / `has_* == true` 时比较对应数值，避免未启用槽位的残值引发误重排。（`resolved_tone` 为解析期派生元数据，已物化到各颜色字段，若无消费方直读可维持不比对。）

### 3. `ControlNode` 内部缓存字段私有封装核对（`packages/zui_controls/lib.zil:262-269`）
- 核查 `#14` 其余 6 个改动文件，**零外部代码**直接读写 `style_dirty`、`style_dirty_queued` 及 `resolved_style_{theme_id,theme_rev,high_contrast,rules_rev,registry_stamp,env_sig}`（`L262-269`）。
- 在 `ZIL main@ec372719` 上实测将上述字段收口为模块私有字段 `style_cache: NodeStyleCache`（不加 `pub`）：
  - 外部包手写 `ControlNode { ... }` 裸字面量编译期即被拒绝：`error[E-VISIBILITY]: field 'style_cache' on 'pkg_ctrl.ControlNode' is private`；
  - 外部包直接读写 `node.style_cache.*` 同样触发 `error[E-VISIBILITY]`；
  - `ControlNode.new_basic(...)` 与 `ControlTree` 按下标更新 API 在 O0/O2 下零回归，完全零破坏现有下游调用，无需任何新语言特性。
- *(W2 附注：第二十一轮验收提到的 `encoding_from_vk_format` 对未知值返回无值，直接使用现有 ZIL `Option<ColorEncoding>` 即可，无上游语言缺口。)*

---

## 二、W4 · Issue `#341` 跟踪与三态区分

- **ZIL `main`**：[`ec372719`](https://github.com/zil-lang/zil/commit/ec3727197c4422e3c93e40998a63caefb2ac2cd0)（主线全量 CI 绿灯；开放 PR 0 项，开放 Issue 仅 [#341](https://github.com/zil-lang/zil/issues/341)）。
- **Issue `#341`**：继续保持 **OPEN**，`std.io.Error` 迁移说明、Windows 双重按句柄处置失败边界与 `commit()` 非断电持久性边界维持不变。

| 状态维度 | 当前实际状态 |
|---|---|
| **ZIL 源码已合入 `main`** | ✅ [`ec372719`](https://github.com/zil-lang/zil/commit/ec3727197c4422e3c93e40998a63caefb2ac2cd0)（已合入 `#342`/`#345`/`#346`/`#347`/`#348`；开放 PR 0 项，开放 Issue 仅 `#341`） |
| **预构建工具链发布** | ⏳ [`v0.10.0`](https://github.com/zil-lang/zil/releases/tag/v0.10.0) 仍指向 `fd29a73`（待 ZUI 合入 `#12` 后如需要新双平台预构建归档，GM ② 可随时配合切版） |
| **ZUI 工程升级** | ⏳ 本窗口未触碰上游 `zil-lang/zui`（`#12` 候选已切至 `ec372719`，主线 CI 当前仍固定 `13c78349`） |

```sh
# 1. 复验 main@ec372719 文件暂存与 GPU/Vulkan C-ABI 永久回归套件
git checkout ec3727197c4422e3c93e40998a63caefb2ac2cd0
python3 tools/gen_stdlib_reference.py --check
python3 tools/check-repository-layout.py --full --delivery
cargo test --locked -p zil-driver --test stdlib_fs_and_path_native --test win64_stdlib_and_apps_native --test gpu_c_abi_layout_and_dispatch_native

# 2. 模块身份五例复验（保留 [单文件复现](module_identity.py)）
ZIL=/path/to/zil python3 zui-review/handoff/module_identity.py
```
