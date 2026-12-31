# ZUI v0.6.2　跨平台设计取舍与给 GM 的回复

[评审基线 95b81c5](https://github.com/zil-lang/zil/tree/95b81c57cef775620c3767a8ef26450d4b2bc23d/zui-review/v0.6.1) · [设计正文](zui-design-v0.6.2.md) · [实施规划](zui-goal-v0.6.2.md)

**判断标准是各端长期共存后，改一次业务行为、换一款 GPU、迁移一个编辑器分别要改哪里。** 系统调用分散在平台模块是合理成本。若改个光标移动规则要维护五套算法，或每个控件都要知道交换链寿命，边界就划错了。代码共享比例、后端行数和完成度百分比无法回答这些问题。

## 一　四项意见如何处理

| GM 提醒 | 核对 v0.6.1 后的判断 | v0.6.2 的决定 |
|---|---|---|
| 文本不能绑定 DirectWrite | [原第 5.1 节](../v0.6.1/zui-design-v0.6.1.md#L324-L328)列出了首个系统实现，段落决策归属不够明确 | 采纳共享排版方向。段落与坐标映射属于共享层，开放字体与受限字形服务通过同一结果合同接入。见 4.6 |
| 通道从设计时考虑移动设备 | [原第 6.1 节](../v0.6.1/zui-design-v0.6.1.md#L376-L398)已有访问声明和三种权限，仍缺保留旧值与解析结果的细则 | 共享计划描述内容需求，创建通道的一方决定合法实现。见 5.4、6.1 |
| 被动驱动、多指、表面热插拔与遮挡 | [原第 2.5 节](../v0.6.1/zui-design-v0.6.1.md#L196-L200)已有 `step` 与唤醒。新缺口是系统同步应答和独立寿命 | 采纳。分开宿主、输入端、呈现目标和设备。加入触控竞争、已消费边距、浮动遮挡与恢复流程。见 2.5、4.5、5.1、6.5 |
| 文本会话与语义隔离 | 原设计有编辑修订、语义来源和快照查询，缺少两侧交接规则 | 采纳。规定查询、写入、组字、批次、全量与增量恢复、动作身份。见 5.6–5.7 |

## 二　文字选共享排版，怎样兼顾系统体验

**在 A 与 B 之间选择 A 的核心路线。** 同一套段落实现服务 ZUI 的窗口、无窗、游戏和浏览器画布。默认可控字体用共享整形与光栅。系统字体访问、受限字体和彩色字形按需要由平台服务提供。网页原生 DOM 有自己的排版与语义所有者。这是长期分工。

- [Unicode 双向算法](https://www.unicode.org/reports/tr9/)、[断行](https://www.unicode.org/reports/tr14/)和[字素分段](https://www.unicode.org/reports/tr29/)解决三个不同问题。断行机会还要结合实际宽度和语言选出最终行。[HarfBuzz 官方说明](https://harfbuzz.github.io/what-harfbuzz-doesnt-do.html)明确双向处理等工作不归整形器。[ICU 分段与字典](https://unicode-org.github.io/icu/userguide/boundaryanalysis/)和[双向服务](https://unicode-org.github.io/icu/userguide/transforms/bidi.html)可以承担这部分工作。[FreeType 字形度量](https://freetype.org/freetype2/docs/glyphs/glyphs-3.html)说明像素网格微调会改变尺寸和推进量。只固定整形库仍可能换行不同。
- [DirectWrite](https://learn.microsoft.com/en-us/windows/win32/directwrite/text-formatting-and-layout) 提供整段布局能力。若先让每个平台独自换行，编辑器的命中、滚动锚点、截断与候选框都会跟着分叉。若每端都强制读出系统字体文件，又会撞上浏览器的[本地字体权限与支持范围](https://developer.mozilla.org/en-US/docs/Web/API/Local_Font_Access_API)。因此默认长期维护一条可移植排版路径，并允许对某一段使用受限服务。缺少必要映射时不可拼接另一套测量数据。
- **固定回放用输入清单约束可复现性。** 例如系统字体升级使一段汉字多出一行，默认界面应重新测量并恢复键锚点。对照回放则指出字体版本已变，优先使用指定字体包。若两端相同字形位置却只有边缘像素差异，比较光栅与合成路径。不能用截图容差掩盖断行差异，也不能从相同断行推出像素完全相同。

## 三　GPU 应共享哪些东西

[Impeller 的离线管线](https://github.com/flutter/flutter/blob/e5eacc246848e492a954bec951948ebe8d3c4619/engine/src/flutter/impeller/README.md#L120-L148)以 GLSL 为源。可借鉴的是构建期转换、反射和有限变体。受限 WGSL 是 ZUI 的选择，工具可行性见[上一轮 Tint、Naga 与 DXC 的来源](../v0.6.1/discussion.md#L79-L85)。不预设所有目标只需某个固定数量的管线，也不按估算的几千行后端代码做决定。

[Vulkan 的起始动作](https://docs.vulkan.org/refpages/latest/refpages/source/VkAttachmentLoadOp.html)允许不保留旧内容。[Metal](https://developer.apple.com/documentation/metal/setting-load-and-store-actions)有多采样解析及相应的存储选择。[WebGPU 规范](https://www.w3.org/TR/webgpu/#enumdef-gpuloadop)的起始动作只有 `load` 和 `clear`，结束可 `store` 或 `discard`。[D3D12 通道](https://github.com/microsoft/DirectX-Specs/blob/543cd41ff7da48db74c22e711fd391af0c589957/d3d/RenderPasses.md#L212-L234)限制通道内操作。故计划首先回答“哪一份结果还要被谁读”，后端再选动作。

**反例。** 游戏先画 3D 场景，再把同一目标交给 UI 混合透明 HUD。若 UI 为了节省移动端带宽而丢掉旧颜色，就会破坏整个背景。相反，透明组用到的临时模板若没有后继读者，可以丢弃。具体设备是否分块渲染只影响优化收益。已开通道、可安排通道前工作、完整帧图仍按三种授权处理。某个原生 API 有命令列表并不意味着任意宿主都能零拷贝导入。

## 四　平台服务必须保留的差异

- **循环与销毁。** [Flutter 的请求帧入口](https://api.flutter.dev/flutter/dart-ui/PlatformDispatcher/scheduleFrame.html)说明宿主可以按需调度。[Android 表面回调](https://developer.android.com/reference/android/view/SurfaceHolder.Callback)要求销毁回调返回前停止相关线程对该表面的访问。[进程生命周期](https://developer.android.com/guide/components/activities/process-lifecycle)说明系统杀进程时不保证调用销毁入口。由此前者需要明确停用与录制交接，后者需要事先保存可恢复的业务内容。
- **输入与遮挡。** [Android 多点输入](https://developer.android.com/develop/ui/views/touch-and-input/gestures/multi)区分指针 ID 和事件内索引。[Pointer Events](https://www.w3.org/TR/pointerevents3/)说明无悬停能力的触摸仍可能产生进入与兼容鼠标事件。[软键盘](https://developer.android.com/develop/ui/views/layout/sw-keyboard)、[Flutter 的视图遮挡](https://api.flutter.dev/flutter/dart-ui/FlutterView/viewInsets.html)与 [Apple 浮动键盘布局](https://developer.apple.com/documentation/uikit/uikeyboardlayoutguide)要求把内容范围、遮挡与已消费区域分开。窗口变化不能只传一个底部高度。
- **输入法。** [TSF 的锁协议](https://learn.microsoft.com/en-us/windows/win32/api/textstor/nf-textstor-itextstoreacp-requestlock)、[查询尚无布局的返回值](https://learn.microsoft.com/en-us/windows/win32/api/textstor/nf-textstor-itextstoreacp-gettextext)、[Android InputConnection](https://developer.android.com/reference/android/view/inputmethod/InputConnection)的嵌套批次与不同单位删除，以及 [UIKit 标记文本](https://developer.apple.com/documentation/uikit/uitextinput)都要求适配层理解各自协议。仅发一串键盘消息或全部延后到下一帧，会使系统查询落后于刚刚接受的编辑。
- **辅助技术。** [AccessKit 的树更新](https://github.com/AccessKit/accesskit/blob/e3d1bcfb7e71853f182666d8bd9d8c4cdc0bad63/accesskit/src/lib.rs#L3212-L3262)和[动作请求](https://github.com/AccessKit/accesskit/blob/e3d1bcfb7e71853f182666d8bd9d8c4cdc0bad63/accesskit/src/lib.rs#L3332-L3340)支持将语义数据和反向操作分开。[HTML 画布规范](https://html.spec.whatwg.org/multipage/canvas.html#the-canvas-element)说明交互区域要有相应的可聚焦表示。ZUI 增加绑定与快照依据，防止已复用的列表槽位接收旧请求。读屏操作不能依赖 GPU 截图。

## 五　评审结论的边界

本轮依据设计、官方 API、源代码和可推导反例划分责任。没有运行多端应用或声称设备性能。默认建议的 ICU4C、HarfBuzz、FreeType 是可替换的技术选型，公开组件不暴露其类型。ZIL 当前[支持环境](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/docs/guide/supported-language.md#L1-L5)与[实验性 Wasm 限制](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/docs/guide/build.md#L120-L135)决定实际交付范围，不能反推长期设计只需支持桌面。

给后续评审保留一个具体判断方法。假设要在一台不能提供系统字体文件、只能借已开通道、可随时撤销表面的设备上编辑中文。字体来源可以由应用提供，排版仍走共享层。没有动态上传机会则声明词表或能力限制，不能假装编辑文字已经可见。宿主撤销表面只终止相应呈现，替换输入连接才撤销旧输入权。一个反例若需要在检查器业务代码里出现平台特判，就值得回来修改边界。
