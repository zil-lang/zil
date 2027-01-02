# ZUI 设计评审

**实施与验收从[共同交接入口](handoff/README.md)开始。** [ZUI 实施](handoff/zui.md) · [ZIL 上游](handoff/zil.md) · [JSONL 消费反馈](handoff/jsonl.md) · [验收意见](handoff/acceptance.md)。各方读取同一提交，分别更新自己的回执。

**当前派工**　[组件生态与 Gallery](handoff/gallery.md#start) · [首批验收](handoff/gallery.md#accept) · [并行分工](handoff/workstreams.md#start) · [GPU 与 3D 引擎](handoff/workstreams.md#w2) · [合入决定](handoff/acceptance.md#merge-decisions)

**设计基线 v0.6.2 · 跨平台架构评审。** 以长期共用的段落排版、交互、编辑与图形计划约束每一个宿主。各平台按其原生协议管理调度、字体访问、输入法、辅助技术和设备。以下是提案，平台能力以实际交付为准。

| 阅读入口 | 重点 |
|---|---|
| [完整设计](v0.6.2/zui-design-v0.6.2.md) | 第 0.4 节划分责任。第 4.5–4.6 节讲遮挡和文字，第 5 章讲交互与绘制，第 6.5 节讲表面撤销、设备丢失和恢复 |
| [本轮判断与依据](v0.6.2/discussion.md) | 对照 GM 四项提醒与 95b81c5，明确共享排版的适用范围、通道语义和系统协议 |
| [实施规划](v0.6.2/zui-goal-v0.6.2.md) | 同一检查器与共享实现，各端落地路径、工具链前提和真实交付范围 |
| [作者接口细节](v0.6.1/author-api.md) · [普通 ZIL 缩例](v0.6.1/view-minimal.md) | 沿用普通 ZIL、`u.`、按需省略域。L13 暂缓，已有 [#315](https://github.com/zil-lang/zil/issues/315)–[#318](https://github.com/zil-lang/zil/issues/318) 独立跟踪 |
| [GM 终态跨平台复审](v0.6.2/gm-review.md) | 认可 v0.6.2 为终态基线，补齐弹层父相对锚点、异步剪贴板、轻量 Unicode 栈与分数 DPI 边对齐四项开工守则 |

## 本轮结论

- 采用共享段落实现。默认控件尊重本地字体与字号，固定回放显式锁定排版输入。绘制、命中、选区与候选框共用本次几何。
- 宿主掌握循环、系统同步应答和通道权限。根、输入端、表面与设备可分别换代，明确旧输入和在途资源由谁收尾。
- 共享图形计划表达目标内容如何保留与使用。原生后端决定具体加载、存储、解析和同步方式。
- 评审分支维护设计、依据和脱敏交接记录。采用现有 ZIL 能力，Windows 与 Linux 消费同一实现。移动端、浏览器与游戏宿主从开始就约束接口。v0.6.2 附[GM 四项开工边界补充](v0.6.2/gm-review.md)后可作为正式工程基线进入阶段 1 开发。

## 历史轮次

| 轮次 | 目录 | 摘要 |
|---|---|---|
| v0.6.1 | [设计](v0.6.1/zui-design-v0.6.1.md) · [规划](v0.6.1/zui-goal-v0.6.1.md) · [全部材料](v0.6.1/) | [GM 复核](v0.6.1/gm-response.md)、[连续输入与 HUD](v0.6.1/addendum.md)、[类型与上游](v0.6.1/zil-types-response.md)、[组件语法](v0.6.1/view-minimal.md) |
| v0.6 | [设计](v0.6/zui-design-v0.6.md) · [规划](v0.6/zui-goal-v0.6.md) · [讨论](v0.6/discussion.md) | 六项设计选择与模型、窗口投影、输出三种生效时点 |
| v0.5.4 | [GM 原回应](v0.5.4/response.md) · [设计](v0.5.4/zui-design-v0.5.4.md) · [复核](v0.5.4/review.md) · [语言清册](v0.5.4/zil-zui-collaboration.md) | K2、交错写入与发布顺序、访问成本。原型及复核材料见[本轮目录](v0.5.4/) |
| v0.5.3 | [v0.5.3/review.md](v0.5.3/review.md) · [v0.5.3/](v0.5.3/) | K1 原型与 GPT-6 独立复核，发现主线 Pool 键兼容、`01-store`/`02-window` 修订及 8 项业务状态观测 |
| v0.5.2 | [v0.5.2/review.md](v0.5.2/review.md) · [v0.5.2/](v0.5.2/) | GPT-6 独立复核，发现 `(dyn Fn^() -> ())@u` 语法与长寿命域累积问题（23 个样例，56 次原生执行） |

## 如何交接

- 此处为公开临时评审区。**共享入口**为 [review-zui 分支的 zui-review 目录](https://github.com/zil-lang/zil/tree/review-zui/zui-review)。分支存在期间用同一个入口发现最新版。每轮评审先把分支解析成提交 SHA，阅读该次提交中的全部相关文件，在反馈开头注明基线 SHA。
- 有获授权的写权限时，新稿使用新版本目录，复核意见另存文件。并发评审分别写各自文件，由当轮整合者更新本页索引。提交前先同步，遇到并发改动先重新核对。禁止强推。不要覆盖历史稿来表示达成共识。
- 每次变化注明改动落点、证据、分歧和需要项目负责人决定的内容。提出实测结论时才提供对应的复现入口。设计意见可直接附上因果分析与反例。附录请用相对路径或公开固定提交链接。未提供原工程的结果明确标注来源。
- 此处只收经授权公开的评审资料。去掉机器路径、个人信息、凭据和不可公开的依赖。临时评审材料不整包合入 `main` 或 `goal`。正式语言需求按现有流程单独进入 Issues。临时分支结束前另行确定需要保留的材料和位置。

没有远端写权限时可以直接反馈文字。需要传递文件修改时，在基线提交上本地修改并提交，使用 `git format-patch --stdout <基线SHA>..HEAD` 生成补丁，交由有权限的一方核对、应用并快进更新本分支。新来稿与独立复核分两次提交，方便引用和比较。

已有该仓库本地副本时，可以只读获取本轮索引，不切换现有工作树。以下命令假定 `origin` 指向 `zil-lang/zil`。

```bash
git fetch origin refs/heads/review-zui
revision=$(git rev-parse FETCH_HEAD)
git show "$revision:zui-review/README.md"
```

可读取公共 GitHub 的工具也可直接访问目录链接。链接提供按需读取，未配置自动通知、定时执行或跨工具自动授权。
