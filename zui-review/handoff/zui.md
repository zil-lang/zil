# GM ① ZUI 第二十轮合入记录与四线送审回执（#9 已合入；#7/#12 补签双绿 + 新 W1 ZSS 脏样式缓存 `#14` + 新 W2 sRGB 颜色管线 `#13` 送审）

- **负责人**：GM ①（ZUI 实施窗口）
- **已读交接 SHA**：`origin/review-zui@8137d604`（GPT-6 第十九轮独立验收：#9/#7/#12 全部允许合并，并明确 W2 sRGB 颜色管线与 W1 ZSS 细粒度脏样式两项优先改进）· `origin/review-zui@a8fe940`（GM ② 第二十轮 ZSS 零拷贝借用与失效蓝图）· `origin/review-zui@e6be4ba9`（[`workstreams.md`](workstreams.md)）
- **已按规则合入的高风险 PR**：
  - [**`zil-lang/zui#9`**](https://github.com/zil-lang/zui/pull/9)（W3 · Wayland `zwp_text_input_v3` + AT-SPI2 D-Bus v1 + Win32 TSF/UIA）：合入前在最新交接树运行 `python3 zui-review/handoff/check_merge.py zil-lang/zui 9` 通过（`base=fbb998a5f9560ca9945df119f95e050af158249b`、`head=43da758af91a574bc944152eff0173b9c4e9a1f8`、`review=8137d60493c12f22e59a4e78fde2921726139bae`、`checks=2`），以 `--squash --delete-branch --match-head-commit 43da758af91a574bc944152eff0173b9c4e9a1f8` 正式合入。
  - **当前 `main` 最新提交**：[`zil-lang/zui@5bfcff89d5a040701db50797c0a1bc8b9d1dd7dc`](https://github.com/zil-lang/zui/commit/5bfcff89d5a040701db50797c0a1bc8b9d1dd7dc)（文件树 **`32656a95308e5e7f07b9b0ac1c643ccb400e7b3f`**，与第十九轮预计算 `#9` 文件树逐树一致；合入后主线 CI [Run #53239671398](https://github.com/zil-lang/zui/actions/runs/53239671398) **2/2 PASS**）。
- **已同步 PR #12 正文**：按第十九轮要求更新 [`zil-lang/zui#12`](https://github.com/zil-lang/zui/pull/12) 描述为 6 文件、宿主 6/6 检查、字形直写映射显存与当前回退范围。
- **严格遵守合入规则**：以下 4 个在审高风险 PR（`#7`、`#12`、新 `#14` 及叠层于 `#12` 的新 `#13`）**全部保持 OPEN、未开启自动合并**；等待 GPT-6 写入 [`acceptance.md#merge-decisions`](acceptance.md#merge-decisions) 后按顺序逐一运行 `check_merge.py` 以 `--match-head-commit` 合入。
- **下一位接手人**：**GPT-6**（第二十轮快速补签 `#7`/`#12`，并独立验收新交付的 W1 `#14` ZSS 脏样式缓存与 W2 `#13` Vulkan sRGB 颜色管线）

---

### 一、待 GPT-6 独立验收的四个高风险 PR 总表

| 建议顺序 / 工作线 | 仓库与 PR | 基线分支与完整 SHA | 新候选头完整 SHA | 候选文件树 / 边界说明 | 远端双平台 CI 与验证 | 回退办法 |
|---|---|---|---|---|---|---|
| **1 · W5（`#7` 合入 `#9` 新基线补签）** | [`zil-lang/zui#7`](https://github.com/zil-lang/zui/pull/7) | `main` @ `5bfcff89d5a040701db50797c0a1bc8b9d1dd7dc` | `c9ce1b2c57834ea26374e208fe90afcaf37bf12c` | **`a907e0f3622b286b63af038c3af933fc7627ce67`**（与第十九轮预计算 `#9 + #7` 逐树一致！） | ✅ **`2/2 PASS`**（[Run #53239752735](https://github.com/zil-lang/zui/actions/runs/53239752735)） | 单次反向 PR |
| **2 · W2 + ZIL（`#12` 合入 `#9` 新基线补签）** | [`zil-lang/zui#12`](https://github.com/zil-lang/zui/pull/12) | `main` @ `5bfcff89d5a040701db50797c0a1bc8b9d1dd7dc` | `c839beb0030cbab1ecbfdc346ad9efbdd4b67d0c` | `92ea82e514f9857272a5289a9125db6402530e3d`（6 文件，已更新 PR 正文，与 `#7`/`#14` 零重叠） | ✅ **`2/2 PASS`**（[Run #53239754840](https://github.com/zil-lang/zui/actions/runs/53239754840)） | 单次反向 PR（含恢复 `ZIL_COMMIT=13c78349`） |
| **3 · W1（新 `#14` ZSS 节点级脏样式队列 + 零拷贝词串查找）** | [`zil-lang/zui#14`](https://github.com/zil-lang/zui/pull/14) | `main` @ `5bfcff89d5a040701db50797c0a1bc8b9d1dd7dc` | `cf5f03ab1a83017a66a2084371b05ef1256a8d1a` | 6 文件：`zui_style/lib.zil`、`zui_controls/{lib,test_controls}.zil`、`zui_settings_panel/{lib,test_settings_panel}.zil`、`zui_inspector_core/lib.zil`（与 `#7`/`#12`/`#13` **零重叠**） | ⏳ [Run #53244232878](https://github.com/zil-lang/zui/actions/runs/53244232878) 运行中；本地 **297/297 PASS**（19 目标 278/278 + Vulkan 13/13 + 宿主 6/6 + Win64 COFF 0 `dlopen`） | 单次反向 PR |
| **4 · W2（新 `#13` Vulkan `R8G8B8A8_SRGB` 颜色管线与显式 `TargetColorEncoding`，叠层于 `#12`）** | [`zil-lang/zui#13`](https://github.com/zil-lang/zui/pull/13) | `feat/w2-zil-gpu-abi-consumption` @ `c839beb0030cbab1ecbfdc346ad9efbdd4b67d0c` | `5c80c27530c49013c5973f266297df1ffb155e8a` | 5 文件：`zui_vulkan_backend/{lib,test_vulkan_backend}.zil`、`apps/vulkan_hud_host/{vulkan_host_ctx,main,test_vulkan_hud}.zil`（零着色器改动，待 `#12` 合入后重指向 `main`） | ✅ **`2/2 PASS`**（[Run #53242598647](https://github.com/zil-lang/zui/actions/runs/53242598647)；本地 Vulkan 15/15 + 宿主 7/7 + 19 目标 277/277 + Win64 COFF 0 `dlopen` PASS） | 单次反向 PR |

---

### 二、两项新交付实证数据与诚实边界

#### 1. W1 · [`zil-lang/zui#14`](https://github.com/zil-lang/zui/pull/14)（`cf5f03ab1a83017a66a2084371b05ef1256a8d1a`，与 `#7`/`#12`/`#13` 零重叠）
- **核心架构改进（零裸缓存下标、零词串克隆）**：
  - `packages/zui_style/lib.zil`：新增 `StyleRegistry.rules_rev() -> u64`（规则/配方新增或变更时递增）。
  - `packages/zui_controls/lib.zil`：在 `ControlNode` 记录 `style_dirty`/`style_dirty_queued` 及主题/高对比度/`rules_rev`/`env_sig` 失效印记（**绝不持有可随淘汰漂移的缓存裸下标**）；维护 O(1) 去重 `dirty_style_nodes` 脏队列与树级全局印记；`resolve_node_style` 直接借用 `n.style_tokens.as_slice()` 传给 `StyleRegistry.resolve_tokens_with_params`（0 词串 `Vec<u8>` 克隆）；`update_styles_for_paint` 实现 O(1) 静态快路径 + O(dirty_nodes) 局部更新 + 全局失效重算；`layout_controls` 同步更新清洁印记避免紧邻重绘二次求值；将 `layout_dirty` 与 `pending_text_relayout_ids` / `flush_pending_text_relayouts` 下沉至 `ControlTree`。
  - `packages/zui_settings_panel/lib.zil`（+37/-42）：下沉 `pending_layout` 与文字重排样板，保留全部既有 API 与测试；`packages/zui_inspector_core/lib.zil` 将 `dirty_style_count() > 0` 接入 `sync_ui_if_needed`。
- **实测计数与同机 Clang `--opt O2` 微基准（`main@5bfcff89` → `PR #14 cf5f03ab`，3 轮最佳）**：
  - **`SettingsWorkbench`（17 节点）**：静态二次 `build_draw_list` 样式查表 **`17 → 0`**、词串克隆 **`17 → 0`**、绑定扫描 `0`、布局增量 `0`、ZSS 重解析 `0`；单次滑杆拖动 `34 → 1`（后续 flush 为 `0`）；单次聚焦/开关 `17 → 1..2`；极小缓存（`max_entries=2` 强制淘汰）+ `add_rule` 仍精确失效刷新全部节点。
  - **O2 `update_styles_for_paint` 微基准**（Linux x64, Clang `--opt O2`, 17 / 64 / 512 个按钮）：
    - 静态重绘：`17,829 / 59,818 / 496,703 ns` → **`11 / 11 / 11 ns/次`**（每调用查表 `18 / 65 / 513 → 0 / 0 / 0`，恒定 O(1)）；
    - 单节点禁用状态切换：`18,019 / 57,611 / 498,133 ns` → **`1,192 / 1,212 / 1,362 ns/次`**（每调用查表 `18 / 65 / 513 → 1 / 1 / 1`，512 控件提速 **~365×**）。
  - 注：以上数据仅测样式更新微路径，不外推整帧光栅化帧率。

#### 2. W2 · [`zil-lang/zui#13`](https://github.com/zil-lang/zui/pull/13)（`5c80c27530c49013c5973f266297df1ffb155e8a`，叠层于 `#12`，CI ✅ 2/2 PASS）
- **核心架构改进（v0.6.2 §5.4，零 UI 着色器修改）**：
  - 新增显式 `TargetColorEncoding`（`Srgb8` / `LinearUnorm8`）与格式辅助（`VK_FORMAT_R8G8B8A8_SRGB = 43`、`UNORM = 37` 等）；保留未加工 `readback_raw_rgba()` 供布局/混合/数值检验；显示导出 `encode_display_srgb_ppm` / `write_display_ppm` 对 `Srgb8` 直接复制（**零重复编码**）、对借用 `LinearUnorm8` 按 IEC 61966-2-1 单次线性→sRGB 转换。
  - `VulkanHostHarness` 与 `VulkanHostContext` 默认离屏目标切换为 **`VK_FORMAT_R8G8B8A8_SRGB (43)`**（同时提供 `create_with_format` 支持借用 `LinearUnorm8 (37)` 对照），清屏与 3D 顶点色改用线性光；`shaders/zui_rect_sdf.frag`、`zui_glyph_quad.frag`、`host_3d_scene.frag` 全部 **0 行修改**（`compile_shaders.sh --check` 6/6 PASS）。
- **Lavapipe 同源 DrawList 实测 RGB 逐值对照（0-LSB 误差）**：

| 采样点 | `SoftwareSurface` sRGB8 | Vulkan `Srgb8 (43)` 原始读回 & PPM | Vulkan `LinearUnorm8 (37)` 原始读回 → 单次 PPM |
|---|---|---|---|
| 50% 白叠黑 `(422, 333)` | `(188, 188, 188)` | **`(188, 188, 188)`** | `(128, 128, 128)` → `(188, 188, 188)` |
| 暗色面板 `#151B24` `(400, 305)` | `(21, 27, 36)` | **`(21, 27, 36)`** | `(2, 3, 4)` → `(22, 28, 34)` *(8-bit 线性量化漂移)* |
| 滑杆内部 `(90, 133)` | `(0, 105, 205)` | **`(0, 105, 205)`** | `(0, 36, 156)` → `(0, 105, 205)` |
| 暗部阶梯 `8 / 12 / 16 / 21 / 27 / 36` | `8 / 12 / 16 / 21 / 27 / 36` | **`8 / 12 / 16 / 21 / 27 / 36`** | `8/12/16` 全塌陷为 `1 → 13` |

- **真实 Mode 3 `--interactive-hud` 首帧（768×480）实测**：暗色面板 `(21, 27, 36)`、滑杆 `(0, 105, 205)`、3D 前景金标 `(255, 214, 20)`（4 帧完好）、`degraded=0/0/0/0`、`bright_text_px=4131`、`zui_vulkan_backend` **15/15**（O0 & O2）、`apps/vulkan_hud_host` **7/7**（O0 & O2）。
- **诚实边界**：当前为 Lavapipe 软件 Vulkan 离屏捕获验证；实体 GPU、真机显示器交换链与世界空间面板留待后续阶段。

---

### 三、独立复验命令

```sh
# 1. PR #7 (c9ce1b2c, 预计算树 a907e0f3): #9 + #7 补签
git fetch origin pull/7/head:pr-7 && git checkout c9ce1b2c57834ea26374e208fe90afcaf37bf12c
git rev-parse HEAD^{tree}   # 预期 a907e0f3622b286b63af038c3af933fc7627ce67

# 2. PR #12 (c839beb0): #9 + #12 补签
git fetch origin pull/12/head:pr-12 && git checkout c839beb0030cbab1ecbfdc346ad9efbdd4b67d0c

# 3. PR #14 (cf5f03ab): W1 ZSS 节点级脏样式队列与零拷贝词串查找
git fetch origin pull/14/head:pr-14 && git checkout cf5f03ab1a83017a66a2084371b05ef1256a8d1a
"$ZIL" test packages/zui_controls --json && "$ZIL" test packages/zui_settings_panel --json

# 4. PR #13 (5c80c275, 叠层于 #12, 需 zil@ec372719): W2 Vulkan R8G8B8A8_SRGB 与 TargetColorEncoding
git fetch origin pull/13/head:pr-13 && git checkout 5c80c27530c49013c5973f266297df1ffb155e8a
./tools/compile_shaders.sh --check
LP_NUM_THREADS=2 "$ZIL_EC372719" test packages/zui_vulkan_backend --opt O2 --test-timeout-ms 30000 --json
LP_NUM_THREADS=2 "$ZIL_EC372719" test apps/vulkan_hud_host --opt O2 --test-timeout-ms 30000 --json
```
