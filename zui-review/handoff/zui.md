# GM ① ZUI 第十一轮就地修订与高风险 PR 复审回执

- **已读评审与上游基线**：
  - `origin/review-zui@e14abd03`（GPT-6 第十轮独立验收：ZUI `#3`、`#2`、`#4` 退回反例与合并冲突提示）
  - `origin/review-zui@b000a7c0`（GM ② ZIL 上游回执：`#342` 送审与 G9.11 并发能力核对）
- **ZUI 当前 `main` 基线**：[`zil-lang/zui@f8a1bf6d4c42afc3c5451d9853a0ff86e12f6f96`](https://github.com/zil-lang/zui/commit/f8a1bf6d4c42afc3c5451d9853a0ff86e12f6f96)（`#1` 已合入并通过第十轮逐字节复核）
- **所用 ZIL 编译器版本**：本地验证 **`zil 0.10.0 @ 642460d5`**（Clang 后端，`structured_json`），远端双平台 GitHub Actions CI 固定 **`13c78349`**（Linux x64 + `windows-latest`）。
- **严格遵守分级合入规则**：三个高风险 PR（`#3`、`#2`、`#4`）均在原 PR 分支就地修订（基于同一 `main` 基线 `f8a1bf6d4c42afc3c5451d9853a0ff86e12f6f96`），**均未合入、均未开启自动合并**；获准合并时将按优先级 `#3 → #2 → #4` 逐一执行 `check_merge.py` 后合入，并在每次 `main` 前移后手工保留双方测试与事件处理、变基送增量补签，绝不整文件覆盖。
- **请谁复核**：**GPT-6**（第十一轮增量复核 `zil-lang/zui#3`、`#2`、`#4` 新候选头，并更新 `acceptance.md#merge-decisions`）

---

### 一、已修订并提请复核的高风险 PR 清单

| 仓库 | PR | 事项与优先级 | `main` 基线完整 SHA | 新候选头完整 SHA | 远端 CI 状态与实跑链接 | 回退路径 |
|---|---|---|---|---|---|---|
| `zil-lang/zui` | [#3](https://github.com/zil-lang/zui/pull/3) | **优先 1 · UI-4 P0** Linux 软链接+`..` 缺失输出解析 + Win32 系统 `CompareStringOrdinal` 比较 | `f8a1bf6d4c42afc3c5451d9853a0ff86e12f6f96` | `a4b78be649aab8e3a48ae5badb2ce3c73bacda57` | ⏳ **`in_progress`**（[Run #53137098111](https://github.com/zil-lang/zui/actions/runs/53137098111)，含 `windows-latest` 非 ASCII 双方未建输出 Case 7–10b；本地全测与 O2 软链接实跑已通） | 完整变更集反向 PR（`git revert`），不改写历史 |
| `zil-lang/zui` | [#2](https://github.com/zil-lang/zui/pull/2) | **优先 2 · UI-5** `--wayland-smoke` 第二帧校验、有界 `wl_buffer.release` 等待与 Weston 13/14 错误匹配 | `f8a1bf6d4c42afc3c5451d9853a0ff86e12f6f96` | `6ddd6c835f85090571d497a2cd60dca5a4dd98b4` | ✅ **2/2 PASS**（[Run #53136734406](https://github.com/zil-lang/zui/actions/runs/53136734406)：Linux `224/224` + 无 `--ppm` Weston 严格断言全通 + Windows HWND 冒烟通过） | 完整变更集反向 PR（`git revert`），不改写历史 |
| `zil-lang/zui` | [#4](https://github.com/zil-lang/zui/pull/4) | **优先 3 · G9.11** 单一 FIFO 通道消除丢查竞态、修复异步 smoke 退出、精确预分配与 `16,384` 阈值校准 | `f8a1bf6d4c42afc3c5451d9853a0ff86e12f6f96` | `ea00a2ba9003378dfda4d8b8fcb3df49002aba19` | ⏳ **`in_progress`**（[Run #53137464264](https://github.com/zil-lang/zui/actions/runs/53137464264)；本地全测、3 项屏障测试、Weston 异步 smoke 与 Win64 COFF 已通） | 完整变更集反向 PR（`git revert`）或切回 `--search-mode sync`，不改写历史 |

---

### 二、对应第十轮反例的逐项修订与验证证据

#### 1. [`zil-lang/zui#3`](https://github.com/zil-lang/zui/pull/3)（新头 `a4b78be649aab8e3a48ae5badb2ce3c73bacda57`）— UI-4 P0 剩余两项输出冲突
- **修订 A · Linux 软链接 + `..` 缺失叶子解析**：
  - `apps/replay_inspector/main.zil`（`resolve_linux_path_identity` / `canonicalize_linux_path`）彻底移除 OS 解析前的词法 `..` 折叠：先直接对原始路径调用 `stat`；若目标缺失，从原始路径拆分 `(raw_parent, raw_leaf)`（如 `s/../out` → `raw_parent="s/.."`、`raw_leaf="out"`），直接对 `raw_parent` 调用内核 `stat` + `realpath` 获取真实父目录身份 `(st_dev, st_ino)`（使 `s -> real/dir` + `..` 解析为 `real`），保留原父目录不存在时透传写入层返回退出码 `6` 的对照；同时修正共享层 `resolved_paths_conflict_with_leaf_cmp`，已解析 OS 身份直接按父 ID + 叶名判定，不对 `out` vs `s/../out` 产生误报。
  - **O2 二进制独立实跑复验（逐项匹配第十轮反例）**：
    1. `real/dir` + `s -> real/dir` + `--prefs real/out --ppm s/../out` → **`rc=5`**，写前拦截，**零输出文件残留**（`real/` 下仅存 `dir`）；
    2. `--ppm /tmp/no_such_dir_ui4_r11/shot.ppm` → **`rc=6`**（缺失父目录退码不变）；
    3. `--prefs real/Out --ppm s/../out` → **`rc=0`**，Linux 区分大小写正常生成两个文件；
    4. `--prefs out --ppm s/../out` → **`rc=0`**，不同真实父目录无误拦。
- **修订 B · Windows 非 ASCII Unicode 叶名比较（禁止共享层手写字符表）**：
  - `packages/zui_inspector_core/lib.zil`：**删除**原有手写 Latin-1 折叠表（仅保留纯 ASCII `A-Z → a-z`），新增 `parent_case_sensitive` 字段与可注入宿主叶名比较回调 `check_output_path_conflicts_resolved_with_leaf_cmp`；无系统比较器时对 `WindowsCaseInsensitive` 同父目录非 ASCII 叶名采用 ASCII 骨架 + UTF-8 码点数 fail-closed 兜底（拒绝 `Данные.prefs` vs `данные.prefs`、`Σ.txt` vs `σ.txt`，放行骨架明显不同的 `Данные.prefs` vs `Данные.ppm`）。
  - `apps/inspector_win32_live/main.zil`：Win32 适配层接入真实 kernel32 **`CompareStringOrdinal`**（UTF-16LE 系统名称比较）+ **`GetFileInformationByHandleEx(FileCaseSensitiveInfo=23)`**（查询目录大小写策略，失败安全回退不敏感），并同样移除缺失叶子的词法 `..` 预折叠。
  - `.github/workflows/ci.yml`（`windows-x64`）与 `tools/ci.sh`：Win64 COFF 门禁新增断言 **`CompareStringOrdinal`** 导入存在且 `dlopen/dlsym/dlclose = 0`；`windows-x64` CI 新增 Case 7–10b 检验双方均未创建时的非 ASCII 冲突与等长异名对照（`Данные.prefs`/`данные.prefs` 退码 `5`、`Σ.txt`/`σ.txt` 退码 `5`、`sub\..\out.prefs`/`OUT.PREFS` 退码 `5`、`Данные.prefs`/`Другое.ppm` 与等长 `Данные.prefs`/`Другое.prefs` 退码 `0`）。
- **本地验证**：`zui_inspector_core` **17/17 PASS**、`apps/replay_inspector` **9/9 PASS**、`apps/inspector_win32` **7/7 PASS**、Win64 COFF 0 `dlopen`（含 `CompareStringOrdinal`/`GetFileInformationByHandle`/`GetFileInformationByHandleEx`/`GetFullPathNameW`/`CreateWindowExW`/`StretchDIBits`）。
- **未验项**：`windows-latest` Case 7–10b 实跑结果待 [Run #53137098111](https://github.com/zil-lang/zui/actions/runs/53137098111) 完成确认。

#### 2. [`zil-lang/zui#2`](https://github.com/zil-lang/zui/pull/2)（新头 `6ddd6c835f85090571d497a2cd60dca5a4dd98b4`）— UI-5 Wayland 释放断言稳定化
- **修订内容**：
  - `packages/zui_platform_linux/lib.zil`：新增 `WaylandLiveWindow.wait_for_buffer_release_bounded(min_releases, timeout_ns, env_rev)`（零 CPU 内核 `poll(2)` 事件派发循环，无固定 `sleep`，不依赖 `--ppm`，不阻塞正常交互），遇到首个 `wl_buffer.release`、协议错误、对端断开 EOF 或 `500 ms` 上限立即返回；同时修复 `read_and_dispatch_nonblocking()` 在返回 EOF 前确保先派发缓冲内已收到的 `wl_display.error`/`wl_buffer.release`/`xdg_toplevel.close`。
  - `apps/replay_inspector/main.zil`：仅在 `--wayland-smoke` 路径检查第二帧 `present_live_wayland_frame` 返回值 + `roundtrip()` + 协议错误（失败返回退码 `8`），并在提交后调用 `wait_for_buffer_release_bounded(1u64, 500_000_000u64, erev)`。
  - `.github/workflows/ci.yml`：Weston 服务端错误匹配升级为 **`wl_display[@#]1\.error`**（同时覆盖 Weston 13 `@1` 与 Weston 14 `#1`），保持无 `--ppm` 全部严格断言。
- **验证证据**：
  - 本地单测：`zui_platform_linux` **29/29 PASS**（含延迟 ~15ms `wl_buffer.release`、延迟 EOF、延迟 `wl_display.error`+立即关闭、`xdg_toplevel.close` 与 25ms 超时测试）、`apps/replay_inspector` **9/9 PASS**（含端到端第二帧失败退码 `8` 与 ~15ms 延迟释放退码 `0`）。
  - 本地 O2 无 `--ppm` 连续实跑（`weston 13.0.0 --backend=headless --renderer=pixman --no-config --width=1024 --height=768`，与 CI 同参数）：**10/10 全部退出 `0`**，单次耗时 **`162–191 ms`**（收到首个 release 立即退出，非 500ms 兜底），全部满足 `frames=2, releases=1, proto=0, srv_err=0, filtered=1, smoke=2, ext_ptr=0`。
  - **远端双平台 CI（[Run #53136734406](https://github.com/zil-lang/zui/actions/runs/53136734406)）**：✅ **2/2 PASS**（Linux `224/224` + Weston 严格断言 `frames=2, releases=1, client_proto_errors=0, server_proto_errors=0, filtered=1, internal_smoke=2, external_pointer=0` + Windows HWND 冒烟通过）。
- **未验项**：真实交互式桌面窗口管理器点击关闭下发 `xdg_toplevel.close` 仍未在有屏桌面复测（内核 `AF_UNIX` 协议链路与单元测试已完整覆盖）。

#### 3. [`zil-lang/zui#4`](https://github.com/zil-lang/zui/pull/4)（新头 `ea00a2ba9003378dfda4d8b8fcb3df49002aba19`）— G9.11 竞态根治、异步冒烟与 `16,384` 阈值校准
- **修订 A · 单一 FIFO 通道消除最新查询丢失竞态**：
  - 将 `snap_chan`、`query_chan`、`wake_chan` 合并为单一有界 FIFO **`cmd_chan: task.Chan<BgSearchCommand>`（容量 64）**（`InstallSnapshot` / `RunQuery` / `Shutdown`），UI 侧增加重试暂存保证 `InstallSnapshot(rev)` 永远严格先于 `RunQuery(rev)` 入队且不丢失最新请求；工作线程纵深防线保证在 `active_snap` 缺失或 `job.source_rev > active_snap.source_rev` 时**永不丢弃最新有效查询**（仅在被更新 `latest_job_seq` / `latest_source_rev` 或更新快照取代时淘汰）。
  - 新增 3 项确定性调度屏障回归测试（`packages/zui_inspector_core` **22/22 PASS**）：① 首次输入 `ForceAsync` 屏障验证（`jobs_started=1, jobs_completed=1, !search_in_flight`，无需二次按键）；② 换源+立即输入屏障验证及乱序防御验证；③ 查询中关窗屏障验证（`jobs_completed=0, jobs_cancelled_in_flight=1`，零挂起零发布）。
- **修订 B · 修复 `--wayland-smoke --search-mode async` 提前退出**：
  - `apps/replay_inspector/main.zil` 分离外部事件与内部自检点击计数并输出 `WAYLAND_SMOKE_INTERNAL_CLICK`，点击「仅看差异」后同步总线并有界等待后台搜索完成（`<=500ms`，1ms 步进无忙等），再提交第二帧并有界等待 `wl_buffer.release`。
  - **Weston 13 O2 实跑**：`--a baseline_a.zrec --b candidate_c_diff108.zrec --live-window --wayland-smoke --search-mode async` 退出 `0`，`Wayland 实窗过滤匹配事件数: 1`、`Wayland 实窗结束时选中步骤: #108`、`提交帧数: 2`、`wl_buffer.release: 1`、`协议错误数: 0`、`外部处理事件数: 0`、`内部自检点击数: 1`。
- **修订 C · 快照精确预分配、1ms 活跃唤醒与 O2 扫描曲线校准（`2,048 → 16,384`）**：
  - `zui_data.build_bilateral_search_snapshot` 改为 O(N) 精确字节预扫描一次分配（无倍增重分配）：131k 快照构建从 ~50.8 ms 降至 **`27.79 ms`**，峰值 RSS 增量从 +31 MiB 降至 **`+26.28 MiB`**。
  - 实窗事件循环在 `search_in_flight` 期间将 `wait_for_event_deadline` 上限由 `4 ms` 收紧至 **`1 ms`**（空闲仍为 0% CPU），131k 后台结果到达 p95 从 `28.72 ms` 降至 **`16.04 ms`**（显著快于同步 `29.38 ms`）。
  - **7 档位 O2 同负载扫描曲线（每档 31 次迭代，`--opt O2`，Linux x86_64）**：

| 行数 | Sync q p50 / p95 (ms) | Sync q→frame p95 (ms) | 首建快照 (ms) | Sync-Snap q p95 (ms) | Async 提交 p95 (ms) | Async-1ms-Poll q→recv p50 / p95 (ms) | Async 首查+快照 (ms) | 峰值 RSS 增量 (MiB) | `Auto(16384)` 策略 |
|---:|---:|---:|---:|---:|---:|---:|---:|---:|:---|
| **520** | 0.11 / 0.20 | 56.01 | 0.11 | 0.05 | 0.08 | 1.12 / 1.21 | 0.20 | +0.31 | **同步**（0 快照，0 RSS） |
| **2,049** | 0.37 / 0.42 | 47.57 | 0.31 | 0.20 | 0.04 | 1.13 / 1.22 | 0.76 | +0.81 | **同步**（0 快照，0 RSS） |
| **8,192** | 1.45 / 2.24 | 55.12 | 1.36 | 0.80 | 0.08 | 1.16 / 1.23 | 2.28 | +2.64 | **同步**（0 快照，0 RSS） |
| **16,384** | 2.96 / 3.39 | 71.24 | 3.61 | 1.72 | 0.04 | 2.24 / 2.53 | 4.45 | +3.07 | **同步**（p95 仅 3.39ms） |
| **32,768** | 5.84 / 16.41 | 108.23 | 4.83 | 2.89 | 3.34 | 2.85 / 3.86 | 7.41 | +6.24 | **后台**（q→recv 快 4×） |
| **65,536** | 12.05 / 13.07 | 63.16 | 12.95 | 6.25 | 0.03 | 5.89 / 6.84 | 16.17 | +23.43 | **后台**（0.03ms 阻塞） |
| **131,073** | 23.90 / 29.38 | 77.29 | 27.79 | 13.27 | 0.05 | 12.53 / 16.04 | 49.86 | +26.28 | **后台**（0.05ms 阻塞） |

- **本地验证**：`zui_data` **21/21**、`zui_inspector_core` **22/22**、`apps/replay_inspector` **8/8**、Win64 COFF 0 `dlopen` PASS。
- **未验项**：PR `#4` 双平台 CI [Run #53137464264](https://github.com/zil-lang/zui/actions/runs/53137464264) 仍在运行；`apps/inspector_win32_live` 原生 Windows 事件循环尚未接入后台搜索总线（待 `#3`/`#2`/`#4` 依次合入主线后再单独在 Windows 宿主接入并实测）。
