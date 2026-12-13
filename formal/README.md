# ZIL 形式化验证

这个目录是 `research/formal-verification` 分支的研究入口。按主题和规范版本组织，复核时请引用具体提交和相应的输入摘要。

| 主题 | 审查对象 | 证据和复现 |
| --- | --- | --- |
| [所有权、借用与域模型 v0.14](ownership/v0.14/README.md) | [修订版 v0.14 快照](ownership/v0.14/zil_scope.md) | 实施输入：v0.13 精简 `??`（仅作空替代，移除 `?? e => d`） |
| [异步与任务 v0.10](async/v0.10/README.md) | [v0.10 快照](async/v0.10/zil_async.md) | 实施输入：v0.9 加命名修订（`sync`、`SyncOnly`、`Share`） |
| [所有权、借用与域模型 v0.13](ownership/v0.13/README.md) | [修订版 v0.13 快照](ownership/v0.13/zil_scope.md) | 实施输入：v0.12 加裸指针、链式失败处理与命名修订 |
| [异步与任务 v0.9](async/v0.9/README.md) | [v0.9 快照](async/v0.9/zil_async.md) | 实施输入：v0.8 加符号修订（`T!E`） |
| [异步与任务 v0.8](async/v0.8/README.md) | [v0.8 快照](async/v0.8/zil_async.md) | 外部修订原样输入：容量、静止、复用、裸机与零堆 |
| [所有权、借用与域模型 v0.12](ownership/v0.12/README.md) | [修订版 v0.12 快照](ownership/v0.12/zil_scope.md) | 实施输入：v0.11 加符号修订（`T!E`、`!x`） |
| [异步与任务 v0.6](async/v0.6/README.md) | [v0.6 快照](async/v0.6/zil_async.md) | 设计输入与待复核项，由 v0.5 输入重写，与域模型 v0.11 共用术语 |
| [所有权、借用与域模型 v0.11](ownership/v0.11/README.md) | [修订版 v0.11 快照](ownership/v0.11/zil_scope.md) | 设计输入，接入异步与任务 v0.6 |
| [所有权、借用与域模型 v0.10](ownership/v0.10/README.md) | [修订版 v0.10 快照](ownership/v0.10/zil_scope.md) | 设计输入与待复核项，按 v0.9 第三轮审查修订 |
| [所有权、借用与域模型 v0.9](ownership/v0.9/README.md) | [修订版 v0.9 快照](ownership/v0.9/zil_scope.md) | [复核表](ownership/v0.9/review.md) · [验证范围](ownership/v0.9/verification.md) · [zil-check 清单](ownership/v0.9/zil-check.md) |
| [所有权、借用与域模型 v0.8](ownership/v0.8/README.md) | [修订版 v0.8 快照](ownership/v0.8/zil_scope.md) | [三组 Lean 证明与验证范围](ownership/v0.8/verification.md) · [判例](ownership/v0.8/cases.md) · [zil-check 清单](ownership/v0.8/zil-check.md) |
| [所有权、借用与域模型](ownership/v7.7/README.md) | [终态设计 v7.7 快照](ownership/v7.7/zil_scope.md) | [Lean 引理](ownership/v7.7/Kernel.lean) · [判例](ownership/v7.7/cases.md) · [验证范围](ownership/v7.7/verification.md) |

**适用范围**　v7.7 与后续修订版 v0.8 至 v0.14 均指各自的所有权设计快照，异步 v0.6 至 v0.10 指异步设计快照。仓库主线的 [ZIL-LANG-1.5](https://github.com/zil-lang/zil/blob/main/_zil_design.md) 有独立的版本和规范来源。这里的条件证明和有限模型不直接构成主线编译器的安全证明。若应用于其他规范，请另列条款对应关系、额外假设和不再成立的引理。

## 复现

在仓库根目录执行。需要 Bash、Lean 4.15.0 和 Python 3.10 以上，使用标准库。使用 elan 时，脚本所在目录的 `lean-toolchain` 固定 Lean 版本。

```bash
bash formal/ownership/v7.7/check.sh
bash formal/ownership/v0.8/check.sh
bash formal/ownership/v0.9/check.sh
```

## 多人协作

- 新研究内容放在 `formal/<主题>/<规范版本>/`。同一输入的修改在原目录演进，沿用稳定的定理编号，保留原始输入哈希。新输入单独定版。
- 从本研究分支的同一提交拆分任务分支和独立工作树。不同任务尽量分别修改所属章节和证明模块，共享定义及总表由集成者汇总。提交和审查均以本研究分支为目标。
- 证明应注明规范条款、结论等级、前提和未覆盖部分。给出反例时说明具体被推翻的命题，区分原规则与删减检查的模型。模型或证明改动附可复现命令。
- 实时任务和协调索引沿用 [goal 看板](https://github.com/zil-lang/zil/blob/goal/goal.md)。登记时引用研究分支的固定提交、目录和未决项。原始运行输出保存在各自的工作区。拟进入主线的规范修正或回归测试另行审查。

## 分支内容

保留分支从原库继承的目录。研究提交只维护 `formal/`，便于与上游比较、选择性移植和逐项复核。移除其他目录会在共同历史上记录批量删除。若只需本轮材料，可在此分支的仓库根目录导出独立压缩包。

```bash
git archive --format=zip --output=zil-ownership-v0.9.zip HEAD:formal/ownership/v0.9/
```
