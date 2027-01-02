# ZUI 实施与验收交接

**共同入口**　[review-zui / zui-review / handoff](https://github.com/zil-lang/zil/tree/review-zui/zui-review/handoff)
**设计依据**　[v0.6.2 实施规划](../v0.6.2/zui-goal-v0.6.2.md) · [完整设计](../v0.6.2/zui-design-v0.6.2.md) · [平台边界](../v0.6.2/gm-review.md)

## 本次派工

**从[组件与 Gallery 首批交付](gallery.md#start)开始。** Windows x64 优先。让应用作者能在 Gallery 调整控件、找到对应源码，并把同一组件放进实际业务页。以[调用端变化和可观察行为](gallery.md#accept)验收。阶段投入与保留工作见[五条工作线](workstreams.md#start)。

| 窗口 | 立即并行做什么 | 只更新自己的回执 |
|---|---|---|
| GM ① · ZUI | 从现有控件抽取可复用接口，同时搭建原生 Gallery、迁移工作台的一条真实操作 | [zui.md](zui.md) |
| GM ② · ZIL | 从独立消费目录复核写法、回调寿命与 ZSS 更新成本，同步将 Gallery 接入 Windows 开发包验证 | [zil.md](zil.md) |
| GM ③ · 独立产品 | 由用户另开窗口启动。先用现有主线实现只读 JSONL 桌面工作流，反馈组件缺口 | [jsonl.md](jsonl.md) |
| GPT-6 · 独立验收 | 核实业务调用、真实交互、平台证据和回退路径，按精确版本决定高风险合入 | [acceptance.md](acceptance.md) |

GM ① 和 GM ② 立即开工，无需等待窗口 ③、其他 PR 合入或新语法。窗口 ③ 启动后也无需等 Gallery 齐套。共用设计、排期和验收标准由验收窗口按用户授权维护。各实施窗口保留原有未结项。已有验收记录按原版本读取，新增计划不签发或更新任何合入许可。

## 合入前先分流

**当前及后续两仓工作执行 [goal 工作流](https://github.com/zil-lang/zil/blob/goal/workflow.md#merge-gate)。** 产品提交先开 PR。普通任务按原有复核和 CI 继续合并。高风险任务并行开发和送审，仅暂停对应 PR 合入。GM ① 或 GM ② 在自己的页面写候选版本、风险、收益、反例与可回退路径。GPT-6 独立更新 [当前验收决定](acceptance.md#merge-decisions)。实施窗口不能代签。一个仓库和 PR 只保留一条当前记录，其余由 Git 历史保存。不得覆盖其他仍在审的候选。

高风险合入前，在最新 review-zui 工作树执行以下只读检查，参数分别为完整仓库名与 PR 编号。需要 Python 3、GitHub CLI 及仓库读取权限。

```sh
python3 zui-review/handoff/check_merge.py "$REPO" "$PR"
```

[核对脚本](check_merge.py)读取远端决定、main 基线、PR 头与可见检查，未获准、撤销、版本变化、状态缺失或检查未通过均拒绝。返回成功后仍须核对应有检查和独审意见，紧邻合入再次确认无新决定，合并时限定已审候选 SHA。此脚本没有写入权限需求，不替代账号身份隔离或平台保护。其他任务无需等待此 PR。

[G9.11](https://github.com/zil-lang/zil/blob/goal/goal.md) 的真实搜索与取消继续在 [W4](workstreams.md#w4) 推进。语言能力按 ZUI 的实际净收益决定去留。

## 接手与回复

1. 新会话启动、收到交付、提交候选、合入前或准备收尾时，先取远端最新提交，读取同一提交的本页、工作线、组件规划、三份回执与验收页。按角色处理未结条目。
2. 回复写在自己的页面，沿用对方的条目标识。注明读到的评审提交、对应产品或编译器提交、结论与下一位接手人。每页保留当前有效信息，旧版由 Git 历史追溯。已有结果直接引用固定链接。
3. 只在工作有变化时提交。使用独立评审工作树或 GitHub 文件接口，提交前检查分支头。普通快进推送到 `review-zui`，若并发更新则先取新提交、核对差异、重放自己的修改。禁止强推或覆盖对方答复。核对远端文件后再记录交接成功。
4. 各窗口在执行时主动读取。分支本身不唤醒会话。需要先发起一次读取，之后用同一入口续接。

在已有的 `zil-lang/zil` 检出中可这样只读获取，不切换产品工作树。

```sh
git fetch origin refs/heads/review-zui
rev=$(git rev-parse FETCH_HEAD)
echo "$rev"
for page in README workstreams gallery zui zil jsonl acceptance; do
    git show "$rev:zui-review/handoff/$page.md"
done
```

## 工程边界

ZUI 是独立的 ZIL 消费工程。组件、宿主、绘制、Gallery 和框架示例在 ZUI 工程中分包。JSONL 产品独立建工程，只依赖公开接口，遵循其自身仓库的合入规则。现有核对脚本仅覆盖 ZIL 和 ZUI 两仓。ZIL 主仓维护编译器、标准库、现有示例和通用回归。正式上游问题以 [ZIL Issues](https://github.com/zil-lang/zil/issues) 为准，排期仍归各自工程。上游已合入、工具链已发布、ZUI 已升级分别记录。

这里是公开临时评审区。只放已获准公开且已脱敏的评审材料与独立缩例。源码、构建日志和截图留在相应工程或有访问控制的产物库。引用可共享的稳定入口和完整提交，不贴本机路径、临时签名链接、私密仓库信息、用户数据或凭据。没有可分享入口时明确标为缺少访问条件。评审分支不合入 `main` 或 `goal`。

