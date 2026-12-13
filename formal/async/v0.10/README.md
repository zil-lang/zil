# 异步与任务 v0.10

[v0.10 快照](zil_async.md)，SHA-256 为 `b0ed00fcc51782c7480e79da99edf987952bfe909f1b468e6b4478ea51f14c9f`。相对 [v0.9](../v0.9/zil_async.md) 只改命名，语义不变。配套 [域模型 v0.13](../../ownership/v0.13/README.md)。

| 修订 | 内容 |
|---|---|
| 不挂起块 | `nosuspend { … }` → `sync { … }`，节点 `SyncBlock{block}`；`with nosuspend` → `with sync`，节点 `Contract{sync}` |
| 受限值标记 | `NoSuspend` → `SyncOnly`（OS 锁守卫、线程局部借用等不得跨挂起点存活） |
| 线程 trait | `Sync` → `Share` |
| 说明 | §3.3 写明 `sync` 不加锁、不表示线程安全 |
| 引用 | v0.8 原稿引用的 `review-0.8.md` 未随稿提供，改为文字说明 |
