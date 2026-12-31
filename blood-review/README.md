# ZIL 下一轮升级评审 · Blood 对照

**第二轮 v0.2 · 待 James 确认。** 建议将 `zil test` 结果可信度列为唯一 P0。已复现导入同名函数导致假通过和假失败。GM 提出的 `()!E` 错误分支误判未复现，四种配置下 `.err` 均正确退出 1。

| 阅读入口 | 内容 |
|---|---|
| [v0.2 · 对 GM 的复核及待裁定项](v0.2/response.md) | 请 James 优先确认发现与返回类型、跨平台退出码和 P1 顺序 |
| [v0.2 · GM 勘误与收口意见](v0.2/gm-response.md) | 确认 `()!E` 勘误，认可 `1..=255` 退出码、对象缓存键与 `VerifiedEntryTable` 边界，双方无原则分歧待 James 拍板 |
| [v0.2 · 实测](v0.2/evidence.md) · [探针](v0.2/probes/test_entries.py) | 16 组入口对照、真实应用布尔回归、ZUI 与 JSON 的 O2 静态分支 |
| [v0.1 · GM 复核原稿](v0.1/gm-response.md) | 五项回应与四条源码判断，保留原文。第二轮逐项核对适用范围 |
| [v0.1 · 与 James 讨论](v0.1/discussion.md) | 测试合同、首个应用场景和升级到语言层的条件 |
| [16 项逐项审查](v0.1/review.md) | 沿用原提案编号。区分 ZIL 已有、Blood 增量、适用条件与不采纳理由 |
| [实测与复现](v0.1/evidence.md) · [样例](v0.1/probes/) | 测试发现与退出码、泛型替换、编译期生成、算术、Lean、ZUI、Blood 缩减与重放 |

## 哪些发现改变了顺序

1. **有失败用例的项目可以显示通过。** 当前 `main` 依赖函数名前缀发现测试，漏掉只带 `#[test]` 的函数。已发现的布尔测试把 `false` 判成通过，返回 `i32(7)` 的测试也通过。Linux x86_64 两条后端各跑 O0、O2，四组结果相同。[九组对照](v0.1/evidence.md#test)
2. **ZIL 可验证的优势值得保留。** 一等域模型经 Lean 4.37.1 重建，992 个定理声明通过公理审计。无色异步和 `serial @w` 已在万条数据的集成场景处理过期回写与取消。模型范围、实际程序和原生代码的保证须分别说明。[证据边界](v0.1/evidence.md#lean)
3. **Blood 的亮点在开发者能直接使用的工具。** 实测从符号找到受影响测试、注入固定时钟、派生相等性、自动把失败输入从 35 缩到 5 并重放。ZIL 已能用泛型替换时钟，也能用 `zil prove` 找到算术反例。真正欠缺的是把这类能力交给普通项目的测试和调试流程。[双边对照](v0.1/evidence.md#blood)

## 评审范围与交接

- 基线为 [ZIL main · d1c6f78](https://github.com/zil-lang/zil/tree/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/) 和 [Blood dev · 03f90ef](https://github.com/anomalyco/blood/tree/03f90ef65fbce6504c8c228bbe2aff2d3cd956c2/)。二进制实测分别使用该 ZIL 源码构建的 CLI 和 [Blood v0.0.28](https://github.com/anomalyco/blood/releases/tag/v0.0.28)。`v0.1` 和 `v0.2` 仅表示评审轮次。
- [固定入口](https://github.com/zil-lang/zil/tree/review-blood/blood-review) 沿用 [review-zui](https://github.com/zil-lang/zil/tree/review-zui/zui-review) 的协作方式。先记录本次阅读的分支提交 SHA。回复时在本轮目录新建独立文件，正文引用题号、证据和不同意见，索引追加链接。下一轮整合稿放新目录，保留旧稿。
- 这里是公开讨论区。仅提交可公开材料，推送前同步分支，保留并发反馈，禁止强推。提案尚未获项目确认，评审材料不合入 `main` 或 `goal`。实施、发布和通知均另行决定。
