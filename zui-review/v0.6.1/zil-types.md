# ZUI 的孩子类型与 ZIL 的数组推导

评审基线 [review-zui @ 0ea0bf39](https://github.com/zil-lang/zil/tree/0ea0bf39adeaa04ad4c4bc8ee4600c54b58464aa/zui-review/v0.6.1) · [ZIL 0.10 主线 d1c6f78](https://github.com/zil-lang/zil/commit/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2) · [作者接口原稿](zui-design-v0.6.1.md)

**保留 `u.col("gap-8", [ … ])`。ZUI 在构造器返回时统一孩子类型，ZIL 优先补齐已知元素类型的传递。** 目前没有理由改变 `[]` 的文法、布局或所有权。下文第 1 节给出设计稿第一章的接口修订建议。第 3、4 节是上游候选需求，未提单，均不阻塞检查器。

## 1　同一个父节点究竟需要知道什么

输入框需要编辑模型和占位文字，按钮需要激活行为。列布局只需要按序接收本轮可挂接的孩子。**专有参数在进入父容器之前就有了唯一的检查位置。** 若父容器按所有控件的联合处理孩子，每新增一种控件就要扩充这个集合。即使通过泛型消除手写分支，父容器仍会依赖它用不到的类型信息。

GM 指出的风险成立，但有一个条件。`.ph()` 的接收者是专用类型，不能推出整个链仍是专用类型。看最后一个表达式的结果即可。如果都返回 `El<@r>`，数组成立。如果 `InputEl`、`ButtonEl` 仍各自返回自身，就连 `if flag { input } else { button }` 和组件的单一返回类型也要处理同样的分歧。这两处都超出了数组规则的作用范围。

### 建议的作者接口

```zil
u.col("gap-8", [
    u.inp("Ctl", .{ value: m.query, ph: "搜索事件" })
        .name("搜索事件").target(Search),
    u.btn("Act", "筛选").expanded(m.open).tog(m.open),
    u.show(hint, u => u.txt("tx-mut", "回车定位")),
    u.fb_with(m.results, render_rows, searching, retry_search),
])
```

以上为拟议 API。`hint` 是构造时的布尔值。四项最终都得到 `El<@r>`，不要求每项补 `.el()`。

| 原稿或来稿中的用法 | 建议落点 | 决定依据 |
|---|---|---|
| `inp(...).ph(...)` | 固定两个参数，第二个为具体的输入配置。没有占位时写 `.{ value: m.query }` | 必填绑定和默认字段由同一类型检查。避免假定第三个实参可以省略，也不让 `txt(...).ph(...)` 通过检查。占位文字不代替无障碍名称 |
| `fb(...).pending(...).failed(...)` | 常见形式 `fb(resource, ready)`。需要定制时用 `fb_with(resource, ready, pending, failed)`，加载和失败视图可用具名函数 | 修正我上一轮把专有方法挂在统一返回类型上的建议。函数参数分别提供闭包上下文，任一入口直接返回 `El`。挂接后仅构造命中分支 |
| `item(...).sel(...)` | `u.item("Event", .{ selection: m.selected, key: row.key() }, [u.txt("", row.title())]).cmd(Locate(row.key()))` | 选择属于列表协议。选择与激活可同时存在。第二个参数为行配置，第三个统一为子项数组 |
| `name / target / disabled`，`cmd / tog / expanded` | 前一组对应通用语义、寻址与禁用。后一组仅在可解释为组合行为时保留短链 | `cmd` 和 `tog` 竞争同一默认激活入口，禁止静默覆盖。提供激活须同时定义键盘、焦点和辅助操作。与原生编辑冲突的组合在挂接时明确拒绝。`expanded` 仅反映实际控制的展开状态 |
| 单次显隐、持续显隐、循环 | `show(bool, build)`、`when(source, build)`、`frag` 或 `list` | `show(false, …)` 不调用构造函数，返回无节点的空位，后续兄弟的声明位置不变。`when` 拥有动态范围。大量数据继续按窗口拉取 |

统一 `El` 的代价是失去部分角色的静态区分。专有选项靠配置类型静态拒绝，跨控件组合由库校验。第三方控件也可先用自己的强类型配置或构造器，最后经普通组件函数交出 `El`。复杂控件将来若普遍需要保留专用链，可以给 `frag` 的构造上下文提供逐个 `push(child)` 的泛型入口，每次调用单独检查和归一化。不引入整棵树的泛型类型。

### 数组、切片与挂接分工

- **短的固定声明**用 `kids: [El<@r>; N]` 和 `#N: usize`。入口只转发 `kids[..]^` 给接收 `[El<@r>]^` 的共享实现。`N` 是表达式槽数，`none` 可产生零个实际节点，`frag` 可产生多个。数组长度不等于挂接数。
- **已有动态数据**直接借切片或写入构造上下文。共享实现只在调用中读句柄，记录候选父子关系，不把数组地址或切片保留到下一帧。域相同仍可能有两个根。挂接要核对根、构造轮次、单次挂接与成环，复制句柄不复制挂接权。
- **成本**来自短期句柄数组、线性扫描和按长度产生的入口。相同元素类型、相同长度无需按控件种类排列再专门化。[已有转发样例](../v0.5.2/probes/b_tree.zil)和[旧复核](../v0.5.2/review.md)显示不同长度确有不同入口。没有据此声称无复制、无分配或编译成本可忽略。

## 2　其他语言在哪一步统一类型

| 对照 | 实际机制 | 适合 ZIL 的部分 |
|---|---|---|
| Rust | [数组元素同型](https://github.com/rust-lang/reference/blob/e88e83147c199adbf35ebf3619278fb20d310037/src/expressions/array-expr.md#L18-L24)，已知 `[U; n]` 时[期望类型逐项传递](https://github.com/rust-lang/reference/blob/e88e83147c199adbf35ebf3619278fb20d310037/src/type-coercions.md#L83-L98)。`&[T; N]` 可在[受支持的指针位置](https://github.com/rust-lang/reference/blob/e88e83147c199adbf35ebf3619278fb20d310037/src/type-coercions.md#L155-L163)[变为切片引用](https://github.com/rust-lang/reference/blob/e88e83147c199adbf35ebf3619278fb20d310037/src/type-coercions.md#L185-L191) | `f(&[a,b])` 仍有显式借用。实现同一个 trait 或 `Into` 并不会自动把任意 `[a,b]` 变成目标数组 |
| GPUI | [`child` 和 `children` 的实际实现](https://github.com/zed-industries/gpui/blob/ae352876787d0f3ec39592b7ba8fc6186eb4700e/crates/gpui/src/element.rs#L198-L218)中，逐个 `child` 可以每次选不同的具体类型，批量 `children` 接收有一个 `Item` 类型的迭代器。二者均汇入 `AnyElement` | 保留逐个添加作为扩展手段。常用数组里提前返回统一句柄，比在每个调用点写转换更合适 |
| Blood 语言 | [列表检查器](https://github.com/anomalyco/blood/blob/d97d31408ba88e990b37bd2f17f41966c53e2d58/compiler/check/expr/collection.blood#L83-L189)按数组、切片、`Vec` 等上下文取得元素提示，还利用部分已知的信息。[不匹配例](https://github.com/anomalyco/blood/blob/d97d31408ba88e990b37bd2f17f41966c53e2d58/compiler/check/list_tests.blood#L33-L57)仍拒绝布尔和字符串混放。[数组借成切片](https://github.com/anomalyco/blood/blob/d97d31408ba88e990b37bd2f17f41966c53e2d58/compiler/check/expr/coerce.blood#L638-L650)要求元素类型精确匹配 | 先借鉴元素提示。把字面量直接构造成拥有容器、把数组借成切片是另外两项决定 |
| Blood UI | [`v.col` 接收构造函数](https://github.com/anomalyco/blood/blob/d97d31408ba88e990b37bd2f17f41966c53e2d58/docs/guide/ui.md#L24-L34)，[按钮函数](https://github.com/anomalyco/blood/blob/d97d31408ba88e990b37bd2f17f41966c53e2d58/pkg/ui/kit/button.blood#L95-L106)接收 `mut View` 与专有样式，直接向视图写入 | 适合循环和命令式构造。它没有借助语言的异构数组解决这个问题 |
| Dart / Swift | [Dart 集合控制流](https://github.com/dart-lang/language/blob/34bb30f666a601ef9aec6df85616cf04056f89ff/accepted/2.3/control-flow-collections/feature-specification.md#L268-L289)可在运行时改变项数。[Swift Result Builders](https://github.com/swiftlang/swift-evolution/blob/d0aae69cad105358714847c79c2d4be5f16019fb/proposals/0289-result-builders.md#L66-L76)可把各表达式交给构造方法组合 | 前者解决数量，后者改变代码的构造过程。把它们直接塞进定长数组会引入长度、存储或类型组合的新规则 |

ZIL 已有三种清楚的表示。位置类型各异用 `(A, B)`。有限变体需要按索引遍历用显式 `[A | B; N]` 或具名枚举。开放的组件集合在模块边界交出 `El`。[匿名联合](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/_zil_design.md#L246-L249)带标签，增加变体可能改变表示与分派。默认把误混的一个值推成新联合会把报错推迟到消费端。装箱成动态对象又引入了本场景用不到的所有权和分派选择。

## 3　最值得现在交给 ZIL 的需求

### L10　定长数组在推导长度时保留已知元素类型

**建议按类型推导缺口提报，优先级候选 P2。** [上下文记录规则](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/_zil_design.md#L282-L285)要求有确定期望类型。下例的 `A` 已经确定，只有 `N` 需要推导。让库作者把数组长度参数化，不应迫使调用者重写每一个记录。

```zil
struct A { n: i32, v: i32 = 0 }
fn take<#N: usize>(xs: [A; N]) -> i32 { i32(N) }
fn main() -> i32 { take([.{ n: 1 }, .{ n: 2 }]) }
```

用上述主线构建的 `zil 0.10.0` 执行 `zil check FILE --diagnostic-format short`。以下仅为类型和静态核验结果，未测运行时间，也未编译完整 ZUI。

| 改动 | 实际结果 |
|---|---|
| 上面三行原样 | 两个元素都报 `E-RECORD-NO-CONTEXT` |
| 只把调用改成 `take.<2usize>([.{ n: 1 }, .{ n: 2 }])` | 通过 |
| 保持推导 `N`，两个元素改成 `A { n: 1 }`、`A { n: 2 }` | 通过 |
| 令 `A`、`B` 各只有 `n: i32`，形参为 `[A \| B; N]`，调用 `take([a,b])`，其中 `a: A`、`b: B` | 报 `E-TYPE-MISMATCH`，第二项期望 `A`。只加 `.<2usize>` 通过 |
| `take<#N: usize>(xs: [i32; N])` 接收 `[]` | 通过。改为 `take<T, #N: usize>(xs: [T; N])` 且无其他 `T` 的约束时，报 `E-TYPE-INFERENCE`，合理 |
| 形参 `[i32]^`，传 `[1,2]` 或 `[1,2]^` | 分别得数组和数组引用，均报 `E-TYPE-MISMATCH`。传 `[1,2][..]^` 通过。这是 L8，和 L10 独立 |

同一次核对中，两个普通方法分别接收输入配置和空参数，均返回 `El<@r>`。`u.col([u.inp(.{ value: 1, ph: 2 }), u.btn()])` 经 `[El<@r>; N]` 转发到只读切片通过。此处 `value/ph` 用整数代表，未检验真实绑定存储。**内层 `inp` 的形参已经给记录提供上下文，所以当前组件写法无需等待 L10。**

<details>
<summary>展开查看同型句柄与切片转发的核对源码</summary>

```zil
struct @Ui { k: i32 }
struct El<@r> { u: Ui@r }
struct Input { value: i32, ph: i32 = 0 }
impl Ui {
    fn inp<@r>(self: Ui@r, opts: Input) -> El<@r> { El { u: self } }
    fn btn<@r>(self: Ui@r) -> El<@r> { El { u: self } }
    fn col<@r, #N: usize>(self: Ui@r, kids: [El<@r>; N]) -> i32 { attach(kids[..]^) }
}
fn attach<@r>(kids: [El<@r>]^) -> i32 { i32(kids.len()) }
fn main() -> i32 {
    let u: Ui@ = Ui { k: 1 }@;
    u.col([u.inp(.{ value: 1, ph: 2 }), u.btn()])
}
```

仅供 `zil check`。返回值是数组长度，未执行挂接。

</details>

[前端源码](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/crates/zil-typeck/src/infer/expr.rs#L1430-L1456)显示，普通非空数组的逐项期望路径匹配 `Array`，紧邻的重复数组还识别 `ArrayConst`。[无目标路径](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/crates/zil-typeck/src/infer/expr.rs#L201-L225)则约束各元素到一个共同类型。这与现象吻合。应同时检查泛型调用构造期望类型的位置，尚不能断定只补一个匹配分支就足够。

**建议的推导规则**　形参已给出 `[E; N]`，且 `E` 已足以确定目标时，先把 `E` 传给每个元素，按原有记录、联合注入和借用规则检查，再把实际项数与 `N` 统一。空数组只提供长度零。未知 `T` 不根据字段名搜索全局类型，也不合成联合。相同 `N` 出现在两处时长度冲突必须报错，错误元素定位到其本身。保持左到右、一次求值、部分初始化清理和独立核验。

此改进同样服务于协议字段表、批量几何顶点与命令表。限定为已有目标的单向传递，不枚举候选组合，不增加运行期表示。过渡期可写具名记录或显式长度。若上游确认规范已有此义务，再转为误拒修复。

### L11　域不匹配要显示来源，再评估能否省略

[ZIL 已有借用来源与裸 `@` 的省略规则](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/spec/scope.md#L256-L297)。`T^s` 关心借用能否覆盖所需区间，`T@s` 还标识对象所在的域。对照 [Rust 唯一输入生命周期与接收者规则](https://github.com/rust-lang/reference/blob/e88e83147c199adbf35ebf3619278fb20d310037/src/lifetime-elision.md#L22-L31)，直接把“唯一输入”推广到任意嵌套域参数可能改变身份约束。

```zil
struct Ui { k: i32 }
struct El<@r> { u: Ui@r }
fn kid(u: Ui@) -> El<@_> { El { u: u } }
fn col<@r, #N: usize>(kids: [El<@r>; N]) -> i32 { i32(N) }
fn main() -> i32 { let u: Ui@ = Ui { k: 1 }@; col([kid(u), kid(u)]) }
```

上例在返回构造处报 `E-TYPE-MISMATCH`，人类可读信息是 `` expected `El`, found `El` ``。改成 `fn kid<@r>(u: Ui@r) -> El<@r>` 通过。`fn kid(u: Ui@) -> Ui@ { u }` 的直接返回也能通过。因此先提诊断改进，要求显示冲突的域参数或尚未绑定的位置、输入来源与建议的显式签名。此例不足以判定 `El<@_>` 必须被接受。

**语义扩展暂缓。** 如果后续大量工厂函数需要重复写同一个域，可评估复用已有的 `<@_>`。限一个明确的输入域、结果名义类型的一个域槽，等价展开成显式签名后再做权限和逃逸检查。遇到多个可能来源、嵌套回调或独立分配域就要求写明。不得用调用者后续用途反推域，不得把两个不同根当作同一实例。

## 4　其他需求如何分流

| 项目 | 本轮建议 | 适用边界 |
|---|---|---|
| 泛型记录里的闭包 | 建议单列为 L12 推导增强候选，次于 L10 | [之前同约束的对照](discussion.md)中，记录字段里的未标注闭包失败，显式参数与直接实参通过。仅在字段对应唯一已知 `Fn^` 入参签名时传递提示。捕获、权限、存活期照旧校验。可复用于解析器回调、流处理配置 |
| L8 数组到切片 | 暂用显式切片或薄转发。若真实工程显示大量按长度实例化带来成本，优先评估 `[T; N]^ → [T]^` | 只在确知期望只读切片时转换已有借用，保留原来源和期限。不得隐式取可变借用、延长临时值、分配 `Vec` 或做逐项转换。此方案仍需显式 `^`，**不会**直接接受裸 `[a,b]` |
| L9 尾参默认值 | 暂缓 | [现行文法](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/spec/grammar.ebnf#L13-L36)区分字段默认值和形参。先让选项进入具体记录。如果跨库频繁出现仅差末个选项的函数对，再评估只允许尾部、常量默认值和可追踪的跨包默认值变更 |
| `r.fmt`、ZSS 字面量 | 优先补标准库的写入式格式化与既有 L1 静态 UTF-8 读取。暂无插值语法需求 | 先用明确类型的写入器。通用格式串检查、参数个数和精度规则需独立定义，ZSS 静态词表校验同样能复用编译期字节读取 |
| `[]` 自动装箱、推导联合、任意 `Into`、UI 专用语法 | 不采纳 | 开放组件在库边界统一，封闭数据由作者声明联合。保持错误位置明确、存储可见、候选搜索有界 |

**文本的实际成本。** [整数格式化](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/lib/std/int.zil#L1-L5)已有定长结果，[Windows 浮点格式化](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/lib/std/windows/float.zil#L152-L169)使用固定有效数字，不能据此承诺支持 `{:.1}`。建议派生文本按需写入本次求值独占的缓冲区，与旧文本比较，变化时再把结果转到实例拥有的存储。嵌套求值不能覆盖未读内容。超容量要扩容或报告失败，禁止静默截断关键文字。可争取稳态复用，不能承诺任何文案都零分配。

**另外两处样例校正。** GM 的文档写入例使用了 Rust 风格的 `?` 早退。[ZIL 的传播运算符是 `!`](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/_zil_design.md#L165-L170)，可用 `-> ()!Conflict` 配合 `doc.expect_rev(...)!;`。完成校验也不能排除更新索引或写入历史时失败，仍需先备齐资源或具备回滚能力。高频状态徽标优先绑定具体 `tone` 或状态值，避免每次拼整串样式再解析。

## 5　协作与实施顺序

沿用[既有分工](../v0.5.4/zil-zui-collaboration.md)。本轮核对仓库标签有 `area/zui`、`bug`、`enhancement`、`question`，没有来稿举例的 `from:zui` 和 `gap`。对未定性的推导差异，先附最小源码、工具链提交、实际诊断、预期及绕行。只有改变语义时才展开兼容性与四项目标评估。正式结论回到对应 Issue，临时分支不另管状态。

[实施第 1–2 步](zui-goal-v0.6.1.md)先定 `El`、固定数量入口与通用行为。随后接输入、列表与异步边界时按第 1 节划分专有参数。上游优先讨论 L10 和 L11，L12 利用已有缩例继续判断。**留给 GM 的评审重点**是专有类型的保留时长。若有常用控件必须把专有类型带过父容器边界才能保持安全或显著降低作者成本，请给出一个最短的调用例和需要静态拒绝的错误写法。
