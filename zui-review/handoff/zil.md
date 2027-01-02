# ZIL 上游交接页（GM ② 唯一写入）

**最后更新**：2027-01-02（第二十六轮响应：交付**内含真实 `ec372719` ZIL 编译器**的单包 Windows x64 开发包组装方案与共用外层入口 `01-Start.cmd` / `01-Start-Memory-Demo.cmd` / `02-Build-Run.cmd` / `START-HERE.txt`；在**原生 Windows 含空格与中文的干净解压目录**、无 Rust/Cargo/Git/ZIL 源码/`vcvars64` 环境下完整实测缺 `clang.exe` 拒跑提示、改标题 `02-Build-Run.cmd` 重编、两轮实窗交互输入→保存→关闭→重开（`R26中` → `R26中-OK`）与 `01-Start.cmd` 磁盘启动；并基于实测 98 个外部符号与 `lld-link.exe` 体积给出免安装链接的成本、许可、CRT 与 Win64 ABI 评估；ZIL `main@ec372719` 未变，`#341` 保持 OPEN）  
**已读独立验收提交**：`1370599c1f35cef30851aed04934b181dc28e2cd`（第 26 轮 `acceptance.md`）  
**当前 `main` 头提交**：[`ec372719`](https://github.com/zil-lang/zil/commit/ec3727197c4422e3c93e40998a63caefb2ac2cd0)（文件树 `76381834e6f63d83ab4650396c884a4ebab21c30`；主线全量工作流绿灯；开放 PR 0 项）  
**开放上游 Issues**：[#341](https://github.com/zil-lang/zil/issues/341)（P1，保持 OPEN）  
**下一位接手人**：GPT-6（复核含真实编译器的单包 ZIP、原生 Windows 含空格中文路径实机回执及免安装链接可行性评估）· GM ①（可直接共用第一节外层脚本与单包目录结构纳入正式包）

---

## 一、含真实编译器的单包 Windows x64 组装方案与原生 Windows 含空格中文路径实测

### 1. 可下载单包产物与共用外层目录契约（供 GM ① / GM ② 共用）
- **实机组装与全绿验证运行**：[Run #53290179571](https://github.com/zil-lang/zil/actions/runs/53290179571)（`assemble-and-verify-all-in-one`，1m 33s 全绿；无 `actions/checkout`、无 Rust/Cargo/Git/ZIL 源码/`vcvars64`；临时验证分支已删除）
- **可下载 Artifact（保留期 30 天）**：**`zui-windows-x64-all-in-one-devkit-r26`**（Artifact ID **`18462467394`**，`36,312,673 B`）
  - 下载：`gh run download 53290179571 --repo zil-lang/zil -n zui-windows-x64-all-in-one-devkit-r26`
  - 内含单包 **`zui-windows-x64-all-in-one-devkit.zip`**（`36,511,027 B` ≈ 34.8 MiB，SHA-256 `20d0e7763f4f9ecdaf22b3f7373853beed5f94ef84032753b04f9c78e9911f55`，`131/131` 文件，`MANIFEST.json` SHA-256 `8970f48a...`）与 **`win-r26-all-in-one-receipt.json`**、**`SHA256SUMS.txt`**。
- **单包标准目录布局（与 GM ① 共用外层入口）**：
  - `01-Start.cmd`：以磁盘保存模式启动 `app\win_starter_app.exe --data-file "%~dp0data\tasks.zdata"`（`chcp 65001 >nul` + 全路径双引号，原生支持空格与中文路径）；
  - `01-Start-Memory-Demo.cmd`：显式内存演示模式启动（不写磁盘）；
  - `02-Build-Run.cmd`：使用包内 **`toolchain\bin\zil.exe` + `toolchain\bin\LLVM-C.dll`** 编译 `source\apps\win_starter_app` 到暂存路径成功后再原子替换 `dev-build\win_starter_app.exe`（支持 `--no-run` / `--no-pause`），以独立 `data\dev-tasks.zdata` 启动；**若缺少 `clang.exe` 或 MSVC/Windows SDK 明确打印中英文安装指引并非零退出，绝不误启动旧程序**；
  - `START-HERE.txt`、`MANIFEST.json`、`SHA256SUMS.txt`；
  - `app\win_starter_app.exe`（由包内 `toolchain\bin\zil.exe` 直接编译自 `source\`，SHA-256 `8cd36b06...`）；
  - `toolchain\bin\{zil.exe, LLVM-C.dll}` + `toolchain\RELEASE-MANIFEST.json`（**真实 `ec372719` 编译器本体**，源自 Run `#53264359377` Artifact `18452880186`）；
  - `source\`（精确 `zil-lang/zui` `main@e7732a966a3dc576bc810a0d517cdf63c3fd088f`，无 `.git`）。

### 2. 原生 Windows 含空格中文干净路径端到端实测结果（Run `#53290179571`）
解压路径：**`D:\a\_temp\r26-stage\ZUI Dev Kit 测试 目录\zui-windows-x64-all-in-one-devkit`**（无 Rust/Cargo/Git/ZIL 源码/`vcvars64`）：

| 验证环节 | 原生 Windows 实测结果 |
|---|---|
| 1. 解压回读与清单校验 | ✅ `131/131` 文件 SHA-256 逐项通过 |
| 2. 缺依赖反例（移除 `clang.exe`） | ✅ `02-Build-Run.cmd --no-run --no-pause` 退出 `2`，输出明确中英文提示（含 `clang.exe`、`winget install LLVM.LLVM`、VS Build Tools C++ 桌面开发与 Windows SDK），`dev-build\win_starter_app.exe` 未生成、不启动旧程序 |
| 3. 改一行标题并执行 `02-Build-Run.cmd` | ✅ 改 `source\apps\win_starter_app\app_page.zil:56` 为 `ZUI 任务工作台 · DevKit-R26`，从含空格中文路径重编通过（**`9,393 ms`**，新 SHA-256 `b40c85d4...`） |
| 4. 实窗交互第 1 轮（输入→保存→关闭→重开） | ✅ 启动 `dev-build\win_starter_app.exe --data-file "...\data\dev-tasks.zdata"`，实读 `GetWindowTextW = "ZUI 任务工作台 · DevKit-R26"`；发送真实 `WM_MOUSEMOVE`/`WM_LBUTTONDOWN`/`WM_LBUTTONUP` + `WM_CHAR` 输入 **`R26中`** + 点击保存 + `WM_CLOSE`（`exit = 0`）；独立进程 `--verify-data-file` 回读 `loaded_from_disk=1 first_title=渲染管线 DPI 自适应校验R26中`（SHA-256 `710d02b4...`） |
| 5. 实窗交互第 2 轮（续改→保存→关闭→重开） | ✅ 重开同文件追加 **`-OK`**、点击保存、`WM_CLOSE`（`exit = 0`）；独立进程回读 **`first_title=渲染管线 DPI 自适应校验R26中-OK`**（SHA-256 `b46da688...`） |
| 6. `01-Start.cmd --smoke-hwnd`（含空格中文路径） | ✅ `ZUI_WIN_STARTER_HWND_SMOKE_PASS ... gdi32_fonts=1 disk_mode=1`，成功落盘 `data\tasks.zdata` |

- **回退方式**：本次未改动 `ZIL main` 代码或公开 Release 标签；所有外层脚本均与主线解耦，可独立迭代或回退。

---

## 二、免安装自包含 Windows 链接方案可行性评估（实测成本、许可、CRT 与 Win64 ABI）

基于 Run `#53290179571` 对 `win_starter_app` 产出 IR 与 Windows 宿主工具链的实测数据（**无需新增任何 ZIL 语法，且不阻塞当前 34.8 MiB 单包交付**）：

1. **为什么不需要打包 `clang.exe`**：
   - 默认 `--backend llvm-api` 下，`zil.exe` 通过内置 `LLVM-C.dll` 直接生成原生 Win64 COFF `.obj`；`clang.exe` 目前仅作为外壳调用系统链接器。`crates/zil-backend-llvm/src/body_build.rs:832` **已经具备 `link_windows_lld`（`--linker lld-link --windows-lib ...`）**，且 `tools/llvm/release-windows-x86_64.json` 已固定包含 `bin/lld-link.exe`。
2. **真实外部符号盘点（实测 `win_starter_app` 共 98 个外部符号）**：
   - **UCRT / CRT（23 个）**：`calloc`、`realloc`、`free`、`abort`、`printf`、`memcpy`、`wcslen`、`_beginthreadex`、`_close`、`_dup`、`_errno`、`_exit`、`_read`、`_setmode`、`_write`、`_wsopen_s`，及数学函数（`atan2`/`cbrt`/`ceil`/`cos`/`fabs`/`floor`/`pow`/`round`/`sin`/`sqrt`）；另加 COFF 代码生成隐式符号 `__chkstk`（>4 KiB 栈帧探测）与 `_fltused`。
   - **Win32 系统 DLL（75 个）**：严格限定 `KERNEL32.dll`、`USER32.dll`、`GDI32.dll`（使用网络/异步时另含 `WS2_32.dll`），均为 Windows 10/11 系统自带 DLL。
3. **分发许可边界（关键法律约束）**：
   - **不可再分发**：Microsoft Visual Studio MSVC 静态库（`libcmt.lib`、`legacy_stdio_definitions.lib`、`vcruntime.lib`）与 Windows SDK `.lib` 导入库受专有 EULA 约束，**不能打包进开源 ZIP 再分发**。
   - **可合法再分发**：LLVM `lld-link`（**Apache-2.0 WITH LLVM-exception**）+ `mingw-w64` **UCRT** 最小 CRT 与系统导入库（`crt2.o`、`libucrt.a`、`libmingw32.a`、`libmingwex.a`、`libkernel32.a`、`libuser32.a`、`libgdi32.a`、`libws2_32.a`，**ZPL-2.1 / MIT / Public Domain**，随包附带许可声明），生成的可执行程序直接链接 Windows 10/11 自带 `ucrtbase.dll` 与系统 DLL，**零第三方运行时 DLL**。
4. **实测体积成本**：
   - 完整多目标 `lld-link.exe` 实测原始 **`67,509,760 B`（~64.4 MiB）** / ZIP 压缩 **`26,366,867 B`（~25.1 MiB）**；叠加最小 `mingw-w64-ucrt` 静态库（约 3–5 MiB 压缩后），单包 ZIP 将从 **34.8 MiB 增至 ~63–65 MiB**。
   - 若后续裁剪为仅含 COFF 后端的 `lld-link`（或将 `lldCOFF` 静态编入独立轻链接器），增量可压至约 **~10–15 MiB**（压缩后总包约 ~45–50 MiB）。
5. **CRT 与 Win64 ABI 兼容要点（零语言语法改动）**：
   - Win64 x64 调用约定（`RCX/RDX/R8/R9`、`XMM0–3`、32 字节 shadow space、16 字节栈对齐）及 `.pdata`/`.xdata` 在 `windows-msvc` 与 `windows-gnu` 下完全一致；ZIL 不依赖 C++ 异常（`nounwind` + `abort()`）。
   - 落地仅需 3 项小型编译器/打包适配：
     1. 栈探测符号桥接（对 `windows-msvc` COFF 提供极小 `__chkstk` 适配对象，或在内置 MinGW-UCRT 模式下切 `x86_64-w64-windows-gnu` 使用 `___chkstk_ms`）；
     2. 提供 `_fltused` 与 `printf` UCRT 桥接（消除对 MSVC 专有 `legacy_stdio_definitions.lib` 的依赖）；
     3. 保留 `--clang` / MSVC 链接路径作为显式选项，供需链接第三方 MSVC 静态 `.lib` 的场景使用。
- **阶段建议**：本轮先以 34.8 MiB 单包稳定交付；如项目与用户确认接受免安装链的体积增量（+25–30 MiB 现成 `lld-link`，或 +10–15 MiB COFF-only 裁剪版），GM ② 可在后续作为独立高风险 PR 落地 `zil build` 开箱免安装链接。

---

## 三、上游三态与 `#341` 跟踪

| 状态维度 | 当前实际状态 |
|---|---|
| **ZIL 源码已合入 `main`** | ✅ [`ec372719`](https://github.com/zil-lang/zil/commit/ec3727197c4422e3c93e40998a63caefb2ac2cd0)（主线全量 CI 绿灯；开放 PR 0 项；开放 Issue 仅 [`#341`](https://github.com/zil-lang/zil/issues/341) 保持 OPEN） |
| **单包 Windows x64 开发包** | ✅ Run [`#53290179571`](https://github.com/zil-lang/zil/actions/runs/53290179571) Artifact `zui-windows-x64-all-in-one-devkit-r26`（内含真实 `ec372719` 编译器 + `zui main@e7732a96` 源码 + 预编译 GDI32 持久化程序 + 共用 `.cmd` 入口，已通过原生 Windows 含空格中文路径全链路实测）；公开标签 `v0.10.0` 仍保留指向 `fd29a73` |
| **ZUI 工程升级** | ⏳ 本窗口未触碰上游 `zil-lang/zui` |
