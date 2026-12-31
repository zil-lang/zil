# ZUI v0.6.1　组件的上下文传递与数据捕获

评审基线 [6d93178](https://github.com/zil-lang/zil/blob/6d93178650e551ea466e7a2f62fab474de139f99/zui-review/v0.6.1/view-syntax.md) · [显式接口](author-api.md) · [实施规划](zui-goal-v0.6.1.md)

**采纳 GM 的局部遮蔽、跨模块调用和 `Vec` 反例。** 撤回[上一稿](view-syntax.md)第 2 节的统一 `move` 和第 4–5 节依靠前置词表决定调用目标的方案。保留编译期传参、单一构造接口和 ZSS 静态词表预处理。下文修订了 GM 建议的补参时机和延迟闭包规则。L13 仍是语言提案。

## 1　作者只需分别决定两件事

`view` 让调用者在每次执行时提供构造上下文。`move` 让闭包在创建时按值保存用到的外部数据。两次动作可能相隔很多帧。

```zil
import panels as panes;

#view fn inspector(m: Inspector, hint: bool) {
    col("Panel gap-8", [
        btn("Act", "筛选").expanded(m.open).tog(m.open),
        show(hint, view { txt("tx-mut", "回车定位") }),
        when(m.open, move view { check("仅看差异", m.only_diff) }),
        panes.summary(m),
        fb_with(m.results, render_rows, searching, retry_search),
    ])
}
```

这是期望写法，当前 ZIL 尚不支持。示例假定 `m` 只含允许长期持有的可复制句柄，`panes.summary` 是公开组件。`move` 留下的是 `m.only_diff` 句柄，勾选状态仍可变化。若先读出布尔值再捕获，留下的就是那个时点的值。ZIT 的动态读取时点不能由简写改掉。

| 情形 | 等价的显式写法 | 决定因素 |
|---|---|---|
| 本次构造内按需显示 | `u0.show(hint, u1 => u1.txt("tx-mut", "回车定位"))` | `show` 在返回前用完回调，允许短借用 |
| 延迟展开筛选 | `u0.when(m.open, move u1 => u1.check("仅看差异", m.only_diff))` | 按值留住句柄，展开时才收到 `u1` |
| `move view(row) { … }` | `move (u2, row) => …` | 每次得到当次的上下文和行，动作只存稳定键 |
| 跨模块直接调用 | `panes.summary(u0, m)` | 从目标声明获知首参角色 |
| 传递组件函数 | `u0.fb_with(m.results, render_rows, searching, retry_search)` | 函数值保留完整签名，调用方稍后传入上下文 |

普通块沿用本层上下文。每个 `view` 块都用自己的形参遮蔽外层，哪怕两次恰好收到同一个句柄。普通闭包、事件、派生计算和 `go` 都不继承隐式绑定。无捕获的面板优先直接传函数名。

## 2　L13 可以比通用宏系统小很多

**先在普通函数的首参上表达意图。** 下面的 `#[context]` 是建议的参数属性名。ZIL [文法允许参数属性](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/spec/grammar.ebnf#L28-L32)，[解析器也在读取参数时收集属性](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/crates/zil-syntax/src/parser/items.rs#L483-L486)。这只说明有现成的语法位置，绑定语义仍需实现。

```zil
fn inspector<@r>(#[context] u: Ui@r, m: Inspector, hint: bool) -> El<@r>
```

按提案，标记后的函数体可以直接写 `col(…)`，遇到同名冲突可写 `u.col(…)`。调用方也能识别跨模块组件。**省去重复的 `u.` 和缩短函数头可以分开交付。** 首版只允许标记普通函数的第一个参数，且该参数须为域指针 `T@r`。绘图命令记录器和编码器也能使用。无需开放任意类型的隐式搜索、自动借用或多个候选上下文。

`#view fn` 只需按库提供的一份签名模板生成域参数、这个首参及 `El<@r>` 返回类型。`view` 块只需生成带新上下文形参的闭包，保留作者写下的 `move`。两者都不需要知道正文中哪个名字是控件。模板如何导入可等 ZIL 声明扩展方案确定，先保留上面的长签名。若支持短写，`view { … }` 只在显式启用的组件语法内作为构造块识别，避免在普通 ZIL 中抢占同名记录构造。生成的绑定使用独立符号。

### 名字先有归属，调用再补参数

1. **裸名遵守词法遮蔽。** 局部 `key` 优先。它不可调用时就地报错，不能退回 `u.key`。普通可见名字按 ZIL 规则解析，只有无普通绑定的裸调用才查询当前这一个接收者的可见方法。找不到或有歧义就诊断，不按哪个调用能通过类型检查来回试探。
2. **限定名先区分模块和对象。** 按[普通模块导入](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/spec/grammar.ebnf#L7-L11)解析 `panes.summary`。只有明确标记的直接函数调用在有上下文时补首参。普通 `panes.format(m)`、`obj.summary(m)` 和 `.cmd(…)` 保持原义。首参恰好是 `Ui@r` 不构成授权。
3. **一次只用最内层绑定。** 当前绑定与目标首参不兼容就报错，不向外找。在没有绑定的普通函数里照写 `panes.summary(u, m)`。在已绑定区域需要显式指定另一根时，使用带完整签名的函数值或普通显式辅助函数。不按参数个数切换模式。[函数值调用](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/crates/zil-typeck/src/infer/call.rs#L4114-L4123)始终保留首参，不偷偷闭包化。
4. **标记随公开声明导出。** 同一符号的别名保持同一语义。增删标记会影响调用方的源码兼容性与缓存，完整函数值类型和底层调用约定仍与显式写法一致。用户无需维护跨文件组件清单。

### 为什么不能只在类型检查结束后处理

GM 说得对，Compose 确实在 [IR 阶段加参数](https://github.com/JetBrains/kotlin/blob/c923a1cf14b0f1b3997a5b88ad282e00548a7b86/plugins/compose/compiler-hosted/src/main/java/androidx/compose/compiler/plugins/kotlin/lower/ComposerParamTransformer.kt#L509-L525)。它也在 [K2 前端用已解析的函数符号检查调用环境](https://github.com/JetBrains/kotlin/blob/c923a1cf14b0f1b3997a5b88ad282e00548a7b86/plugins/compose/compiler-hosted/src/main/java/androidx/compose/compiler/plugins/kotlin/k2/ComposableCallChecker.kt#L55-L70)。ZUI 另外还要让普通函数值保留真实的 `Ui@r` 首参。

在 ZIL 当前实现中，[直接调用先核对实参数量](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/crates/zil-typeck/src/infer/builtins.rs#L1950-L1964)，随后[按形参约束推导闭包参数](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/crates/zil-typeck/src/infer/builtins.rs#L2025-L2088)。若声明有两个参数而调用只写一个，等到 IR 才第一次补参，前端早已报错。若把首参从所有前端签名抹去，`fb_with` 又失去了它要检查的完整函数值。

**推荐在调用目标确定后、该次调用校验参数数量与推导实参前，建立包含上下文的逻辑参数列表。** `col` 走真实方法调用，`panes.summary` 走普通函数首参。[方法接收者有专门的借用处理](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/crates/zil-typeck/src/infer/builtins.rs#L1984-L2016)，不可把普通首参一律伪装成方法接收者。域、权限、捕获、清理和独立核验都应看见与手写相同的调用。后端可以晚些生成传参指令。

[编辑器语义索引](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/crates/zil-typeck/src/semantic_index.rs#L1-L13)可以复用。还需把隐藏首参映射到来源、让签名提示按可见参数编号、让重命名检测遮蔽，并在组件标记或可见方法变化时更新调用方。这里仍有工具链成本。

## 3　捕获、存活与能调用几次分别检查

- **怎么捕获**按 [ZIL 捕获表](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/_zil_design.md#L330-L342)。普通 `view` 依用途借用或移动，消费非 `Copy` 值仍会移动。`move view` 在创建时复制或移动，哪怕 `show(false, …)` 从未调用正文。已有借用的来源期限不会延长。
- **能存多久**由接收方实际持有环境的时间决定。`show` 要保证回调不被保存或转发给长期持有者。[`with sync`](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/_zil_design.md#L319-L324) 只保证不挂起。延迟分支可以无捕获，也可以持有存活期足够的域句柄。短命行借用加上 `move` 依然不能跨帧。
- **能调用几次**由 `Fn^ / Fn~ / Fn` 合同决定。移入一个向量后每次只读，与第一次调用就消费向量，是不同的调用能力。需要重建的分支不能接受仅能消费一次的环境。

因此推荐把长期持有的数据显式写成 `move view`，不按 `when / list / tab` 的名字自动加 `move`。同样的构造函数放进窗口或 HUD 都沿用原有的根、候选轮次、槽位代际和重复挂接检查。

## 4　结论与证据范围

[第 1–4 步](zui-goal-v0.6.1.md)照常使用显式接口。语言侧优先评审首参标记和直接调用规则，再决定如何缩短函数头和构造块。静态 ZSS 词表的校验和预处理可以独立推进。此次没有改动编译器、提交新 Issue 或调整已有排期。

在 [ZIL d1c6f78](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/_zil_design.md) 上用 `zil check` 独立复核 GM 的两个问题。只核验下列**手写普通 ZIL**。同步缩例无法证明跨帧持有合法，也未验证拟议语法。

<details>
<summary>同步 show 只读 Vec，强制 move 导致后续读取失败</summary>

将下例单独保存为 `show.zil` 并执行 `zil check show.zil`。保留 `move` 时第 16 行再次读取 `xs` 触发 `E-SAFETY-SOLVE: use of moved value xs (UseOfUninit)`。只删除第 15 行的 `move` 即到达 `verify`。

```zil
struct @Ui { base: i32 }
struct El<@r> { ui: Ui@r, n: i32 }
impl Ui {
    fn txt<@r>(self: Ui@r, n: i32) -> El<@r> { El { ui: self, n: n } }
    fn col<@r, #N: usize>(self: Ui@r, xs: [El<@r>; N]) -> El<@r> { self.txt(i32(N)) }
    fn show<@r, F>(self: Ui@r, yes: bool, f: F) -> El<@r> where F: Fn^(Ui@r) -> El<@r> {
        if yes { f(self) } else { self.txt(0) }
    }
}
fn header<@r>(u0: Ui@r, yes: bool) -> El<@r> {
    var xs: Vec<i32> = Vec.new();
    xs.push(42);
    u0.col([
        u0.txt(i32(xs.len())),
        u0.show(yes, move u1 => u1.txt(i32(xs.len()))),
        u0.txt(i32(xs.len())),
    ])
}
fn main() -> i32 {
    let u: Ui@ = Ui { base: 0 }@;
    let e = header(u, true);
    if e.n == 3 { 0 } else { 1 }
}
```

</details>

<details>
<summary>带域参数的三个函数名直接传给 fb_with，通过 verify</summary>

将下例单独保存为 `fb.zil` 并执行 `zil check fb.zil`。这个调用点无须给三个函数名手写 `.<@r>`。

```zil
struct @Ui { base: i32 }
struct El<@r> { ui: Ui@r, n: i32 }
impl Ui {
    fn txt<@r>(self: Ui@r, n: i32) -> El<@r> { El { ui: self, n: self.*.base + n } }
    fn fb_with<@r, R, P, F>(self: Ui@r, res: i32, ready: R, pending: P, failed: F) -> El<@r>
        where R: Fn^(Ui@r, i32) -> El<@r>, P: Fn^(Ui@r) -> El<@r>, F: Fn^(Ui@r) -> El<@r>
    {
        if res > 0 { ready(self, res) } else if res == 0 { pending(self) } else { failed(self) }
    }
}
fn render_rows<@r>(u: Ui@r, rows: i32) -> El<@r> { u.txt(rows) }
fn searching<@r>(u: Ui@r) -> El<@r> { u.txt(0) }
fn retry_search<@r>(u: Ui@r) -> El<@r> { u.txt(-1) }

fn inspector<@r>(u0: Ui@r, res: i32) -> El<@r> {
    u0.fb_with(res, render_rows, searching, retry_search)
}
fn main() -> i32 {
    let u: Ui@ = Ui { base: 10 }@;
    let e = inspector(u, 5);
    if e.n == 15 { 0 } else { 1 }
}
```

</details>
