# ZUI ⇄ ZIL 双向伴生协同规范与候选 Issue 清册（v0.5.2 同步版）
> **公开评审副本**　保留来稿观点和原始行号，已清理本机路径。文中“定稿”“实测”及工单分类为来稿声明。请同时参阅[独立复核与修订意见](review.md)，尤其是 G1 更正。
> **适用范围**：ZUI（当前同仓或未来独立仓）与 `zil-lang/zil` 的长期双向协作。
> **状态**：候选草案尚未向 GitHub 提交；按官方 `zil 0.10.0`（`fd29a73`）全量实测更新，包含形态 B 实测新发现的 `C3`、`G1`、`L8`、`L9` 以及布局偏移 `L4`。

---

## 一、载体分工（单一职责，拒绝双真相源）

| 载体 | 唯一职责 | 严禁放什么 |
|---|---|---|
| **`zil-lang/zil` GitHub Issues** | 跨项目缺陷、能力缺口、RFC 讨论、定性决策、优先级与关联 PR 的**唯一公开信源** | 不放无复现猜测、不把 ZUI 内部实现琐事塞进上游 |
| **ZIL `goal` 分支** | 已接受且准备实施任务的排期、负责人与验收追踪（严守 `goal.md` ≤ 150 行红线） | 不做全量 Issue 抄录池，不合入 `main` |
| **ZIL `main` 分支** | 正式语言规范、编译器/标准库实现与永久正反例回归测试 | 不放排期、过程报告或临时任务号文件 |
| **ZUI 消费项目** | 真实场景验证、固定工具链、兼容绕行（`ZIL-WORKAROUND(zil-lang/zil#N)`）与升级清债 | 不自建跨仓同步机器人或永久 inbox 分支 |

离线或未连网时，仅在当前私有工作区/任务分支暂存单问题草稿；联网查重并创建远端 Issue 后立即清理本地草稿。

---

## 二、三类反馈通道与分级纪律

### 1. 三类通道（避免把“能力缺口”全写成重型 RFC）

| 通道 | 适用范围 | 最小有效证据 | 推荐标签 |
|---|---|---|---|
| **通道 A：Bug（正确性 / 诊断 / 性能退化）** | 疑似合法程序误拒、误编译、安全漏检、性能回退、宿主线程异常 | 固定版本与命令 + 最小复现（前端例力争单文件 ≤40 行）+ 最邻近可用对照 + 精确错误码；合法性未定直接写“请判定” | `bug`, `area/zui`, `area/safety` 或 `area/perf` |
| **通道 B：能力缺口（已规划未覆盖）** | 规范/文档已有设计或内部已实现，但公开入口、目标（如 `wasm32`）或运行时尚未覆盖 | 最小能力探针 + 与现有规范/实现位置的对照 + 实际阻塞面 | `enhancement` 或 `documentation`, `area/zui` |
| **通道 C：RFC（新增语义或标准库能力）** | 现有语言与库方案存在长期结构性成本，需新增或调整通用语义 | 先发轻量问题陈述，收敛后同单补全评审六问 | `enhancement`, `area/zui`（标题前缀 `RFC:`） |

### 2. 优先级纪律（严格对齐 `zil-lang/zil` 现有标签）

- **P0**：严重误编译、内存安全破坏、数据损坏或核心不可用，阻塞合入/发布（**严禁将一般便利或未证阻塞的增强标为 P0**）。
- **P1**：特定场景合法程序误拒（如 `C1`/`C2`/`C3` 候选）、明显性能退化。
- **P2**：一般功能增强或关键能力缺口（如 `G1`/`L1`/`L4`/`L8` 候选）、诊断质量与工具体验。
- **P3**：便利性增强、语法微调与潜在优化（如 `L9`/`L7`）。

### 3. RFC 六问评审提纲（参考提纲，非机械官僚门槛）

对普通 Bug 与小型能力缺口无需填写长文；仅对通道 C（新增语言语义/标准库）用于对齐收益与边界：

1. 哪段真实代码、输入或目标受影响？有哪些可核验证据？
2. 现有库、显式写法、构建工具或宿主协议能否解决？代价在哪？
3. 需要的最小通用语义是什么？哪些非法行为必须继续拒绝？
4. 对独立安全核验、运行性能与内存、维护成本、编译效率分别有何净影响？
5. 除 ZUI 外有哪些自然用途，或为何一个核心场景已足以支撑改变？
6. 如何验收、如何平滑迁移、明确不覆盖什么？

---

## 三、双向闭环与发版后 Issue 治理

### 1. 双向反馈闭环

```text
[正向] ZUI 真实开发受阻 → 最小复现 + 邻近对照 + 当前绕行
       → zil-lang/zil Issue → ZIL 定性/分级/决策 → 实现与双后端正反例验收
       → ZUI 用候选编译器实测回归 → 升级版本 + 撤除 ZIL-WORKAROUND(#N)

[反向] ZIL 修改域模型/闭包/异步/布局/CT 语义
       → 标注候选 SHA 与迁移点 → 触发 ZUI 真实消费者回归验证 → 反馈结果与未测目标
```

- 仅当问题完全解决时 PR 使用 `Fixes #N`；部分改善只做关联。
- 上游修好可结案，ZUI 仍锁定旧版本时可继续保留 `ZIL-WORKAROUND(zil-lang/zil#N)`，**以新工具链真实消费测试通过作为撤除绕行的唯一依据**。

### 2. 发版后已解决的 Issue 不建议删除

- 技术上管理员可删除，但工程上应保持 **`Closed` 归档**（保护 `Fixes #N` 审计链与 Release Notes 防 404、防人类/AI 重复提单、编号本就不回收、保留透明工程信誉）。仅在误贴密钥/隐私或纯粹垃圾单时删除。
- 清爽治理方式：默认筛选 `is:open` + 按版本建 `Milestone` 一键归档 + 过程草稿留在本仓或 `goal` 分支。

---

## 四、经官方 `zil 0.10.0` 全量实测后的追踪总表

> **已撤除**：原 **L2（结构体字段默认值及省略）** 经双人四组合实测确认 `zil 0.10.0` 已原生支持，正式撤销提案并已在 ZUI 形态 B 中直接采用。

| 编号 | 通道 | 建议分级 | 摘要与当前动作 |
|---|---|---|---|
| **C1** | Bug（疑似误拒） | P1 候选 | **建议首批提交**：匿名联合含域指针 `bool \| S@u` 报 `TypeMismatch`（5 行缩例） |
| **C2** | Bug（疑似误拒） | P1 候选 | **建议首批提交**：单域局部闭包读 `p.a.*.x` 报 `EscapingLocalBorrow`（9 行缩例） |
| **C3** | Bug（疑似误拒） | P1 候选 | **建议首批提交（形态 B 新发现）**：闭包捕获 `Ui@r` 并返回 `El<@r>` 报 `RegionEscape`，改为参数传 `u =>` 则 O0/O2 全过（8 行缩例） |
| **G1** | 能力缺口 | P1/P2 候选 | **建议提交（形态 B 新发现）**：`spec/traits.md` §6 已设计的 `dyn Fn^(...)@p` 在 0.10.0 报 `E-UNSUPPORTED`，同域自安置 `dyn Trait@u` 报 `EscapingLocalBorrow` |
| **L1** | 增强 / RFC | P2 候选 | **建议提交**：`#(...)` 支持只读静态 UTF-8 字面量长度与字节索引（对应 `crates/zil-interp/src/machine.rs:739-745`） |
| **L4** | 能力缺口 | P2 候选 | **建议跟进（GPU 布局偏移 offset）**：编译器内部已实现 `(Meta::Layout, "field_offsets")`（`crates/zil-check/src/ct_original/builtins.rs:175,327`），但缺公开只读查询入口（`offset/size/align`）；用于 GPU 顶点/实例与 FFI 编译期对齐校验，不扩大为完整反射 |
| **L8** | 通用 RFC | P2 候选 | **建议提交（形态 B 新发现）**：定长数组字面量 `[T; N]` 到只读切片 `[T]^` 的隐式适配，消灭 `col<#N>` 单态化与全语言 `[..]` 噪音 |
| **L9** | 通用 RFC | P2/P3 候选 | **建议评估（形态 B 新发现）**：函数参数默认值（`opts: BtnOpts = .{}`），消除无可选参数时的空 `.{}` 并惠及全语言 `Opts` API |
| **L3** | 能力缺口 | 暂不定级 | 先做 `H1` 宿主步进与窗口线程亲和实测，凭证据决策 |
| **L5** | 能力缺口 | 暂缓 | 区分 `v0.10.0` 发行包与主线 `bytes-v1`，跑通 `W1` 跨帧协议后按实缺提单 |
| **L6** | 能力缺口 | 暂缓 | 核对主线 `syntax use` / `#alias` 锁定提供者实现范围后再决策 |
| **L7** | 观察项 | P3 观察 | 拆分为“匿名联合切片模式匹配”与“上下文枚举简写”观察 |

---

## 五、七份即用型 GitHub Issue 草案（待确认后可直接提交）

### 草案 1（C1）：Bug — `bool | S@u` 匿名联合误拒（`bug`, `area/safety`, `area/zui`, `P1` 候选）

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
- **现象与对照**：报 `SafeReject / E-SAFETY-SOLVE / Constraint(TypeMismatch)`；仅将 `bool | S@u` 换为 `bool | i64`，四组合均原生返回 0。
- **期望与绕行**：请确认匿名联合是否允许域指针成员；若允许请修复并保留跨域逃逸负例，若禁止请给出明确前端诊断。ZUI 绕行：`ZIL-WORKAROUND(zil-lang/zil#TBD-C1)` 使用无域只读令牌 `ReadBool`。

---

### 草案 2（C2）：Bug — 局部闭包读结构体域指针误拒（`bug`, `area/safety`, `area/zui`, `P1` 候选）

- **标题**：`Solver: local closure reading scope pointer inside struct parameter rejected with EscapingLocalBorrow`
- **环境**：官方 Linux x86_64 `zil 0.10.0`（`fd29a73`），`zil check callback_read_min.zil --json`。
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
- **现象与对照**：报 `SafeReject / E-SAFETY-SOLVE / EscapingLocalBorrow`（单域、无自由变量捕获、无写操作）。移入具名函数 `fn read<@a>(p: View<@a>) -> i64 { p.a.*.x }` 或直接传 `A@a` 时四组合均返回 0。
- **期望与绕行**：请确认闭包直读与具名函数调用语义一致性。ZUI 绕行：`ZIL-WORKAROUND(zil-lang/zil#TBD-C2)` 拆为具名函数。

---

### 草案 3（C3）：Bug — 闭包捕获 `T@r` 并返回含 `@r` 结构体误报 `RegionEscape`（`bug`, `area/safety`, `area/zui`, `P1` 候选）

- **标题**：`Solver: closure capturing scope pointer Ui@r and returning El<@r> rejected with RegionEscape, while passing Ui@r as parameter succeeds`
- **环境**：官方 Linux x86_64 `zil 0.10.0`（`fd29a73`），`zil check repro_c3_fail.zil`。
- **最小复现（8 行）**：
  ```zil
  struct @Ui { n: i64 }
  struct El<@r> { ui: Ui@r, id: i64 }
  impl Ui {
      fn txt<@r>(self: Ui@r) -> El<@r> { self.*.n += 1; return El { ui: self, id: self.*.n }; }
      fn when<@r>(self: Ui@r, f: #Fn^() -> El<@r>) -> El<@r> { return f(); }
  }
  fn view<@r>(u: Ui@r) -> El<@r> { return u.when(() => u.txt()); }
  fn main() -> i32 { let u: Ui@ = Ui { n: 0 }@; if view(u).id == 1 { return 0; } return 1; }
  ```
- **现象与对照**：报 `analyze:SafeReject:E-SAFETY-SOLVE: RegionEscape { region: 0 }`；仅将 `when` 签名改为 `f: #Fn^(Ui@r) -> El<@r>` 并调用 `u.when(u => u.txt())`（同源域 `@r`，语义完全等价），O0 与 O2 均原生构建并返回 0；若 `El` 不含 `@r`，捕获 `u` 的 `() => u.txt()` 亦 O2 返回 0。
- **期望与绕行**：请确认按 `_zil_design.md` §6.2（捕获 `T@p` 复制句柄并保留 `@p` 存活依赖）此写法是否应合法；若合法请修复求解器对捕获域返回值的区域等价传播（同时保留返回局部子域的逃逸负例）。ZUI 绕行：`ZIL-WORKAROUND(zil-lang/zil#TBD-C3)` 动态边界暂时显式传入 `u => ...`。

---

### 草案 4（G1）：能力缺口 — `spec/traits.md` §6 一等域动态回调 `dyn Fn^(...)@p`（`enhancement`, `area/zui`, `P1`/`P2` 候选）

- **标题**：`Gap: implement spec/traits.md §6 domain-allocated dynamic callbacks dyn Fn^(...)@p and self-domain handler storage`
- **环境**：官方 Linux x86_64 `zil 0.10.0`（`fd29a73`），对照 [`spec/traits.md`](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/spec/traits.md#L125-L135) §6。
- **最小探针**：
  ```zil
  struct @Ui {
      flag: bool,
      handlers: Vec<dyn Fn^() -> () @self>,
  }
  fn main() -> i32 {
      let u: Ui@ = Ui { flag: false, handlers: Vec.new() }@;
      let f = (() => { u.*.flag = !u.*.flag; })@u;
      let h: dyn Fn^() -> () @u = f;
      _ = u.*.handlers.reserve(1);
      _ = u.*.handlers.try_push(h);
      u.*.handlers.get(0) match {
          Option.Some(cb) => { cb.*(); },
          Option.None() => {}
      };
      if u.*.flag { return 0; }
      return 1;
  }
  ```
- **现象与现状**：`dyn Fn^() -> () @self` 类型已可解析，但转换与调用分别报 `E-TYPE-MISMATCH` 与 `E-UNSUPPORTED: calls of values and methods`；另用普通 `trait Action` + `dyn Action@u` 测试同域自安置（`probe_b8o`）报 `EscapingLocalBorrow`。
- **价值与绕行**：`dyn Fn^(...)@p` 是 ZIL 区别于 Rust（避免每条回调一次 `Box<dyn Fn>` + `Rc`）的核心零堆装箱多态能力，UI 事件回调、游戏事件总线、定时器和异步订阅全部受益。ZUI 当前绕行：`ZIL-WORKAROUND(zil-lang/zil#TBD-G1)` 使用类型化枚举 `Cmd` 与内置动作方法（`.tog`/`.sel`）。

---

### 草案 5（L1）：增强 — 编译期 `#(...)` 只读 UTF-8 字面量（`enhancement`, `area/zui`, `P2` 候选）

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
- **现象**：报 `E-CT-EVAL: Unsupported { what: "static UTF-8 data (the module carries no static table)" }`（定长数组 `#(...)` 已通）。
- **边界**：仅支持编译期纯函数只读字面量长度与字节索引，严禁带出解释器地址；通用受益于静态路由、协议关键字与 ZSS 编译期校验。

---

### 草案 6（L4）：能力缺口 — 编译期结构体布局与字段偏移（offset / size / align）公开只读查询（`enhancement`, `area/zui`, `P2` 候选）

- **标题**：`Gap: expose bounded compile-time layout query (size, align, field_offsets) for GPU vertex/instance ABI and FFI verification`
- **背景与代码锚点**：主线前端内部已实现 `(Ty::Meta(Meta::Layout), "field_offsets")`（`crates/zil-check/src/ct_original/builtins.rs:175,327`）与 LLVM 侧 `field_offsets` 计算，但发行包暂无公开只读查询入口（`std.meta` 不可用）。
- **真实动因与证据**：在 GPU 实例化绘制与 3D 引擎对接实验中，故意互换着色器字段偏移时 GPU 静默接受错位布局并导致 64/64 测试像素全错；同样问题普遍存在于 C ABI / FFI / 二进制协议编解码与 DMA 缓冲中。
- **最小目标与边界**：仅暴露受限的、带明确目标 ABI 口径的只读布局常量查询（类型 `size`、`align` 与具名字段字节 `offset`），不扩展为完整运行期反射。ZUI 当前使用显式字段写入器 + 字段互换像素反例守护。

---

### 草案 7（L8 & L9）：通用 RFC — 定长数组隐式只读切片 `[T; N] → [T]^` 与函数参数默认值（`enhancement`, `area/zui`, `P2`/`P3` 候选）

> 正式提交时拆成两张独立 RFC 单，以下先并列给出最小问题陈述：

1. **`RFC: allow implicit borrow coercion from fixed array [T; N] to read-only slice [T]^ at call sites`（L8，P2 候选）**
   - **现状**：`fn sum(xs: [i64]^) -> i64` 调用 `sum([1, 2, 3])` 报 `E-TYPE-MISMATCH`，必须写 `sum([1, 2, 3][..])` 或由库写 `fn f<#N: usize>(xs: [T; N])` 常量泛型转发。
   - **通用收益**：在明确仅作只读切片 `[T]^` 借用（生命周期限定于当次表达式/调用）的前提下支持隐式适配，可消除所有容器/格式化/批绘制/SQL 参数 API 的 `[..]` 噪音，并彻底避免 `#N` 常量泛型单态化膨胀。

2. **`RFC: support default values for trailing function parameters (matching struct field defaults)`（L9，P2/P3 候选）**
   - **现状**：ZIL 0.10.0 已完整支持结构体字段默认值（`struct Opts { overscan: i64 = 6 }`），但 `fn greet(x: i64, y: i64 = 10)` 报 `E-PARSE-EXPECTED: expected RParen`。
   - **通用收益**：允许尾随参数（尤其是配置记录 `opts: BtnOpts = .{}`）带编译期确定默认值，与结构体字段默认值形成正交闭环；全语言所有带可选 `Opts` 参数的库接口都可省去空 `.{}` 或拆分双函数名。
