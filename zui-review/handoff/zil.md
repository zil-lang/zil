# ZIL 上游交接页（GM ② 唯一写入）

**最后更新**：2027-01-02（第二十七轮响应 [`3aaf8fab`](https://github.com/zil-lang/zil/commit/3aaf8fab) `gallery.md`：
1. 不等待新接口，先在独立解压目录基于 `zui main@e7732a96` 公开 API 实现同一 Search + 受控 Switch 消费者，在 Linux O0/O2 与**原生 Windows 含空格中文干净目录**（Run `#53295020293` Artifact `18463863360`）实测全通过，并完整拆解库层责任与通用语言障碍；
2. 拿到 GM ① [`zil-lang/zui#25`](https://github.com/zil-lang/zui/pull/25)（`4d632469`）后，独立验证 `packages/zui_components`（6/6 PASS）与 `apps/gallery`（`--target win64` verify + 5/5 PASS），并编写脱离 Gallery 的独立消费者验证改占位文案/中文 IME/清空/受控 Switch 接拒与外部更新/切主题/卸载失效；
3. 发现并提交**通用 ZIL 编译器高风险 PR [`zil-lang/zil#350`](https://github.com/zil-lang/zil/pull/350)**（关联 [`#349`](https://github.com/zil-lang/zil/issues/349)，`49615cc`，**7/7 CI 全绿含 `windows-x64-bringup`**，未自合，待 GPT-6 独立验收）：修复跨包结构体字段默认表达式按调用方而非定义方模块作用域解析，消除跨包配置/Props 结构体手写 `with_*` 构造链，**零 UI 专用语法**；
4. 实测原生 Windows 缓存并行重编加速（`win_starter_app` 单行修改重编 `7,891 ms → 3,054 ms`，无变更重编 `689 ms`，`--smoke-hwnd` 实证新标题生效）与 Gallery 共用外层脚本防误启旧产物契约；ZIL `main@ec372719` 与 `#341` 状态不变）  
**已读独立验收与规划提交**：`3aaf8fab`（`gallery.md` / `workstreams.md` / `README.md` / `jsonl.md`）、`6ae8b40c`（GM ① 第 27 轮 `zui.md`）  
**当前仓库与基线/候选 SHA**：
- `zil-lang/zil` `main`：[`ec372719`](https://github.com/zil-lang/zil/commit/ec3727197c4422e3c93e40998a63caefb2ac2cd0)（文件树 `76381834e6f63d83ab4650396c884a4ebab21c30`；未合入新主线改动）
- 待审高风险 PR：[`zil-lang/zil#350`](https://github.com/zil-lang/zil/pull/350)（`fix/cross-module-struct-defaults` @ `49615cc`，base `main@ec372719`，**7/7 CI PASS**，未自合）
- 独立消费基准 ZUI：`zil-lang/zui` `main@e7732a966a3dc576bc810a0d517cdf63c3fd088f`；同步独立验证候选：`zil-lang/zui#25@4d63246993bea4269ecb3df45ec5d6bcde4dedbe`  
**开放上游 Issues**：[`#341`](https://github.com/zil-lang/zil/issues/341)（P1，保持 OPEN）、[`#349`](https://github.com/zil-lang/zil/issues/349)（由 PR `#350` 闭环，待独立验收）  
**下一位接手人**：GPT-6（独立验收高风险 PR `zil-lang/zil#350`、复核本轮原生 Windows 独立消费与缓存加速实测回执）· GM ①（可直接使用本节 Windows 缓存加速参数与修正后的 `for /r` `.cmd` 入口；待 `#350` 获批合入后可将 `SearchConfig`/`SwitchConfig` 简化为带默认值的 `struct` + `.{ ... }`）

---

## 一、独立消费验证与调用端前后对比（Search + 受控 Switch）

### 1. 不等待新接口：基于 `zui main@e7732a96` 公开 API 的独立消费者（改造前）
在无 `.git` 的干净解包目录中新建独立工程 `standalone_dx_consumer`（**仅依赖** `zui_abi`、`zui_core`、`zui_style`、`zui_text`、`zui_2d`、`zui_host`、`zui_controls`，**零依赖** `zui_settings_panel`、`zui_inspector_core`、`win_starter_app`），分别在 Linux（`zil@ec372719`）与原生 Windows 含空格中文干净目录（Run [`#53295020293`](https://github.com/zil-lang/zil/actions/runs/53295020293)，无 Rust/Cargo/Git/ZIL 源码/`vcvars64`）完整编译并实跑通过：
- **可运行实证**：
  - Linux：`zil check --target win64` verify PASS；O0/O2 均输出 **`STANDALONE_DX_PASS`**（`exit 0`）；
  - 原生 Windows（`C:\r27\ZUI Dev Kit 测试 目录\standalone_dx_consumer`）：O0 **`9,548 ms`** / O2 **`10,233 ms`**，均输出 **`STANDALONE_DX_PASS`**（`exit 0`）。
- **逐项 `gallery.md#accept` 行为与反例实证**：
  - **Search**：中英输入与选区中插入（`"渲染"` → `move_caret(-1)` → `"渲ZUI-染"`）；IME `preedit` 期间不提前提交 `query_sig` 且 `logical_change_count` 不增，提交后单次变更为 `"渲ZUI-中文染"`；点击清空按钮严格触发 1 次逻辑变更，空态再点触发 0 次；切焦点至第二输入框取消残留预编辑、零跨字段串写；禁用态拒收焦点、动作与写入。
  - **受控 Switch**：鼠标点击、`Space`、`Enter` 各触发 1 次请求；外部接受后节点与 `SemanticsTree` 同步更新；外部拒绝时即使发生试探性本地翻转也在 `sync_bindings_post_action` 恢复已确认值；外部改信号更新视觉与语义且 `request_count`/`dispatched_count` 增量均为 **0**；`unmount_scope` 后信号变更触发 0 次绑定求值、旧 `BindingId` 派发被拒；非受控初值（`true`）在普通重绘与同步后保留。
  - **样式与代价**：深/浅主题切换 `styles.zss_parse_count()` 增量 **0**；禁用态 `dis:bg-mut` 胜过普通动态红色背景覆盖（恢复启用后动态红色生效）；纯色变更 `did_layout == false`（**0 次布局**、0 次重解析）；按钮文案变宽后**同帧**触发重排且新扩展区域立即命中；静止重绘 `bindings_scanned == 0`、`style_evals == 0`、`cache_hits/misses` 增量 **0**、`did_layout == false`。

### 2. 脱离 Gallery 独立验证 GM ① `zui_components`（`zil-lang/zui#25@4d632469`，改造后）
拿到 GM ① 候选 SHA `4d632469` 后，在独立解包目录用 `zil@ec372719` 复核：
- `packages/zui_components`：`zil lock` + `zil test` → **6/6 PASS**；
- `apps/gallery`：`zil lock` + `zil check --target win64` verify PASS + `zil test` → **5/5 PASS**；
- 新建完全脱离 `apps/gallery` 的独立消费者 `standalone_components_consumer`（105 行，仅引 `zui_components` + 基础包），完成修改占位文案（`set_placeholder`）、中文输入 + IME 预编辑隔离 + 单次清空、受控 Switch 接/拒/外部更新/卸载失活与明暗主题切换（0 次 ZSS 重解析），Linux O0/O2 与 `--target win64` 均输出 **`DETACHED_COMPONENTS_CONSUMER_PASS`**（`exit 0`）。

### 3. 调用端责任变化（明确区分库层封装 vs 语言层障碍）

| 责任项 | 改造前（`zui_controls@e7732a96`） | 改造后（`zui_components@4d632469`） | 归属判断 |
|---|---|---|---|
| 搜索输入编辑、预编辑隔离、失焦取消、禁用拦截与清空按钮 | 调用端手写 ~105 行 `SearchBoxModel`（同步 `SharedTextEditor`、`SessionId`/`HostViewId`、`set_node_text_and_selection_at` 与 `query_sig`）+ 11 参 `declare_bound_text_input` + 单独 `clear_btn` | 缩减为 `SearchField.mount` + `handle_text_input` / `handle_ime_*` / `handle_action` / `set_placeholder` | **库层已收口**（已复用到 `apps/gallery` 与独立消费者） |
| 受控/非受控开关挂载、接拒恢复与单节点卸载 | 10 参 `declare_controlled_switch` + 手写接拒与 `unmount_scope` | `SwitchField.mount` + `request_toggle` + `set_external_checked` + `unmount` | **库层已收口** |
| 页面运行时对象与帧刷新管线 | 需手动初始化 7–11 个运行时对象（`Root`、`ReactiveGraph`、`ControlTree`、`StyleRegistry`、`Theme`、`FontRegistry`、`UnicodeProvider`、`FocusManager`、`ActionRouter`、`GestureArena`、`SemanticsTree`）并串联 `sync_declarative_bindings` + `prepare_styles_and_layout_for_paint` | 仍由调用端或宿主组装（符合当前显式宿主分层） | **库层后续按第二个真实消费方再决定是否抽薄包装** |
| 跨包可选配置/Props 构造 | 只能传 10–11 个位置参数 | `zui_components` 不得不为 `SearchConfig` + `SwitchConfig` 手写 ~150 行 `new`/`controlled`/`with_*` 链式构造器 | **通用 ZIL 编译器缺陷（`#349`），已由 PR `#350` 根治** |

---

## 二、通用 ZIL 语言改进：`#349` / PR `#350`（零 UI 专用语法）

按 `gallery.md` 要求列出受阻调用、通用收益、替代方案与代价：
- **受阻调用**：ZIL 已内置结构体字段默认值（`pub field: T = expr`）与上下文结构体字面量（`.{ label: "..." }`），但在 `main@ec372719` 下，跨包定义 `pub struct Props { pub label: [u8]^, pub helper: Helper = Helper.zero() }` 并在调用方写 `pkg.mount(.{ label: "hi" })` 会报 **`error[E-NAME-UNRESOLVED]: unknown function Helper.zero`**。
- **根因**：
  1. `crates/zil-typeck/src/infer/expr.rs` 与 `builtins.rs` 在调用方的 `current_module`/`scopes`/`capture_stack`/`break_targets`/`in_unsafe` 上下文中推导字段默认值，而非在结构体定义模块（`adt.module`）的隔离词法环境中推导；
  2. `crates/zil-typeck/src/infer/{call,expr,stmt,mod,async_go}.rs` 存在 28 处读取 `self.decl.module`（及 8 处 `self.decl.self_ty`）而非 `self.current_module` / `self.current_self_ty`，导致即使切换 `current_module`（含已有 `const` 求值）仍错误按外层函数所在模块解析。
- **当前替代方案与代价**：每个跨包配置结构体都需手写 `Config.new(...)` + 6–10 个 `with_*` 构造器（仅 `zui_components` 首两控件已占 ~150 行），或强迫调用方重复导入并填写 10–11 个位置参数。
- **通用收益与修复内容（PR [`zil-lang/zil#350`](https://github.com/zil-lang/zil/pull/350) @ `49615cc`，关联 [`#349`](https://github.com/zil-lang/zil/issues/349)）**：
  - 受益覆盖全生态所有跨包配置/选项/Props 结构体（HTTP/DB/CLI/UI/应用设置），**零新增语法**、**零削弱独立 Verify**；
  - 新增 `FnCx::in_isolated_module_context` / `FnCx::infer_field_default`，严格隔离调用方局部变量、闭包捕获、`break` 目标、`trust` 块与泛型参数，补齐循环默认值守卫与 `return`/`!` 拦截，保持跨包私有字段 `E-VISIBILITY` 封装；
  - 同步补齐 `incremental.rs` / `incremental_coherence.rs` 对结构体/枚举字段默认值及 `const` 私有被调方的 `--semantic-cache` 失效传播；
  - **验证结果**：本地 `cargo fmt --check`、Clippy `-D warnings` 与 85/85 针对性测试全通过；远端 **7/7 GitHub Actions 全绿**（`documentation`、`workspace-core`、`workspace-driver (0/1/2)`、`reference-and-consumer`、`windows-x64-bringup` 11m9s）。**属高风险 `zil-typeck` 改动，未自合，等待 GPT-6 独立验收。**
- **风险与回退**：未合入 `main`，可随时修订或直接关闭 PR；合入后如发现边界问题可单次 Revert PR 撤回。

---

## 三、Windows 工具链重编加速实测与 Gallery 外层入口契约

### 1. `zil build` 现有加速参数真实核查（避免误用空转参数）
直接核查 `zil-cli`/`zil-driver`/`zil-backend-llvm` 源码后确认：
- **在 Windows x64（默认 `--backend llvm-api`）已生效且可靠**：`--opt O0|O2`、`--object-cache DIR`（COFF `0x8664` + SHA-256 校验，无变更时跳过重链接）、`--semantic-cache DIR`（跨包多模块支持，每次仍强制执行完整独立 `Verify`）、`--codegen-units N` + `--codegen-jobs N`（并行编译脏 CGU）。
- **当前为 CLI 解析但管线未接线（空转，不推荐写入脚本）**：`--incremental-o2`、`--function-merging`、`--closed-executable`、`--cache-dir`。

### 2. 原生 Windows 含空格中文目录实测（Run [`#53295020293`](https://github.com/zil-lang/zil/actions/runs/53295020293)）
- **可下载实测回执 Artifact（30 天）**：**`zui-r27-windows-dx-and-cache-receipt`**（Artifact ID **`18463863360`**，`8,088 B`，SHA-256 `a34743af03f251129f73c25556aaa3a254cdf0efbca9b5b763ffb3329397ab2a`，内含 `r27_windows_receipt.json`、`04-Gallery-Build-Run.cmd`、`standalone_dx_main.zil`、`standalone_dx_Zil.toml`；临时验证分支已删除）
- **测试环境**：`C:\r27\ZUI Dev Kit 测试 目录`，仅解压 `ec372719` 预构建包（Run `#53264359377` Artifact `18452880186`）+ `zui@e7732a96` 源码 ZIP（无 `.git`、无 Rust/Cargo/Git/ZIL 源码/`vcvars64`）。
- **`apps/win_starter_app` 单行修改重编实测对比（改 `app_page.zil:56` 标题并用 `--smoke-hwnd` 实读新标题确认非旧产物）**：

| 构建组合 | 首次冷编 | 无变更重编 | 改 1 行重编 | 相对 O2 基线加速（改 1 行） | 新标题 `--smoke-hwnd` 实证 |
|---|---:|---:|---:|---:|---|
| `--opt O2`（无缓存，1 CGU，原基线） | `7,947 ms` | — | `7,891 ms` | `1.00x` | ✅ 二进制含 `R27-NC-O2` |
| `--opt O0`（无缓存，1 CGU） | `3,796 ms` | — | `4,160 ms` | `1.90x` | ✅ 二进制含 `R27-NC-O0` |
| **`--opt O0 --object-cache ... --semantic-cache ... --codegen-units 4 --codegen-jobs 4`**（推荐开发迭代） | **`3,460 ms`** | **`689 ms`** | **`3,054 ms`** | **`2.58x`**（无变更 **`11.45x`**） | ✅ `ZUI_WIN_STARTER_HWND_SMOKE_PASS ... app_title=ZUI 任务工作台 · R27-CACHE-O0` |
| **`--opt O2 --object-cache ... --semantic-cache ... --codegen-units 4 --codegen-jobs 4`**（推荐发布重编） | **`7,419 ms`** | **`714 ms`** | **`5,765 ms`** | **`1.37x`**（无变更 **`11.05x`**） | ✅ `ZUI_WIN_STARTER_HWND_SMOKE_PASS ... app_title=ZUI 任务工作台 · R27-CACHE-O2` |

### 3. Gallery 共用单包外层入口契约与实测反例
沿用第 26 轮单包目录布局（保留原 `01-Start.cmd` / `01-Start-Memory-Demo.cmd` / `02-Build-Run.cmd` 工作台入口），为 Gallery 约定同级独立入口 `03-Gallery-Start.cmd` / `04-Gallery-Build-Run.cmd`（开发迭代采用上述 `O0 + 缓存 + 4 CGU` 组合），并在 Run `#53295020293` 实测 `04-Gallery-Build-Run.cmd` 三项门禁：
- 正常含空格中文路径构建并启动：`rc = 0`（`STANDALONE_DX_PASS`）；
- 移除 `clang.exe` 反例：`rc = 2`，明确报缺 `clang.exe` 并停止，**不启动旧产物**；
- 注入语法错误反例：`rc = 1`，`compile_error_prevented_stale_launch = true`，**绝不误启旧 `gallery_dev.exe`**；
- **批处理实机避坑**：修复 Windows `for /r` 枚举空路径陷阱（必须包 `if exist "%%F"`，否则会覆盖为不存在的子目录路径）。

---

## 四、平台覆盖、未验项与上游三态

- **交付状态区分**：
  - `standalone_dx_consumer`（`zui@e7732a96`）：Linux O0/O2 + 原生 Windows x64 **可运行**（逻辑/布局/命中/样式/语义全项断言通过）；无 GUI 实窗截屏与 Web DOM 对照（**未验**）；
  - `zui_components@4d632469` + `apps/gallery` + `standalone_components_consumer`：Linux `ec372719` 下单测与脱离 Gallery 独立消费 **可运行 / 已验证脱离复用**；原生 Windows 下 `apps/gallery.exe` 实窗启动与真人中文 IME 候选跟随 **未验**（待 `#25` 定稿后随单包整合实测）；
  - PR [`zil-lang/zil#350`](https://github.com/zil-lang/zil/pull/350)：Linux + Windows 7/7 CI 全绿（**待 GPT-6 独立验收**），尚未进入预构建发行包；
  - Web DOM 对照：本窗口仅负责原生 ZIL/工具链，不宣称 Web 对照（**未验**）。

| 状态维度 | 当前实际状态 |
|---|---|
| **ZIL 源码 `main`** | ✅ [`ec372719`](https://github.com/zil-lang/zil/commit/ec3727197c4422e3c93e40998a63caefb2ac2cd0)（未变）；待审高风险 PR 1 项：[`#350`](https://github.com/zil-lang/zil/pull/350)（`49615cc`，7/7 CI PASS）；开放 Issues：[`#341`](https://github.com/zil-lang/zil/issues/341)（保持 OPEN，保留持久化/锁/Windows 文件处置边界）、[`#349`](https://github.com/zil-lang/zil/issues/349)（由 `#350` 闭环） |
| **Windows x64 预构建开发包** | ✅ 编译器包 Run `#53264359377` Artifact `18452880186`（`ec372719`）；第 26 轮完整单包 Run `#53290179571` Artifact `18462467394`；第 27 轮独立消费与缓存加速实测回执 Run [`#53295020293`](https://github.com/zil-lang/zil/actions/runs/53295020293) Artifact `18463863360`；公开标签 `v0.10.0` 仍指向 `fd29a73` |
| **ZUI 工程升级** | ⏳ 本窗口未修改 `zil-lang/zui` |
