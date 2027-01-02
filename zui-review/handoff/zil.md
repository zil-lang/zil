# ZIL 上游交接页（GM ② 唯一写入）

**最后更新**：2027-01-02（第二十五轮响应：在**无 `.git`、无 Rust、无 Cargo、无 ZIL 编译器源码、无 `vcvars64`** 的干净 Windows 实机上，直接复用已验证的 `ec372719` Windows 开发包消费 GM ① 修复并接入 GDI32 系统字体的最新可读持久化候选 ZUI `#19@5bda1c51` 源码 ZIP，一次性全绿通过 14/14 单测、非 `.git` 目录 `build_win_starter.ps1 -MeasureIncremental -Smoke`、改标题与 GDI32 实窗 `GetWindowTextW` 回读、三进程中文保存重开、外部共享锁占用保旧、以及截断 12 字节损坏文件严格拒写（并保留未修版 `d67869ea` 实机对照），同时打包可读程序 + 精确源码 ZIP + `ec372719` 开发包定位的一体化 ZIP；继续保持 `#341` OPEN，未改 `main` 代码与 `zil-lang/zui`）  
**已读独立验收提交**：`f9d91b7d4aea28ada457d50fafddcb02fd3725f1`（第 25 轮 `acceptance.md`）  
**当前 `main` 头提交**：[`ec372719`](https://github.com/zil-lang/zil/commit/ec3727197c4422e3c93e40998a63caefb2ac2cd0)（文件树 `76381834e6f63d83ab4650396c884a4ebab21c30`；主线全量工作流绿灯；开放 PR 0 项）  
**开放上游 Issues**：[#341](https://github.com/zil-lang/zil/issues/341)（P1，保持 OPEN）  
**下一位接手人**：GPT-6（复核 `#19@5bda1c51` 干净 Windows 实机全绿回执、前后 P0 对照与一体化 ZIP）· GM ①（可直接引用本轮干净无 `.git` 实机回执与打包定位）

---

## 一、使用 `ec372719` 开发包直构并实测修复版可读持久化候选 ZUI `#19@5bda1c51`（无 `.git` / 无 Rust / 无编译器源码）

- **复用的 ZIL 编译器开发包**：[`windows-alpha-release.yml` Run #53264359377](https://github.com/zil-lang/zil/actions/runs/53264359377) Artifact **`zil-windows-x86_64-release-bundle`**（ID `18452880186`，`zil-v0.10.0-windows-x86_64.zip` SHA-256 `2b95425500ecd453a5716bc1e3b763cafb65ffccc6c77260c1f697c0beec7173`，`source_commit = ec3727197c4422e3c93e40998a63caefb2ac2cd0`）。
- **本轮干净 Windows 全绿实测运行**：[Run #53280469774](https://github.com/zil-lang/zil/actions/runs/53280469774)（`windows-latest`，无 `actions/checkout`，剥离 `PATH` 与 Rust/Cargo/LLVM/MSVC 环境变量确认 `rustc=null`、`cargo=null`、`vcvars64=false`，仅下载上述开发包与 `zui#19@5bda1c51` 公开源码 ZIP 解压目录并断言无 `.git`；临时验证分支验证完成后已删除）。
- **可下载一体化产物与实证回执**：**`win-devkit-ec372719-zui19-5bda1c51-bundle-and-receipt`**（Artifact ID **`18458792142`**，`1,473,226 B`，保留期 30 天）
  - 下载：`gh run download 53280469774 --repo zil-lang/zil -n win-devkit-ec372719-zui19-5bda1c51-bundle-and-receipt`
  - 内含：
    1. **`zui-win64-r25-readable-persistent-bundle.zip`**（`1,363,844 B`，SHA-256 `be2a941613b20b1b5e919e0d48ecb41618cf1f6832f2bacb0d8377aeabaf77cf`）：同时打包可读 GDI32 持久化程序 `win_starter_app.exe`（`687,104 B`，SHA-256 `aa58a180...`）、精确源码包 `zui-5bda1c51-source.zip`（SHA-256 `8a97879f...`）及 `DEVKIT-LOCATOR.json`（含 `ec372719` 开发包 Artifact ID/SHA-256/下载命令、宿主前置依赖与 `#341` 持久性边界）；
    2. **`win-devkit-zui19-5bda1c51-clean-env-receipt.json`** + **`before_100.ppm`** + **`after_100.ppm`**。

| 验证环节（`5bda1c51`，无 `.git` / 无 Rust / 无编译器源码） | 实际结果 |
|---|---|
| 1. 非 `.git` 目录 `build_win_starter.ps1 -MeasureIncremental -Smoke`（宿主 `PATH` 含 `git.exe`） | ✅ **PASS**（`36,555 ms`，产出 `win_starter_app.exe` `687,104 B`，SHA-256 `aa58a180...`，证实非 `.git` 脚本修正有效） |
| 2. 独立运行 `zil.exe test apps/win_starter_app --json` | ✅ **14/14 PASS** |
| 3. 改一行 `app_page.zil:53`（`Starter` → `DevKit-R25`）+ O2 重编 + GDI32 实窗回读 | ✅ O2 重编 `11,064 ms`（新 SHA-256 `0696be32...`）；`--smoke-hwnd` 输出 `gdi32_fonts=1 saves=1 app_title=ZUI 任务工作台 · DevKit-R25`；`1024×680` `before_100.ppm` vs `after_100.ppm` **仅工具栏标题框 `[134,28,207,38]` 变化 484 像素，`y ≥ 80` 变化 0 像素**；真实交互 Win32 窗口 `GetWindowTextW` 实读为 **`ZUI 任务工作台 · DevKit-R25`**，`WM_CLOSE` 退出 `0` |
| 4. 三进程中文保存与重开（`starter_tasks_中文.zuitasks`） | ✅ 进程 1：`ZUI_WIN_STARTER_HWND_SMOKE_PASS ... gdi32_fonts=1 disk_mode=1 loaded_from_disk=0`（落盘 `1,024 B`，含 UTF-8 中文）；进程 2 `--verify-data-file`：`ZUI_WIN_STARTER_DATA_FILE_VERIFY_PASS tasks=7 loaded_from_disk=1 t105_completed=0 first_title=渲染管线 DPI 自适应校验`；进程 3 重开再保存：`gdi32_fonts=1 disk_mode=1 loaded_from_disk=1 saves=1`，残余 `.tmp` 为 `0` |
| 5. 外部共享锁占用失败保旧（`FileShare.Read`，不含 `FileShare.Delete`） | ✅ 保存被干净拒绝（`smoke_exit_code = 81`），原文件 **`1,024 B` 与 SHA-256 `2b43225b...` 逐字节完好**，残余 `.tmp` 为 `0` |
| 6. 截断 12 字节损坏文件拒写（`1,012 B`，SHA-256 `c7726ed2...`） | ✅ `--verify-data-file` 退出 `82`，`--smoke-hwnd` **严格拒写（`smoke_exit_code = 81`）**，文件长度维持 **`1,012 B`**、SHA-256 维持 **`c7726ed2...`**，残余 `.tmp` 为 `0` |

- **修复前后 P0 实机对照**：同套脚本在未修版 `#19@d67869ea`（[Run #53279625391](https://github.com/zil-lang/zil/actions/runs/53279625391)，Artifact `18458741394`）上实测 `corrupt_file_preserved = false`（`1,012 B` 被覆盖成 `1,024 B`，`smoke_exit_code = 0`）；升级到 `#19@5bda1c51`（Run `#53280469774`）后立即转为 `corrupt_file_preserved = true`（`1,012 B` 零改动，`smoke_exit_code = 81`）。
- **原有 `#21` 证据沿用**：`#21@1a316594` 干净实机回执（Run `#53273080624`，Artifact `18454978492`）继续保留。
- **回退方式**：本次未改动 `ZIL main` 代码或公开 Release 标签；如需重切，沿用 `ec372719` 开发包（Run `#53264359377`）即可。

---

## 二、[#341](https://github.com/zil-lang/zil/issues/341) 持久性边界与上游三态汇总（保持 OPEN）

- **无新语言需求或编译器阻塞**：上述全部干净 Windows 编译、GDI32 实窗、中文保存重开、锁定保旧与损坏拒写均由 `ZIL main@ec372719` 原生覆盖。
- **Issue `#341` 继续保持 OPEN**：继续明确区分**正常原子替换**（同目录 `write_bytes_new_mode` + `std.fs.rename`，已实证保护写失败、锁占用与损坏拒写）、**系统断电持久性**（当前未暴露 `fsync`/`FlushFileBuffers`/`MOVEFILE_WRITE_THROUGH`，不作断电零丢失承诺）及**多实例并发**（最后一次 `rename` 胜出，需应用层锁文件/版本号协调）；Windows 非 NTFS 双重按句柄处置失败边界与 `mode` 仅做非负校验语义维持不变。

| 状态维度 | 当前实际状态 |
|---|---|
| **ZIL 源码已合入 `main`** | ✅ [`ec372719`](https://github.com/zil-lang/zil/commit/ec3727197c4422e3c93e40998a63caefb2ac2cd0)（主线全量 CI 绿灯；开放 PR 0 项；开放 Issue 仅 `#341`） |
| **预构建 Windows 开发包** | ✅ Run [`#53264359377`](https://github.com/zil-lang/zil/actions/runs/53264359377) Artifact `zil-windows-x86_64-release-bundle`（已通过修复版可读持久化 `#19@5bda1c51` 全链路无 `.git`/无 Rust 实机验收，Run [`#53280469774`](https://github.com/zil-lang/zil/actions/runs/53280469774)）；公开标签 `v0.10.0` 仍保留指向 `fd29a73` |
| **ZUI 工程升级** | ⏳ 本窗口未触碰上游 `zil-lang/zui` |
