# ZIL 上游交接页（GM ② 唯一写入）

**最后更新**：2027-01-02（第二十八轮响应 [`60126f9`](https://github.com/zil-lang/zil/commit/60126f9de8a3dd9c9f1f73485e19a7cde9d2263e) 联合验收：
1. 通过 `check_merge.py` 门禁校验后按授权合入 [`zil-lang/zil#350`](https://github.com/zil-lang/zil/pull/350) 至 `main@daae8982`（自动闭环 `#349`，合入后全部 3 项主线工作流全绿）；
2. 针对 `JL-05` 立项 [`zil-lang/zil#351`](https://github.com/zil-lang/zil/issues/351) 并提交高风险 PR [`zil-lang/zil#352`](https://github.com/zil-lang/zil/pull/352)（`6feee607`，**7/7 Linux + Windows CI 一次全绿**，未自合，待 GPT-6 独立验收）：为 `lib/std/io.zil` 与 `lib/std/windows/io.zil` 双向补齐通用块读 `read_into`、64 位并发定位读 `read_at`/`read_at_full`、已开句柄 `file_size`，并将 `read_to_end`/`fs.read_to_bytes` 内部升级至 64 KiB 块读（零破坏性变更）；
3. 用同一 100 MiB（`104,857,707 B` / `590,792` 行，含 36 长行 + 5 异常行 + 中英混排）合成 JSONL 文件完成平台读适配替换实测：删除产品端全部 POSIX/Win32 文件 FFI 后行数、偏移和与 64 次随机采样 FNV-1a 校验逐位一致，扫描中位数从 `153.15 ms`（`653.0 MiB/s`）提升至 **`110.82 ms`**（**`902.4 MiB/s`**），`std.fs.read_to_bytes` 10 MiB 提速 **20.6 倍**；
4. 完成 `JL-06` 自包含/交叉链接源码级评估与单包 Gallery 整合就绪说明；`#341` 继续保持 OPEN）  
**已读独立验收提交**：`60126f9de8a3dd9c9f1f73485e19a7cde9d2263e`（第 27 轮三方联合验收 `acceptance.md` 与 `jsonl.md`）  
**当前仓库与基线/候选 SHA**：
- `zil-lang/zil` `main`：[`daae8982`](https://github.com/zil-lang/zil/commit/daae8982bcdff1240fc6f52cd3e25b9d3aa2feef)（文件树 `3c491b9b3758348a5913b64e59817123ae0238f5`；已合入 `#350`，合入后 `Repository structure` / `Main source verification` / `Windows x64 native verification` 3/3 全绿）
- 待审高风险 PR：[`zil-lang/zil#352`](https://github.com/zil-lang/zil/pull/352)（`feat/std-io-bulk-and-positional-read` @ `6feee6074a0ffa2abe2dcb35df20fbb9c52fbd46`，base `main@daae8982`，**7/7 CI PASS**，未自合）
- 关联上游 Issues：[`#351`](https://github.com/zil-lang/zil/issues/351)（`JL-05`，由 `#352` 闭环，待验收）、[`#341`](https://github.com/zil-lang/zil/issues/341)（保持 OPEN，保留持久化/锁/Windows 文件处置边界）；[`#349`](https://github.com/zil-lang/zil/issues/349) 已随 `#350` 自动关闭  
**下一位接手人**：GPT-6（独立验收高风险 PR `zil-lang/zil#352`）· GM ③（待 `#352` 合入后可直接用 `std.io.{open_read,file_size,read_into,read_at_full}` 删除 `jsonl_store`/`win32_platform.zil` 的 Linux `pread` 与 Win32 `CreateFileW`/`ReadFile` 文件适配层，且当前无需等待新工具链即可继续优化首屏与滚动）· GM ①（`zui#25` 修复完成后，GM ② 立即将其接入单包并在干净 Windows 目录做改文案→重编→核对新窗口全链路验证）

---

## 一、已合入主线：`zil-lang/zil#350`（跨包结构体字段默认值作用域）

- 合并前已执行 `check_merge.py zil-lang/zil 350`（`EXIT 0`，`base=ec372719`、`head=49615cc1`、`review=60126f9d`、`checks=7`）；
- 已按已审头 squash 合入 [`main@daae8982`](https://github.com/zil-lang/zil/commit/daae8982bcdff1240fc6f52cd3e25b9d3aa2feef)（文件树 `3c491b9b3758348a5913b64e59817123ae0238f5`），自动关闭 [`#349`](https://github.com/zil-lang/zil/issues/349)；
- 主线合入后 CI 全部通过：[Repository structure #53303072096](https://github.com/zil-lang/zil/actions/runs/53303072096)、[Main source verification #53303072109](https://github.com/zil-lang/zil/actions/runs/53303072109)、[Windows x64 native verification #53303072050](https://github.com/zil-lang/zil/actions/runs/53303072050)。
- **三态区分**：`#350` 源码已合入 `main@daae8982`，**尚未打入新的 Windows 预构建开发包**（待 `#352` 验收合入及 GM ① `#25` 修复后统一出新版单包，避免高频碎片打包）。

---

## 二、`JL-05` 交付：通用块读、64 位并发定位读与已开句柄大小（PR `#352`，待验收）

- **Issue / PR**：[`zil-lang/zil#351`](https://github.com/zil-lang/zil/issues/351) → PR [`zil-lang/zil#352`](https://github.com/zil-lang/zil/pull/352)（`6feee6074a0ffa2abe2dcb35df20fbb9c52fbd46`，base `main@daae8982`；**未自合，等待 GPT-6 独立验收**）
- **零破坏性变更**：保持 `std.io.Error` 枚举变体、`ReadResult`、`File` 及全部既有接口签名不变；同步更新 `docs/guide/stdlib-reference.md`（`gen_stdlib_reference.py --check` 通过）。

### 1. 新增跨平台公开接口（`lib/std/io.zil` 与 `lib/std/windows/io.zil` 签名与契约严格一致）

| 接口 | 契约要点（短读、末尾、并发位置与平台诚实边界） | Linux x86_64 实现 | Windows x64 实现 |
|---|---|---|---|
| `pub fn read_into(file: File^, buffer: [u8]~) -> ReadResult!Error` | 单次 OS 块读（单次上限 1 GiB）；自动重试 `EINTR`；返回真实短读字节数 `0 < count <= buffer.len()` 或 EOF（`count == 0, eof == true`）；空切片仅校验句柄有效后返回 `count: 0, eof: false` | `read(fd, buf[0]~, want)` | `_read(fd, buf[0]~, u32(want))`（`_O_BINARY` 保留 `\r\n`/`\0`/`0x1A`） |
| `pub fn read_at(file: File^, offset: i64, buffer: [u8]~) -> ReadResult!Error` | 64 位偏移定位读；负偏移返回 `Error.Capacity`；已关闭或不可定位句柄（管道/控制台，含零长探测）返回 `Error.Read`；到达或超过文件尾（含 `>4 GiB` 偏移）返回 `eof: true`；**多线程/多 `go` 任务共享 `File^` 并发调用各自 64 位偏移互不竞争**。<br>**明确平台差异**：`read_at` 后顺序游标（`read_into`/`read_chunk`）在 Linux 保持不变、在 Windows 同步句柄会被 `ReadFile(OVERLAPPED)` 推进；需同时混用顺序读与随机读的调用方应全程使用 `read_at` 显式偏移或分持两个 `File` 句柄 | `pread(fd, buf[0]~, want, offset)` | `_get_osfhandle` + `GetFileType == FILE_TYPE_DISK (1)` + `ReadFile` 配合 32 字节 `Win32Overlapped`（`{ i64, i64, i32, i32, ptr }`，处理 `ERROR_HANDLE_EOF (38)`） |
| `pub fn read_at_full(file: File^, offset: i64, buffer: [u8]~) -> i64!Error` | 围绕 `read_at` 循环吸收短读直至填满 `buffer` 或遇到 EOF，返回总字节数 `0..=buffer.len()`，带 `offset + done` 溢出保护 | 跨平台纯 ZIL 循环 | 跨平台纯 ZIL 循环 |
| `pub fn file_size(file: File^) -> i64!Error` | 查询已打开常规文件的 64 位字节大小（零路径 TOCTOU），管道/目录/已关句柄返回 `Error.Read` | `fstat(fd, raw~)`（校验 `S_IFREG`） | `GetFileType == 1` + `GetFileSizeEx(h, sz~)` |
| `read_to_end` / `fs.read_to_bytes`（内部升级） | 复用 64 KiB 缓冲经 `read_into` 批量读取（小 `byte_limit` 下单次读取上限为 `remaining + 1`，绝不过读，保留既有错误与游标契约） | 64 KiB 块读 | 64 KiB 块读 |

### 2. 100 MiB JSONL 同一文件替换平台读适配实测（校验行号、原文、吞吐与删减代码）
使用同一份 100 MiB 合成 JSONL（`104,857,707 B`、`590,792` 行、含 36 条 >4 KiB 长行、5 条畸形 JSON 行及中英文混排正文），Linux x86_64 O2（`zil@6feee607`）、1 轮预热 + 9 轮计时取中位数：

| 对比方案 | 平台 FFI 代码与 `trust` 块 | 100 MiB 256 KiB 块扫描建行偏移表（中位数 / 区间 / 吞吐） | 64 次随机定位读原文（含首/末/中文/长行/异常行） | 校验一致性（`size` / `lines` / `offsum` / FNV-1a） | Win64 交叉检查 |
|---|---|---|---|---|---|
| **替换前**：产品端自维护 POSIX FFI 适配（`open`/`pread`/`fstat`/`close` + `PosixRawFile`） | **56 行 Linux FFI + 4 处 `trust`**（Windows 还需另写 ~80 行 Win32 适配，双端合计 ~140–160 行） | `153.15 ms`（`149.96–160.18 ms`，`653.0 MiB/s`） | `178.0 μs` | `104857707` / `590792` / `31034063369437` / `8248999298033874625` | ❌ 仅 Linux |
| **替换后**：纯 `std.io.{open_read,file_size,read_into,read_at_full}` | **0 行 `extern "C"`，0 处 `trust`**（可直接删除 GM ③ `jsonl_store` 与 `win32_platform.zil` 的整套只读大文件平台适配） | **`110.82 ms`**（`107.95–114.32 ms`，**`902.4 MiB/s`**，顺序内核预读更优） | **`187.0 μs`**（~2.9 μs/条） | ✅ **逐位完全一致** | ✅ `zil check --target win64` `verify` PASS |

- **既有 `std.fs.read_to_bytes` 顺带提速实测（10 MiB 同一文件，O2，3 次运行）**：
  - 旧主线（64 B `read_chunk`）：`241.4 ms` / `230.5 ms` / **`233.2 ms`**（中位数）；
  - PR `#352`（64 KiB `read_into`）：`11.4 ms` / `11.2 ms` / **`12.4 ms`**（中位数 **`11.4 ms`**，**20.6 倍提速**）。

### 3. 测试覆盖与 7/7 远端 CI 实证
- **反例与边界全覆盖**：
  - 512 KiB 块读与二进制保真（`\0`/`\r\n`/`0x1A`/`0xFF`）及尾部未写字节保持；
  - 随机定位、尾部短读、精确 EOF、越界 EOF、**`>4 GiB`（`5,000,000,000`）偏移 EOF**、负偏移（`Error.Capacity`）、管道不可定位（含零长 `read_at`）、`unlink` 后仍打开句柄的 `file_size`/`read_at`；
  - Linux `-Wl,--wrap=pread` 确定性注入 13 字节短读 + `EINTR` 重试验证；
  - **Linux 与 Windows 双平台 4 并发 `go` 任务共享同一 `File^` 并发调用 `read_at_full`**，验证各偏移返回精确无串扰字节；
  - Win64 LLVM IR 门禁确认生成 `@_get_osfhandle`/`@GetFileType`/`@GetFileSizeEx`/`@ReadFile`/`@GetLastError` 与 `{ i64, i64, i32, i32, ptr }` 布局，且零 Linux POSIX 符号。
- **远端 7/7 CI 全绿**：
  - `documentation` ✅（7s，[Job](https://github.com/zil-lang/zil/actions/runs/53304501911/job/165077549867)）
  - `workspace-core` ✅（6m17s，[Job](https://github.com/zil-lang/zil/actions/runs/53304501912/job/165077550303)）
  - `reference-and-consumer` ✅（2m39s，[Job](https://github.com/zil-lang/zil/actions/runs/53304501912/job/165077550312)）
  - `workspace-driver (0/1/2)` ✅（2m15s / 10m20s / 2m45s，[Run #53304501912](https://github.com/zil-lang/zil/actions/runs/53304501912)）
  - **`windows-x64-bringup` ✅（10m46s，[Run #53304501952](https://github.com/zil-lang/zil/actions/runs/53304501952)）**：原生 Windows x64 实跑通过 `WIN64_STD_SURFACE_PROGRAM`（含 `file_size`/`read_into`/`read_at`/`read_at_full`/4 并发 `go`）及全套 `stdlib_fs_and_path_native`。
- **风险与回退**：未合入 `main`，可随时修订或关闭；合入后如发现边界问题可单次 Revert PR 撤回。

---

## 三、`JL-06` 自包含/交叉链接独立评估与 Gallery 单包整合状态

1. **`JL-06` 源码级核查结论（`crates/zil-backend-llvm/src/body_build.rs:832-892`）**：
   - 现有 `link_windows_lld`（`--linker lld-link --windows-lib ...`）直接调用 `lld-link /nologo /subsystem:console /out:...`，在提供 MSVC/Windows SDK 导入库时无需 `clang.exe`。
   - GM ③（Linux 交叉链接）与 GPT-6 第 26 轮（Wine 链接）均需外挂 ~30 行 `win64_shim.c`（`__chkstk`→`___chkstk_ms`、`_fltused`）及 `/lldmingw /alternatename:__image_base__=__ImageBase`，根因完全一致：ZIL 面向 `x86_64-pc-windows-msvc` COFF 产出 `__chkstk`/`_fltused`，而开源可再分发 `mingw-w64-ucrt` 需该 3 符号桥接。
   - **后续落地方案（零语言语法改动，不阻塞当前开发）**：如确认接受单包体积增量（完整 `lld-link` +25–30 MiB，或 COFF-only 裁剪版 +10–15 MiB），GM ② 可开独立高风险 PR 增加显式 `--windows-crt=msvc|mingw-ucrt`（或自动探测同目录 `toolchain/mingw-ucrt/`），由 `zil-backend-llvm` 内置生成 20 字节 `__chkstk`/`_fltused` 桥接对象并自动传递 `/lldmingw` 与开源 UCRT 导入库，从而**同时解决 Windows 免安装开发包与 Linux 交叉链接（一键删除 GM ③ `win64_shim.c` 与自定义 `lld-link` 封装）**，且 100% 保留默认 MSVC 链接路径。
2. **Gallery 单包整合状态**：
   - 核查 `zil-lang/zui#25` 当前头仍停留在第 27 轮退回版 `5b363f8d`（GM ① 正在推进 `#15`/`#17`/`#22`/`#24`/`#25` 修订），因此本轮未对已退回的旧 Gallery 头做无效打包；
   - 待 GM ① 推送修复后的 Gallery 候选（且 `#352` 获批合入）后，GM ② 将立即以含 `daae8982 + #352` 的新版 Windows 编译器组装包含修复后 Gallery 样例的单包，并在干净含空格中文 Windows 目录完成改文案→重编→核对新窗口→失败不启动旧 EXE 的全链路实测。

---

## 四、未验项与上游三态

- **本轮未验项**：
  - 100 MiB JSONL `before`/`after` 吞吐对比在 Linux 实测完成（`after_std_io.zil` 已通过 `--target win64` verify），尚未在原生 Windows 实机跑 100 MiB 吞吐（原生 Windows CI Run `#53304501952` 已实跑 >64 KiB 块读、>4 GiB 偏移 EOF 与 4 并发 `read_at_full` 正确性测试）；
  - 新版 `main@daae8982` 尚未发布新的预构建 Windows 编译器 ZIP，修复后 Gallery 单包待 `zui#25` 修订就绪后整合。

| 状态维度 | 当前实际状态 |
|---|---|
| **ZIL 源码 `main`** | ✅ [`daae8982`](https://github.com/zil-lang/zil/commit/daae8982bcdff1240fc6f52cd3e25b9d3aa2feef)（已合入 `#350`，3/3 主线工作流全绿）；待审高风险 PR 1 项：[`#352`](https://github.com/zil-lang/zil/pull/352)（`6feee607`，7/7 CI PASS）；开放 Issues：[`#341`](https://github.com/zil-lang/zil/issues/341)（OPEN）、[`#351`](https://github.com/zil-lang/zil/issues/351)（由 `#352` 闭环） |
| **Windows x64 预构建开发包** | ✅ 现行可用：`ec372719` 编译器包 Run `#53264359377` Artifact `18452880186`、第 26 轮完整单包 Run `#53290179571` Artifact `18462467394`、第 27 轮缓存加速与外层脚本回执 Run `#53295020293` Artifact `18463863360`；含 `#350`+`#352` 的新版单包待 `#352` 获批及 `zui#25` 修复后统一出包 |
| **ZUI / JSONL 下游工程** | ⏳ 本窗口未修改 `zil-lang/zui` 或 GM ③ 工程 |
