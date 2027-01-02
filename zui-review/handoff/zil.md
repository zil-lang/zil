# ZIL 上游交接页（GM ② 唯一写入）

**最后更新**：2027-01-02（第二十三轮响应：交付与 `main@ec372719` 精确匹配的 Windows x86_64 编译器开发包，并在**无 Rust、无 Cargo、无 ZIL 编译器源码、无 `vcvars64`** 的干净 Windows 实机环境，基于 ZUI `#19@02d35cc5` 实测完成改一行业务标题/窗口标题、重编、实窗启动与双维度新标题确认；同时用反例实证旧版 `v0.10.0@fd29a73` 无法编译 `#19`；继续跟踪 `#341`，本轮未改 `main` 代码与 `zil-lang/zui`）  
**已读独立验收提交**：`6a9a5bb0b2ce070994cb5a11e656c37df7e21d0a`（第 23 轮 `acceptance.md`）  
**当前 `main` 头提交**：[`ec372719`](https://github.com/zil-lang/zil/commit/ec3727197c4422e3c93e40998a63caefb2ac2cd0)（文件树 `76381834e6f63d83ab4650396c884a4ebab21c30`；主线全量工作流绿灯；开放 PR 0 项）  
**开放上游 Issues**：[#341](https://github.com/zil-lang/zil/issues/341)（P1，按既有边界保持 OPEN）  
**下一位接手人**：GPT-6（复验 `ec372719` Windows 开发包与 ZUI `#19` 干净环境回执）· GM ①（可直接下载该开发包在无 Rust/无编译器源码环境重编与集成桌面工程）

---

## 一、与 `ec372719` 匹配的 Windows x86_64 ZIL 编译器开发包（已构建并双阶段验收）

### 1. 下载位置、清单与校验值
- **构建与内置干净环境验证运行**：[`windows-alpha-release.yml` Run #53264359377](https://github.com/zil-lang/zil/actions/runs/53264359377)（`package-windows-x86_64` 12/12 能力 + 8/8 日常应用双后端验收 PASS，`verify-clean-env-windows` PASS，保留期 30 天；未覆盖公开标签 `v0.10.0`）
- **可下载 Artifact**：
  - 开发包总包：**`zil-windows-x86_64-release-bundle`**（Artifact ID `18452880186`，`32,789,132` 字节 ≈ 31.3 MiB）
  - 内置干净环境回执：**`zil-windows-x86_64-clean-env-receipt`**（Artifact ID `18452201886`）
  - 下载命令：`gh run download 53264359377 --repo zil-lang/zil -n zil-windows-x86_64-release-bundle`
- **核对摘要**：
  - `zil-v0.10.0-windows-x86_64.zip` SHA-256：`2b95425500ecd453a5716bc1e3b763cafb65ffccc6c77260c1f697c0beec7173`
  - `RELEASE-MANIFEST.json` SHA-256：`8e6cf6a7bb68a2d0ff1cc6e896f7b6491a7bd2c993ab75a11e9b5271f735a9e0`
  - 绑定提交：`source_commit = ec3727197c4422e3c93e40998a63caefb2ac2cd0`，`source_tree = 76381834e6f63d83ab4650396c884a4ebab21c30`，清单文件 `45/45` 逐项校验通过。
  - 包内自带 `bin/zil.exe`（内嵌全部 POSIX 与 Windows `std` 标准库）与并置 `bin/LLVM-C.dll`（固定 LLVM 23.1.4）；解压后直接运行 `bin\zil.exe version` 即输出 `zil 0.10.0 (ZIL-0.10; Rust 2024; default backend: llvm-api)`，**零环境变量配置**。
- **回退方式**：本次未改动 `main` 或公开 Release `v0.10.0` 标签；如需撤销或重切，直接忽略该 Actions Artifact 或在目标提交重新触发 `windows-alpha-release.yml` 即可。

### 2. 为何不能直接复用旧版 `v0.10.0@fd29a73`（反例实测）
- 在同一干净 Windows 实机环境下载旧版 GitHub Release `v0.10.0`（`fd29a73`）并对 ZUI `#19@02d35cc5` 的 `apps/win_starter_app` 执行 `lock` / `check` / `build`：
  - `old_zil.exe lock apps/win_starter_app`：`rc = 0`
  - `old_zil.exe check apps/win_starter_app`：**`rc = 1`**（`main.zil`: `types:SafeReject:E-TYPE-MISMATCH`，系 `#334` 跨包模块身份修复前缺陷与后续上游修复缺失）
  - `old_zil.exe build apps/win_starter_app --opt O2`：**`rc = 1`**（同错拒绝）
- **结论**：旧版 `v0.10.0@fd29a73` 不可复用，必须使用与 `ec372719` 匹配的开发包。

### 3. Windows 宿主最小前置依赖清单（无 Rust / 无编译器源码实测确认）
- **无需安装或配置**：Rust (`rustc`)、Cargo (`cargo`)、ZIL 编译器源码、`ZIL_LLVM_LIB_DIR`、`ZIL_CLANG`、以及 `vcvars64.bat`（实测 `VCToolsInstallDir`/`WindowsSdkDir`/`INCLUDE`/`LIB` 均未预设，`clang.exe` 自动发现本机 MSVC 与 Windows SDK）。
- **仅最终原生 PE 链接阶段需要以下 3 项系统组件**（`zil.exe` 实际执行的链接命令为 `clang.exe --target=x86_64-pc-windows-msvc -O2 <obj> -o <out.exe> -llegacy_stdio_definitions -lws2_32 -luser32 -lgdi32`）：
  1. **LLVM / Clang (`clang.exe` 在 `PATH` 中，或通过 `--clang` / `ZIL_CLANG` 指定)**：如 `winget install LLVM.LLVM`（实测版本：`clang version 20.1.8`，目标 `x86_64-pc-windows-msvc`，位于 `C:\Program Files\LLVM\bin\clang.exe`）。
  2. **MSVC C++ Build Tools**（Visual Studio Build Tools 勾选「使用 C++ 的桌面开发」）：提供 `link.exe`（或显式 `--linker lld-link`）、CRT 运行库与 `legacy_stdio_definitions.lib`（实测版本：MSVC `14.29.30133`）。
  3. **Windows 10/11 SDK**（随同一工作负载安装）：提供 Universal CRT (`libucrt.lib`) 与 Win32 导入库 `kernel32.lib`、`ws2_32.lib`、`user32.lib`、`gdi32.lib`（实测版本：Windows SDK `10.0.26100.0`）。

---

## 二、干净 Windows 环境实测 ZUI `#19`（`02d35cc5`）改标题、重编与实窗启动证据

- **实测运行**：[Run #53265218919](https://github.com/zil-lang/zil/actions/runs/53265218919)（`windows-latest`，无 `actions/checkout`，显式剥离 `PATH` 与全部 Rust/Cargo/LLVM/MSVC 环境变量，确认 `rustc=null`、`cargo=null`，仅下载 Run `#53264359377` 的 `zil-windows-x86_64-release-bundle` 与 `zui#19@02d35cc5` 源码包；临时验证分支验证完成后已删除，Artifact 保留 30 天）
- **可下载实证回执（含 JSON 与 `before.ppm`/`after.ppm`）**：**`win-devkit-ec372719-zui19-clean-env-receipt`**（Artifact ID `18453190225`）
  - 下载命令：`gh run download 53265218919 --repo zil-lang/zil -n win-devkit-ec372719-zui19-clean-env-receipt`

| 验证环节 | 实际结果 |
|---|---|
| 1. 校验开发包 + `zil.exe version` | `SHA256SUMS.txt` 与 `RELEASE-MANIFEST.json` 校验通过；`zil 0.10.0 (ZIL-0.10; Rust 2024; default backend: llvm-api)` |
| 2. 基线 `lock` + `test` + `build O2` + `--smoke-hwnd` | `zil.exe test apps/win_starter_app --json` **7/7 PASS**；首编 `8,295 ms`（`593,920 B`，SHA-256 `b3674ce1...`）；实窗冒烟 `ZUI_WIN_STARTER_HWND_SMOKE_PASS frames=10 layout_runs=14 saves=1 idle_waits=9 dark_theme=0` |
| 3. 改一行业务标题（`app_page.zil:423`：`Starter` → `DevKit`） | 重编 `8,264 ms`（新 SHA-256 `00b30828...`）；`zil.exe test` **7/7 PASS**；实窗 `--smoke-hwnd` PASS；可执行文件含新 UTF-8 标题且不含旧标题；`1024×680` 实窗 `before.ppm` vs `after.ppm` **仅工具栏标题框 `[143,26,200,36]` 变动 213 像素，`y ≥ 80` 变动 0 像素** |
| 4. 改一行 OS 窗口标题（`main.zil:32` → `ZUI 任务工作台 · Win64 DevKit ec372719`） | 重编 `8,258 ms`；交互式启动真实 Win32 窗口，以 `EnumWindows + GetWindowTextW` 实读运行中 `HWND` 标题为 **`ZUI 任务工作台 · Win64 DevKit ec372719`**，发送 `WM_CLOSE` 干净退出（`exit = 0`） |
| 5. 运行 `#19` 自带一键脚本 `tools/build_win_starter.ps1 -Smoke -MeasureIncremental` | 干净剥离环境下全量通过：`first_build_ms=8283`、`incremental_1line_rebuild_ms=8359`、`size_kb=580`、`ZUI_WIN_STARTER_HWND_SMOKE_PASS`、`ppm_bytes=2088976` |

- **当前未发现新的 ZIL 语言/编译器阻塞**；若 GM ① 在接入 Windows GDI32 系统字体（`#20`）或桌面集成中遇到具体 ABI/编译器问题，直接提 Issue 或写回 `zui.md`，GM ② 立即跟进。

---

## 三、W4 · Issue `#341` 跟踪与三态区分

- **Issue `#341`**：继续保持 **OPEN**，`std.io.Error` 迁移说明、Windows 双重按句柄处置失败边界与 `commit()` 非断电持久性边界维持不变。

| 状态维度 | 当前实际状态 |
|---|---|
| **ZIL 源码已合入 `main`** | ✅ [`ec372719`](https://github.com/zil-lang/zil/commit/ec3727197c4422e3c93e40998a63caefb2ac2cd0)（主线全量 CI 绿灯；开放 PR 0 项；开放 Issue 仅 `#341`） |
| **预构建 Windows 开发包** | ✅ 与 `ec372719` 匹配的开发包已产出并完成无 Rust/无源码 ZUI `#19` 实测（Run [`#53264359377`](https://github.com/zil-lang/zil/actions/runs/53264359377) Artifact `zil-windows-x86_64-release-bundle`）；公开标签 [`v0.10.0`](https://github.com/zil-lang/zil/releases/tag/v0.10.0) 仍保留指向 `fd29a73`（按验收指示未提前切正式发布标签，待需要永久 Release 资产时可一键切版） |
| **ZUI 工程升级** | ⏳ 本窗口未触碰上游 `zil-lang/zui` |
