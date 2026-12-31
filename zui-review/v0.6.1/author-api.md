# ZUI v0.6.1　父容器与子项的类型边界

[GM 复核 701cb6e](https://github.com/zil-lang/zil/blob/701cb6e25a613c0967345ac53c3da62ed5aeb42d/zui-review/v0.6.1/zil-types-response.md) · [上轮类型分析](zil-types.md) · [设计正文](zui-design-v0.6.1.md) · [实施顺序](zui-goal-v0.6.1.md)

**采纳 GM 的标签页反例，修正“所有子项都立即返回 `El`”的说法。** 判断标准是直接使用方还需检查什么。列布局只关心可挂接的内容，标签栏还需要键、标题与延迟构造的面板。`tab` 先交给 `tabs` 检查，`tabs` 再交给 `col` 布局。每层的数组仍只有一个元素类型。

本文汇总设计正文第一章与后续评审的接口选择。以下控件为拟议库接口，文末单独列出经过 ZIL 检查的范围。

## 1　日常代码

```zil
u.col("Panel gap-8", [
    u.inp("Ctl", .{ value: m.query, ph: "搜索事件" })
        .name("搜索事件").target(Search),
    u.btn("Act", "筛选").expanded(m.open).tog(m.open),
    u.when(m.open, move u => u.check("仅看差异", m.only_diff)),
    u.show(hint, u => u.txt("tx-mut", "回车定位")),
    u.tabs("Tabs", m.active, [
        u.tab(Page.Overview, "概览", move u => overview_pane(u, m)),
        u.tab(Page.Diff, "差异", move u => diff_pane(u, m)),
    ]),
])
```

这里 `m` 只含允许跨调用持有的可复制句柄。`move` 保存所需值，每次建面板都从参数取得当次的 `u`。`show` 在构造时决定，`when` 追踪来源。专有选项在入口检查，常用通用行为保留短链。

| 直接使用方 | 接收什么 | 何时统一成 `El<@r>` |
|---|---|---|
| `col / row / stack` | 固定孩子序列 `[El<@r>; N]`，内部可转发只读切片 | 单个孩子进入数组前 |
| `split / when / fb` | 分别接收左右内容、条件分支、资源成功分支等有明确职责的构造函数 | 构造函数被调用时交出内容。边界本身立即返回 `El`，不预建所有内容 |
| `list / item` | `list` 接数据源与行函数。`item` 接行配置 `.{ selection: m.selected, key: row.key() }` 和普通内容数组 | 行函数返回 `El`。行键与数据源一致，`.cmd(Locate(row.key()))` 单独定义激活 |
| `tabs / radio_group` | 直接项为 `Tab<@r, K>` 或同一值类型的选项。受控选择与项共用 `K` | 容器检查和接管定义后 |
| 表格的列、菜单的项 | 列按同一行模型定义。菜单以具名枚举区分动作、分隔符和子菜单 | 列和菜单项是描述数据。表格和菜单对外返回 `El` |

`fb(resource, ready)` 提供默认加载和失败视图，定制时用 `fb_with(resource, ready, pending, failed)`。`split` 的两个函数和 `fb_with` 的各个函数可以使用独立泛型参数，无需彼此同型。`u.show` 返回普通内容，不能塞进标签定义数组。标签数量随数据变化时，由稳定键的定义序列提供增删与重排。

## 2　标签页还需要解决闭包存储

**两个面板函数都满足同一个 `Fn^` 签名，依然可能是两种具体类型。** 如果 `tab` 返回 `Tab<K, F>`，把每个闭包的 `F` 留在返回类型中，组数组时就会重新遇到异构问题。上例要求 `tab` 在返回前处理好这个差异。

- **少量固定页**保留每页就近写构造函数的体验。`u.tab` 的输入可泛型化，输出为不携带 `F` 的 `Tab<@r, K>`。无捕获时可用薄函数指针。有捕获时可登记到候选作用域，描述项中只留类型统一的构造句柄。挂接成功由容器接管，候选失败或未被接纳时释放，删除页时先撤销再回收。只延迟面板构造，登记时已经发生的捕获仍有成本。
- **同模板的文档页或大量动态页**共享一个 `build(u, key)`，每项只存键、标题和必要状态。表格同理，按列登记渲染方法，可见单元格使用行与列的身份取值。避免为每个文档、每个单元格各建一份闭包环境。先按真实消费者选择入口，无需首版实现两套控件。
- **存活期**与数组分开。短期数组和标题借用不能被后台回调直接保留。需要持续持有的数据须拥有或有足够长的有效来源。`move` 不会延长借用。未激活页默认不建内容，离开时按动态分支规则释放，保留编辑数据用页键关联模型，确需保留子树时显式选 `keep`。

**静态拒绝**普通 `El` 混入标签、选中键与标签键类型不匹配、列访问错误行模型。**运行期校验**同一容器内重复键、跨根或过期构造句柄。重复键使本次候选失败，保留已发布版本。受控的当前页被删除时，由模型在同次修改中选定后继或清空。外部更新暂时缺少对应项时显示空内容，不用旧下标猜测新选择，也不在构造中回写模型。切换或重排后，迟到的面板结果还须核对页键和实例代际。

## 3　只核对会改变设计选择的一点

在 [ZIL 主线 d1c6f78](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/_zil_design.md#L330-L349) 用 `zil check` 检查以下缩例。两个函数的输入输出相同，捕获分别为整数和布尔值。

```zil
struct Tab<F> { build: F }
fn tab<F: Fn^(i32) -> i32>(f: F) -> Tab<F> { Tab { build: f } }
fn main() -> i32 {
    let n = 3;
    let flag = true;
    let a = tab(move (x: i32) => x + n);
    let b = tab(move (x: i32) => if flag { x } else { 0 });
    let pages = [a, b];
    0
}
```

`[a, b]` 的第二项报 `E-TYPE-MISMATCH`，期望和实际均显示为 `Tab<Fn^(i32) -> i32>`。拒绝具有合理依据，诊断可改进为同时指出两个闭包的定义位置和各自捕获。它与 [#316](https://github.com/zil-lang/zil/issues/316) 有相似的显示问题，后者处理域参数，不能假定已覆盖闭包身份。

<details>
<summary>对照检查通过。数组只存键，构造函数由容器共享</summary>

```zil
enum Page { Overview, Diff }
struct Tab { key: Page }
fn tabs<#N: usize, F: Fn^(Page) -> i32>(xs: [Tab; N], build: F) -> i32 {
    if N == 0usize { return 1; }
    build(xs[0].key)
}
fn main() -> i32 {
    let n = 3;
    let flag = true;
    tabs([Tab { key: Page.Overview }, Tab { key: Page.Diff }],
        move (p: Page) => p match {
            Page.Overview => n - 3,
            Page.Diff => if flag { 0 } else { 1 },
        })
}
```

此例只验证类型组合。选第一项仅为缩减代码，未验证真实控件、延迟调用或资源回收。

</details>

## 4　对上游与实施的影响

已核对 [#315 数组元素提示](https://github.com/zil-lang/zil/issues/315)、[#316 域诊断](https://github.com/zil-lang/zil/issues/316)、[#317 记录中的闭包参数推导](https://github.com/zil-lang/zil/issues/317)、[#318 编译期 UTF-8](https://github.com/zil-lang/zil/issues/318)。四项均已建单。即使 #315 和 #317 完成，也不能推导出两个任意捕获环境具有相同表示。保留 ZIL 现有同构数组语义。

[历史求解器材料](../v0.5.4/zil-zui-collaboration.md)沿用[上次复核的分类](../v0.5.4/review.md)。C2 与 `Vec<Ui@u>.get(0)` 可分别请求判定。C1 先确认联合成员的域合同，C3 分开判断 `UnknownBlock` 诊断和返回来源。空键例没有向量或实际键，只能作为 [#311](https://github.com/zil-lang/zil/issues/311) 的关联线索，不预判同因。

**实施顺序不变。** 第 1–2 步只需要普通元素、绑定和分支。首次需要标签页或列定义时再实现对应协议，不为潜在的所有容器预设一套公共抽象。
