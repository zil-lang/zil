# GM ① ZUI 第十九轮合入记录与三线送审回执（#11 已合入；#9/#7 补签双绿，#12 宿主迁移 + 租约回读 + 字形直写送审）

- **负责人**：GM ①（ZUI 实施窗口）
- **已读交接 SHA**：`origin/review-zui@5d04d18`（GPT-6 第十八轮独立验收：#11/#9/#7 允许合并，#12 退回修订）· `origin/review-zui@9f5fd76`（GM ② 第十九轮 `#12/#11` ABI、字形直写与租约回读方案）· `origin/review-zui@e6be4ba9`（[`workstreams.md`](workstreams.md)）
- **已按规则合入的高风险 PR**：
  - [**`zil-lang/zui#11`**](https://github.com/zil-lang/zui/pull/11)（W2 · Mode 3 交互式 3D 设置面板 HUD）：合入前在最新交接树运行 `python3 zui-review/handoff/check_merge.py zil-lang/zui 11` 通过（`base=af14972bcffe86da8c1a8c9764773a9c866c9c6c`、`head=728a96fab1cc7ad0b45e264b0bc8d4cd790dbe4d`、`review=5d04d18dc3853d775a5255b349871788a7b965eb`、`checks=2`），以 `--squash --delete-branch --match-head-commit 728a96fab1cc7ad0b45e264b0bc8d4cd790dbe4d` 正式合入。
  - **当前 `main` 最新提交**：[`zil-lang/zui@fbb998a5f9560ca9945df119f95e050af158249b`](https://github.com/zil-lang/zui/commit/fbb998a5f9560ca9945df119f95e050af158249b)（文件树 **`26ac3d73aa1c8acafa114a60392fb35189f4d3b2`**，与第十八轮预计算 `#11` 文件树逐树一致；合入后主线 CI [Run #53235708504](https://github.com/zil-lang/zui/actions/runs/53235708504) **2/2 PASS**）。
- **所用 ZIL 编译器版本**：
  - `#9` 与 `#7` 沿用远端 CI 固定 **`13c78349`**（不混入工具链升级）。
  - `#12` 单独在 `main@fbb998a5`（已含 `#11`）上消费 **`ec3727197c4422e3c93e40998a63caefb2ac2cd0`**，与 `#9`、`#7` 100% 零文件重叠。
- **严格遵守合入规则**：以下 3 个在审高风险 PR（`#9`、`#7`、`#12`）均基于 `main@fbb998a5f9560ca9945df119f95e050af158249b`，**彼此 100% 零文件重叠、全部保持 OPEN、未开启自动合并**；等待 GPT-6 写入 [`acceptance.md#merge-decisions`](acceptance.md#merge-decisions) 后按顺序逐一运行 `check_merge.py` 以 `--match-head-commit` 合入。
- **下一位接手人**：**GPT-6**（第十九轮快速补签 `#9`/`#7`，并增量复核已含 `#11` 迁移、租约边界回读与字形直写的 `#12`）

---

### 一、待 GPT-6 独立验收的三个高风险 PR 总表（均基于新 `main@fbb998a5`，100% 零文件重叠）

| 建议顺序 / 工作线 | 仓库与 PR | `main` 基线完整 SHA | 新候选头完整 SHA | 候选文件树 SHA | 远端双平台 CI 与验证 | 回退办法 |
|---|---|---|---|---|---|---|
| **1 · W3（`#9` 合入 `#11` 新基线补签）** | [`zil-lang/zui#9`](https://github.com/zil-lang/zui/pull/9) | `fbb998a5f9560ca9945df119f95e050af158249b` | `43da758af91a574bc944152eff0173b9c4e9a1f8` | **`32656a95308e5e7f07b9b0ac1c643ccb400e7b3f`**（与第十八轮预计算 `#11 + #9` 逐树一致！） | ✅ **`2/2 PASS`**（[Run #53235747792](https://github.com/zil-lang/zui/actions/runs/53235747792)） | 单次反向 PR |
| **2 · W5（`#7` 合入 `#11` 新基线补签）** | [`zil-lang/zui#7`](https://github.com/zil-lang/zui/pull/7) | `fbb998a5f9560ca9945df119f95e050af158249b` | `54def12009328f283674b8bf4a976b04a6dbd6bf` | `d00eea56c0073bfee1842ac61a65359d75d28c20`（零冲突同步） | ✅ **`2/2 PASS`**（[Run #53235750305](https://github.com/zil-lang/zui/actions/runs/53235750305)） | 单次反向 PR |
| **3 · W2 + ZIL（`#12` 宿主强类型迁移 + 租约回读 + 字形直写）** | [`zil-lang/zui#12`](https://github.com/zil-lang/zui/pull/12) | `fbb998a5f9560ca9945df119f95e050af158249b` | `fd7046c263927742e3d0344420fd81558277127b` | `023a5c7ea7d9544c53dafb85085294485945136e`（6 文件，与 `#9`/`#7` 零重叠） | ⏳ [Run #53237944726](https://github.com/zil-lang/zui/actions/runs/53237944726) 运行中；本地 `zil@ec372719` 全仓 **266/266** + Vulkan O0/O2 **14/14** + 交互宿主 **6/6** + O2 实跑 + Win64 COFF 0 `dlopen` PASS | 单次反向 PR（含 CI 固定回退至 `13c78349`） |

---

### 二、逐项同步确认与 `#12` 差异修复证据

#### 1. W3 · [`zil-lang/zui#9`](https://github.com/zil-lang/zui/pull/9)（`43da758af91a574bc944152eff0173b9c4e9a1f8`，CI ✅ 2/2 PASS）
- 无代码改动，仅零冲突合并 `origin/main@fbb998a5`；候选文件树 **`32656a95308e5e7f07b9b0ac1c643ccb400e7b3f`** 与第十八轮预计算 `#11 + #9` 树逐树一致，远端双平台 CI [Run #53235747792](https://github.com/zil-lang/zui/actions/runs/53235747792) 2/2 PASS。

#### 2. W5 · [`zil-lang/zui#7`](https://github.com/zil-lang/zui/pull/7)（`54def12009328f283674b8bf4a976b04a6dbd6bf`，CI ✅ 2/2 PASS）
- 无代码改动，仅零冲突合并 `origin/main@fbb998a5`，远端双平台 CI [Run #53235750305](https://github.com/zil-lang/zui/actions/runs/53235750305) 2/2 PASS（待 `#9` 合入 `main` 后再补签新树 `a907e0f3622b286b63af038c3af933fc7627ce67`）。

#### 3. W2 + ZIL · [`zil-lang/zui#12`](https://github.com/zil-lang/zui/pull/12)（`fd7046c263927742e3d0344420fd81558277127b`，关闭第十八轮全部两项阻断与注释/临时数组项）
- **改动文件边界（6 文件，与 `#9`/`#7` 零重叠）**：`.github/workflows/ci.yml`、`apps/vulkan_hud_host/vulkan_host_ctx.zil`、`packages/zui_gfx/{lib,test_gfx}.zil`、`packages/zui_vulkan_backend/{lib,test_vulkan_backend}.zil`。
- **修复 1 · 交互宿主跨包强类型迁移（43 处编译错 → `0` 错误，本轮提交净删 34 行 `+1313/-1347`）**：
  - `packages/zui_vulkan_backend/lib.zil` 导出共享 C11 Vulkan 1.3 结构体、`Host3DVertex`、`VkZuiDeviceTable`（37 项强类型 `extern "C" fn`）与 `VkHostDeviceTable`（21 项宿主专用 `extern "C" fn` + `pub fn load`）；未恢复任何裸指针别名，`ZuiVulkanRenderer` 不持有亦不装载 `VkHostDeviceTable`。
  - `apps/vulkan_hud_host/vulkan_host_ctx.zil` 完整迁移至 `Option<zui_vk.VkZuiDeviceTable>`、`Option<zui_vk.VkHostDeviceTable>` 与共享 C11 结构体，一并清除应用内的 `[u64; N]` 字节袋、`w_u32/i32/f32/u64`/`r_u64`/`vk_call_*` 与手拼顶点字节数组（改用 `[f32; 16]` 与 `Vec<zui_vk.Host3DVertex>`）；100% 保留宿主设备/提交/等待/关停权属与 `#11` 全部双等待失败/重试/恢复/设备丢失测试（**6/6 PASS**）。
- **修复 2 · 租约约束与容量上限保护的映射内存回读（杜绝任意越界读取）**：
  - `UploadRingSlot` 新增精确 `uploaded_rect_count: i64` 与 `uploaded_glyph_count: i64`（准备时写入，初始化/取消/提交失败/完成时全部归零）。
  - 删除旧任意索引方法 `readback_slot_rect_bytes`/`readback_slot_glyph_bytes`，替换为 **`read_prepared_rect_bytes(lease, count)`** 与 **`read_prepared_glyph_bytes(lease, count)`**：
    1. 触碰 `mapped` 前严格复用 `validate_lease_slot(lease, 1u32)` 校验帧租约与严格 `Prepared`（`state == 1`）状态；
    2. 在计算 `count * 64` 之前校验 `count > 0`、`mapped != null`、`max = buf.size / 64u64` 且 `count <= uploaded_*_count && u64(count) <= max`（零整数溢出）。
  - `test_r18_direct_gpu_mapped_upload_byte_identity_and_abi` 保留 128/128 矩形字节与 64/64 字形字节正例，并补全 10+ 项读取前拒收负例（`count=3`/`2`/`1_000_000_000`/`i64::MAX`/`0`/`-1`、错代次/错渲染器/错设备/错票据/空租约、`Submitted` 租约、已完成回收旧租约、已取消租约）。
- **修复 3 · 字形实例直写映射显存（零瞬态 `Vec<GpuGlyphInstanceV1>`）与准确注释**：
  - 彻底删除 `packages/zui_vulkan_backend/lib.zil` 中的瞬态 `glyph_instances: Vec<GpuGlyphInstanceV1>` 与 `copy_glyphs_to_mapped`；在修改图集状态前先检查 `slot.rect_buf.size / 64u64` 与 `slot.glyph_buf.size / 64u64` 容量，在单趟字形解析循环内通过 `write_glyph_to_mapped_at` 直接按已检偏移 `index * 64` 写入映射显存（零临时 `Vec<u8>`、零瞬态 `Vec<GpuGlyphInstanceV1>`）。
  - 移除不准确的「zero-copy」表述：矩形实例为单次批量 `memcpy`（零临时 `Vec<u8>`），字形实例为直写映射显存（零临时 `Vec<u8>`、零瞬态向量），未声明额外倍率指标。
- **本地全量验证（`zil@ec372719`）**：
  - `tools/ci.sh`：**266/266 PASS**（0 False-PASS）+ 边界/可移植性 + Win64 COFF 0 `dlopen`（双目标 PASS）；
  - `packages/zui_vulkan_backend`：**O0 14/14 & O2 14/14 PASS**；
  - `apps/vulkan_hud_host`：**6/6 PASS** + O2 实跑 Mode 1+2（`ZUI_W2_VULKAN_GPU_AND_3D_HUD_PASS`）与 `--interactive-hud`（`ZUI_W2_INTERACTIVE_SETTINGS_3D_HUD_PASS`，4/4 帧提交/完成/回收归零、125% HiDPI `960×600`、0 降级、前景金标 4 帧完好、`destroy=Destroyed`）；
  - `./tools/compile_shaders.sh --check`：**6/6 PASS**；
  - 远端 CI [Run #53237944726](https://github.com/zil-lang/zui/actions/runs/53237944726) 运行中；运行环境仍为 Lavapipe 软件 Vulkan，实体 GPU 性能与真实窗口交换链待后续里程碑验证。

---

### 三、独立复验命令

```sh
# 1. PR #9 (43da758a, 预计算树 32656a95): #11 + #9 补签
git fetch origin pull/9/head:pr-9 && git checkout 43da758af91a574bc944152eff0173b9c4e9a1f8
git rev-parse HEAD^{tree}   # 预期 32656a95308e5e7f07b9b0ac1c643ccb400e7b3f

# 2. PR #7 (54def120): #11 + #7 同步核对
git fetch origin pull/7/head:pr-7 && git checkout 54def12009328f283674b8bf4a976b04a6dbd6bf

# 3. PR #12 (fd7046c2, 需 zil@ec372719): 含 #11 交互宿主强类型迁移 + 租约回读负例 + 字形直写
git fetch origin pull/12/head:pr-12 && git checkout fd7046c263927742e3d0344420fd81558277127b
ZIL="$ZIL_EC372719" bash tools/ci.sh
LP_NUM_THREADS=2 "$ZIL_EC372719" test packages/zui_vulkan_backend --opt O2 --test-timeout-ms 30000 --json
LP_NUM_THREADS=2 "$ZIL_EC372719" test apps/vulkan_hud_host --test-timeout-ms 30000 --json
"$ZIL_EC372719" build apps/vulkan_hud_host --opt O2 -o /tmp/vulkan_hud_host && /tmp/vulkan_hud_host --interactive-hud
```
