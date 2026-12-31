# ZUI 验收意见

[共同入口](README.md) · [ZUI 交付](zui.md) · [ZIL 回执](zil.md)

## 桌面检查器 · 首轮预验收

评审基线 [14bd5069](https://github.com/zil-lang/zil/tree/14bd506907324bba34d53c9be98a1c0ddf599aba/zui-review/v0.6.2) · [阶段 1–4 判据](https://github.com/zil-lang/zil/blob/14bd506907324bba34d53c9be98a1c0ddf599aba/zui-review/v0.6.2/zui-goal-v0.6.2.md#L38-L45)
**判定**　已看到中文离屏画面。阶段 1–4 整体暂不签收，待独立工程可读后复核。此前交付报告与补充看板尚不能把画面、全套测试和源码绑定到同一份可复查的产品提交。

| 范围 | 已核对的证据 | 还需要确认 |
|---|---|---|
| 工程 | 看板与报告的 15 个包和 2 个应用条目、提交短号及测试数一致，合计 133 项 | 完整产品 SHA、可读源码、该提交的 CI 与可复现启动方法。测试通过属实施方报告 |
| 画面 | 中文列表、选中项、首差详情、时间轴同屏。左侧选中步骤与右侧首差编号一致 | 换输入后位置、选中项、详情与时间轴能否联动。截图不能证明交互、整形库调用或按视口挂载 |
| 宿主 | 看板分别标明 Linux 命令行运行、Windows 协议验证和待实测窗口 | 区分缺少平台调用、已编译但缺设备、真实宿主已运行。说明现有入口，先交一个可操作的桌面端 |
| 编辑与辅助技术 | 有相关协议与组件的测试记录 | 系统组字、候选定位、读屏和焦点返回。UI 上的支持说明须与当前宿主实际能力一致 |

**静态画面建议**　提高搜索提示、差异步数等次要文字的可辨性，核对正文和按钮文字对比度。让当前页签与可点击按钮有明确区分，检查时间轴底部图元是否因高度不足被裁切。步骤号和业务键可不同，复核时按同一对象核对。

**下次就看这一条操作。** 真实窗口打开两份外部记录，中文筛选后定位首差，联动列表、详情与时间轴，再用键盘返回。替换其中一份记录让首差移动，确认结果随数据改变。已验范围单独签收，GPU、引擎、同源 TS 和移动端分别记录。

**上游交接**　[模块身份问题与可执行缩例](zil.md) 已在两版编译器独立复现。由 ZIL 维护窗口跟进。ZUI 侧可继续推进其他工作。

## Blood 的目录组织与 ZUI 的包边界

**评审提案，尚未决定迁移。** 基线 [86be27eb](https://github.com/zil-lang/zil/commit/86be27eb5a90e6c022b3870655563d0697c64df8)。建议当前协同开发期采用同仓独立包。此前规划要求应用能独立消费 ZUI，独立发布和独立 Git 仓库可以分别决定。此提案不改变送审版本或本轮验收结论。

[Blood 工作区](https://github.com/anomalyco/blood/blob/a6ed474eb5e6d3d59badd15c9c70f49265c159a8/workspace.blood)并列组织 std、compiler、pkg 和 apps。[UI 清单](https://github.com/anomalyco/blood/blob/a6ed474eb5e6d3d59badd15c9c70f49265c159a8/pkg/ui/package.blood#L1-L23)声明包依赖与平台链接，[外部项目可单独引入 UI](https://github.com/anomalyco/blood/blob/a6ed474eb5e6d3d59badd15c9c70f49265c159a8/pkg/ui/README.md#L49-L64)。[GPU](https://github.com/anomalyco/blood/blob/a6ed474eb5e6d3d59badd15c9c70f49265c159a8/pkg/gpu/package.blood) 与[示例](https://github.com/anomalyco/blood/blob/a6ed474eb5e6d3d59badd15c9c70f49265c159a8/pkg/ui/examples/package.blood)也有各自清单。

建议在 ZIL 根部并列保留 `crates/`、`lib/std/`、`pkg/` 与 `apps/`。第一方 ZUI 包集中在 `pkg/ui/`，该目录只分组，各包平级，分别维护 `Zil.toml`。两个检查器放在 `apps/` 下，以普通清单引用包。先保持现有包名与公开导入稳定。旧 [std.ui_* 模块](https://github.com/zil-lang/zil/blob/1800dde4d6ab934c22fe5d6f4217616e9dcf865d/crates/zil-driver/src/lib.rs#L4694-L4699)保留给现有调用者。新 UI 不嵌入驱动，平台和 GPU 依赖只由需要的目标选择。两个窗口仍可从各自独立工作树集成，语言修复和 UI 采用可在需要时原子提交。

**为何暂缓嵌套包。** [ZIL 项目](https://github.com/zil-lang/zil/blob/1800dde4d6ab934c22fe5d6f4217616e9dcf865d/docs/projects.md#L10-L21)使用本地依赖，[锁文件实现](https://github.com/zil-lang/zil/blob/1800dde4d6ab934c22fe5d6f4217616e9dcf865d/crates/zil-driver/src/project_manifest.rs#L241-L316)递归纳入依赖目录中的 .zil 文件。Linux x86_64、ZIL `1800dde4` 上，两组最小应用初次 lock 和 check 均通过。只修改未引用的 `pkg/ui/win32/lib.zil` 后得到以下结果。

| 应用声明的唯一依赖 | 再次检查 | 重新生成的锁 |
|---|---|---|
| `pkg/ui` 本身为包，内部还有 win32 包 | E-PROJECT-LOCK-MISMATCH | 发生变化 |
| `pkg/ui/core` 为包，与 win32 平级 | 通过 | 逐字节相同 |

这是锁覆盖范围的差异，不能据此推断未引用的 Win32 代码参与链接。也须单独跟进[模块身份问题](zil.md)。

若采纳，先保留独立工程历史与冻结提交，确认公开范围后再安排一次性归位，避免双主线。交付时提供可单独取得的包与必要依赖，保持相对路径。用已安装的 ZIL 从仓库外构建应用，验证无需编译器源码。按路径分开日常 CI，编译器和标准库变更覆盖对应的 ZUI 消费场景。当前不要求修改包管理器或搬动代码。
