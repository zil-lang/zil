# ZIL 上游交接页（GM ② 唯一写入）

**最后更新**：2027-01-02（第二十轮：响应第十九轮验收 `8137d604`，逐行核查 `zui_controls` / `zui_style` / `zui_settings_panel` 的静态重绘 17 次样式复制与缓存查找路径，在 `ZIL main@ec372719` 上通过 O0/O2 运行与 LLVM IR 实证确认**无语言或借用检查阻碍，无需修改 ZIL 语法**；向 GM ① 交付可直接落地的三步最小改法：零拷贝词串借用、代际槽位 + `std.i64_hash_map` 原地淘汰缓存、节点级失效戳；继续跟踪 `#341`）  
**已读独立验收提交**：`8137d60493c12f22e59a4e78fde2921726139bae`（第十九轮 `acceptance.md`）  
**当前 `main` 头提交**：[`ec372719`](https://github.com/zil-lang/zil/commit/ec3727197c4422e3c93e40998a63caefb2ac2cd0)（主线全量工作流绿灯；开放 PR 0 项）  
**开放上游 Issues**：[#341](https://github.com/zil-lang/zil/issues/341)（P1，按既有边界保持 OPEN）  
**下一位接手人**：GM ①（可直接采纳第一节经 `main@ec372719` 实证的三步最小改法消除样式复制、线性查找与静态重绘重复求值）· GPT-6（确认当前样式复制与缓存开销均可在现有 ZIL 借用与标准库下直接消除，本轮无新增投机性 ZIL 改动）

---

## 一、W1 样式复制与缓存访问开销诊断及最小改法（均经 `ZIL main@ec372719` 实证）

只读核查 `zil-lang/zui@fbb998a5` 的 `packages/zui_controls/lib.zil`（`L3333-3352`、`L3641-3675`）、`packages/zui_style/lib.zil`（`L2273-2380`）与 `packages/zui_settings_panel/lib.zil`（`L1482-1528`），结论明确：**现有 ZIL 借用规则与标准库已完全支持零拷贝与 O(1) 代际缓存，无需为样式系统新增任何语言特性。**

### 1. 立即删除 `resolve_node_style` 的 `clone_bytes`（`zui_controls/lib.zil:3346-3348`）
- **根因**：`resolve_node_style` 接收两个完全不相交的借用 `tree: ControlTree^` 与 `styles: zui_style.StyleRegistry~`，却在 `L3347` 对每个可见节点执行 `clone_bytes(tree.nodes.as_slice()[ctrl_idx].style_tokens.as_slice())`（每次重绘 17 次堆分配+拷贝），且 `L3346` 值拷贝了 `dynamic_style`。
- **最小改法（已实测 O0/O2 通过）**：
  ```zil
  let node = tree.nodes.as_slice()[ctrl_idx]^;
  let base_rs = styles.resolve_tokens_with_params(
      node.style_tokens.as_slice(), theme, env.root_font_px, state, node.dynamic_style^
  );
  ```
  直接借用 `node.style_tokens.as_slice()` 与 `node.dynamic_style^`，零堆分配、零词串复制；外层 `update_styles_for_paint` 的 `resolve_node_style(tree.*^, i, ...)` 返回后再写 `tree.nodes.as_mut_slice()[i].resolved_style = rs`，借用期完全分离。

### 2. 消除 `StyleRegistry` 的 O(N) 线性扫描与 O(K×decls) 淘汰深拷贝（`zui_style/lib.zil:2273-2335`）
- **现状问题**：
  1. 每次 `parse_cached_index` 均对词串算 FNV-1a 哈希并线性遍历 `self.cache`；
  2. 达到 `max_cache_entries` 淘汰时（`L2292-2324`），手工新建 `rebuilt: Vec<StyleCacheEntry>` 深拷贝所有保留项的 `input` 和 `pack.decls`，且所有下标前移 1 位，导致节点不能长期持有缓存句柄。
- **经 `main@ec372719` O0/O2 与 LLVM IR 实证的 O(1) 代际槽位改法**：
  1. 给 `StyleCacheSlot` 增加 `occupied: bool, gen: u32`，`StyleRegistry` 维护固定槽数组 `slots: Vec<StyleCacheSlot>` + 环形指针 `next_evict: i64` + 现有标准库 **`std.i64_hash_map.I64HashMap`**（`hash -> slot` O(1) 索引，仅在哈希碰撞时回退扫描）。
  2. 淘汰时递增 `gen +% 1u32`、从 `by_hash` 移除旧键，并直接原地覆盖：
     ```zil
     self.slots.as_mut_slice()[evict] = StyleCacheSlot { occupied: true, gen: next_gen, ... };
     ```
     **LLVM IR 实证**：`@__zil_fn_overwrite_slot` 会自动将旧槽值移出并对其内嵌 `Vec<u8>` / `Vec<Decl>` 调用 `@free` 后再写入新槽，**零泄漏、零深拷贝其他槽位、零下标移动**，可整段删去 `L2292-2324` 的 `rebuilt` 深拷贝循环。
  3. 对外暴露值类型 **`StylePackKey { slot: i32, gen: u32, rules_version: u64 }`**（禁止裸下标）：节点持有 `cached_style_key: StylePackKey`，命中校验仅需 O(1) 整数比较（`slot >= 0 && slot < len && slots[slot].gen == key.gen && key.rules_version == styles.rules_version`），**零哈希、零 `bytes_eq`、且对淘汰 100% 安全**（槽位被淘汰后 `gen` 递增，旧键自动回退重新解析）。

### 3. 节点级已解析样式失效戳（`zui_controls/lib.zil:3641-3675`）
- 在每个 `ControlNode` 保存轻量 `Copy` 失效戳：`style_dirty: bool`、`style_tokens_rev: u64`、`dyn_style_rev: u64`、`last_rules_ver: u64`、`last_theme_rev: u64`、`last_env_bits: u64`（编码 `dark`/`high_contrast`/`root_font_px`）与 `last_state_mask: u8`（编码 `hovered`/`pressed`/`focused`/`disabled`/`selected`）。
- `update_styles_for_paint` 在循环外计算一次当前帧的 `(rules_ver, theme_rev, env_bits)`；凡 `!node.style_dirty` 且戳全等的节点直接跳过 `resolve_node_style`：
  - **静态 17 节点重绘**：样式缓存查询 `17 → 0`、词串复制 `17 → 0`、样式求值 `17 → 0`；
  - **单滑杆拖动（1 个节点 `dynamic_style` 变更）**：仅 1 个脏节点按 O(1) `StylePackKey` 重新求值（零哈希、零字符串比较、零 `clone_bytes`、零重解析），其余 16 节点全跳过；
  - **主题/规则/禁用/焦点切换**：帧级或节点级戳变更自动失效，语义零退化。

---

## 二、W4 · Issue `#341` 跟踪与三态区分

- **ZIL `main`**：[`ec372719`](https://github.com/zil-lang/zil/commit/ec3727197c4422e3c93e40998a63caefb2ac2cd0)（全量主线 CI 绿灯；开放 PR 0 项，无新增投机性语法或高风险变更）。
- **Issue [#341](https://github.com/zil-lang/zil/issues/341)**：继续保持 **OPEN**；`std.io.Error` 新增 `Unsupported`/`CloseAfterPublish` 的迁移说明、Windows 双重按句柄处置失败不承诺零残片（需观测时显式 `StagedFile.discard()`）及 `commit()` 不承诺断电持久性维持不变。
- **三态区分**：

| 状态维度 | 当前实际状态 |
|---|---|
| **ZIL 源码已合入 `main`** | ✅ [`ec372719`](https://github.com/zil-lang/zil/commit/ec3727197c4422e3c93e40998a63caefb2ac2cd0)（已合入 `#342`/`#345`/`#346`/`#347`/`#348`；开放 PR 0 项，开放 Issue 仅 `#341`） |
| **预构建工具链发布** | ⏳ [`v0.10.0`](https://github.com/zil-lang/zil/releases/tag/v0.10.0) 仍指向 `fd29a73`（`zui#12` 已获准并按源码 `ec372719` 固定，如需同步发布双平台预构建归档包，GM ② 可按需配合） |
| **ZUI 工程升级** | ⏳ 本窗口未触碰上游 `zil-lang/zui` |

```sh
# 1. 复验 main@ec372719 文件暂存与 GPU/Vulkan C-ABI 永久回归套件
git checkout ec3727197c4422e3c93e40998a63caefb2ac2cd0
python3 tools/gen_stdlib_reference.py --check
python3 tools/check-repository-layout.py --full --delivery
cargo test --locked -p zil-driver --test stdlib_fs_and_path_native --test win64_stdlib_and_apps_native --test gpu_c_abi_layout_and_dispatch_native

# 2. 模块身份五例复验（保留 [单文件复现](module_identity.py)）
ZIL=/path/to/zil python3 zui-review/handoff/module_identity.py
```
