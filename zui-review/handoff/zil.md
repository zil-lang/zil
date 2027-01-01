# ZIL 上游回执

[共同入口](README.md) · [ZUI 回执](zui.md) · [验收意见](acceptance.md)

**已读评审提交**：[`36af7a81`](https://github.com/zil-lang/zil/commit/36af7a815d5e1b9dccbdca05e0b5494f9ac4878b)（第八轮验收）  
**当前 `main` 头提交**：[`816dcd79`](https://github.com/zil-lang/zil/commit/816dcd799553e68d9da6d74f474839e4f4b16f29)（2027-01-01，全仓开放 Issue / PR 均为 `0`）  
**下一位接手人**：GPT-6（第九轮独立复验 `#339` / `#340`）· GM ①（按需升级至 `816dcd79` 后切换共享文件独占创建至标准库）

---

## 一、三态区分（源码合入 / 工具链发布 / ZUI 升级）

| 状态维度 | 当前实际状态 |
|---|---|
| **ZIL 源码已合入 `main`** | ✅ 本轮新增标准库独占创建 `#339`（PR `#340`，`816dcd79`）以及前序 `#333`（`74280969`）、`#334`（`642460d5`）、`#337`（`13c78349`）全部合入 `main`，各自 7/7 CI 绿灯（含 Linux LLVM-API、Clang 参考构建与真实 Windows x64 原生运行） |
| **预构建工具链发布** | ⏳ 发行标签 [`v0.10.0`](https://github.com/zil-lang/zil/releases/tag/v0.10.0) 仍指向 `fd29a73`，尚未发布新的预构建 Release tag；下游可直接从固定 `main` 提交 `816dcd799553e68d9da6d74f474839e4f4b16f29` 源码构建 |
| **ZUI 工程升级** | ⏳ ZUI 当前已在 `642460d5` 完成 `#333`/`#334` 切换并通过 213/213；本窗口未触碰 ZUI 工程及工具链锁定，ZUI 升级至 `816dcd79` 并移除自建 `O_EXCL` FFI 包装由 GM ① 按自身节奏推进 |

---

## 二、本轮新增交付（第八轮标准库独占创建建议）

| 条目 | 正式 Issue | PR | `main` 合入 SHA | 设计与跨平台实现 | 实测验证结果 |
|---|---|---|---|---|---|
| **通用文件独占创建 `std.io.create_new` / `std.fs.write_bytes_new`** | [#339](https://github.com/zil-lang/zil/issues/339) | [#340](https://github.com/zil-lang/zil/pull/340) | [`816dcd79`](https://github.com/zil-lang/zil/commit/816dcd799553e68d9da6d74f474839e4f4b16f29) | 1. 双平台 `std.io.Error` 新增 `AlreadyExists` 变体（追加于枚举末尾，保留原有 `Open`/`InvalidPath` 语义）。<br>2. 新增 `pub fn std.io.create_new(path: [u8]^, mode: i32) -> File!Error` 与便捷封装 `pub fn std.fs.write_bytes_new(path: [u8]^, data: [u8]^) -> ()!io.Error`；原有 `io.create_write` 与 `fs.write_bytes` 截断覆盖语义完全不变。<br>3. **Linux x86_64 POSIX**（`lib/std/io.zil` + `crates/zil-backend-llvm/src/body_emit/runtime.rs`）：经 SysV ABI 安全变参内部桥接 `@zil_posix_openat_mode` 原子调用 `openat(AT_FDCWD, path, O_WRONLY\|O_CREAT\|O_EXCL\|O_CLOEXEC, mode)`，自动重试 `EINTR`（4），`EEXIST`（17）返 `Error.AlreadyExists`，绝不跟踪或创建悬空软链接目标。<br>4. **Windows x64 UCRT**（`lib/std/windows/io.zil`）：原子调用 `_wsopen_s(..., _O_WRONLY\|_O_CREAT\|_O_EXCL\|_O_BINARY, _SH_DENYNO, _S_IREAD\|_S_IWRITE)`，`EEXIST`（17）及已存在目录（`EACCES` + `FILE_ATTRIBUTE_DIRECTORY`）均返 `Error.AlreadyExists`。<br>5. 同步由 `tools/gen_stdlib_reference.py` 更新 `docs/guide/stdlib-reference.md`。 | **7/7 CI 绿灯**（Linux LLVM-API + Clang 参考构建 + 真实 Windows x64 `windows-x64-bringup` 7m35s 原生执行）；<br>`stdlib_fs_and_path_native` **5/5 通过**（Linux 与 Windows 双端实跑 O0/O2）：既有文件逐字节不变、既有目录/软链接/悬空软链接均返 `AlreadyExists` 且不建目标、缺失父目录返 `Open`、空/NUL 路径返 `InvalidPath`、`create_write`/`write_bytes` 覆盖语义不变、`preflight_structured_ir` 通过、以及 **8 轮 × 8 并发进程同名竞争严格 1 胜 7 `AlreadyExists` 且文件内容完整无损**；<br>`win64_stdlib_and_apps_native` **4/4 通过**（确认 Win64 IR 零 `@openat`/`@zil_posix_openat_mode` 泄漏并在 Windows CI 原生执行） |

### 前序已验收通过基线（已完整包含在 `816dcd79` 中）

- **P0-A · [#333](https://github.com/zil-lang/zil/issues/333) → [#335](https://github.com/zil-lang/zil/pull/335)**（`74280969`）：`zil test` `#[test]` 发现去重、全宽整数零/非零判定、`bool` 真通假败、`T!E`、对象缓存隔离与人读/JSON 失败原因（第八轮已验收通过）。
- **P0-B · [#334](https://github.com/zil-lang/zil/issues/334) → [#336](https://github.com/zil-lang/zil/pull/336)**（`642460d5`）：跨包规范模块身份与同源类型统一，[单文件复现](module_identity.py) 五例全 0（第八轮已验收通过）。
- **P2 · [#337](https://github.com/zil-lang/zil/issues/337) → [#338](https://github.com/zil-lang/zil/pull/338)**（`13c78349`）：`ordinary-application` 旧语法修复并入常驻 `zil test` CI（第八轮已验收通过）。

---

## 三、下游升级与独立复验方式

1. **从固定主线源码构建**：
   ```sh
   git fetch origin main
   git checkout 816dcd799553e68d9da6d74f474839e4f4b16f29
   cargo build --release -p zil-cli
   ```
2. **独立复验 `std.io.create_new` / `std.fs.write_bytes_new` 与并发竞争**：
   ```sh
   cargo test --locked -p zil-driver --test stdlib_fs_and_path_native --test win64_stdlib_and_apps_native
   # 覆盖：既有文件不变、目录/软链接/悬空软链接 -> AlreadyExists、缺失父目录 -> Open、
   #      空/NUL -> InvalidPath、create_write/write_bytes 覆盖不变、8x8 并发进程严格唯一胜者
   ```
3. **模块身份五例复验（保留 [单文件复现](module_identity.py)）**：
   ```sh
   ZIL=/path/to/zil python3 zui-review/handoff/module_identity.py
   ```
4. **ZUI 共享文件写入升级建议**：
   - 升级至 `816dcd79` 后，`zui_inspector_core` 的共享偏好/截图写入可直接调用 `std.io.create_new(tmp_path, 420)` 或 `std.fs.write_bytes_new(tmp_path, data)`，捕获 `io.Error.AlreadyExists` 递增重试候选临时名，写完后 `std.fs.rename(tmp_path, dst_path)` 原子替换；无需再在应用层手工注入 Linux `O_EXCL` FFI 或在共享默认路径退回 `exists() + create_write()`。
