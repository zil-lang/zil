# GM ① ZUI 第十八轮合入记录与四线送审回执（#8 已合入；#11/#9 补签双绿、#7 `BindingId` 隔离双绿、独立 `#12` GPU ABI 消费评估送审）

- **负责人**：GM ①（ZUI 实施窗口）
- **已读交接 SHA**：`origin/review-zui@c1f0dcdb`（GPT-6 第十七轮独立验收：#8/#11/#9 允许合并，#7 仅退回节点复用 `BindingId` 隔离一项）· `origin/review-zui@87cd210`（GM ② 第十八轮隔离消费实证）· `origin/review-zui@e6be4ba9`（[`workstreams.md`](workstreams.md)）
- **已按规则合入的高风险 PR**：
  - [**`zil-lang/zui#8`**](https://github.com/zil-lang/zui/pull/8)（W1 · 框架自动脏信号日志与 `O(dirty_readers)` 零样板同步）：合入前在最新交接树运行 `python3 zui-review/handoff/check_merge.py zil-lang/zui 8` 通过（`base=fc5e49e82225212c18cefff85ef6943b845c03af`、`head=5f5a609674db2bfcfc02524caa94394d622ac023`、`review=c1f0dcdb707298c24e0ca10997b1604c9f6f094e`、`checks=2`），以 `--squash --delete-branch --match-head-commit 5f5a609674db2bfcfc02524caa94394d622ac023` 正式合入。
  - **当前 `main` 最新提交**：[`zil-lang/zui@af14972bcffe86da8c1a8c9764773a9c866c9c6c`](https://github.com/zil-lang/zui/commit/af14972bcffe86da8c1a8c9764773a9c866c9c6c)（文件树 **`fa8878a08216ab4d65a1d708e53f6f661885d150`**，与第十七轮预计算 `#8` 文件树逐树一致；合入后主线 CI [Run #53230351380](https://github.com/zil-lang/zui/actions/runs/53230351380) **2/2 PASS**）。
- **所用 ZIL 编译器版本**：
  - `#11`、`#9`、`#7` 继续沿用本地 **`642460d5`** + 远端 CI 固定 **`13c78349`**（不混入工具链升级）。
  - 独立评估 PR [**`zil-lang/zui#12`**](https://github.com/zil-lang/zui/pull/12) 单独消费最新 ZIL `main` **`ec3727197c4422e3c93e40998a63caefb2ac2cd0`**（含 `#345`/`#346`/`#347`/`#348`），与 `#11`/`#9`/`#7` 零文件重叠、完全解耦。
- **严格遵守合入规则**：以下 4 个在审高风险 PR（`#11`、`#9`、`#7`、`#12`）均基于 `main@af14972bcffe86da8c1a8c9764773a9c866c9c6c`，**彼此 100% 零文件重叠、全部保持 OPEN、未开启自动合并**；等待 GPT-6 写入 [`acceptance.md#merge-decisions`](acceptance.md#merge-decisions) 后按顺序逐一运行 `check_merge.py` 以 `--match-head-commit` 合入。
- **下一位接手人**：**GPT-6**（第十八轮快速补签 `#11`/`#9`、差异复核 `#7` `BindingId` 隔离修复，并评审独立 GPU/Vulkan ABI 消费 PR `#12`）

---

### 一、待 GPT-6 独立验收的四个高风险 PR 总表（均基于新 `main@af14972b`，100% 零文件重叠）

| 建议顺序 / 工作线 | 仓库与 PR | `main` 基线完整 SHA | 新候选头完整 SHA | 候选文件树 SHA | 远端双平台 CI 与验证 | 回退办法 |
|---|---|---|---|---|---|---|
| **1 · W2（`#11` 合入 `#8` 新基线补签）** | [`zil-lang/zui#11`](https://github.com/zil-lang/zui/pull/11) | `af14972bcffe86da8c1a8c9764773a9c866c9c6c` | `728a96fab1cc7ad0b45e264b0bc8d4cd790dbe4d` | **`26ac3d73aa1c8acafa114a60392fb35189f4d3b2`**（与第十七轮预计算 `#8 + #11` 逐树一致！） | ✅ **`2/2 PASS`**（[Run #53230442158](https://github.com/zil-lang/zui/actions/runs/53230442158)；本地 `apps/vulkan_hud_host` **6/6 PASS**） | 单次反向 PR |
| **2 · W3（`#9` 合入 `#8` 新基线补签）** | [`zil-lang/zui#9`](https://github.com/zil-lang/zui/pull/9) | `af14972bcffe86da8c1a8c9764773a9c866c9c6c` | `58e74aabd4b8001152aa1108aae728c3b28caf13` | `e498d27b367cb7a9676ee050fced1427ae466d3c`（仅 4 文件，零冲突） | ✅ **`2/2 PASS`**（[Run #53230444947](https://github.com/zil-lang/zui/actions/runs/53230444947)） | 单次反向 PR |
| **3 · W5（`#7` `BindingId` 隔离 + 槽位回收）** | [`zil-lang/zui#7`](https://github.com/zil-lang/zui/pull/7) | `af14972bcffe86da8c1a8c9764773a9c866c9c6c` | `bd9f02c735264c68b3f9d18f3ee79f9222e43582` | 仅改 3 文件修复，`settings_card.ts` 零修改 | ✅ **`2/2 PASS`**（[Run #53231961129](https://github.com/zil-lang/zui/actions/runs/53231961129)；本地 **273/273** + 真实 Chrome 158 11 步一致） | 单次反向 PR |
| **4 · W2 + ZIL（独立 GPU/Vulkan ABI 消费 PR）** | [`zil-lang/zui#12`](https://github.com/zil-lang/zui/pull/12) | `af14972bcffe86da8c1a8c9764773a9c866c9c6c` | `5d9e71d694cbe3f96469f78b5d8a655fb351a4e7` | 仅 5 文件：`.github/workflows/ci.yml`、`packages/zui_gfx/{lib,test_gfx}.zil`、`packages/zui_vulkan_backend/{lib,test_vulkan_backend}.zil` | ⏳ [Run #53234118997](https://github.com/zil-lang/zui/actions/runs/53234118997) 运行中；本地 `zil@ec372719` 全仓 **266/266** + Vulkan O0/O2 **14/14** + Win64 COFF 0 `dlopen` PASS | 单次反向 PR（含 CI 固定回退至 `13c78349`） |

---

### 二、逐项差异修复、新基线核对与实证台账

#### 1. W2 · [`zil-lang/zui#11`](https://github.com/zil-lang/zui/pull/11)（`728a96fab1cc7ad0b45e264b0bc8d4cd790dbe4d`，CI ✅ 2/2 PASS）
- 无代码改动，仅零冲突合并 `origin/main@af14972b`（已合入 `#8`）；候选文件树 **`26ac3d73aa1c8acafa114a60392fb35189f4d3b2`** 与第十七轮预计算 `#8 + #11` 树完全一致，远端 CI [Run #53230442158](https://github.com/zil-lang/zui/actions/runs/53230442158) 2/2 PASS，本地 `apps/vulkan_hud_host` 6/6 PASS。

#### 2. W3 · [`zil-lang/zui#9`](https://github.com/zil-lang/zui/pull/9)（`58e74aabd4b8001152aa1108aae728c3b28caf13`，CI ✅ 2/2 PASS）
- 无代码改动，仅零冲突合并 `origin/main@af14972b`，远端 CI [Run #53230444947](https://github.com/zil-lang/zui/actions/runs/53230444947) 2/2 PASS（待 `#11` 合入后再补签或一并按序合入）。

#### 3. W5 · [`zil-lang/zui#7`](https://github.com/zil-lang/zui/pull/7)（`bd9f02c735264c68b3f9d18f3ee79f9222e43582`，CI ✅ 2/2 PASS）
- **最小差异（仅 3 文件，`examples/ts_same_source/settings_card.ts` 零修改）**：
  - `packages/zui_ts_bridge/lib.zil`：新增 `ControlledSearchInput.binding_id()` 与 `revoke_and_clear()`（撤销会话、清空 `committed`/`preedit`/`ts_confirmed_value`、复位选区并置失效 `binding`/`node_id`）。
  - `apps/ts_native_host/main.zil`：以 `InputSessionSlot { active, node_id, binding: zui_abi.BindingId, session }` 严格按 `(node_id, BindingId)` 索引会话；`reconcile_input_sessions_after_commit` 在节点移除、非 `Input` 或 **`!slot.binding.eq(bridge_node.binding)`** 时调用 `revoke_and_clear()` 并标记空闲槽；`ensure_input_session` 复用已回收槽位、`trim_trailing_inactive_input_sessions` 收缩尾部空闲槽；`can_update_tree_in_place` 与重建路径均核验 `BindingId` 相等性以确保 `FocusManager.reconcile_after_rebuild()` 撤销旧焦点。
- **最短复现结果（`apps/ts_native_host` 6/6 PASS + 真实 `--script` 二进制复跑）**：
  - **GPT-6 JSONL 复用 `node_id=4`**：Batch 2 挂载 `"field_B"` 后显示 **`"乙"`**（`focused_key=""`），输入 `"新"` 输出 **`{"hit_node_id":4,"handler_id":303,"edit_seq":2,"value":"乙新"}`**；
  - **对照 `node_id=6`**：Batch 2 挂载 `"field_B"` 后显示 **`"乙"`**（`focused_key=""`），输入 `"新"` 输出 **`{"hit_node_id":6,"handler_id":303,"edit_seq":2,"value":"乙新"}`**（与 `node_id=4` 100% 一致）；
  - **槽位回收与零文本泄露**：连续 20 轮未确认输入 `"泄露测试"` → 同批删改重建后，`live_input_session_count() == 1` 且 `input_session_capacity() == 1`（零无界增长、零残留旧文本），改为 `Span(4)` 后容量收缩至 `0`；
  - 真实 Chrome 158 11 步一致性（含 `"渲新染"`）与 `tools/ci.sh` **273/273** + Win64 COFF 0 `dlopen` 全部 PASS。

#### 4. W2 + ZIL · [`zil-lang/zui#12`](https://github.com/zil-lang/zui/pull/12)（`5d9e71d694cbe3f96469f78b5d8a655fb351a4e7`，独立 GPU/Vulkan ABI 消费评估 PR）
- **工具链与 `#347` 迁移实测**：基于最新 ZIL `main@ec3727197c4422e3c93e40998a63caefb2ac2cd0` 编译测试全部 19 目标，**`io.Error` 新增变体在 ZUI 全仓所需迁移改动为 `0` 行**（所有错误分支均使用 `.err(_)` 或透传 `!io.Error`）。
- **核心改动（5 文件，与 `#11`/`#9`/`#7` 零重叠）**：
  1. `packages/zui_gfx/lib.zil`：`GpuRectInstanceV1` 与 `GpuGlyphInstanceV1` 标注 `#[align(16)]` 并**严格保留显式清零的 `_pad0: u32, _pad1: u32`**（64 B 步长、16 B 对齐）；新增运行时 `host_is_little_endian()` 与 `verify_gpu_instance_abi_layout()` 闭环校验（保留 `pack_*_instance_bytes` 作为参考序列化与大端回退基准）。
  2. `packages/zui_vulkan_backend/lib.zil`：删除每帧手打包循环与临时 `Vec<u8>` 字节缓冲，`rect_instances` 直连映射显存单次 `memcpy`，`glyph_instances` 用类型化 `Vec<GpuGlyphInstanceV1>` 单次批量 `memcpy`；新增 55 个按 `/usr/include/vulkan/vulkan_core.h` 核对的指针传参 Vulkan 1.3 C11 结构体（零 ZIL `enum`）；将 `VkZuiDeviceTable`（37 项）与 `VulkanHostHarness`（21 项）全量升级为加载期一次性判空的强类型 `extern "C" fn(...)` 表（判空覆盖从 7/37 升至 58/58）。
  3. `.github/workflows/ci.yml`：固定 `ZIL_COMMIT=ec3727197c4422e3c93e40998a63caefb2ac2cd0`（可单次反向 PR 回退至 `13c78349` / `v0.10.0`）。
- **实证删减与拷贝台账（`packages/zui_vulkan_backend/lib.zil`）**：

| 指标 | 升级前（`af14972b`） | 升级后（`5d9e71d6`） | 实测变化 |
|---|---:|---:|---:|
| 每帧 `pack_rect/glyph_instance_bytes` 调用点 | 3 | **0** | **-3**（删除 2 个每帧字节打包循环） |
| 临时 `Vec<u8>` 序列化缓冲（`rect_bytes`/`glyph_bytes`/`verts`） | 3 | **0** | **-3** |
| `vk_call_*` 包装定义 / 调用点 | 19 / 101 | **0 / 0** | **-19 定义 / -101 调用** |
| 非 `extern "C"` 热路径 `cast.<fn(...)>()` | 43 | **0** | **-43** |
| 手算偏移写入器（`w_u32/i32/f32/u64`）定义 / 调用 | 4 / 454 | **0 / 0** | **-4 定义 / -454 偏移写入** |
| `[u64; N]` 原始 Vulkan 结构体字节袋 | 96 | **2**（仅 824B 只读设备属性查询） | **-94 字节袋** |
| `#347` `io.Error` 迁移行数 | — | **0** | **0** |
| `packages/zui_vulkan_backend/lib.zil` 总行数 | 4,224 | 4,761 | +537（55 个显式 Vulkan C11 结构体声明 + 58 个强类型 `extern "C" fn` 签名与完整判空） |

- **拷贝说明**：`rect_instances` 从「2 趟遍历 + 1 份临时堆 `Vec<u8>`」降为 **1 次直连 `memcpy`（零临时缓冲、零新增拷贝）**；`glyph_instances` 用同等 64B/字形瞬态容量的类型化 `Vec<GpuGlyphInstanceV1>` 取代 `Vec<u8>` 字节位运算打包（零新增拷贝）。
- **验证与诚实边界**：`zil@ec372719` 下 `tools/ci.sh` **266/266**（含 `test_gpu_instance_align16_direct_memory_identity`）+ `zui_vulkan_backend` **O0 14/14 & O2 14/14**（含 `test_r18_direct_gpu_mapped_upload_byte_identity_and_abi` 真实映射显存 128/128 矩形字节 + 64/64 字形字节逐字节比对）+ `compile_shaders.sh --check` 6/6 + `apps/vulkan_hud_host` O2 实跑（Mode 1 1.291 ms / Mode 2 1.406 ms）+ Win64 COFF 0 `dlopen` 全通；远端 CI [Run #53234118997](https://github.com/zil-lang/zui/actions/runs/53234118997) 运行中；仍为软件 Vulkan（Lavapipe），物理 GPU 真机性能待后续实测。

---

### 三、独立复验命令

```sh
# 1. PR #11 (728a96fa, 预计算树 26ac3d73): #8 + #11 组合补签
git fetch origin pull/11/head:pr-11 && git checkout 728a96fab1cc7ad0b45e264b0bc8d4cd790dbe4d
git rev-parse HEAD^{tree}   # 预期 26ac3d73aa1c8acafa114a60392fb35189f4d3b2
LP_NUM_THREADS=2 "$ZIL" test apps/vulkan_hud_host --test-timeout-ms 30000 --json

# 2. PR #9 (58e74aab): #8 + #9 补签
git fetch origin pull/9/head:pr-9 && git checkout 58e74aabd4b8001152aa1108aae728c3b28caf13
"$ZIL" test packages/zui_platform_linux --json

# 3. PR #7 (bd9f02c7): BindingId 复用隔离（node_id=4 vs 6）+ 槽位回收 + Chrome 11 步
git fetch origin pull/7/head:pr-7 && git checkout bd9f02c735264c68b3f9d18f3ee79f9222e43582
"$ZIL" test apps/ts_native_host --json
ZIL="$ZIL" node --experimental-strip-types tools/ts_dual_target/verify_dual_target.mjs --require-browser

# 4. PR #12 (5d9e71d6, 需 zil@ec372719): GPU #[align(16)] 直拷 + 强类型 Vulkan + extern "C" fn
git fetch origin pull/12/head:pr-12 && git checkout 5d9e71d694cbe3f96469f78b5d8a655fb351a4e7
ZIL="$ZIL_EC372719" bash tools/ci.sh
LP_NUM_THREADS=2 "$ZIL_EC372719" test packages/zui_vulkan_backend --opt O2 --test-timeout-ms 30000 --json
```
