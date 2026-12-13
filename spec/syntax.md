# ZIL 具名语义节点、表面符号与链式/裸指针规范（`spec/syntax.md`）

> 权威对应：[`_zil_design.md`](../_zil_design.md)（`ZIL-SYNTAX`）与 [`spec/grammar.ebnf`](grammar.ebnf)。本附件规范 ZIL 的具名 AST 节点边界、表面符号终态对照、词法最长匹配、空值/错误链式处理、裸指针与外部接口以及语法扩展写法。

---

## 1. 具名语义节点与单一对照表

符号只是解析器表层的缩写。解析器只产生具名节点；`zil-typeck`、`zil-solve`、`zil-check`、`zil-ir`、`zil-backend-llvm`、`zil-interp`、`zil-ide` 等下游阶段只识别具名节点，禁止直接匹配词法记号或运算符字面量（由 `tools/check-architecture.mjs` 强制检查）。

`zil-syntax` 维护唯一的「写法 ↔ 节点」对照表（`SYNTAX_TABLE`），同时驱动解析、规范打印输出、诊断渲染与 `zil fix` 迁移。全部有效 `.zil` 语料满足 `parse -> print -> parse` 节点结构等价（忽略源码区间）。

| 写法 | 具名节点 |
| --- | --- |
| `T^`、`T^p` / `T~`、`T~p` | `Ref { ty, unique: false/true, source: Option<p> }` |
| `T@`、`T@p` | `ScopePtr { ty, scope: Option<p> }` |
| `T?` / `T!E` | `Optional { ty }` / `ErrorUnion { ok: T, err: E }` |
| `T^&` / `T~&` | `RawPtr { ty, write: false/true }` |
| `x^` / `x~` / `x.*` | `Borrow { expr, unique: false/true }` / `Deref { expr }` |
| `x@`、`x@p` | `Place { expr, scope: Option<p> }` |
| `x.^&` / `x.~&` | `AddrOf { expr, write: false/true }` |
| `x!` | `Propagate { expr }` |
| `x?.f`、`x?.m(a)`、`x?[i]` | `OptionalChain { expr, postfix }` |
| `x ?? d` / `a ??= v` | `Coalesce { expr, else_expr }` / `CoalesceAssign { target, value }` |
| `!x` / `-x` | `Not { expr }` / `Neg { expr }` |
| `a \|^ b` / `a \|^= b` | `Xor { left, right }` / `XorAssign { target, value }` |
| `struct @S` / `struct @S: u32` | `ScopeStruct { name, addr: Native/U32/U16 }` |
| `<@s>` / `for<@s>` | `ScopeParam { name }` / `ForScope` |
| `@p^`、`@p~`、`@p{...}` | `Access { scope, mode }` |
| `@g { ... }` | `Merge { target, body }` |
| `with ...` | `Contract { ... }` |
| `go`、`select`、`sync`、`with sync` | `Go` / `Select` / `SyncBlock` / `Contract` |
| `#name { ... }` | `SyntaxExt { name, body }` |

---

## 2. 符号终态与词法规则

原则：**前缀表示值运算，后缀表示指针、投影或控制**。类型写法与表达式写法保持一致：若 `x: T`，则 `x^: T^`，`x~: T~`，`x@p: T@p`，`x.^&: T^&`，`x.~&: T~&`。

- **词法最长匹配**：`!=`、`??`、`??=`、`?.`、`?[`、`.*`、`.^&`、`.~&`、`|=`、`|^`、`|^=` 各为独立记号。`&` 仅作按位与，`*` 仅作乘法，`^` 与 `~` 仅作借用/指针后缀。
- **类型后缀组合**：后缀从左到右组合：`T@?` 为可选域指针，`T?@` 为装有可选值的槽，`T??`（词法 `??` 在类型位置拆分为两层 `Optional`）为嵌套可选。`!` 在类型中结合最松，成功类型在前、错误类型在后：`T!E`、`T?!E`、`T!(E1 | E2)`。
- **字符串字面量类型**：`[u8]^`（静态来源）。
- **逻辑与位运算**：`!x` 对布尔为逻辑非、对整数为按位取反；`a |^ b`、`a |^= b` 为按位异或。
- **模式**：`p^`、`p~` 为借用绑定（用于复合模式时匹配并解引用对应引用类型）；`p?` 匹配非空并绑定载荷，可组合为 `p^?`、`p~?`。
- **语法扩展**：以 `#name { ... }` 调用，替代旧 `name! { ... }`；扩展结果同样只能产出上述具名节点并经完整语义核验。
- **旧写法退出**：`&T`、`&mut T`、`&x`、`&mut x`、`*x`、`x?`（传播）、`~x`、`a ^ b`、`a ^= b`、`ref p`、`ref mut p`、`<life a>`、`'a`、`error_ok`、`error_err`、`with x = expr { ... }`、`name! { ... }`、`Transfer`、`Sync` 一律静态拒绝并输出指向新写法的迁移诊断。

---

## 3. 空值与错误的链式处理

`T?` 与 `T!E` 统称可失败值，以下操作均作用于最外一层：

- **传播 `x!`**：只做早退，从不 panic。
  - `T!E` 要求所在函数或闭包返回 `U!F`，且 `E` 与 `F` 相同或为 `F` 匿名联合的成员（或子联合）时自动注入；不做其他隐式类型转换。
  - `T?` 要求返回 `U?` 或 `U?!F`（返回 `.ok(Option.None)`）；在返回 `U!E` 的函数中传播 `T?` 静态报错并提示使用 `x.ok_or(e)!`。
- **错误构造**：期望类型唯一确定时可隐式注入（含向 `T!(E1 | E2)` 的唯一错误成员注入）；显式构造统一使用 `.ok(v)` 与 `.err(e)`。
- **可选链 `x?.f`、`x?.m(a)`、`x?[i]`**：遇到空值或错误即短路跳过其后整条后缀链。链中出现的 `!`、调用、成员与下标只在未短路时求值。
  - 链的结果展平但不剥离泛型类型参数 `T`（保持参数多态性：实例化 `T = i32?` 时 `Wrapper<T>?` 的 `w?.inner` 仍为 `T? = i32??`）：仅有空值得 `R?`，仅有错误得 `R!(E1 | E2 ...)`，两者皆有得 `R?!(E1 | E2 ...)`。
  - 链式赋值 `a?.f = rhs` 只求值一次 `a`，为空时跳过右侧与写入，写入位置须可变。
- **空替代 `x ?? d` 与写回 `a ??= v`**：
  - `??` 右结合、右侧惰性求值，作用于 `T?` 与 `T!E`（后者丢弃错误值）。右侧可为载荷类型 `T`、另一可失败值、或发散表达式（`return`、`break`、`continue`、`panic(...)`）。
  - `a ??= v` 仅作用于可变 `T?` 位置，左侧仅求值一次，非空时不求值右侧。
- **优先级**：后缀高于前缀（`!ok()!` 等价于 `!(ok()!)`）；`??` 低于算术、移位、位运算与范围，高于比较与逻辑（`a ?? 0 + 1` 为 `a ?? (0 + 1)`，`a ?? 0 == n` 为 `(a ?? 0) == n`）。
- **强制取值**：统一使用 `.unwrap()` 与 `.expect(msg)`。

---

## 4. 裸指针与外部接口

- **类型**：`T^&`（只读裸指针）、`T~&`（可读写裸指针）、不透明目标 `c_void`（仅允许出现在裸指针之后，禁止按值构造、传递或解引用 `c_void`）。`T^&?` / `T~&?`（`Option<RawPtr>`）在 ABI 与代码生成中采用零值空指针优化（单一机器指针，空为 `null`）。
- **取裸地址**：`x.^&` 对任意具址位置合法，`x.~&` 要求位置可变。取裸地址安全，**不建立借用、不延长存活期、不产生 loan**。
- **安全转换**：`T~& -> T^&`、`T^ -> T^&`、`T~ -> T~&`、`T~ -> T^&`、任意 `T^& -> c_void^&`、任意 `T~& -> c_void~&` 以及 `.cast_const()`、`.addr()`、`==`、`!=` 均安全。
- **Unsafe 操作**：解引用 `p.*`、偏移 `p.add(n)`、可写升级 `.cast_mut()` 与跨类型重解释 `.cast::<U>()` 必须在 `unsafe { ... }` 块内执行。经 `T^&` 写入恒为编译错误（即使在 `unsafe` 内）。
- **独立核验**：`zil-check` 沿控制流图独立跟踪 `unsafe` 嵌套深度（`UnsafeEnter` / `UnsafeExit`），拒绝任何在深度为 `0` 处出现的裸指针解引用、`PtrAdd`、不安全 `PtrCast`，以及分支汇合或函数返回处不平衡的 `unsafe` 深度，即使证书被伪造亦不得通过。
- **跨线程约束**：裸指针默认不满足跨线程安全传递；外部 `extern "C"` 函数接受 `T^&`、`T~&`、`c_void^&`、`c_void~&` 与 `Option<RawPtr>`。

---

## 5. 保留能力 Trait

编译器推导的内建能力 trait 统一为：`Send`、`Share`、`Linear`、`StableAddr`、`SyncOnly`（以及既有 `Copy`、`Drop`、`Fn`/`FnMut`/`FnOnce`）。用户代码不得声明或伪装这些保留 trait 名称；旧名称 `Transfer` 与 `Sync` 已退出并提示改用 `Send` 与 `Share`。
