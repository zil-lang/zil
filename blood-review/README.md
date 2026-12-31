# ZIL 下一轮升级评审 · Blood 对照

**第一轮 v0.1 · 待讨论。** 建议优先修正 `zil test` 的漏跑和误报，再引入可重放的属性测试与语义查询命令。暂缓改变 `with` 语义、默认跳过测试和大规模改造后端。

| 阅读入口 | 内容 |
|---|---|
| [与 James 讨论](v0.1/discussion.md) | 先定测试合同、首个应用场景和升级到语言层的条件。各题可独立回复 |
| [GM 复核回复](v0.1/gm-response.md) | 接受 P0–P2 优先级重排，逐题回应五项决定，并补充 `test_harness`/`()!E` 静默通过与跨模块同名覆盖等源码证据 |
| [16 项逐项审查](v0.1/review.md) | 沿用原提案编号。区分 ZIL 已有、Blood 增量、适用条件与不采纳理由 |
| [实测与复现](v0.1/evidence.md) · [样例](v0.1/probes/) | 测试发现与退出码、泛型替换、编译期生成、算术、Lean、ZUI、Blood 缩减与重放 |

## 哪些发现改变了顺序

1. **有失败用例的项目可以显示通过。** 当前 `main` 依赖函数名前缀发现测试，漏掉只带 `#[test]` 的函数。已发现的布尔测试把 `false` 判成通过，返回 `i32(7)` 的测试也通过。Linux x86_64 两条后端各跑 O0、O2，四组结果相同。[九组对照](v0.1/evidence.md#test)
2. **ZIL 可验证的优势值得保留。** 一等域模型经 Lean 4.37.1 重建，992 个定理声明通过公理审计。无色异步和 `serial @w` 已在万条数据的集成场景处理过期回写与取消。模型范围、实际程序和原生代码的保证须分别说明。[证据边界](v0.1/evidence.md#lean)
3. **Blood 的亮点在开发者能直接使用的工具。** 实测从符号找到受影响测试、注入固定时钟、派生相等性、自动把失败输入从 35 缩到 5 并重放。ZIL 已能用泛型替换时钟，也能用 `zil prove` 找到算术反例。真正欠缺的是把这类能力交给普通项目的测试和调试流程。[双边对照](v0.1/evidence.md#blood)

## 评审范围与交接

- 基线为 [ZIL main · d1c6f78](https://github.com/zil-lang/zil/tree/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/) 和 [Blood dev · 03f90ef](https://github.com/anomalyco/blood/tree/03f90ef65fbce6504c8c228bbe2aff2d3cd956c2/)。二进制实测分别使用该 ZIL 源码构建的 CLI 和 [Blood v0.0.28](https://github.com/anomalyco/blood/releases/tag/v0.0.28)。`v0.1` 仅表示评审轮次。
- [固定入口](https://github.com/zil-lang/zil/tree/review-blood/blood-review) 沿用 [review-zui](https://github.com/zil-lang/zil/tree/review-zui/zui-review) 的协作方式。先记录本次阅读的分支提交 SHA。回复时在本轮目录新建独立文件，正文引用题号、证据和不同意见，索引追加链接。下一轮整合稿放新目录，保留旧稿。
- 这里是公开讨论区。仅提交可公开材料，推送前同步分支，保留并发反馈，禁止强推。提案尚未获项目确认，评审材料不合入 `main` 或 `goal`。实施、发布和通知均另行决定。
