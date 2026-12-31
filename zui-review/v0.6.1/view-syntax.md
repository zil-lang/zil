# ZUI 组件简写提案　让编译器传递构造上下文

基于 [review-zui @ b347a81](https://github.com/zil-lang/zil/tree/b347a818ac3d401b8227894e1cb88344a2a79510/zui-review/v0.6.1) 的[作者接口](author-api.md)和[设计正文](zui-design-v0.6.1.md)。本文是设计建议。`#view fn` 和 `view { … }` 是建议写法，当前工具链尚不支持。文中控件沿用拟议的 ZUI 接口。

**推荐在组件定义处标一次 `#view`，控件直接写 `col / btn / txt`。编译时把每次调用还原成带显式上下文的普通 ZIL。** 手写完整形式仍是公开接口。两种写法能互调，运行时只维护一套构造与挂接机制。无需线程局部变量、全局当前窗口或第二棵蓝图树。

## 1　希望作者实际写出的代码

```zil
syntax use zui.views as view;

#view fn inspector(m: Inspector, hint: bool) {
    key("Ctrl+F", FocusSearch);
    col("Panel gap-8 p-16", [
        inp("Ctl", .{ value: m.query, ph: "搜索事件" })
            .name("搜索事件").target(Search),
        btn("Act", "筛选").expanded(m.open).tog(m.open),
        when(m.open, view { check("仅看差异", m.only_diff) }),
        show(hint, view { txt("tx-mut", "回车定位") }),
        fb_with(m.results, render_rows, searching, retry_search),
    ])
}

#view fn render_rows(rows: Rows) {
    list("events", rows, .{ row_h: 32 }, view(row) {
        item("Event", .{ key: row.key(), selection: rows.selection }, [
            txt("flex-1 trunc", row.title()),
        ]).cmd(Locate(row.key()))
    })
}
```

`Rows` 在此代表带选择句柄的结果视图。`Inspector` 和 `Rows` 只让可长期持有的句柄进入延迟构造。`row` 是本次构造的临时访问，动作仍只保存稳定键。

- `#view fn` 声明一个产生单个 `El` 的普通组件。与业务相关的参数照写，固定的域参数、`Ui` 入参和返回类型由这个声明形式给出。
- `view { … }` 显式表示“由调用者提供构造上下文的内容”。`view(row) { … }` 再接一个行参数。执行次数由接收它的 API 决定。`show` 在本次构造中按需调用，`when` 按状态进入分支，`list` 按窗口建行。
- 属性位置的 `r => …` 仍计算值，`() => …` 仍是普通闭包。业务函数、`if`、记录、数组、`match`、`!` 和修饰链沿用 ZIL。`render_rows` 作为函数值传入时不提前执行。
- `tab` 等专有构造器保留自己的返回类型。`tabs("Tabs", m.active, [tab(Page.Diff, "差异", view { diff_pane(m) })])` 仍由 `tabs` 校验直接子项。需要返回 `Tab` 或其他专有类型的辅助函数可用显式签名。

## 2　关键在于编译后发生什么

控件调用的上下文在源码中是可确定的。`col` 的参数确定父子关系，`Ui` 提供构造权限、资源归属、候选登记和读取入口。两者分别处理。

| 作者看到的写法 | 普通 ZIL 中的等价操作 |
|---|---|
| `#view fn inspector(m: Inspector, hint: bool)` | `fn inspector<@r>(u0: Ui@r, m: Inspector, hint: bool) -> El<@r>` |
| `btn("Act", "筛选").tog(m.open)` | `u0.btn("Act", "筛选").tog(m.open)` |
| `when(m.open, view { check("仅看差异", m.only_diff) })` | `u0.when(m.open, move u1 => u1.check("仅看差异", m.only_diff))` |
| `view(row) { item(…) }` | `move (u2, row) => u2.item(…)` |
| `diff_pane(m)`，已声明的组件，在标签内容内 | `diff_pane(u3, m)`，使用这次标签构造收到的参数 |
| `peek(open)`、`key("Ctrl+F", FocusSearch)` | `u0.peek(open)`、`u0.key("Ctrl+F", FocusSearch)`。不改变查询时点或快捷键的作用域 |
| `r => r.get(m.busy)`、`Locate(row.key())` | 保留原来的求值与调用 |

**最重要的反例。** 搜索面板第一次挂接时筛选区关闭。几秒后用户打开，原构造轮次已结束。此时 `check` 必须使用分支调用时传入的 `u1`。若预处理器只是把所有标签都替换成 `u0.xxx`，闭包会持有旧上下文，第一次展开就可能写到失效候选。哪怕两个参数处于同一语言域、同一窗口，仍不能交换。

因此，普通块继承当前词法绑定，嵌套 `view` 新建绑定并遮蔽外层。普通闭包、事件、异步任务、`go` 和派生计算不继承构造绑定。`on_click(() => txt(...))` 在没有显式合法构造入口时直接报错。事件改变模型，随后由构造入口提供新的上下文。独立函数不能借调用栈上恰好有个组件就取得权限。

**捕获规则必须可见。** `view` 块定义为[按值捕获的构造闭包](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/_zil_design.md#L330-L342)，等价于上表的 `move`。示例中的 `m.only_diff` 是复制句柄，后续仍读最新模型。普通值捕获的是快照，非 `Copy` 拥有值按 ZIL 的 `move` 规则转移，之后再使用原值会报错。编辑器应在 `view` 上显示被移动的路径。对同一份数据要用多个分支时宜显式传入可复制句柄。语法提供者不猜测类型，也不自动克隆。借用不能因此延长，临时行、帧缓冲和短命引用仍须通过原有逃逸检查。保留回调环境、撤销和释放的成本与[原接口](author-api.md)一致。

## 3　为何选这条路

| 方案 | 得到什么 | 成本与选择 |
|---|---|---|
| A　显式 `u.` | 归属清晰，普通 ZIL 易调试 | 保留作完整接口、底层库和混合多个上下文时的写法 |
| B　线程局部构造器 | 外观简洁 | 每次调用依赖当前线程状态。嵌套根、再入、异常退出与任务切换都需额外管理。缺少上下文时通常只能运行期发现。放弃 |
| C　先构造值描述 | 描述可独立存放、组合、转交 | 存储可以内联或使用区域分配，未必每个容器都分配堆内存。为省前缀引入第二套表示和消费过程，收益不足 |
| D　编译期补入上下文 | 保留 A 的调用与检查，日常接近 ZIT | 推荐。成本集中在名字绑定、源位置、编辑器支持与增量编译。若展开和手写产生相同的已核调用，就没有由简写引入的逐节点查找或额外分配 |

**修正 GM 对因果的判断。** 省前缀与 GC、全局 `document`、堆分配没有必然关系。[Blood 的构造函数](https://github.com/anomalyco/blood/blob/d97d31408ba88e990b37bd2f17f41966c53e2d58/docs/guide/ui.md#L24-L34)和[套件按钮](https://github.com/anomalyco/blood/blob/d97d31408ba88e990b37bd2f17f41966c53e2d58/pkg/ui/kit/button.blood#L99-L105)显式接收视图。[GPUI 的 Div](https://github.com/zed-industries/gpui/blob/ae352876787d0f3ec39592b7ba8fc6186eb4700e/crates/gpui/src/elements/div.rs#L93-L99)把交互状态放在外部，孩子使用内联容量为 2 的 `SmallVec`，不能据此断定每个孩子序列都会上堆。

最贴近这次需求的是 [Compose 对组件上下文的说明](https://github.com/androidx/androidx/blob/c21c20567fd628c801346cf13af84af82bd2b828/compose/runtime/runtime/src/commonMain/kotlin/androidx/compose/runtime/Composable.kt#L22-L32)。Kotlin 编译器实际[给函数增加参数](https://github.com/JetBrains/kotlin/blob/c923a1cf14b0f1b3997a5b88ad282e00548a7b86/plugins/compose/compiler-hosted/src/main/java/androidx/compose/compiler/plugins/kotlin/lower/ComposerParamTransformer.kt#L509-L525)、[在调用点传参](https://github.com/JetBrains/kotlin/blob/c923a1cf14b0f1b3997a5b88ad282e00548a7b86/plugins/compose/compiler-hosted/src/main/java/androidx/compose/compiler/plugins/kotlin/lower/ComposerParamTransformer.kt#L399-L411)，还[区分嵌套函数](https://github.com/JetBrains/kotlin/blob/c923a1cf14b0f1b3997a5b88ad282e00548a7b86/plugins/compose/compiler-hosted/src/main/java/androidx/compose/compiler/plugins/kotlin/lower/ComposerParamTransformer.kt#L756-L774)。ZUI 可以只取其中的参数传递机制，继续保留 ZIT 的一次挂载与按读者更新。另一个经验来自 [Kotlin 的 DSL 作用域限制](https://github.com/JetBrains/kotlin-web-site/blob/08d2216ff2c72a9fede8c7062222fa958f456175/docs/topics/type-safe-builders.md#L335-L356)，内层不能意外调用外层构造器。

**同域双根仍需校验。** [ZIL 域身份](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/spec/scope.md#L169-L174)约束对象和来源，不保证每个业务根独占一个语言域。两个窗口也可共用业务模型。挂接仍须核对根、候选轮次、槽位代际、重复挂接和成环。显式与简写使用同一条检查路径。多窗口、HUD 和世界面板能共用同一组件函数。

## 4　ZIL 应增加的最小能力

### 先复用现有设计

[语言规范](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/_zil_design.md#L354-L359)已设计 `syntax use` 和带来源映射的语法扩展。[文法](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/spec/grammar.ebnf#L150-L166)包含 `#emit` 和具名扩展。[阶段规则](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/_zil_design.md#L468-L476)要求语法扩展只处理定界语法，不能提前读取尚未完成的类型。

**建议的首个入口**是现有文法能表达的 `syntax use zui.views as view;` 加 `#emit #view { fn inspector(…) { … } };`。一个块可以放多个组件。语法提供者输出普通函数项。上面的 `#view fn …` 是可选的单声明简写，等价于只包一个函数的上述形式。可以先交付成组形式，减少新文法成本。两种形式共用同一套展开规则。

当前主线 [d1c6f78 的接口表](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/spec/interfaces.json#L197-L204)将相关能力标为 `ContractToImplement`。对仓库[有效别名样例](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/tools/language/language-readiness-probes/probes/syntax-valid-alias/main.zil)执行 `zil check` 仍报 `E-UNSUPPORTED: syntax imports`，[实现中也有对应拒绝](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/crates/zil-typeck/src/items/mod.rs#L3170-L3177)。另用仓库[多提供者示例](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/tests/comptime-generated-items/project/providers_hygiene_main.zil)及配套 `--syntax-lock tests/comptime-generated-items/locks/providers-five.lock` 检查，遇到 `E-CT-ORIGINAL`。这两项只说明现有路径尚不能直接承载示例，不能据此判定所有扩展都不可行。`#(...)` 纯值求值也不负责改写函数。

### 上游候选 L13　允许显式导入的语法扩展为一组普通函数绑定接收者

1. **名字要有明确来源。** 提供者声明有限的构造名与目标方法映射，同一扩展块先收集组件声明。单声明形式若要跨块简写，由前端先收集显式标记的组件名，冻结为同一张表。跨包简写只认显式引入的组件符号和公开绑定。普通函数不自动获得参数。同名冲突要求限定名或改别名，不根据参数数量、返回类型或“找不到名字”猜测。引入新控件不能静默改变旧调用。
2. **区分直接调用、函数值和成员。** 只对绑定表中的直接调用补接收者。`obj.btn()`、`.cmd(...)`、记录字段、字符串、注释、普通函数和作为值传递的回调都保持原义。普通 ZIL 从外部调用展开后的组件仍写 `inspector(u, m, hint)`。自定义控件无需改动编译器。
3. **卫生展开。** 域参数和构造实参按符号身份新建，不与用户的 `u0`、`row` 或 `@r` 相撞。`view { … }` 和 `view(row) { … }` 仅在已导入的组件语法范围内作为构造块识别，冲突时要求改名或显式限定。每个构造块建立新符号。只传已有参数，不重复求值、不重排参数、不改变 `if` 惰性、移动次序或失败清理。产物再经正常名称解析、类型、权限、独立核验与代码生成。
4. **限制实现规模。** 首版只依赖导入和声明中冻结的词表，无需基于类型的隐式参数搜索、运行期服务定位或对业务模型反射。扩展不能读未完成类型。若锁定的提供者已能完整表达这些操作，L13 只需补足可用性与工具链，无须新设语言特性。
5. **开发体验属于交付内容。** 在 `btn` 上跳到真实方法，悬停能看到接收者来源，定位错误回到作者写下的参数，重命名更新绑定，可查看展开后的函数。按组件文本、导入绑定、提供者版本与有效签名失效缓存。编译期工作与生成节点计入原预算。构建、检查、格式化和编辑器要共享同一个展开器。

相同的机制也可服务绘图命令记录器、二进制编码器和查询构造器。语言负责显式选择作用域、生成普通调用和保留诊断。控件词表、样式和什么时候执行构造块归库定义。

## 5　预编译还值得做什么

- **先消除重复书写。** 保留一个普通 ZIL 调用作为每种简写的参照。不要用正则替换源码，也不要求作者维护一份生成文件。若语法提供者暂未交付，需要提前使用时可把同一套语法树展开器接在构建前，输出放构建缓存，附源位置。编辑器不能共享时，显式写法仍可独立工作。
- **再处理真正的常量。** 对 `"Panel gap-8 p-16"`，已冻结词表可提前校验、切词和生成共享样式引用。主题颜色、缩放与 `hover/disabled` 等状态仍在具体根解析。动态注册的词或动态字符串走原有缓存。词表版本变化使对应静态结果失效。[#318](https://github.com/zil-lang/zil/issues/318)支持后可用于静态字节读取，去掉 `u.` 本身不依赖它。
- **保留运行期行为。** 不预先执行 `when`、订阅、资源查询或用户函数。不因模板相同就共享有状态的节点、焦点和闭包。数字位置不能取代列表业务键。跨实例共享的预编译产物只含静态数据。
- **衡量真实代价。** 简写相对手写的目标是相同的接收者、调用顺序、捕获与分配路径。构造本身仍有成本，语法展开也会占用构建时间。保留一个原生入口即可独立排查 UI 问题，避免要求所有宿主使用预处理器。

## 6　当前证据与实施顺序

手工将 `#view fn panel(n: i32, open: bool) { col([txt(1), when(open, view { txt(n) })]) }` 展开为下列普通 ZIL。在主线 `d1c6f78` 上，`zil check` 到达 `verify`。这只证明目标形式可以表达。此缩例同步调用分支，没有实现展开器、跨帧存储或完整控件。

<details>
<summary>查看实际通过静态核验的手写展开形式</summary>

```zil
struct @Ui { base: i32 }
struct El<@r> { ui: Ui@r, n: i32 }
impl Ui {
    fn txt<@r>(self: Ui@r, n: i32) -> El<@r> {
        El { ui: self, n: self.*.base + n }
    }
    fn col<@r, #N: usize>(self: Ui@r, xs: [El<@r>; N]) -> El<@r> {
        self.txt(i32(N))
    }
    fn when<@r>(self: Ui@r, yes: bool, f: #Fn^(Ui@r) -> El<@r>) -> El<@r> {
        if yes { f(self) } else { self.txt(0) }
    }
}
fn panel<@r>(u0: Ui@r, n: i32, open: bool) -> El<@r> {
    u0.col([u0.txt(1), u0.when(open, move u1 => u1.txt(n))])
}
fn main() -> i32 {
    let u: Ui@ = Ui { base: 0 }@;
    let result = panel(u, 7, true);
    result.n - 2
}
```

</details>

[前四步产品计划](zui-goal-v0.6.1.md)继续用显式接口。语言侧先解决现有语法提供者的可用性，再用一个包含自定义子组件、动态分支和错误回调的检查器校验展开。需要确认调用与手写等价，普通回调拿不到外层构造绑定，错误能定位到原文。通过后优先在业务组件推广简写，核心库继续保留显式接口。暂不加入 TLS、整树重建、全局隐式参数推导或新的异构数组规则。
