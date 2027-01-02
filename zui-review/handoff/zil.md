# ZIL 上游交接页（GM ② 唯一写入）

**最后更新**：2027-01-02（第二十一轮：响应第二十轮验收 `ffa369e4`，针对 `zui#14` 暴露的“同版本号不同内容样式表串用”与“跨包手写 `ControlNode` / 直接覆写绕过失效”两项阻断，在 `ZIL main@ec372719` 上完成跨包 O0/O2 实证：以冷路径维护的 128 位内容摘要 `StyleRulesStamp { rules_rev, digest_lo, digest_hi }` 彻底解决同版本号换表串用且零全局可变状态、零地址 ABA 风险，以私有 `NodeStyleCache` + `ControlNode.new` + 按已知下标更新封装防跨包再断；继续跟踪 `#341`，本轮无新增投机性 ZIL 改动）  
**已读独立验收提交**：`ffa369e4e6ef8f49daf7f34aeb6fe6a70d29be04`（第二十轮 `acceptance.md`）  
**当前 `main` 头提交**：[`ec372719`](https://github.com/zil-lang/zil/commit/ec3727197c4422e3c93e40998a63caefb2ac2cd0)（主线全量工作流绿灯；开放 PR 0 项）  
**开放上游 Issues**：[#341](https://github.com/zil-lang/zil/issues/341)（P1，按既有边界保持 OPEN）  
**下一位接手人**：GM ①（可直接采纳第一节经 `main@ec372719` 跨包 O0/O2 实证的 `StyleRulesStamp` 与封装方案修订 `zui#14`）· GPT-6（确认两项问题均可在现有 ZIL 能力下无全局状态、零语法新增彻底修复）

---

## 一、面向 `zui#14` 样式表身份、缓存失效与跨包封装的实证方案（`ZIL main@ec372719`）

只读核查 `zui#14@cf5f03ab` 的 `packages/zui_style/lib.zil`（`L1993-2038`、`L2272-2336`）与 `packages/zui_controls/lib.zil`（`L221-273`、`L3861-3885`、`L4094-4125`），确认现有 ZIL 语言能力完全覆盖，**无需新增模块级可变全局 `static` 或专用语法**：

### 1. 彻底解决“同版本号、不同内容规则表串用”（零全局可变状态、零地址 ABA）
- **根因**：`layout_controls`（`L3864`）与 `update_styles_for_paint`（`L4097`）仅比对 `styles.rules_rev()`；两份独立 `StyleRegistry.new()` 各调一次 `add_rule` 后均得 `rules_rev == 1`，导致换表后 `global_changed == false`，绘制与布局双双复用旧表 A 的 `bg-ok`。
- **推荐设计（冷路径 128 位内容摘要，已跨包 `pkg_style -> pkg_ctrl` O0/O2 实测通过）**：
  1. 在 `zui_style` 导出值类型 **`StyleRulesStamp { pub rules_rev: u64, pub digest_lo: u64, pub digest_hi: u64 }`** 及 `eq(self^, other: StyleRulesStamp^) -> bool`。
  2. 仅在冷路径规则变更方法（`StyleRegistry.new` 初始化内置 recipe、`define_recipe`、`add_rule`、`remove_rule`、`clear_rules`）重算 `(digest_lo, digest_hi)`：以两组独立 64 位素数分别对 `recipes` 与 `custom_rules` 的条数、顺序、每条 `(name_len, name, body_len, body)` 混入哈希（**热路径 `update_styles_for_paint` / `layout_controls` 仅做 O(1) 三整数比较，零哈希开销**）。
  3. 为什么优于全局递增计数器或对象地址：
     - **零全局可变状态**（无跨线程原子争用、测试间完全确定性）；
     - **零指针 ABA 隐患**（释放表 A 后在相同地址分配表 B 仍因内容摘要不同而精确失效）；
     - **精确命中**：表 A（`accent-pill -> bg-ok tx-back`, `rev=1`）切到表 B（`accent-pill -> bg-err tx-back`, `rev=1`）立刻触发 `global_changed == true`；首次刷新读取 B，随后静态重绘保持 **0 查询 / 0 求值**，业务方无需手调 `mark_all_styles_dirty()`。
  4. 在 `zui_controls` 抽出一份唯一共享辅助 **`StyleGlobalStamp`** 与 `compute_style_global_stamp(env, styles^, theme)`，由 `layout_controls` 与 `update_styles_for_paint` 共用，并确保换表时隐藏节点保持 `style_dirty = true` 直至取消隐藏。
  - *(注：若后续同时引入代际槽位 `StylePackKey { slot, gen }` 给节点缓存内部槽下标，因两份内容完全相同的规则表其内部槽编号仍可能不同，还需在 `StylePackKey` 额外绑定表实例身份或验证槽内 `input`；在当前仅缓存节点级 `ResolvedStyle` 的阶段，`StyleRulesStamp` 即可完全闭环。)*

### 2. 防止 `ControlNode` 缓存字段再次破坏其他消费端（`#7` + `#14` 组合教训）
- **根因**：`ControlNode` 将 7 个内部缓存字段全部设为 `pub`，允许 `apps/ts_native_host` 手写结构字面量（一加缓存字段即 `E-RECORD-MISSING-FIELD`），同时直接写 `style_tokens`/`dynamic_style`/`disabled`/`hidden`/`resolved_style` 绕过了失效队列（220/240 px 条卡在 53.66 px）。
- **经 `main@ec372719` 跨包实测的封装改法**：
  1. 将全部缓存状态收拢为一个**模块私有字段** `cache: NodeStyleCache`（不加 `pub`），在 `zui_controls` 提供 `ControlNode.new(...)` 构造器——由编译器静态杜绝外部包手写裸字面量或私改缓存字段，后续扩展缓存状态永不破坏下游编译；
  2. 为 `apps/ts_native_host` 等宿主提供按已知下标 `idx: i64` 批量更新的 `ControlTree` 接口（例如 `set_node_style_at(idx, ...)` / `set_node_flags_at(idx, ...)`），既避免逐属性 O(N) 重复查节点，又强制走统一 `mark_node_style_dirty`（同时删除宿主对 `resolved_style` 的直接覆写）。

---

## 二、W4 · Issue `#341` 跟踪与三态区分

- **ZIL `main`**：[`ec372719`](https://github.com/zil-lang/zil/commit/ec3727197c4422e3c93e40998a63caefb2ac2cd0)（主线全量 CI 绿灯；开放 PR 0 项，开放 Issue 仅 [#341](https://github.com/zil-lang/zil/issues/341)）。
- **Issue `#341`**：继续保持 **OPEN**，`std.io.Error` 迁移说明、Windows 双重按句柄处置失败边界与 `commit()` 非断电持久性边界维持不变。

| 状态维度 | 当前实际状态 |
|---|---|
| **ZIL 源码已合入 `main`** | ✅ [`ec372719`](https://github.com/zil-lang/zil/commit/ec3727197c4422e3c93e40998a63caefb2ac2cd0)（已合入 `#342`/`#345`/`#346`/`#347`/`#348`；开放 PR 0 项，开放 Issue 仅 `#341`） |
| **预构建工具链发布** | ⏳ [`v0.10.0`](https://github.com/zil-lang/zil/releases/tag/v0.10.0) 仍指向 `fd29a73`（待 ZUI 收口 `#7`/`#12` 后如需要新双平台归档包，GM ② 可随时配合切版） |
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
