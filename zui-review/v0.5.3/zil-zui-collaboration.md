# ZUI ⇄ ZIL 双向伴生协同规范与候选 Issue 清册（v0.5.3）

> **适用范围**：ZUI 与 `zil-lang/zil` 的长期双向协作。  
> **状态**：候选草案尚未向 GitHub 提交；已按 `review-zui` @ `60cd61ea` 交叉评审与官方 `zil 0.10.0`（`fd29a73`）四组合实测修订——**正式撤回原 G1（域动态回调）草案**，拆出极窄的 `Vec<T@u>.get(0)` 读取问题，并用可读标题避免编号冲突。

---

## 一、载体分工（单一职责，拒绝双真相源）

| 载体 | 唯一职责 | 严禁放什么 |
|---|---|---|
| **`review-zui` 临时评审分支** | 正式提单前的设计讨论、跨模型评审与可复验原型实验 | 不整包合入 `main` 或 `goal`，不替代正式工单状态 |
| **`zil-lang/zil` GitHub Issues** | 跨项目缺陷、能力缺口、RFC 讨论、定性决策、优先级与关联 PR 的**唯一公开信源** | 不放无复现猜测、不把 ZUI 内部琐事塞进上游 |
| **ZIL `goal` 分支** | 已接受且准备实施任务的排期、负责人与验收追踪（严守 `goal.md` ≤ 150 行红线） | 不做全量 Issue 抄录池，不合入 `main` |
| **ZIL `main` 分支** | 正式语言规范、编译器/标准库实现与永久正反例回归测试 | 不放排期、过程报告或临时任务号文件 |
| **ZUI 消费项目** | 真实场景验证、固定工具链、兼容绕行（`ZIL-WORKAROUND(zil-lang/zil#N)`）与升级清债 | 不自建跨仓同步机器人 |

---

## 二、三类反馈通道与分级纪律

| 通道 | 适用范围 | 最小有效证据 | 推荐标签 |
|---|---|---|---|
| **通道 A：Bug** | 疑似合法程序误拒、误编译、安全漏检、性能退化、宿主线程异常 | 固定版本与命令 + 最小复现（前端例力争 ≤40 行）+ 最邻近可用对照 + 精确错误码；合法性未定写“请判定” | `bug`, `area/zui`, `area/safety` 或 `area/perf` |
| **通道 B：能力缺口** | 规范已有设计或编译器内部已有能力，但公开入口、目标或实现尚未覆盖 | 最小能力探针 + 与现有规范/实现锚点对照 + 实际阻塞面 | `enhancement` 或 `documentation`, `area/zui` |
| **通道 C：RFC** | 现有语言与库方案存在长期结构性成本，需新增通用语义或标准库 | 先发轻量问题陈述，收敛后补全六问评审提纲 | `enhancement`, `area/zui`（标题前缀 `RFC:`） |

### 优先级纪律（严格对齐 `zil-lang/zil` 现有标签）

- **P0**：严重误编译、内存安全破坏、数据损坏或核心不可用，阻塞合入/发布（严禁将便利增强标为 P0）。
- **P1**：特定场景合法程序误拒、明显性能退化。
- **P2**：一般功能增强、关键能力缺口、诊断质量与工具体验。
- **P3**：便利性增强与潜在优化。

### RFC 六问评审提纲（仅通道 C 使用，非机械门槛）

1. 哪段真实代码、输入或目标受影响？有哪些可核验证据？
2. 现有库、显式写法、构建工具或宿主协议能否解决？代价在哪？
3. 需要的最小通用语义是什么？哪些非法行为必须继续拒绝？
4. 对独立安全核验、运行性能与内存、维护成本、编译效率分别有何净影响？
5. 除 ZUI 外有哪些自然用途，或为何一个核心场景已足以支撑改变？
6. 如何验收、如何平滑迁移、明确不覆盖什么？

---

## 三、双向闭环与已解决 Issue 归档策略

```text
[正向] ZUI 真实受阻 → 最小复现 + 邻近对照 + 当前绕行
       → zil-lang/zil Issue → ZIL 定性/分级/决策 → 实现与双后端正反例验收
       → ZUI 用候选编译器实测回归 → 升级版本 + 撤除 ZIL-WORKAROUND(#N)

[反向] ZIL 修改域模型/闭包/异步/布局/CT 语义
       → 标注候选 SHA 与迁移点 → 触发 ZUI 真实消费者回归验证 → 反馈结果与未测目标
```

- 仅当问题完全解决时 PR 使用 `Fixes #N`；上游结案后，ZUI 以新工具链真实消费测试通过作为撤除 `ZIL-WORKAROUND` 的唯一依据。
- **已解决或已否决的 Issue 保持 `Closed` 归档，不删除**（保护 `Fixes #N` 与 Release Notes 防 404、防人类/AI 重复提单、编号不回收、保留工程审计链）；仅在误贴密钥/隐私或纯垃圾单时删除。通过 `is:open` 默认筛选与按版本 `Milestone` 保持清爽。

---

## 四、经官方 `zil 0.10.0` 四组合实测后的唯一候选追踪总表

> **已撤回条目**：
> 1. 原 **L2（结构体字段默认值及省略）**：已双人四组合证实 `zil 0.10.0` 原生支持，撤回提案并已采用。
> 2. 原 **G1（从零实现 `dyn Fn^()@p`）**：经复核确认为漏写括号所致，`zil 0.10.0` 已支持 `(dyn Fn^() -> ())@u` 及显式域参数 `Ui<@r>@r` 跨函数注册（[`probes/dyn_fn_explicit_region.zil`](probes/dyn_fn_explicit_region.zil) 四组合通过），撤回原草案，拆出下表极窄的“域指针向量可选读取”条目。

| 条目（可读标题） | 通道 | 建议分级 | 现状与动作（提交前须在最新 `main` 复测确认） |
|---|---|---|---|
| **匿名联合含域指针误拒**（原 C1） | Bug | P1 候选 | **首批提交候选**：`bool \| S@u` 传 `true` 报 `TypeMismatch`；修复后仍须在 ZUI 保持只读约束 |
| **局部闭包读结构体域指针误拒**（原 C2） | Bug | P1 候选 | **首批提交候选**：`(p: View<@a>) => p.a.*.x` 报 `EscapingLocalBorrow`，具名函数对照通过 |
| **高阶闭包捕获域指针返回误报 `RegionEscape`**（原 C3） | Bug | P1 候选 | **首批提交候选**：`u.when(() => u.txt())`、`move` 与直接返回 `Ui@r` 均报 `RegionEscape`，本地立即调用和显式传参 `u => u.txt()` 通过；按高阶返回来源判定请上游定性 |
| **域指针向量 `.get(0)` 报 `EscapingLocalBorrow`**（原 G1 拆出） | Bug | P1 候选 | **首批提交候选**：`Vec<Ui@u>.get(0)` 报 `EscapingLocalBorrow`，按下标 `handlers[0]` 及普通 `Vec<i32>.get(0)` 均四组合通过（见 `../v0.5.2/probes/g1_ptr_get.zil` 等三例） |
| **编译期 `#(...)` 只读静态 UTF-8 字面量**（L1） | 增强 / RFC | P2 候选 | **候选**：仅支持只读长度与字节索引，不带出解释器地址（对应 `crates/zil-interp/src/machine.rs:739-745`） |
| **编译期布局与字段偏移公开只读查询**（L4） | 能力缺口 | P2 候选 | **候选**：内部已有 `(Meta::Layout, "field_offsets")`（`crates/zil-check/src/ct_original/builtins.rs:175,327`），缺公开入口；分别验证主机 ABI、着色器布局与字段语义，不扩大为完整反射 |
| **定长数组 `[T; N]` 隐式只读切片 `[T]^`**（L8） | 通用 RFC | P2 候选 | **先测后提**：先用薄转发/循环并实测真实构建成本；若提变更须明确临时值寿命、借用逃逸、空数组推导与重载 |
| **尾随函数参数默认值**（L9） | 通用 RFC | P3 候选 | **暂缓**：结构体默认记录已支持，当前能力足够对比链式/记录接口，省略空记录属额外便利 |
| **串行域线程亲和 / Wasm / 语法扩展 / 杂项**（L3/L5/L6/L7） | 缺口 / 观察 | 暂缓 | 分别等待 `H1` 宿主、`W1` 跨帧与锁定语法提供者实测补证 |
| **本轮新增观察（未提单）**：`Vec<S>.get_mut(i)` 嵌套变参 `LoanConflict`；`impl<@s>` 局部数组切片 `kids[..]` `EscapingLocalBorrow` | 观察 | 暂缓 | 已在 [`probes/`](probes/) 保存独立成对对照，视 `K1/K2` 消费频率再定是否提单 |

---

## 五、六份即用型 GitHub Issue 草案（提交前须查重并在最新 `main` 复测）

### 草案 1：Bug — 匿名联合含域指针误拒（原 C1）

- **标题**：`Solver: anonymous union containing scope pointer (bool | S@u) rejected with TypeMismatch even when passing bool`
- **环境**：官方 Linux x86_64 `zil 0.10.0`（`fd29a73`），`zil check sum_ptr.zil --json`。
- **最小复现**：
  ```zil
  struct @S { x: i64 }
  fn accept<@u>(v: bool | S@u) -> i32 { 0 }
  fn main() -> i32 {
      let s: S@ = S { x: 1 }@;
      accept.<@s>(true)
  }
  ```
- **对照与期望**：仅改为 `bool | i64` 时四组合均返回 0。请确认匿名联合是否允许域指针成员并给出一致行为或明确前端诊断。

---

### 草案 2：Bug — 局部闭包读结构体域指针误拒（原 C2）

- **标题**：`Solver: local closure reading scope pointer inside struct parameter rejected with EscapingLocalBorrow`
- **环境**：官方 Linux x86_64 `zil 0.10.0`（`fd29a73`）。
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
- **对照与期望**：移入具名函数 `fn read<@a>(p: View<@a>) -> i64 { p.a.*.x }` 或直接传 `A@a` 时四组合均返回 0。请判定闭包与具名函数一致性。

---

### 草案 3：Bug — 高阶闭包捕获域指针并返回同域值报 `RegionEscape`（原 C3）

- **标题**：`Solver: higher-order call returning captured scope pointer (Ui@r / El<@r>) rejected with RegionEscape while local call and explicit parameter pass`
- **环境**：官方 Linux x86_64 `zil 0.10.0`（`fd29a73`），对应 `../v0.5.2/probes/c3_*.zil`。
- **最简复现**：
  ```zil
  struct @Ui { n: i64 }
  fn build<@r>(f: #Fn^() -> Ui@r) -> Ui@r { f() }
  fn view<@r>(u: Ui@r) -> Ui@r { build.<@r>(() => u) }
  fn main() -> i32 {
      let u: Ui@ = Ui { n: 12 }@;
      if view(u).*.n == 12 { 0 } else { 1 }
  }
  ```
- **对照与期望**：`c3_capture`、`c3_move` 与本缩例均报 `E-SAFETY-SOLVE / RegionEscape`；而本地直接调用 `let f = () => u.txt(); f()`（`c3_local`）与显式传参 `u => u.txt()`（`c3_pass`）四组合均返回 0。请上游判定高阶闭包返回捕获域指针的来源合同。

---

### 草案 4：Bug — `Vec<T@u>.get(0)` 读取域指针元素报 `EscapingLocalBorrow`（原 G1 拆出）

- **标题**：`Solver: Vec<Ui@u>.get(0) rejected with EscapingLocalBorrow while direct indexing handlers[0] and Vec<i32>.get(0) succeed`
- **环境**：官方 Linux x86_64 `zil 0.10.0`（`fd29a73`），对应 `../v0.5.2/probes/g1_ptr_get.zil`、`g1_ptr_index.zil`、`g1_plain_get.zil`。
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
- **对照与期望**：不含任何动态闭包或自持有结构；将 `handlers.get(0)` 改为 `handlers[0].*.n`（`g1_ptr_index.zil`），或将元素改为 `i32`（`g1_plain_get.zil`），四组合均原生返回 0。请上游判定可选读取借出域指针元素的合法性。

---

### 草案 5：增强 — 编译期 `#(...)` 只读静态 UTF-8 字面量（L1）

- **标题**：`Comptime: support read-only UTF-8 byte slice length and indexing for string literals in #(...)`
- **环境**：官方 Linux x86_64 `zil 0.10.0`（`fd29a73`），对应主线 `crates/zil-interp/src/machine.rs:739-745`。
- **最小用例**：
  ```zil
  fn count_bytes(x: [u8]^) -> i64 { x.len() }
  fn main() -> i32 {
      let n = #(count_bytes("col gap-8"));
      if n == 9 { 0 } else { 1 }
  }
  ```
- **现象与边界**：报 `E-CT-EVAL: Unsupported { what: "static UTF-8 data (the module carries no static table)" }`。仅求值只读长度与字节索引并返回标量/纯值，不向运行期泄露解释器地址。

---

### 草案 6：能力缺口 — 编译期受限布局与字段偏移查询（L4）

- **标题**：`Gap: expose bounded compile-time layout query (size, align, field_offsets) for GPU vertex/instance ABI and FFI verification`
- **源码锚点**：主线前端内部已存在 `(Ty::Meta(Meta::Layout), "field_offsets")`（`crates/zil-check/src/ct_original/builtins.rs:175,327`），发行包尚无公开导入入口。
- **最小边界**：仅提供带明确目标 ABI 口径的只读 `size`/`align`/`field_offsets` 常量查询，不扩展为运行期反射；分别验证主机 ABI、着色器布局与字段语义。
