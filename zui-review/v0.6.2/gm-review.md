# ZUI v0.6.2　终态跨平台架构复审与开工前收口

> **评审基线**：`zil-lang/zil` `review-zui` @ [`976d9f0a55656fa8e848a13802b01e2f3f31d53b`](https://github.com/zil-lang/zil/tree/976d9f0a55656fa8e848a13802b01e2f3f31d53b/zui-review/v0.6.2)  
> **对照文档**：[设计正文](zui-design-v0.6.2.md) · [实施规划](zui-goal-v0.6.2.md) · [跨平台取舍](discussion.md)

## 总体结论

**v0.6.2 已达到终态跨平台中台的架构标准，无需要推翻重构的结构性缺陷，可以直接以此为工程基线开工。**

尤其认可相对 v0.6.1 补强的四项关键约束：
1. **单向平台依赖**（删除 Windows 模块后其他目标仍可独立构建，Linux 作为第二个原生消费者尽早揭露 Win32 假定）。
2. **五重生命周期彻底解耦**（`Root / HostView / InputSession / Surface / Device / Process`，含中文组字期间表面销毁 + 宿主换代恢复链路）。
3. **共享段落排版引擎 + 区分默认系统字体体验与固定字体包可复现回放**（避免盲目承诺跨端像素 100% 一致，同时防止断行与光标映射分叉）。
4. **渲染通道先表达附件内容读写需求（`Load / Clear / DiscardPrevious` + `Store / Discard` + 解析）**，再由各后端映射原生动作，同时兼顾移动端分块渲染与 3D 场景 HUD 叠画。

按终态架构逐层排雷后，仅剩 **4 处具体跨平台边界**值得在开工写共享接口时直接钉死（均为小范围契约补充，不推翻 v0.6.2，也不需要另开 v0.7 纸面轮次）：

---

## 仍可能导致跨平台返工的 4 处边界与直接修法

### 1. 弹层与右键菜单定位：用父相对 `PopupAnchor` 替代全局屏幕坐标（Wayland 必踩坑）

- **现状隐患**：[设计第 4.3 节](zui-design-v0.6.2.md#L323)说明“浮层按锚点、可用空间与安全区选择翻转、避让或缩小”，[规划表](zui-goal-v0.6.2.md#L58)也指出 Linux Wayland 不能假定拥有屏幕全局坐标。但当前未把“主表面内裁剪弹层”与“可溢出父窗口的宿主定位弹层”写进共享宿主契约。
- **跨平台反例**：
  - Win32 / macOS 桌面小窗口边缘的右键菜单或自动补全需要**溢出父窗口边界**；
  - Linux Wayland 禁止客户端传全局 `(screen_x, screen_y)`，必须通过 `xdg_positioner` 传递**相对父表面的锚点矩形 + 翻转/滑移/缩放策略**交由合成器定位；
  - Android / iOS / Web 画布 / 游戏 HUD 则只能限制在单一表面 `LayoutEnv` 内。
- **开工钉死方案**：
  - 共享层从第 1 天定义 `PopupAnchor { anchor_rect_in_parent, preferred_edge, align, fallback: Flip | Slide | Resize }`，**严禁共享控件或布局层出现屏幕全局坐标**。
  - 宿主声明 1 位能力 `PopupMode = InSurfaceOverlay | HostPositionedSubsurface`。后者下由 Wayland `xdg_positioner` / Win32 / AppKit 负责定位并回报实际布局矩形；前者下由共享布局在 `LayoutEnv` 内直接翻转避让。

### 2. 剪贴板、拖放与文件选择：从第 1 天采用“手势内发起 + 异步回执”契约（Wayland / Web / 移动端必踩坑）

- **现状隐患**：桌面实现极易在共享文本编辑器或控件里写出同步阻塞调用 `host.read_clipboard_text() -> String`。
- **跨平台反例**：
  - Linux Wayland 的剪贴板（`wl_data_offer.receive`）通过跨进程管道 FD 异步读取，同步读可能死锁或阻塞窗口线程；
  - Web `navigator.clipboard.readText()` 强制异步且必须在用户手势栈内发起；
  - iOS / Android 粘贴可能触发系统权限横幅或跨进程读取。
- **开工钉死方案**：
  - 共享宿主接口只提供**异步请求型** `request_clipboard(gesture_token, req_id)` / `request_file_pick(...)`，**禁止同步阻塞读剪贴板接口进入共享层**。
  - Win32 适配器可在当前同步阶段或下一微步立刻兑现回执；Wayland / Web / 移动端无缝走真正异步回执，并沿用既有 `(root_gen, session_gen, req_seq)` 验活与撤权机制。所有编辑控件写一次即可全端零重构。

### 3. 文字外部依赖瘦身：保留 `text` 统一边界，但首版慎用重型 ICU4C

- **现状隐患**：[规划第 2 节](zui-goal-v0.6.2.md#L49)把 **ICU4C** 列为 Unicode 分段与双向文本的首选。完全认同“段落/整形/光栅由共享层拥有、外部 ABI 隔离在 `text` 后面”，但实际工程落地时：
  - HarfBuzz（单文件聚合编译，纯 C ABI）与 FreeType（纯 C）都很轻量且易交叉编译；
  - **ICU4C 是庞大的 C++ 工程 + 数十 MB `icudt` 数据包**，对独立 ZIL 消费工程、Windows/Linux 交叉构建、游戏 HUD 嵌入与未来 Wasm 包体积都是最重的摩擦源。
- **务实替代顺序（不改任何 `text` 公开接口）**：
  - **默认核心（轻量零 C++ 巨兽）**：用**纯 ZIL 或极小纯 C 表驱动实现**覆盖 UAX #29（字素/词）、UAX #14（断行）、UAX #9（BiDi，如 SheenBidi 类轻量核）、UAX #24（脚本划分）+ **HarfBuzz + FreeType**；
  - **按需插拔**：仅当产品需要泰语/高棉语/老挝语等无空格字典断行或复杂本地化排序时，再通过同一 `UnicodeProvider` 接口可选接入 ICU4X 或裁剪版 ICU4C。

### 4. 分数 DPI 缩放下的物理像素对齐规则（Windows 125%/150%、Wayland 分数缩放、Android 2.625x）

- **现状隐患**：[设计第 4.6 节](zui-design-v0.6.2.md#L356)规定“默认以逻辑度量排版，设备像素对齐在绘制阶段处理”。
- **反例**：在 Windows 125%/150% 或 Wayland `wp-fractional-scale-v1` 下，若对每个元素的 `(x, y, w, h)` 各自独立取整，相邻两个色块之间会出现 **1 物理像素裂痕（hairline seam）**，且 1px 细线会随机跳成 1px / 2px。
- **开工钉死方案**：`LayoutEnv` 传入精确缩放比，绘制阶段对布局盒与边框统一按**父级累积物理边坐标取整**（`snap(x)`, `snap(x + w)` 再相减得物理宽度），而非独立对宽高取整。

---

## 最终决策建议

1. **不再开启 v0.7 纸面大改**：以上 4 项均是进入第 1–4 步编码时直接落在 `host` / `text` / `z2d` 接口里的具体守则，与 [v0.6.2 设计](zui-design-v0.6.2.md) 完全兼容。
2. **立即按 [zui-goal-v0.6.2.md](zui-goal-v0.6.2.md) 阶段 1 开工**：先建独立 ZIL 消费工程与单向模块依赖，Windows 独立窗口 + Linux 无窗消费者同跑同一套 `zui/core`、`layout`、`text`、`z2d` 软件呈现，落实表面解绑重绑无损存活。
