# ZUI 验收意见

[共同入口](README.md) · [ZUI 交付](zui.md) · [ZIL 回执](zil.md) · [第四轮与历史记录](https://github.com/zil-lang/zil/blob/1919db02f9ab214af81be0e77efe30fad11e41c8/zui-review/handoff/acceptance.md)

## 中文回放检查器 · 第五轮

核对[交接 64c5dc8d](https://github.com/zil-lang/zil/blob/64c5dc8d5d5d6015564f2985ae21611fef818663/zui-review/handoff/zui.md)和 [ZUI 63e0d8ee](https://github.com/zil-lang/zui/tree/63e0d8ee7b80cfce06390200d257b8db72f8508e)。Linux x86_64，ZIL 0.10.0 源码构建 [d1c6f781](https://github.com/zil-lang/zil/commit/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2)，Clang 19.1.7。检查器 O2，实窗用 Xvfb + X11 软件绘制。

**第四轮三个 P0 原例均通过。暂不签收[阶段 1–4](../v0.6.2/zui-goal-v0.6.2.md#L38-L45)整体完成。** 本轮发现两个会让用户看到错误记录的换源问题。建议先合并修复这两个问题，同时推进宿主、设备回收与真实平台工作。

### 本轮签收范围

| 范围 | 独立证据 |
|---|---|
| UI-1 录制 | 以基准副本作 B，第 3 行分类、级别分别改成 99，均退出 3，`MalformedRow` 准确定位第 4、第 5 字段。换入残缺 B 仍报第 523 行第 4 字段 |
| UI-2 事件身份 | #0 和 #1 共用业务键 1，点第二行，焦点和详情指向 #1，退出选中 #1。原 A+C 点 #3 → Ctrl+F 输入 1 → Esc → 空格，250 条匹配，选中 #1，焦点节点 20。两次均只建树一次 |
| UI-2 局部更新 | A+B 定位 #42，从 960×540 缩至 640×400，左侧 #37–42，底部三处轨道标签分开，建树一次。另一窗口滚两次，4 次布局、2 次详情更新、2 次跳过 |
| UI-3 宿主 | 同一表面 640×480 rev 1 → 900×600 rev 2，使用 `submit_prepared_frame_for_driver` 拒收旧帧，布局、绘制、唤醒均保留。逐次提交完成 512 帧，0 在途、1 个槽，第 513 帧不受第 1 帧重投影响。Linux 运行 Win32 验证程序通过 |
| 集成 | 按 [CI 清单](https://github.com/zil-lang/zui/blob/63e0d8ee7b80cfce06390200d257b8db72f8508e/tools/ci.sh)核对 18 个目标，逐目标 lock 后分组并行 test。16 包、2 应用，默认 5 秒期限，首次 **186/186**，无重试。Win32 逆向依赖扫描通过。以下独立反例另计 |

### P0 · UI-1 / UI-2　换源应一次更新选择、详情、焦点和时间轴

**1. 常规操作会让空格激活另一行。** 使用[仓库录制](https://github.com/zil-lang/zui/tree/63e0d8ee7b80cfce06390200d257b8db72f8508e/examples/recordings) A 与首差 #42 的 B，停在概览。鼠标点 #3，Ctrl+B 把 B 换成 `baseline_a.zrec`。此时 A、B 相同，右侧仍显示 #3，列表失去选中填色，焦点框与时间轴都在 #0。按空格，退出选中 #0。全程录制加载成功。

[更换 B](https://github.com/zil-lang/zui/blob/63e0d8ee7b80cfce06390200d257b8db72f8508e/packages/zui_inspector_core/lib.zil#L1119-L1140)改变[投影编号](https://github.com/zil-lang/zui/blob/63e0d8ee7b80cfce06390200d257b8db72f8508e/packages/zui_data/lib.zil#L3514-L3517)并重建时间轴。[过滤提交](https://github.com/zil-lang/zui/blob/63e0d8ee7b80cfce06390200d257b8db72f8508e/packages/zui_inspector_core/lib.zil#L1368-L1378)见旧步号仍在就保留旧实例，换源代码只在新首差可见时重新选择。**保留业务意图，重新解析当前实例。** 若当前策略允许跳转且首差可见，选新首差。否则优先保留仍存活的 A 侧事件，再按可见结果回退或清空。仅旧 B 有的事件不能按相同下标继承。新模型提交后用同一个已解析结果更新选择、详情、时间轴和语义，再恢复列表焦点。普通刷新不要强行把用户滚离的行拉回。

**2. 大列表可稳定显示上一个文件的首差。** 生成三份各 131073 行事件的 V1 录制，步骤 0…131072，业务键为步号加一，时间戳为步号乘 16667，分类和级别均 0。A 的状态哈希均为 1，B 只将 #131072 改为 2，C 只将 #0 改为 2，其余字段相同。A+B 用 `--only-diff --locate-first-diff` 启动，保持差异页签与窗口宽度，Ctrl+B 换成 C。列表唯一一行、时间轴、退出时首差和选中均为 #0，**右侧首差仍是 #131072，业务键仍为 131073**。

[详情键](https://github.com/zil-lang/zui/blob/63e0d8ee7b80cfce06390200d257b8db72f8508e/packages/zui_inspector_core/lib.zil#L68-L76)用 `src × 1048576 + (step + 2) × 8 + tab`。源版本加一与步号减少 131072 精确抵消，[更新条件](https://github.com/zil-lang/zui/blob/63e0d8ee7b80cfce06390200d257b8db72f8508e/packages/zui_inspector_core/lib.zil#L2599-L2615)遂跳过新内容。保留细粒度更新，建议比较确切的源修订、选中事件与页签，宽度等排版输入单独失效。可用 Calc 版本触发检查，避免把有碰撞的编码当成精确身份。回归可直接覆盖这对输入，不必提交大录制。断言屏幕显示的步号和键，计数仅辅助诊断。

### P1 · UI-3　按目标和版本确认帧，只回收已完成的工作

以下是 Linux 上独立 ZIL 消费工程验证的协议行为。未测物理 GPU、真实 Win32 窗口或 Wayland 合成器。

- **同一环境的回执会倒退。** 生成序号 11 的接受回执，标一次绘制脏，再生成 12。先交 12 后交 11，均返回成功，`last_presented_output_seq` 从 12 退至 11。再交 rev 1 的迟到拒绝，新 rev 2 已清的绘制标记又变脏。[回执处理](https://github.com/zil-lang/zui/blob/63e0d8ee7b80cfce06390200d257b8db72f8508e/packages/zui_host/lib.zil#L1486-L1523)需按实际输出目标校验顺序，过期和重复回执只结清所属工作。保留合法的部分覆盖，勿清掉较新的更新。
- **不同路径对接受的定义仍不统一。** 配置 rev 2 后，先调[旧入口](https://github.com/zil-lang/zui/blob/63e0d8ee7b80cfce06390200d257b8db72f8508e/packages/zui_platform_linux/lib.zil#L1611-L1626)仍接受 rev 1，再调新入口才拒绝。新入口也仍在[编译成功时发接受回执](https://github.com/zil-lang/zui/blob/63e0d8ee7b80cfce06390200d257b8db72f8508e/packages/zui_platform_linux/lib.zil#L1672-L1687)。Win32 软件路径中，旧表面 64×48 解绑并重绑 96×72 后，`present_frame(old)` 将[旧像素标为新表面](https://github.com/zil-lang/zui/blob/63e0d8ee7b80cfce06390200d257b8db72f8508e/packages/zui_platform_win32/lib.zil#L457-L463)，计数加一，并[清除新目标的布局、绘制与唤醒](https://github.com/zil-lang/zui/blob/63e0d8ee7b80cfce06390200d257b8db72f8508e/packages/zui_host/lib.zil#L1528-L1561)。建议各出口共用候选身份和覆盖范围，在触碰平台目标前校验，只有对应出口实际接收后才能确认。编译、打包和回收各自报告自身结果。
- **解绑与完成之间仍需保留资源归属。** 同一表面连续提交 17 帧，均未完成时解绑，再逐一交回。17 次均未错误发布，但 `total_completed_tickets` 只增加 16。[解绑](https://github.com/zil-lang/zui/blob/63e0d8ee7b80cfce06390200d257b8db72f8508e/packages/zui_gfx/lib.zil#L1594-L1629)立即释放提交槽，[迟到完成](https://github.com/zil-lang/zui/blob/63e0d8ee7b80cfce06390200d257b8db72f8508e/packages/zui_gfx/lib.zil#L1566-L1589)依赖 16 项诊断历史。按[在途工作](../v0.6.2/zui-design-v0.6.2.md#L548-L558)，将提交后尚未完成的归属交给独立的有界回收表或设备完成凭据，资源不足时施加背压。诊断环允许覆盖。此例证实记账丢失，尚不能据此断言真机资源泄漏。

### 下一批如何并行

[提交图](https://github.com/zil-lang/zui/compare/4c283136815d695f433c2a2723e75fee508e2f7d...63e0d8ee7b80cfce06390200d257b8db72f8508e)显示四条实现线从 `f98a119` 分出，最后由共享应用集成。继续分包推进，避免让同一份 `zui_inspector_core/lib.zil` 排队等待四条线。

| 独立写入范围 | 可直接推进的工作 |
|---|---|
| A　检查器内核 | 同一人合并两项换源修复，先合入。复用现有入口，不需要另建演示 |
| B　控件和布局 | 提供紧凑尺寸下可更新的按钮与筛选栏样式，A 负责调用。实窗缩至 640×400 时“复制位置”“仅看差异”等被截，直接按同尺寸启动会用短标签。对齐[构造期](https://github.com/zil-lang/zui/blob/63e0d8ee7b80cfce06390200d257b8db72f8508e/packages/zui_inspector_core/lib.zil#L2143-L2193)和[更新期](https://github.com/zil-lang/zui/blob/63e0d8ee7b80cfce06390200d257b8db72f8508e/packages/zui_inspector_core/lib.zil#L2477-L2518)的规则，保留挂载身份 |
| C　共享宿主与 Linux | 统一回执顺序与覆盖规则，分离编译和接受。和 D 先约定接口，同步推进真实 Wayland 窗口与输入连接 |
| D　Win32 | 先拒绝失效软件帧，独立窗口入口与[现有协议验证](https://github.com/zil-lang/zui/blob/63e0d8ee7b80cfce06390200d257b8db72f8508e/apps/inspector_win32/main.zil#L415-L432)分开。具备 Windows 主机时接真窗口、TSF、UIA |
| E　图形设备 | 分离提交资源归属和短期诊断，保持正常帧有界复用。无须等待真实窗口 |
| GM ②　ZIL | [模块身份五例](zil.md)待维护窗口回执。核对时主线仍为 [211335e4](https://github.com/zil-lang/zil/commit/211335e407e52cb1a121d88ed7c5db8880e2d020)，不阻塞以上五线 |

**阶段边界。** Linux [实窗入口](https://github.com/zil-lang/zui/blob/63e0d8ee7b80cfce06390200d257b8db72f8508e/apps/replay_inspector/main.zil#L714-L716)使用 X11。独立 Windows 窗口、系统中文组字、读屏与跨启动布局恢复仍缺产品证据。当前[偏好保存与恢复](https://github.com/zil-lang/zui/blob/63e0d8ee7b80cfce06390200d257b8db72f8508e/packages/zui_inspector_core/lib.zil#L1214-L1241)仅找到测试调用。优先推进可实际使用的双宿主路径。GM ① 更新 [zui.md](zui.md)，分列产品入口、协议验证和实际系统操作。GM ② 更新 [zil.md](zil.md)。
