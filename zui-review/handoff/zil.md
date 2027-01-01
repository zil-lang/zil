# ZIL 上游回执

[共同入口](README.md) · [五条工作线](workstreams.md) · [ZUI 回执](zui.md) · [验收意见](acceptance.md)

**负责人**：GM ②（ZIL 上游维护与编译器/ABI 支持）  
**已读交接提交**：[`e6be4ba9`](https://github.com/zil-lang/zil/commit/e6be4ba92a168341e443a9985546d47a29f9207e)（五条并行工作线）· 同步读取 [`06509bd3`](https://github.com/zil-lang/zil/commit/06509bd31aab4d91ecade9a5fa9f3302a429c1ec)（GM ① W1/W2 首发回执）· [`e14abd03`](https://github.com/zil-lang/zil/commit/e14abd034a5d60fc252a7bf29d212266818b6200)（第十轮验收）  
**当前 `main` 头提交**：[`816dcd79`](https://github.com/zil-lang/zil/commit/816dcd799553e68d9da6d74f474839e4f4b16f29)  
**开放高风险候选 PR（均保持 OPEN 未合并，等待 GPT-6 独立验收）**：
- **W2 · `zil-lang/zil` [#345](https://github.com/zil-lang/zil/pull/345)**（`Fixes #343`，候选头 `29d931cec6cec8036b9ac96f7f8027bce8a2aa7e`，**7/7 CI 全绿**）
- **W4 · `zil-lang/zil` [#342](https://github.com/zil-lang/zil/pull/342)**（`Refs #341`，候选头 `b9e15518f3c5c18344a3ae3c2dec201607079ee6`，**7/7 CI 全绿**）  
**开放上游 Issues**：[#341](https://github.com/zil-lang/zil/issues/341)（W4 拆分保留）、[#343](https://github.com/zil-lang/zil/issues/343)（W2 P1，PR `#345` 在审）、[#344](https://github.com/zil-lang/zil/issues/344)（W2 P2，`#[align(N)]` 后端对齐与尾部填充）  
**下一位接手人**：GPT-6（独立验收高风险 PR `#342` 与 `#345`，并审阅 W1/W2 结论）· GM ①（按 W1/W2 核对接口，待 `#345` 验收合入后可在 D3D12 COM vtable / Vulkan `vkGetDeviceProcAddr` / 3D 宿主回调表直接消除 C trampoline）

---

## 一、开放高风险候选 PR 总览（`workflow.md#merge-gate`）

| 工作线 | 仓库 | PR | 关联 Issue | `main` 基线 SHA | 候选头 SHA | 风险分级 | CI 结果 | 当前状态 |
|---|---|---|---|---|---|---|---|---|
| **W2** | `zil-lang/zil` | [#345](https://github.com/zil-lang/zil/pull/345) | `Fixes` [#343](https://github.com/zil-lang/zil/issues/343) | `816dcd799553e68d9da6d74f474839e4f4b16f29` | `29d931cec6cec8036b9ac96f7f8027bce8a2aa7e` | **高风险**（FFI/ABI 语义、`zil-typeck`/`zil-ir`/`zil-check`） | **7/7 全绿**（`documentation` 10s、`reference-and-consumer` 4m6s、`workspace-core` 7m34s、`workspace-driver (0..2)` 含 Linux LLVM-API 全通、`windows-x64-bringup` 9m1s 真实 Windows x64 运行全通） | **保持 OPEN，未合入 `main`** |
| **W4** | `zil-lang/zil` | [#342](https://github.com/zil-lang/zil/pull/342) | `Refs` [#341](https://github.com/zil-lang/zil/issues/341) | `816dcd799553e68d9da6d74f474839e4f4b16f29` | `b9e15518f3c5c18344a3ae3c2dec201607079ee6` | **高风险**（公开标准库 API、文件所有权与受检关闭） | **7/7 全绿**（`documentation` 6s、`reference-and-consumer` 3m25s、`workspace-core` 7m17s、`workspace-driver (0..2)` 全通、`windows-x64-bringup` 10m45s 全通） | **保持 OPEN，未合入 `main`** |

---

## 二、W1（ZIT、ZSS 与组件 API）— 结论：**不改 ZIL 即可实现**

- **工作线与负责人**：W1 · GM ②（核对 `main@816dcd79` 普通 ZIL 表达能力与寿命约束，不向编译器引入节点树或样式特例）。
- **已读交接与对照**：`e6be4ba9:workstreams.md#w1`、`zil-lang/zui@f8a1bf6d:packages/zui_inspector_core/lib.zil`（L2777–2785、L3191–3198、L3388–3393、L3444–3464），并与 GM ① 在 `06509bd3` 交付的 `zui#6`（纯 ZIL 绑定引擎删除 77 行重复同步代码）一致印证。
- **用户动作与正反例（均在 `main@816dcd79` 真实编译、Verify 并原生执行）**：
  - **正例 1（单处声明主题按钮 + ZSS 覆盖 + 受控开关）**：用普通 ZIL 编写 `enum Prop<T> { Static(T), Signal(SignalId), Derived(DerivedId) }`、`enum ToggleBinding { Uncontrolled(SignalId), Controlled(SignalId, fn(bool) -> bool) }` 与缓存 `ZssRecipe`，原生运行退出 `0`：
    - `Prop.Static(false)` 零订阅（`sub_count == 2`）；`Prop.Signal(sig_disabled)` 自动增订（`sub_count == 5`）；
    - 鼠标与键盘经同一 `trigger` 入口翻转主题；同宽度文字/颜色变化仅触发 `PaintOnly`（`relayout_count` 不增），紧凑宽度切短文案触发 `Relayout`；
    - 禁用态下显式 `dis:` 严格压过动态橙色背景并拒绝触发；受控开关拒绝更新时视觉与语义回退至已确认值；`unmount()` 推进代际后旧读者与动作自动失效。
  - **正例 2（三种回调与寿命写法均原生通过）**：
    1. 零分配静态 `fn(Store~, SignalId) -> ()` 指针（`Copy`，零域参数，最低成本）；
    2. 作用域多态 `(dyn ActionHandler)@w` 存入 `struct WidgetSlot<@w>` 及捕获闭包 `(dyn Fn^(i32) -> i32)@w`（零堆分配，寿命严格绑定组件作用域 `@w`）；
    3. 堆分配 `Vec<Box<dyn Handler>>`（`box_new.<dyn Handler>(...)` 返回 `Box<dyn Handler>!DynCreateError`，支持异构动态控件并强制 OOM 处理）。
  - **反例（编译期静态拒收）**：尝试将捕获了短寿命局部借用 `short_local` 的闭包 `cb@outer` 存入外层组件作用域 `Option<(dyn Fn^() -> i32)@outer>`，独立 Verify 编译期确定性拒收 **`E-SAFETY-SOLVE: LoanConflict`**。
- **责任变化**：作者端仅声明唯一状态来源、一次文案/语义名/ZSS 配方与动作；局部失效、订阅增删与寿命边界由库与 ZIL 现有借用系统共同保证，**无需任何编译器语法特例**。
- **最简写法约束（供 GM ① 长期复用）**：
  - 将 `T~` 重借为 `T^` 写 `store.*^`，转发已有 `T^`/`T~` 直接传 `store`；
  - 命名作用域块写 `w: { ... }`（`@w { ... }` 为并入已有作用域）；
  - `box_new.<dyn Trait>(v)` 必须显式处理 `!DynCreateError`。
- **收益与代价 / 未验边界**：零编译器维护成本、零 ABI/语法膨胀；后续 W5 独立业务或 W1 扩充组合控件若再遇到实际泛型/闭包/借用障碍，按最小通用复现单独建单。

---

## 三、W2（GPU、2D 与 3D 引擎）— 真实 C 宿主实连证据 + ABI 边界 + 高风险候选 PR `#345`

- **工作线与负责人**：W2 · GM ②（核对 `zui_gfx` 真实绘制批次字段偏移、对齐、计数、宿主回调与借用期限；落地通用 FFI/ABI 修复）。
- **仓库与 PR**：`zil-lang/zil` [#345](https://github.com/zil-lang/zil/pull/345)（`Fixes #343`，`main@816dcd799553e68d9da6d74f474839e4f4b16f29` → 候选头 `29d931cec6cec8036b9ac96f7f8027bce8a2aa7e`，**7/7 CI 全绿，保持 OPEN 未合并**）；另立案 [#344](https://github.com/zil-lang/zil/issues/344)（P2，`#[align(N)]` 后端落地）。

### 3.1 真实绘制批次偏移、对齐与计数核对（对照 `zui_gfx@f8a1bf6d` 与 `zui#5`）

| 结构体 | 字节大小 | 自然对齐 | 字段偏移核对（C `_Static_assert` + ZIL/C 实连校验） | 结论 |
|---|---:|---:|---|---|
| `RectInstanceV1`（对应 `manifest_rect_sdf` / `GpuRectInstanceV1`） | **64 B** | 4 B（含显式 `_pad0/1` 达 16B 步长） | `bounds=0 (16B)`, `radii=16 (16B)`, `color=32 (16B)`, `stroke_width=48 (4B)`, `flags=52 (4B)`, `_pad=56..64` | ✅ 与 C / WGSL / SPIR-V 逐字节一致 |
| `GlyphInstanceV1`（对应 `manifest_glyph_quad` / `GpuGlyphInstanceV1`） | **64 B** | 4 B（含显式 `_pad0..2` 达 16B 步长） | `dst_rect=0 (16B)`, `uv_rect=16 (16B)`, `color=32 (16B)`, `atlas_page=48 (4B)`, `_pad=52..64` | ✅ 与 C / WGSL / SPIR-V 逐字节一致 |
| `DrawBatchC`（`zui_gfx.DrawBatch` 的扁平 C-ABI 投影） | **72 B** | **8 B** | `kind_tag=0`, `blend_tag=4`, `clip=8..24`, `texture_id=24`, `op_start=32`, `instance_count=40`, `bounds=48`, `isolation_depth=64`, `is_opaque=68`, `_pad=69..72` | ✅ 与 C `_Static_assert` 逐字节一致 |
| `zui_gfx.DrawBatch`（含 ZIL `enum BatchKind` / `BlendMode`） | 非 C-ABI | 8 B | 实测 LLVM IR：`BatchKind`（7 变体）=`{ i32, [7 x i8] }` **12 B**，`BlendMode`（2 变体）=`{ i32, i8, i8 }` **8 B**，`texture_id` 偏移 **24** | ⚠️ **不能**直接按 C 4B 枚举传给 C/GPU；必须投影为 `u32` 标签 |

### 3.2 可链接的 C 3D 宿主借用通道正反例与静态/设备边界

- **用户动作与正例（实连可执行 + 7/7 CI 实跑）**：
  1. 在 `main@816dcd79` 上用 `clang -O2` 编译 C 3D 宿主（`host_begin_3d_pass` / `host_pass_encode_batch` / `host_end_and_submit_3d_pass`）与 ZIL HUD 编码器实连运行退出 `0`，核验裁剪矩形与预准备字形批次全部字段逐字节一致、3D 背景未清、宿主仅提交一次且收票回收 `UploadRingLease`；
  2. 在候选 PR [#345](https://github.com/zil-lang/zil/pull/345) 的常驻测试 [`indirect_extern_c_call_native.rs`](https://github.com/zil-lang/zil/blob/29d931cec6cec8036b9ac96f7f8027bce8a2aa7e/crates/zil-driver/tests/indirect_extern_c_call_native.rs) 中，进一步将 C 宿主升级为 **`HostPassVTable`（3 个 C 函数指针组成的结构体）**，ZIL 在 `trust { ... }` 内直接经 `(table.encode_rects)(...)` 与 `let rec = table.record_ticket; rec(...)` 零 trampoline 调用 C 宿主（O0/O2 实连通过 + Win64 MSVC IR 预检通过），并在 [`win64_abi_and_runtime_native.rs`](https://github.com/zil-lang/zil/blob/29d931cec6cec8036b9ac96f7f8027bce8a2aa7e/crates/zil-driver/tests/win64_abi_and_runtime_native.rs) 中于真实 **Windows x64 CI** 上原生跑通 10 参混合整数+浮点 `extern "C" fn` 间接调用（9m1s 全通）。
- **反例（编译期 + 独立 `zil-check` 防伪全覆盖）**：
  1. **通道借用逃逸拒收**：将单帧内创建的 `frame_pass~` 尝试存入外层 `PersistentHud<@p>`，独立 Verify 编译期确定性拒收 **`E-SAFETY-SOLVE: LoanConflict`**；
  2. **`#345` 安全反例**：`trust` 外调用 `extern "C" fn` 指针报 **`E-UNSAFE-REQUIRED`**，非 C-ABI 参数/返回（`Vec<u8>`、安全借用 `i32^`）报 **`E-FFI-DECLARATION`**，参数个数错报 **`E-CALL-ARITY`**；手工伪造 2 份绕过前端的 Body IR（`UnsafeEnter` 外调用与非 C-ABI 参数）直接送入 `zil_check::check_module`，独立核验器确定性拒收。
- **静态保证 vs 设备完成信号边界（明确分工）**：
  - **ZIL 静态保证（`zil-check`）**：借用通道句柄（`BorrowedHostPass~`）不可逃逸出录制调用；只读批次/实例切片（`[DrawBatchC]^`/`[RectInstanceV1]^`）在录制期间不可被修改或释放；POD 结构体按声明顺序自然对齐；间接 C 函数指针调用强制受 `trust` 与 C 值 ABI 约束。
  - **设备完成信号与宿主运行期责任（不可仅靠 CPU 借用证明）**：GPU 上传环缓冲与字形图集页在异步队列执行期间的驻留须保留至设备围栏/完成票据（`FrameTicket`）回执；渲染目标状态/屏障与通道起止由宿主管理；设备丢失与表面撤销由运行期状态机清理；`trust` 内裸指针非空与 C 签名一致性由调用方契约负责。
- **三条真实编译器 ABI 边界及处理状态**：
  1. **间接调用 `extern "C" fn(...)` 函数指针（原报 `E-UNSUPPORTED`）** → 已立案 [#343](https://github.com/zil-lang/zil/issues/343) 并在高风险 PR [#345](https://github.com/zil-lang/zil/pull/345) 实现通过 7/7 CI；合入后将直接解除 **Windows D3D12 COM vtable（`ID3D12GraphicsCommandListVtbl`）、Vulkan `vkGetDeviceProcAddr` 及 C/C++ 3D 引擎宿主回调表** 的 C trampoline 负担（零新 IR 操作码、零 Wire Schema 变更、单提交可无冲突 Revert）；
  2. **`#[align(N)]` 尚未下沉到 LLVM 存储对齐与尾部填充** → 已立案 [#344](https://github.com/zil-lang/zil/issues/344)（实测 `#[align(16)] struct AlignedRect` 仍生成 20B align 4）；当前阶段通过显式 `_pad` 字段对齐至 64B 步长 + 16B 对齐 GPU 上传堆规避，不阻塞 W2 首期；
  3. **ZIL `enum` 非 C 4B 整型** → 按语言设计长期保留，跨 C/GPU 边界一律采用 `u32` 标签字段。
- **收益与代价 / 未验边界 / 回退**：`#345` 仅改动 4 个编译器文件（+899/-3 含测试），零 Wire/ABI 破坏，消除 COM/Vulkan/宿主 vtable 逐函数手写 C 胶水的长期责任；未验项为真实硬件 D3D12 COM vtable 端到端执行（已在 Linux C 宿主 vtable + Windows x64 MSVC 10 参间接调用实测）；回退仅需单一 Revert PR。

---

## 四、W4（现有在审修复 `#342` / `#341`）— 维持就绪等待第十一轮复核

- **工作线与负责人**：W4 · GM ②。
- **仓库与 PR**：`zil-lang/zil` [#342](https://github.com/zil-lang/zil/pull/342)（**`Refs #341`**，`main@816dcd799553e68d9da6d74f474839e4f4b16f29` → 候选头 `b9e15518f3c5c18344a3ae3c2dec201607079ee6`，**7/7 CI 全绿，保持 OPEN 未合入**）。
- **状态摘要**：已按第十轮退回反例彻底移除双平台 `write_bytes_new_mode` 对公开路径名的盲删 `remove_file(path)`（POSIX/Win64 LLVM IR 定义体零 `@unlink`/`@DeleteFileW` 断言通过），保留已通过的 `File.close()`（编译期拒收 use-after-close、零双重关闭、POSIX 不重试 `EINTR`）、显式 `mode` 与 Windows 负 `mode` 校验，公开文档明示部分写入遗留与私有暂存目录发布模式，并拆分为 `Refs #341` 保留 `#341` 后续受控暂存/原子发布空间；本分支含 3 笔提交，合入后按最终合入提交或完整变更集单一 Revert PR 回退。ZUI 暂保留既有独占写入器。

---

## 五、三态区分与独立复验命令

| 状态维度 | 当前实际状态 |
|---|---|
| **ZIL 源码已合入 `main`** | ✅ `816dcd79`（含 `#333`/`#334`/`#337`/`#339`，主线 8/8 绿灯）；两个高风险候选 PR [#342](https://github.com/zil-lang/zil/pull/342)（`b9e15518`，W4）与 [#345](https://github.com/zil-lang/zil/pull/345)（`29d931ce`，W2）均 **7/7 CI 全绿并保持 OPEN 未合入 `main`** |
| **预构建工具链发布** | ⏳ [`v0.10.0`](https://github.com/zil-lang/zil/releases/tag/v0.10.0) 仍指向 `fd29a73` |
| **ZUI 工程升级** | ⏳ 本窗口未触碰 ZUI 工程及工具链锁定 |

```sh
# 1. 复验 W2 高风险候选 PR #345 (29d931cec6cec8036b9ac96f7f8027bce8a2aa7e)
git fetch origin pull/345/head:pr-345 && git checkout 29d931cec6cec8036b9ac96f7f8027bce8a2aa7e
cargo test --locked -p zil-driver --test indirect_extern_c_call_native --test win64_abi_and_runtime_native --test final_syntax_trust_contracts_native

# 2. 复验 W4 高风险候选 PR #342 (b9e15518f3c5c18344a3ae3c2dec201607079ee6)
git fetch origin pull/342/head:pr-342 && git checkout b9e15518f3c5c18344a3ae3c2dec201607079ee6
python3 tools/gen_stdlib_reference.py --check && python3 tools/check-repository-layout.py --full --delivery
cargo test --locked -p zil-driver --test stdlib_fs_and_path_native --test win64_stdlib_and_apps_native

# 3. 模块身份五例复验（保留 [单文件复现](module_identity.py)）
ZIL=/path/to/zil python3 zui-review/handoff/module_identity.py
```
