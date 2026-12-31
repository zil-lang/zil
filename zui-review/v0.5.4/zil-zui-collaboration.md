# ZUI ⇄ ZIL 双向伴生协同规范与候选 Issue 清册（v0.5.4）

> **适用范围**：ZUI 与 `zil-lang/zil` 的长期双向协作。  
> **状态**：候选草案尚未向 GitHub 提交；已按 `review-zui` @ `52b4cb84` 评审意见，同时在**发行版 `fd29a73`** 与 **主线 `d1c6f78`**（Rust `1.100.0` Cargo `dev`）完成双版核验。今后所有实测记录必须同时注明源码提交 SHA 与构建方式（因两版 CLI 均报告 `0.10.0`）。

---

## 一、载体分工与三类通道（沿用收敛规则）

| 载体 | 唯一职责 |
|---|---|
| **`review-zui` 临时评审分支** | 正式提单前的设计讨论、跨模型评审与可复验原型实验（无远端写权限时经 `git format-patch` 交接） |
| **`zil-lang/zil` GitHub Issues** | 跨项目缺陷、能力缺口、RFC 讨论、定性决策、优先级与关联 PR 的**唯一公开信源**（已结案保持 `Closed` 归档，不删除） |
| **ZIL `goal` 分支** | 已接受且准备实施任务的排期与验收（严守 `goal.md` ≤ 150 行） |
| **ZIL `main` 分支** | 正式语言规范、实现与永久正反例回归测试 |
| **ZUI 消费项目** | 真实场景验证、固定工具链、标注 `ZIL-WORKAROUND(zil-lang/zil#N)` 并在新工具链实测通过后清债 |

- **三类反馈通道**：**通道 A（Bug）** 疑似误拒/误编译/性能退化；**通道 B（能力缺口）** 规范/内部已有设计但公开入口或实现未覆盖；**通道 C（RFC）** 真正新增通用语义或标准库（配六问评审提纲，非机械门槛）。
- **分级口径**：`P0` 仅限严重误编译/内存安全破坏/核心阻塞；`P1` 合法程序误拒或明显退化；`P2` 增强/关键缺口/诊断；`P3` 便利优化。

---

## 二、双版（`fd29a73` + `d1c6f78`）核验后的唯一上游追踪总表

> **已撤回条目**：① 原 **L2（结构体字段默认值）** 已实测原生支持；② 原 **G1（从零实现域动态回调）** 确认为漏写括号，`(dyn Fn^() -> ())@u` 与 `Ui<@r>@r` 跨函数注册均已验证通过。

| 条目（可读标题） | 通道 | 分级 | `release fd29a73` 实测 | `main d1c6f78` 实测 | 下一步动作 |
|---|---|---|---|---|---|
| **匿名联合含域指针误拒**（C1） | Bug | P1 候选 | `E-SAFETY-SOLVE / TypeMismatch` | `E-SAFETY-SOLVE / TypeMismatch` | **首批提交**判定请求（对照 `bool \| i64` 双版通过）；修复后 ZUI 仍保护只读约束 |
| **局部闭包读结构体域指针误拒**（C2） | Bug | P1 候选 | `E-SAFETY-SOLVE / EscapingLocalBorrow` | `E-SAFETY-SOLVE / EscapingLocalBorrow` | **首批提交**（对照具名函数 `read<@a>` 双版通过） |
| **高阶闭包捕获域指针返回诊断**（C3） | Bug | P1 候选 | `E-SAFETY-SOLVE`（`UnknownBlock` + `RegionEscape`） | `E-SAFETY-SOLVE`（2 条诊断：`UnknownBlock` + `RegionEscape`） | **首批提交**：附完整两条诊断，请上游区分内部块定位与闭包返回来源（显式传参 `u =>` 继续可用） |
| **域指针向量 `.get(0)` 可选读取误拒** | Bug | P1 候选 | `E-SAFETY-SOLVE / EscapingLocalBorrow` | `E-SAFETY-SOLVE / EscapingLocalBorrow` | **首批提交**（不含 `Pool`，与 `#311` 完全独立；`handlers[0]` 与 `Vec<i32>.get(0)` 双版通过） |
| **空 Pool 伴随 `Option<Key<@self.entries>> = None` 被拒**（`probes/empty_key.zil`） | Bug 补充 | 关联 `#311` | 原生运行返回 0 | `E-SAFETY-SOLVE / Pool key does not belong to this Pool instance`（`Option<i32>` 通过） | **在已有 [#311](https://github.com/zil-lang/zil/issues/311) 下补充评论**（无域安置、无向量，暂不断言与 `#311` 同因）；ZUI 用 `Store<T>` 绕行 |
| **编译期 `#(...)` 只读静态 UTF-8**（L1） | 增强 / RFC | P2 候选 | `E-CT-EVAL`（`static UTF-8 data`） | `E-CT-UNSUPPORTED`（`static UTF-8 data`） | **候选**：运行期读取双版通过；正式提单时补充非 ASCII UTF-8（如 `"中"` 长度 3 与字节索引）正反例 |
| **编译期受限布局与字段偏移查询**（L4） | 能力缺口 | 暂缓核查 | `import std.meta` 报 `E-NAME-UNRESOLVED` | 同左；主线 `spec/interfaces.json:197-204` 列为 `ContractToImplement` | **先核对上游编译期项目入口与排期**，避免重复提单；暂用显式写入器与字段互换图像反例 |
| **可失败 `Pool.try_put`（避免系统 OOM `abort`）** | 能力缺口 | 观察 | `Pool.put` 无失败分支 | 主线 `runtime.rs:966-995` 扩容失败调用 `abort` | 记为长期观察项；近期 ZUI 仅承诺预算拒绝与业务/显式分配错误恢复 |
| **定长数组隐式切片 `[T; N] → [T]^`（L8） / 尾参默认值（L9） / L3 / L5 / L6 / L7** | RFC / 观察 | 暂缓 | 已复核 | 已复核 | 等待真实构建成本、`H1` 宿主与 `W1` Wasm 实证补齐 |

---

## 三、五份即用型首批提交 / 评论草案（均经双版 `fd29a73` & `d1c6f78` 实测）

### 草案 1（新单，Bug）：匿名联合含域指针误拒（C1）

- **标题**：`Solver: anonymous union containing scope pointer (bool | S@u) rejected with TypeMismatch even when passing bool`
- **环境**：`release fd29a73` & `main d1c6f78`（Linux x86_64）均报 `SafeReject / E-SAFETY-SOLVE / TypeMismatch`。
- **最小复现**：
  ```zil
  struct @S { x: i64 }
  fn accept<@u>(v: bool | S@u) -> i32 { 0 }
  fn main() -> i32 {
      let s: S@ = S { x: 1 }@;
      accept.<@s>(true)
  }
  ```
- **对照**：将 `bool | S@u` 换为 `bool | i64` 时两版四组合均原生返回 0。请确认匿名联合含域指针的合法性合同。

---

### 草案 2（新单，Bug）：局部闭包读结构体域指针误拒（C2）

- **标题**：`Solver: local closure reading scope pointer inside struct parameter rejected with EscapingLocalBorrow`
- **环境**：`release fd29a73` & `main d1c6f78` 均报 `SafeReject / E-SAFETY-SOLVE / EscapingLocalBorrow`。
- **最小复现**：
  ```zil
  struct @A { x: i64 }
  struct View<@a> { a: A@a }

  fn main() -> i32 {
      let a: A@ = A { x: 1 }@;
      let v = View { a: a };
      let f = (p: View<@a>) => p.a.*.x;
      if f(v) != 1 { return 1; }
      return 0;
  }
  ```
- **对照**：移入具名函数 `fn read<@a>(p: View<@a>) -> i64 { p.a.*.x }` 两版四组合均原生返回 0。

---

### 草案 3（新单，Bug）：高阶闭包捕获域指针返回报 `UnknownBlock` 与 `RegionEscape`（C3）

- **标题**：`Solver: higher-order call returning captured scope pointer reports UnknownBlock and RegionEscape while local call and explicit parameter pass`
- **环境**：`release fd29a73`（1 条诊断含 `UnknownBlock` 与 `RegionEscape`）与 `main d1c6f78`（2 条诊断分别含 `UnknownBlock` 与 `RegionEscape`）。
- **最小复现**：
  ```zil
  struct @Ui { n: i64 }
  fn build<@r>(f: #Fn^() -> Ui@r) -> Ui@r { f() }
  fn view<@r>(u: Ui@r) -> Ui@r { build.<@r>(() => u) }
  fn main() -> i32 {
      let u: Ui@ = Ui { n: 12 }@;
      if view(u).*.n == 12 { 0 } else { 1 }
  }
  ```
- **对照**：本地直接调用与显式传参 `u => u.txt()` 两版四组合均原生返回 0。请上游区分内部 `UnknownBlock` 定位问题与高阶闭包返回来源语义。

---

### 草案 4（新单，Bug）：`Vec<Ui@u>.get(0)` 读取域指针元素报 `EscapingLocalBorrow`（独立于 `#311`）

- **标题**：`Solver: Vec<Ui@u>.get(0) rejected with EscapingLocalBorrow while direct indexing handlers[0] and Vec<i32>.get(0) succeed`
- **环境**：`release fd29a73` & `main d1c6f78` 均报 `SafeReject / E-SAFETY-SOLVE / EscapingLocalBorrow`（不含 `Pool` 或动态闭包）。
- **最小复现**：
  ```zil
  struct @Ui { n: i32 }
  fn main() -> i32 {
      let u: Ui@ = Ui { n: 3 }@;
      var handlers: Vec<Ui@u> = Vec.new();
      handlers.push(u);
      if handlers.len() != 1 { return 2; }
      handlers.get(0) match {
          Option.Some(cb) => { if cb.*.*.n == 3 { return 0; } },
          Option.None() => {}
      };
      return 1;
  }
  ```
- **对照**：改用 `handlers[0].*.n` 或改元素为 `i32` 时，两版四组合均原生返回 0。

---

### 草案 5（补充评论至已有 `#311`）：6 行无域安置、无向量空键缩例（`probes/empty_key.zil`）

- **目标**：评论于 [zil-lang/zil#311](https://github.com/zil-lang/zil/issues/311)（暂不断言与 `#311` 同因，请上游判定 `Option<Key<@self.entries>>` 字段支持范围与诊断归属）。
- **最小复现（6 行）**：
  ```zil
  struct Host { entries: Pool<i32>, saved: Option<Key<@self.entries>> }
  fn main() -> i32 {
      var h = Host { entries: Pool.new(), saved: Option.None() };
      if h.entries.len() == 0 { return 0; }
      return 1;
  }
  ```
- **双版对比**：`release fd29a73` 四组合原生返回 0；`main d1c6f78` 报 `E-SAFETY-SOLVE: Pool key does not belong to this Pool instance`。将 `Key<@self.entries>` 替换为 `i32` 后两版四组合均返回 0。
