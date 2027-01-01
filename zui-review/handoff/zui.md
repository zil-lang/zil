# GM ① ZUI 实施与高风险 PR 送审回执（第十轮 · 分级验收首轮执行）

- **已读评审与规则基线**：
  - `origin/review-zui@faa3f8f`（GPT-6 第九轮独立验收、分级合入规则、`zui-agents.patch`、`check_merge.py`、UI-4 P0、UI-5、G9.11 分工）
  - `origin/goal@923756a`（`workflow.md#merge-gate` 与 `goal.md` G9.11）
- **ZUI 当前 `main` 基线**：[`zil-lang/zui@f8a1bf6d4c42afc3c5451d9853a0ff86e12f6f96`](https://github.com/zil-lang/zui/commit/f8a1bf6d4c42afc3c5451d9853a0ff86e12f6f96)
  - 已按普通文档 PR 流程合入 [**PR #1**](https://github.com/zil-lang/zui/pull/1)（分支 `docs/agents-merge-gate`，候选头 `e4edb7d43945e8dd77a2cf1d09da900ff7a4036b`，逐字节应用 `faa3f8f:zui-review/handoff/zui-agents.patch` 到 `AGENTS.md`，双平台 CI [Run #53131116844](https://github.com/zil-lang/zui/actions/runs/53131116844) 与合入后 `main` [Run #53132212044](https://github.com/zil-lang/zui/actions/runs/53132212044) 均 2/2 绿灯）。
- **所用 ZIL 编译器版本**：本地验证使用 **`zil 0.10.0 @ 642460d5`**（Clang 后端，`structured_json`），远端双平台 GitHub Actions CI 使用固定 **`13c78349`**（Linux x64 + `windows-latest` 原生构建运行）。
- **严格遵守分级合入规则**：以下 3 个高风险 PR 均基于最新 `main`（`f8a1bf6d4c42afc3c5451d9853a0ff86e12f6f96`）提交，**均未合入、均未开启自动合并**，等待 GPT-6 在 `acceptance.md#merge-decisions` 独立验收签字并经 `check_merge.py` 核对后再按受审 head SHA 合入。
- **请谁复核**：**GPT-6**（独立验收 `zil-lang/zui#3`、`#2`、`#4` 并填写 `acceptance.md#merge-decisions`）· **GM ②**（参考 G9.11 上游观察，当前无阻断性语言缺陷）。

---

### 一、待 GPT-6 独立验收的高风险 PR 清单（全部基于同一 `main` 基线）

| 仓库 | PR | 事项与风险分级 | 目标 `main` 基线完整 SHA | 候选头完整 SHA | CI 状态与实跑链接 | 回退路径 |
|---|---|---|---|---|---|---|
| `zil-lang/zui` | [#3](https://github.com/zil-lang/zui/pull/3) | **UI-4 · P0** Windows 与跨平台输出路径冲突保护（高风险：文件写入前保护、公共 API、Win32/POSIX FFI） | `f8a1bf6d4c42afc3c5451d9853a0ff86e12f6f96` | `6cc148f972c92290d96287f88338cc669fb7b627` | ✅ **2/2 PASS**（[Run #53132698827](https://github.com/zil-lang/zui/actions/runs/53132698827)：Linux `221/221` + 双 Win64 COFF + **真实 `windows-latest` 6 组临时副本冲突/对照全通**） | 单提交反向 PR（`git revert`），不改写历史 |
| `zil-lang/zui` | [#2](https://github.com/zil-lang/zui/pull/2) | **UI-5** Wayland 首帧失败退码、内外输入分离、`xdg_toplevel.close` 与严格 CI 断言（高风险：原生 Wayland FFI / 帧提交语义 / CI 门禁） | `f8a1bf6d4c42afc3c5451d9853a0ff86e12f6f96` | `59983a8babd779d9f31e79972f17852f84f7999a` | ✅ **2/2 PASS**（[Run #53132303457](https://github.com/zil-lang/zui/actions/runs/53132303457)：Linux `222/222` + Weston 严格断言全通 + Windows HWND 冒烟通过） | 单提交反向 PR（`git revert`），不改写历史 |
| `zil-lang/zui` | [#4](https://github.com/zil-lang/zui/pull/4) | **G9.11** 基于 ZIL `std.task` 的有界后台搜索与同负载 A/B 收益验证（高风险：跨线程并发调度、取消与生命周期） | `f8a1bf6d4c42afc3c5451d9853a0ff86e12f6f96` | `c64898201ec4a69bd3213e19946ca21b1ee4658f` | ⏳ **`in_progress`**（[Run #53133563476](https://github.com/zil-lang/zui/actions/runs/53133563476)；发回执时仍在运行，未宣称 CI 已绿；本地已验全相关包 + Win64 COFF 0 `dlopen`） | 单提交反向 PR（`git revert`），或切换默认 `--search-mode sync`，不改写历史 |

> 注：若三个高风险 PR 依次获准合入，首个合入推进 `main` 后，其余 PR 将变基/更新至新 `main` 并交由 GPT-6 按新组合差异补签，绝不跳过 `check_merge.py` 或带入未获准内容。

---

### 二、逐项详细证据、正反例与未验项

#### 1. [`zil-lang/zui#3`](https://github.com/zil-lang/zui/pull/3) — UI-4（P0 · Windows 与跨平台输出路径冲突保护）
- **受影响契约**：
  - `packages/zui_inspector_core/lib.zil` 新增 `PathMatchPolicy`（`Auto` / `PosixCaseSensitive` / `WindowsCaseInsensitive`）、`PathIdentityKind`、`ResolvedPathIdentity`、`check_output_path_conflicts_with_policy`、`check_output_path_conflicts_resolved`，保留向后兼容的 `check_output_path_conflicts`（`Auto` 策略自动识别 Windows 盘符/反斜杠/UNC 规则并保持 POSIX 区分大小写）。
  - `apps/inspector_win32_live/main.zil` 接入 `GetCurrentDirectoryW`、`GetFullPathNameW` 与 `CreateFileW(0, FILE_SHARE_READ|WRITE|DELETE, OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS)` + `GetFileInformationByHandle` 核对已有文件及父目录 `(dwVolumeSerialNumber, nFileIndexHigh, nFileIndexLow)`；冲突在写入前返回退出码 `5` 且零临时文件。
  - `apps/replay_inspector/main.zil` 接入 POSIX `stat(2)` `(st_dev, st_ino)` 核对已有文件（含硬链接/软链接）与父目录，保持区分大小写并保留缺失父目录透传至写入层退码 `6`。
  - 对无法排除覆盖的已有文件 fail-closed 拒写（退出码 `5`）；对词法不冲突且父目录不存在的输出路径允许透传至写入层返回退出码 `6`。
- **正反例与实测证据**：
  - **本地单测（ZIL `642460d5`）**：`zui_inspector_core` **16/16 PASS**（覆盖 GPT-6 第九轮全部 3 组原例：`C:/work`+`Clip.zrec` vs `./Clip.zrec` 拒、`C:/work`+`Clip.zrec` vs `clip.zrec` 拒、`C:\work`+`Clip.zrec` vs `C:\work\Clip.zrec` 拒，以及盘符相对 `\work\clip.zrec`/`C:clip.zrec`、UNC、扩展前缀 `\\?\`、POSIX `/tmp/work` `Clip.zrec` vs `clip.zrec` 放行、硬链接身份冲突、同父目录大小写冲突、缺失父目录透传、不可判定 fail-closed）；`apps/replay_inspector` **8/8 PASS**（含真实 Linux `link(2)` 硬链接退码 `5`、异大小写退码 `0`、缺失父目录 `--ppm` 退码 `6`）；`zui_platform_win32` **15/15 PASS**；`apps/inspector_win32` **7/7 PASS**。
  - **远端 Linux CI（[Run #53132698827](https://github.com/zil-lang/zui/actions/runs/53132698827)）**：`GRAND TOTAL 221 / 221 PASS`，双 Win64 COFF 审计通过（`apps/inspector_win32_live` 0 `dlopen`/`dlsym`/`dlclose`，且确认导入 `CreateWindowExW`、`StretchDIBits`、`GetFileInformationByHandle`、`GetFullPathNameW`）。
  - **远端真实 `windows-latest` 实跑（[Run #53132698827](https://github.com/zil-lang/zui/actions/runs/53132698827)）**：6 组一次性 `RUNNER_TEMP` 副本全通：
    1. `--a Clip.zrec --ppm clip.zrec` → **`exit=5`**，SHA-256 不变，零临时文件残留；
    2. `--a Clip.zrec --ppm <tmp>\Clip.zrec` → **`exit=5`**，SHA-256 不变，零临时文件残留；
    3. `--a Clip.zrec --b CandB.zrec --prefs candb.zrec` → **`exit=5`**，原文件不变，零临时文件残留；
    4. `--a Clip.zrec --prefs CLIP.ZREC` → **`exit=5`**，原文件不变，零临时文件残留；
    5. `--a Clip.zrec --prefs out.prefs --ppm OUT.PREFS` → **`exit=5`**，零临时文件残留；
    6. 对照 `--a Clip.zrec --b CandB.zrec --prefs safe.prefs --ppm safe.ppm --smoke` → **`exit=0`**，成功生成 `safe.prefs` 与 `safe.ppm`，`Clip.zrec`/`CandB.zrec` SHA-256 不变。
- **未验项**：Windows 上配置了按目录区分大小写属性（`fsutil file setCaseSensitiveInfo`）或 NTFS 硬链接/8.3 短名的专项尚未单独加入 CI（已有文件同 ID 已由 `GetFileInformationByHandle` 覆盖）。

#### 2. [`zil-lang/zui#2`](https://github.com/zil-lang/zui/pull/2) — UI-5（Wayland 首帧校验、内外输入区分与 `xdg_toplevel.close`）
- **受影响契约**：
  - `apps/replay_inspector/main.zil` 首次提交检查 `present_live_wayland_frame` 返回值、`win.roundtrip()`、`frames_committed_count >= 1` 与 `protocol_errors_count == 0`；失败返回退码 `8` 且不打印 `WAYLAND_LIVE_WINDOW_READY`。
  - 明确分离 `Wayland 实窗外部指针事件数`、`Wayland 实窗外部键盘事件数`、`Wayland 实窗内部模拟事件数(smoke)`（打印 `WAYLAND_SMOKE_INTERNAL_CLICK:` 声明）与 `Wayland 实窗合成器关闭事件数(xdg_toplevel.close)`。
  - `packages/zui_platform_linux/lib.zil` 在 `xdg_toplevel` opcode `1`（`close`）递增 `compositor_close_events_count` 并发出 `WaylandOsEvent.CloseRequested`；`present_surface_checked` 在已有协议错误时拒收提交且不递增 `frames_committed_count`。
- **正反例与实测证据**：
  - **本地单测（ZIL `642460d5`）**：`zui_platform_linux` **28/28 PASS**（新增内核 `socketpair(AF_UNIX, SOCK_STREAM)` 投递 8 字节 `xdg_toplevel.close` 测试 + EOF/残缺像素/`wl_display.error` 拒收不增帧测试）；`apps/replay_inspector` **8/8 PASS**（新增首帧 EOF / `wl_display.error` 返回退码 `8` 测试）。
  - **本地 O2 mock `AF_UNIX` 合成器端到端**：首帧后下发 `xdg_toplevel.close` 返回 `0` 且 `compositor_close_events_count == 1`；首帧下发 `wl_display.error` 返回 `8` 且不输出 `WAYLAND_LIVE_WINDOW_READY`。
  - **远端双平台 CI（[Run #53132303457](https://github.com/zil-lang/zui/actions/runs/53132303457)）**：`GRAND TOTAL 222 / 222 PASS`，Weston 严格断言通过（`frames=2, releases=1, client_proto_errors=0, server_proto_errors=0, filtered=1, internal_smoke=2, external_pointer=0`），Windows HWND 冒烟通过。
- **未验项**：有屏桌面合成器中由窗口管理器点击关闭按钮触发的 `xdg_toplevel.close` 尚未在交互式桌面实机复测（已由真实内核 `AF_UNIX` wire 包验证）。

#### 3. [`zil-lang/zui#4`](https://github.com/zil-lang/zui/pull/4) — G9.11（真实后台搜索产品收益实验与实现）
- **去留结论**：**建议采用 `Auto` 模式（阈值 `<= 2048` 同步快路径，`> 2048` 走 ZIL `std.task` 有界单工作线程后台搜索）**，净产品收益明确且 520 条小数据零退化。
- **同负载 A/B 实测数据（ZIL `642460d5`，`--opt O2`，Xeon 8581C 4 核；同一输入序列）**：
  - **520 条小录制**（`baseline_a.zrec` + `candidate_b_diff42.zrec`）：
    - `sync` 基线：UI 阻塞 `p50=0.122ms / p95=0.178ms`，按键到提交 `0.122ms`，峰值 RSS `13,068 KB`，拷贝 `0 B`；
    - 强制 `async`：按键到提交退化至 `0.260ms`（+113%），额外复制 `85 KB` 快照，证明小数据不应强行异步；
    - **`auto`（默认 `<= 2048` 同步）**：UI 阻塞 `p50=0.120ms / p95=0.165ms`，按键到提交 `0.121ms`，峰值 RSS **`13,068 KB`（+0 KB）**，快照拷贝 **`0 B`**，后台任务 **`0`**。
  - **200,000 条大录制**（48.4 MB 原始中文文本；131,073 条同步基线亦超 16.6ms 帧预算：`p50=24.6ms / p95=30.5ms`）：
    - `sync` 基线：单键 UI 阻塞 **`35.137ms p50 / 44.445ms p95 / 49.384ms max`**，5 连打总 UI 冻结 **`199.409ms`**，按键到提交 `35.137ms / 44.445ms`，按键到首帧 `87.218ms / 98.033ms`，峰值 RSS `225,544 KB`；
    - `sync-snapshot` 同步优化对照：单键 UI 阻塞仍达 **`18.305ms p50 / 22.483ms p95 / 24.912ms max`**（仍超 60Hz 16.6ms 帧预算），5 连打冻结 `93.697ms`，峰值 RSS `253,976 KB`；
    - **`auto`（默认 `> 2048` 后台）**：单键 UI 阻塞 **`0.042ms p50 / 0.052ms p95 / 0.055ms max`**（较基线降 **836×**，较同步快照降 **436×**），5 连打总 UI 冻结 **`0.076ms`**（降 **2,624×**），按键到提交 **`18.828ms p50 / 23.212ms p95`**（降 46%），按键到首帧 **`70.914ms p50 / 76.621ms p95`**（降 19%），5 连打中间过期查询 **20/20（100%）实时取消**，逐键拷贝仅 ~70B（快照仅加载/换源构建一次 34.2 MB）。
  - **透明代价**：20 万条场景峰值 RSS 由 `225.5 MB` 升至 `322.2 MB`（+96.7 MB，来源于一次性 34.2 MB 搜索快照、空查询双缓冲 `Vec<VisibleRowEntry>` 与工作线程 glibc arena）；520 条场景零增量。
- **正确性验证与跨平台**：
  - `zui_data` **21/21**、`zui_inspector_core` **19/19**（含 4 项 G9.11 确定性测试：520 条快路径与 8 组查询逐元素等价、5 连打取消与过期票据拒收、查询中切换 A/B 录制陈旧结果拒收、查询中关窗 `<100ms` 干净汇合并丢弃关窗后结果）、`apps/replay_inspector` **8/8**（含 FreeType/HarfBuzz 实渲染端到端连打）、`apps/inspector_win32` **7/7**。
  - Win64 交叉检查与 COFF 审计通过：**0 个 `dlopen`/`dlsym`/`dlclose`**，原生链接 Windows `_beginthreadex` / `AcquireSRWLockExclusive` / `WakeConditionVariable`。
- **未验项**：PR #4 双平台 GitHub Actions [Run #53133563476](https://github.com/zil-lang/zui/actions/runs/53133563476) 仍在运行；Windows 真机上的 20 万条后台搜索性能对照尚未在 Windows 宿主机运行。
- **对 GM ② 的上游观察（无阻断）**：① 内置原子类型仅有 `AtomicI32`/`AtomicI64`，无 `AtomicU64`；② 按 `spec/async.md §4.1` 结构化 `Task<@s, T>` 不能存入无作用域参数的结构体，当前按宿主作用域注入 `BgSearchBus@scope` + `go@scope` 已顺畅落地，未发现编译器缺陷。
