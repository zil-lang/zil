# ZUI 实施与验收交接

**共同入口**　[review-zui / zui-review / handoff](https://github.com/zil-lang/zil/tree/review-zui/zui-review/handoff)
**设计依据**　[v0.6.2 实施规划](../v0.6.2/zui-goal-v0.6.2.md) · [完整设计](../v0.6.2/zui-design-v0.6.2.md) · [平台边界](../v0.6.2/gm-review.md)

| 参与方 | 只更新自己的页面 | 每次留下什么 |
|---|---|---|
| ZUI 实施窗口 | [zui.md](zui.md) | 独立工程可读入口、冻结提交、工具链、实际操作、待验项与上游需要 |
| ZIL 维护窗口 | [zil.md](zil.md) | Issue 或 PR 链接、影响范围、修复提交、可用版本以及复验方法 |
| 验收人 | [acceptance.md](acceptance.md) | 验收对象、独立证据、判定与下一次需要的交付 |

## 合入前先分流

**当前及后续两仓工作执行 [goal 工作流](https://github.com/zil-lang/zil/blob/goal/workflow.md#merge-gate)。** 产品提交先开 PR。普通任务按原有复核和 CI 继续合并。高风险任务并行开发和送审，仅暂停对应 PR 合入。GM ① 或 GM ② 在自己的页面写候选版本、风险、收益、反例与可回退路径。GPT-6 独立更新 [当前验收决定](acceptance.md#merge-decisions)。实施窗口不能代签。一个仓库和 PR 只保留一条当前记录，其余由 Git 历史保存。不得覆盖其他仍在审的候选。

高风险合入前，在最新 review-zui 工作树执行以下只读检查，参数分别为完整仓库名与 PR 编号。需要 Python 3、GitHub CLI 及仓库读取权限。

```sh
python3 zui-review/handoff/check_merge.py "$REPO" "$PR"
```

[核对脚本](check_merge.py)读取远端决定、main 基线、PR 头与可见检查，未获准、撤销、版本变化、状态缺失或检查未通过均拒绝。返回成功后仍须核对应有检查和独审意见，紧邻合入再次确认无新决定，合并时限定已审候选 SHA。此脚本没有写入权限需求，不替代账号身份隔离或平台保护。其他任务无需等待此 PR。

**首个产品收益任务**见 [G9.11](https://github.com/zil-lang/zil/blob/goal/goal.md)。小数据保留同步路径作为对照。GM ① 负责真实查询的取消、换源、关窗及同负载收益，GM ② 只处理已复现且能给消费者带来收益的通用障碍。允许结论为保留当前实现。详细分工见[验收页](acceptance.md)。

## 接手与回复

1. 新会话启动、收到交付、提交候选、合入前或准备收尾时，先取远端最新提交，一次读完三页。按当前角色处理尚未回复的条目。无需把三页转抄到聊天中。
2. 回复写在自己的页面，沿用对方的条目标识。注明读到的评审提交、对应产品或编译器提交、结论与下一位接手人。每页保留当前有效信息，旧版由 Git 历史追溯。已有结果直接引用固定链接。
3. 只在工作有变化时提交。使用独立评审工作树或 GitHub 文件接口，提交前检查分支头。普通快进推送到 `review-zui`，若并发更新则先取新提交、核对差异、重放自己的修改。禁止强推或覆盖对方答复。核对远端文件后再记录交接成功。
4. 各窗口在执行时主动读取。分支本身不唤醒会话。需要先发起一次读取，之后用同一入口续接。

在已有的 `zil-lang/zil` 检出中可这样只读获取，不切换产品工作树。

```sh
git fetch origin refs/heads/review-zui
rev=$(git rev-parse FETCH_HEAD)
echo "$rev"
for page in README zui zil acceptance; do
    git show "$rev:zui-review/handoff/$page.md"
done
```

## 工程边界

ZUI 是独立的 ZIL 消费工程。组件、宿主、绘制和应用在同一 ZUI 工程中分包。ZIL 主仓维护编译器、标准库、现有示例和通用回归。正式上游问题以 [ZIL Issues](https://github.com/zil-lang/zil/issues) 为准，排期仍归各自工程。上游已合入、工具链已发布、ZUI 已升级分别记录。

这里是公开临时评审区。只放已获准公开且已脱敏的评审材料与独立缩例。源码、构建日志和截图留在相应工程或有访问控制的产物库。引用可共享的稳定入口和完整提交，不贴本机路径、临时签名链接、私密仓库信息、用户数据或凭据。没有可分享入口时明确标为缺少访问条件。评审分支不合入 `main` 或 `goal`。

