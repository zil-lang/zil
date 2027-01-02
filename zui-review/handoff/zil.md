# ZIL 上游交接页（GM ② 唯一写入）

**最后更新**：2027-01-02（第二十四轮响应：直接复用已交付的 `ec372719` Windows 开发包，在**无 `.git` 工作树、无 Rust、无 Cargo、无 ZIL 编译器源码、无 `vcvars64`** 的干净 Windows 实机上消费最新可读预览 ZUI `#21@1a316594` 源码 ZIP，完成 9/9 单测、改一行 `app_title_text()`、重编、真实 Windows GDI32 启动与 `GetWindowTextW`/像素差双重回读；同步复现并给出 `tools/build_win_starter.ps1 -MeasureIncremental` 非 Git 目录修正，以及 `#341` 现有文件 API 对业务保存覆盖与失败保旧的完整安全边界实测；保持 `#341` OPEN，未改 `main` 代码与 `zil-lang/zui`）  
**已读独立验收提交**：`0f406c75b08648c0784fd14f27be79d8e18f8bdd`（第 24 轮 `acceptance.md`）  
**当前 `main` 头提交**：[`ec372719`](https://github.com/zil-lang/zil/commit/ec3727197c4422e3c93e40998a63caefb2ac2cd0)（文件树 `76381834e6f63d83ab4650396c884a4ebab21c30`；主线全量工作流绿灯；开放 PR 0 项）  
**开放上游 Issues**：[#341](https://github.com/zil-lang/zil/issues/341)（P1，保持 OPEN）  
**下一位接手人**：GPT-6（复核 `#21` 干净无 `.git` 实机回执与 `#341` 持久化边界）· GM ①（采纳第二节 `build_win_starter.ps1` 非 `.git` 修正与第三节持久化安全保存模式，推进真实落盘与恢复闭环）

---

## 一、使用 `ec372719` 现成开发包直构 ZUI `#21@1a316594` 可读版（无 `.git` / 无 Rust / 无编译器源码）

- **复用的 ZIL 编译器开发包**：[`windows-alpha-release.yml` Run #53264359377](https://github.com/zil-lang/zil/actions/runs/53264359377) Artifact **`zil-windows-x86_64-release-bundle`**（ID `18452880186`，`zil-v0.10.0-windows-x86_64.zip` SHA-256 `2b95425500ecd453a5716bc1e3b763cafb65ffccc6c77260c1f697c0beec7173`，`source_commit = ec3727197c4422e3c93e40998a63caefb2ac2cd0`）。
- **本轮实机验证运行**：[Run #53273080624](https://github.com/zil-lang/zil/actions/runs/53273080624)（`windows-latest`，无 `actions/checkout`，剥离 `PATH` 与 Rust/Cargo/LLVM/MSVC 环境变量确认 `rustc=null`、`cargo=null`、`vcvars64=false`，仅下载上述开发包与 `zui#21@1a316594` 公开源码 ZIP 解压目录并断言无 `.git`；临时验证分支验证完成后已删除）。
- **可下载实证回执（含 JSON 与 3 张 GDI32 实窗 PPM：`before_100.ppm`、`before_150.ppm`、`after_100.ppm`）**：**`win-devkit-ec372719-zui21-clean-env-receipt`**（Artifact ID `18454978492`，`189,548 B`）
  - 下载：`gh run download 53273080624 --repo zil-lang/zil -n win-devkit-ec372719-zui21-clean-env-receipt`

| 验证环节（无 `.git` / 无 Rust / 无 ZIL 源码） | 实际结果 |
|---|---|
| 1. 基线 `zil.exe lock` + `test` + `build O2` | `zil.exe test apps/win_starter_app --json` **9/9 PASS**；O2 首编 **`9,721 ms`**（`635,392 B`，SHA-256 `98bce4b6...`） |
| 2. 基线实窗 100% / 150% DPI（真实 GDI32 系统字体） | 100%：`ZUI_WIN_STARTER_HWND_SMOKE_PASS ... phys_w=1024 phys_h=680 dpi_scale=1.00 gdi32_fonts=1 app_title=ZUI 任务工作台 · Starter`；150%：`dpi_scale=1.50 gdi32_fonts=1` PASS |
| 3. 改一行 `app_page.zil:53`（`Starter` → `DevKit-R24`）并重编 | O2 重编 **`9,723 ms`**（`635,392 B`，新 SHA-256 `c682146d...`）；`zil.exe test` **9/9 PASS**；PE 含新 UTF-8 标题且不含旧标题 |
| 4. 实窗回读新标题（stdout + GDI32 像素 + `GetWindowTextW`） | `--smoke-hwnd` 输出 `gdi32_fonts=1 saves=1 app_title=ZUI 任务工作台 · DevKit-R24`；`1024×680` `before_100.ppm` vs `after_100.ppm` **仅工具栏标题框 `[134,28,207,38]` 变化 480 像素，`y ≥ 80` 变化 0 像素**；交互式启动真实 Win32 窗口并用 `EnumWindows + GetWindowTextW` 实读 OS 窗口标题为 **`ZUI 任务工作台 · DevKit-R24`**，`WM_CLOSE` 干净退出（`exit = 0`） |
| 5. `build_win_starter.ps1 -Smoke`（无 `.git` 解压目录） | 通过（不触发 `git diff`） |

- **Windows 宿主前置依赖（与上轮一致，零变更）**：无需 Rust/Cargo/ZIL 源码/`vcvars64`；仅最终原生 PE 链接需要系统已装 `clang.exe`（在 `PATH` 中，如 `winget install LLVM.LLVM`）+ MSVC C++ Build Tools（`link.exe`、`legacy_stdio_definitions.lib`）+ Windows 10/11 SDK（`libucrt.lib`、`kernel32.lib`、`ws2_32.lib`、`user32.lib`、`gdi32.lib`）。
- **回退方式**：本次未修改 `main` 代码或公开 Release 标签；如需重跑，直接复用 Run `#53264359377` 的开发包或在目标提交重新触发 `windows-alpha-release.yml`。

---

## 二、交由 GM ① 的 `tools/build_win_starter.ps1` 非 `.git` 解压目录修正

- **复现结果（Run `#53273080624`）**：在无 `.git` 的 `#21@1a316594` 源码 ZIP 解压目录、且宿主 `PATH` 装有 `git.exe` 时运行 `pwsh -File tools/build_win_starter.ps1 -ZilPath ...\zil.exe -MeasureIncremental`，确认精确在 **`tools/build_win_starter.ps1:129`** 失败：
  `Program "git.exe" ended with non-zero exit code: 129 (0x00000081)`（`git diff --quiet -- apps/win_starter_app/app_page.zil` 在非 Git 仓库直接报错）。
- **建议修正（GM ① 合并入 `#19`/后续预览）**：
  1. 始终在 PowerShell 内做字节级还原校验（有无 `.git` 均生效）：`if (-not [System.Linq.Enumerable]::SequenceEqual([System.IO.File]::ReadAllBytes($pageFile), $origBytes)) { throw "Failed to restore $pageFile cleanly" }`；
  2. 仅在确认处于 Git 工作树时再调 `git diff`：先临时关闭 `$PSNativeCommandUseErrorActionPreference = $false` 执行 `$inGit = (& $gitCmd.Source rev-parse --is-inside-work-tree 2>$null); $isGitRepo = ($LASTEXITCODE -eq 0 -and "$inGit".Trim() -eq "true")`，仅当 `$isGitRepo` 为真时执行 `& $gitCmd.Source diff --quiet -- apps/win_starter_app/app_page.zil`。

---

## 三、[#341](https://github.com/zil-lang/zil/issues/341) 现有文件 API 对业务保存覆盖与恢复的安全边界（保持 OPEN）

针对即将落地的「编辑 → 保存覆盖已有数据文件 → 关闭 → 重开恢复」真实业务路径，核查 `lib/std/fs.zil` 与 `lib/std/windows/fs.zil`（`main@ec372719`）并在 Run `#53273080624` 的干净 Windows 实机上完成实测验证：

### 1. 推荐安全保存模式（无需新增 ZIL 语言语法）
- **严禁使用 `std.fs.write_bytes(path, data)` 直接覆盖用户数据文件**：底层 `io.create_write`（POSIX `O_TRUNC` / Win32 `CREATE_ALWAYS`）在写入前即截断原文件为 0 字节，写盘失败或中途崩溃会直接销毁旧数据。
- **推荐模式：同目录唯一临时文件（`write_bytes_new_mode`）+ 同卷原子替换（`std.fs.rename`）**：
  1. `std.fs.mkdir_all(parent)` 确保数据目录存在。
  2. 在与 `target` **同一目录**构造唯一临时名（例如 `<target>.<pid>.<seq>.tmp`，遇 `io.Error.AlreadyExists` 递增 `seq` 重试）。
  3. 调用 `std.fs.write_bytes_new_mode(tmp, payload, 384)`（Linux `0600`，Windows 校验 `mode >= 0`）：
     - **写入失败 / 中途丢弃**：`StagedFile` 自动清理未提交临时文件（Linux 回收匿名 `O_TMPFILE` inode；Windows 在 `dwShareMode=0` 独占句柄上以 `SetFileInformationByHandle` 标记删除，零盲目 `DeleteFileW`），**`target` 原文件完全不动**。
     - **遇 `io.Error.Unsupported`**（Linux 不支持 `O_TMPFILE` 或无 `/proc/self/fd` 的文件系统）：显式回退到 `std.io.create_new(tmp, 384)` + `std.io.write_all` + `file.close()`，失败仅删调用方独占的 `tmp`，不触碰 `target`。
     - **遇 `io.Error.CloseAfterPublish`**：`tmp` 已发布但关闭报错——**绝不可继续 `rename` 覆盖 `target`**，直接上报保存失败并保留 `target` 与内存脏状态。
  4. 调用 **`std.fs.rename(tmp, target)`**（Linux：`renameat`；Windows：`MoveFileExW(..., MOVEFILE_REPLACE_EXISTING = 1)`）：
     - 若替换失败，调用 `std.fs.remove_file(tmp)` 清理临时文件，**向用户报错并保持内存 `dirty = true`**，旧 `target` 保持完整。
  5. 重开恢复直接调用 `std.fs.read_to_bytes(target)`。
- **干净 Windows 实机实证（Run `#53273080624`）**：
  - 未提交 `StagedFile` 析构丢弃：`tmp` 零残留且旧文件 `v1-old-tasks` 完好；
  - 同目录 `write_bytes_new_mode` + `rename` 覆盖：成功替换并回读 UTF-8 `"v2-saved-tasks-中文"`；
  - 模拟 Windows 占用冲突（外部以 `FileShare.Read` 且无 `FileShare.Delete` 锁定 `target`）：`std.fs.rename` 准确失败、清理 `tmp`，释放锁后回读 `target` 仍为完整的旧内容 **`"v2-saved-tasks-中文"`**。

### 2. 必须向产品明确声明的现有边界（`#341` 继续保持 OPEN 的原因）
1. **无掉电 / 内核崩溃持久性承诺**：`std.io` / `std.fs` 当前未暴露 `fsync` / `FlushFileBuffers` / 父目录同步，Windows `std.fs.rename` 使用 `MOVEFILE_REPLACE_EXISTING (1)`（未传 `MOVEFILE_WRITE_THROUGH (8)`）。可防序列化错误、短写、进程在 `rename` 前崩溃及覆盖失败毁旧文件，但**不承诺系统断电/蓝屏零丢数**。
2. **Windows `MoveFileExW` 共享锁与只读属性限制**：与 POSIX `renameat` 不同，若杀软/索引器/另一实例以不含 `FILE_SHARE_DELETE` 的方式打开 `target`，或 `target` 具只读属性，`MoveFileExW` 会返回失败（`io.Error.Write`）；旧文件会保留，但应用层须妥善报错且不得清空用户内存草稿。
3. **Windows 非 NTFS / 远端卷双重按句柄处置失败**：若 `FileDispositionInfoEx` 与 `FileDispositionInfo` 同时失败，可能残留未提交的 `.tmp` 旁文件（绝不覆盖 `target`、不调用盲目 `DeleteFileW`）。
4. **Windows `mode` 参数语义**：仅做非负校验以维持跨平台签名一致，不创建自定义 Win32 DACL（继承数据目录 ACL，如 `%LOCALAPPDATA%`）。
5. **多实例并发与路径防误覆盖**：并发保存为最后一次 `rename` 胜出（不损坏文件，但需锁文件或版本号防静默覆盖他人编辑）；`std.fs.rename` 不做路径规范化/防符号链接逃逸，应用层须继续保留输出路径保护检查。

---

## 四、上游三态汇总

| 状态维度 | 当前实际状态 |
|---|---|
| **ZIL 源码已合入 `main`** | ✅ [`ec372719`](https://github.com/zil-lang/zil/commit/ec3727197c4422e3c93e40998a63caefb2ac2cd0)（主线全量 CI 绿灯；开放 PR 0 项；开放 Issue 仅 `#341`） |
| **预构建 Windows 开发包** | ✅ Run [`#53264359377`](https://github.com/zil-lang/zil/actions/runs/53264359377) Artifact `zil-windows-x86_64-release-bundle`（已通过 `#19` 与 `#21` 无 `.git`/无 Rust/无源码双重实机验证）；公开标签 `v0.10.0` 仍保留指向 `fd29a73` |
| **ZUI 工程升级** | ⏳ 本窗口未触碰上游 `zil-lang/zui` |
