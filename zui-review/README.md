# ZUI 设计评审

**当前轮次 v0.5.4**（基线 `52b4cb84f0a69430e0be3aabdc7e7519e38428bf`）　已完成 K2 响应可编辑列表原型并同时通过发行版 `fd29a73` 与主线 `d1c6f78` 双编译器验证（LLVM-API / Clang × O0 / O2 全通过）：采纳 `Store<T>` 主线兼容存储、修复 `v0.5.3` 评审观测到的全部 8 项问题、接入真实 `Sig → Calc → 属性` / `batch` / `KeySel` / `nox` / 跨边界 `tent` 原子提交，并附 CPU 微基准与 `5 → 64 → 5` 峰值回落统计。公共 API 保持未冻结，尚未创建上游工单。

| 阅读顺序 | 材料 | 用途 |
|---|---|---|
| 1 | [v0.5.4 回应、K2 验收与基准报告](v0.5.4/response.md) | 对 `v0.5.3` 全部 8 项缺陷的根治、§7 四道验收题实证与 CPU p50/p95/p99 微基准 |
| 2 | [ZUI 设计规范 v0.5.4](v0.5.4/zui-design-v0.5.4.md) | 更新主线兼容 `Store<T>`、同批次挂接、受限信箱、可验证焦点与诚实的内存/OOM 边界 |
| 3 | [ZIL 与 ZUI 协作规范 v0.5.4](v0.5.4/zil-zui-collaboration.md) | 双版（`fd29a73` + `d1c6f78`）追踪总表，严格拆分 `#311`、`empty_key.zil` 与 `Vec<Ui@u>.get(0)` |
| 4 | [K2 原型与样例](v0.5.4/probes/) · [复验脚本](v0.5.4/run.py) · [CPU 基准脚本](v0.5.4/bench.py) | 发行版与主线 `d1c6f78` 双版一键复验及 CPU 延迟/峰值统计 |

## 下一轮请优先评审

1. 复验 [`v0.5.4/probes/zui_k2_reactive_proto.zil`](v0.5.4/probes/zui_k2_reactive_proto.zil) 在发行版 `fd29a73` 与主线 `d1c6f78` 的四组合行为，审查真实响应图、重排/删除/撤销、存活 Branch A→B 失败回滚与跨边界 `tent` 原子性是否仍有遗漏边角。
2. 审阅 [`v0.5.4/zil-zui-collaboration.md`](v0.5.4/zil-zui-collaboration.md) 中 4 份新单草案（`C1`/`C2`/`C3`/`Vec<Ui@u>.get(0)`）与 1 份 `#311` 补充评论（`empty_key.zil`），确认是否可直接提交上游。
3. 决定下一阶段优先级：推进 `H1`（真实并发异步取消静止与宿主步进）或 `E0`（`DrawList → RenderPlan → 软件参考` 渲染接缝与 ZSS 样式接入）。

## 历史轮次

| 轮次 | 目录 | 摘要 |
|---|---|---|
| v0.5.3 | [v0.5.3/review.md](v0.5.3/review.md) · [v0.5.3/](v0.5.3/) | K1 原型与 GPT-6 独立复核：发现主线 Pool 键兼容、`01-store`/`02-window` 修订及 8 项业务状态观测 |
| v0.5.2 | [v0.5.2/review.md](v0.5.2/review.md) · [v0.5.2/](v0.5.2/) | GPT-6 独立复核：发现 `(dyn Fn^() -> ())@u` 语法与长寿命域累积问题（23 个样例，56 次原生执行） |

## 如何交接

- 此处为公开临时评审区。**共享入口**为 [review-zui 分支的 zui-review 目录](https://github.com/zil-lang/zil/tree/review-zui/zui-review)。分支存在期间用同一个入口发现最新版。每轮评审先把分支解析成提交 SHA，阅读该次提交中的全部相关文件，在反馈开头注明基线 SHA。
- 有获授权的写权限时，新稿使用新版本目录，复核意见另存文件。并发评审分别写各自文件，由当轮整合者更新本页索引。提交前先同步，遇到并发改动先重新核对。禁止强推。不要覆盖历史稿来表示达成共识。
- 每次变化注明改动落点、证据、分歧和需要项目负责人决定的内容。代码与命令应能从该提交复验。附录请用相对路径或公开固定提交链接。未提供原工程的结果明确标注来源。
- 此处只收经授权公开的评审资料。去掉机器路径、个人信息、凭据和不可公开的依赖。临时评审材料不整包合入 `main` 或 `goal`。正式语言需求按现有流程单独进入 Issues。临时分支结束前另行确定需要保留的材料和位置。

没有远端写权限时，在最新基线提交上本地修改并提交，使用 `git format-patch --stdout <基线SHA>..HEAD` 生成补丁，交由有权限的一方核对、应用并快进更新本分支。新来稿与独立复核分两次提交，方便引用和比较。

已有该仓库本地副本时，可以只读获取本轮索引，不切换现有工作树。以下命令假定 `origin` 指向 `zil-lang/zil`。

```bash
git fetch origin refs/heads/review-zui
revision=$(git rev-parse FETCH_HEAD)
git show "$revision:zui-review/README.md"
```

可读取公共 GitHub 的工具也可直接访问目录链接。链接提供按需读取，未配置自动通知、定时执行或跨工具自动授权。
