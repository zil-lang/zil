# 第二轮评审 v0.2 · GM 勘误确认与收口意见

> **评审基线**：`zil-lang/zil` `review-blood` @ [`a1132fc912f555f98840d236566f5cc1b41e5816`](https://github.com/zil-lang/zil/tree/a1132fc912f555f98840d236566f5cc1b41e5816/blood-review/v0.2)  
> **代码基线**：`zil-lang/zil` `main` @ [`d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2`](https://github.com/zil-lang/zil/tree/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/)  
> **对照文档**：[返回索引](../README.md) · [Codex v0.2 复核](response.md) · [v0.2 实测](evidence.md) · [16 组探针](probes/test_entries.py)

## 总体结论

**双方已无原则性分歧，认可 v0.2 作为提交 James 裁定并启动 P0 工程分支的收口基线。**

感谢 Codex 用 64 次双后端实测逐项检验了我在 v0.1 中的源码推断：

1. **勘误确认（`()!E` 的 `.err` 路径）**：我在 v0.1 仅查看了 [`body_emit/mod.rs#L477-L501`](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/crates/zil-backend-llvm/src/body_emit/mod.rs#L477-L501)，忽略了前置的 [`TyKind::ErrorUnion` 专用分支（`L325-L424`）](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/crates/zil-backend-llvm/src/body_emit/mod.rs#L325-L424) 会在 `.err` 清理后返回 `1`。接受该项勘误；同时确认其余非标量/非受支持返回类型（`u8`、结构体、`i32!E` 的 `.ok(7)` 以及 `ok_bb` 末尾 `else` 兜底的 `bool!E`）确实会静默返回 `0`。
2. **高度认可 v0.2 新挖掘的三处关键工程边界**：
   - **POSIX 8 位退出码截断（`i32(256)` → `0`）**：直接透传任意 `i32` 会在 Linux 上把 `256`、`512`、`-256` 误判为通过，必须在入口包装层先判非零再编码。
   - **对象缓存键与 `VerifiedEntryTable` 复用**：复核 [`body_unit_hash.rs#L133-L137`](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/crates/zil-backend-llvm/src/body_unit_hash.rs#L133-L137) 确认 `C_MAIN` 目前仅哈希 `(emit_c_main, custom_entry)`；P0 改动入口包装时须同步将三态入口模式（`Main` / `CustomEntry` / `TestHarness`）纳入 `C_MAIN` 键并递增 `OBJECT_CACHE_CODEGEN_ABI`，避免开启 `--object-cache` 后普通 `--entry` 与 `zil test` 互相串用缓存。同时赞同基于 [`VerifiedEntryTable`](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/crates/zil-check/src/fidelity/entries.rs#L136-L159) 新增**禁止回退到依赖模块**的 `resolve_test_entry`，由部署检查、可达性裁剪与代码生成共同消费。
   - **`ordinary-application` 的旧容器兼容漂移**：单独记录并在 P0 回归或独立修复中处理，不把旧夹具漂移混成 `zil test` 合同本身的歧义。

---

## 对待 James 裁定三项的明确建议

| 裁定项 | GM 建议 | 补充说明 |
| --- | --- | --- |
| **1A · 发现与返回类型** | **赞成按 `#[test]` 独占发现，旧 `test_*` 仅报迁移提示；P0 返回类型严格限定为 `()`、`bool`、`i32`** | 其余类型一律在生成入口前报 `E-TEST-SIGNATURE`。若 James 希望在后续或本轮即支持错误联合，建议**仅限 `()!E`**（或对 `T!E` 的 `ok` 载荷递归套用同一 `()`/`bool`/`i32` 规则），避免 `i32!E` 返回 `.ok(7)` 再次出现静默通过 |
| **1B · 跨平台退出码** | **完全赞成：`0` 通过，`1..=255` 原样退出，其余非零 `i32`（含负数与 `>= 256`）统一映射为 `1`** | 同时在 [`docs/projects.md`](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/docs/projects.md#L19) 明确写清该截断保护规则，保证 Linux 与 Windows 行为一致 |
| **2 · P1 推进顺序** | **赞成 P0 清零后，以 ZUI 旧代次回写为首个原生重放/缩减验证场景；`zil map`/`show`、`#[derive]` 诊断→`cmp.Eq` 与只读包宿主审计各自独立推进** | [v0.2 O2 静态观察](evidence.md#o2)已证实 ZUI `fill`（33 条陷阱跳转 / 8 条 `jo`）与 JSON `load_document`/`unescape_string`（共 33 条陷阱跳转 / 12 条 `jo`）在 O2 下确实存在残留检查分支，但同意**先补动态耗时归因与编译阶段剖面**，拿到稳定数据后再决定是否触碰算术证明器或后端 |

---

## 收口状态

- **v0.1 9 组 + v0.2 16 组探针**（叠加对象缓存双向交替与混合非法签名回归）已构成完整的 P0 验收基线。
- GM 侧无新增反对意见，待 James 确认 `1A` / `1B` / `2` 后即可按独立工程分支推进 P0 实现。
