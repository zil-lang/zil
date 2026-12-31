# ZUI v0.6.1　用普通 ZIL 缩短组件写法

评审基线 [0e9cfdb](https://github.com/zil-lang/zil/tree/0e9cfdbfc82ed62119729c421ce7444634909ae9/zui-review/v0.6.1) · [上一稿](view-binding.md) · [控件接口](author-api.md)

**建议首版不新增语言特性。** 单域组件优先复用 ZIL 的域省略规则，保留 `u.` 和普通闭包。撤回上一稿将 `#[context]` 与 `#view` 分两步引入的建议。L13 暂缓，不作为 ZUI 的前置依赖。

## 1　同一个检查器可以这样写

```zil
import panels as panes;

fn inspector(u: Ui@, m: Inspector, hint: bool) -> El {
    u.col("Panel gap-8", [
        u.btn("Act", "筛选").expanded(m.open).tog(m.open),
        u.show(hint, u => u.txt("tx-mut", "回车定位")),
        u.when(m.open, move u => u.check("仅看差异", m.only_diff)),
        panes.summary(u, m),
        u.fb_with(m.results, render_rows, searching, retry_search),
    ])
}
```

沿用[上一稿的拟议控件与模型](https://github.com/zil-lang/zil/blob/0e9cfdbfc82ed62119729c421ce7444634909ae9/zui-review/v0.6.1/view-binding.md#L11-L25)，便于逐行比较。若从另一个模块引用类型，可写 `import ui as z;` 和 `fn panel(u: z.Ui@, n: i32) -> z.El`。文末的两文件缩例已过静态核验，完整检查器仍是设计示意。

| 经常要做的事 | 推荐写法 | 读代码时能确定什么 |
|---|---|---|
| 当前轮次构造一个控件 | `u.btn(…)` | 构造入口是 `u`，可直接查它有哪些方法 |
| 组合另一个模块的面板 | `panes.summary(u, m)` | 看调用点就知道传了哪个上下文 |
| 构造时按需显示 | `u.show(hint, u => u.txt(…))` | 后一个 `u` 由回调执行者传入 |
| 延迟构造且要保存模型句柄 | `u.when(open, move u => u.check(…, flag))` | `move` 控制捕获，`u` 仍来自本次调用 |
| 有多个可复用分支 | `u.fb_with(res, ready, pending, failed)` | 传函数本身，无需为每个分支包装闭包 |

跨两个根的代码写 `left` 和 `right`。嵌套时担心混淆可写 `u.when(open, move branch => branch.check(…, flag))`。普通闭包有能力捕获外部变量，省略域名不会自动阻止旧句柄进入回调。事件优先存动作与稳定键，构造句柄仍须检查根、轮次和槽位代际。

## 2　短签名能成立的前提

[ZIL 的普通结构](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/spec/scope.md#L143-L150)可通过裸域指针字段携带隐式域。[函数签名中未封装的裸 `@`](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/spec/scope.md#L279-L298)共用域参数。编译器会[识别需要隐式域的签名](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/crates/zil-typeck/src/items/resolve_ty.rs#L1177-L1205)，再[为这类结构补入域实参](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/crates/zil-typeck/src/items/resolve_ty.rs#L660-L675)。

- 如果 `El` 本来就需要持有同域引用，如 `struct El { u: Ui@, slot: i32 }`，普通组件可写 `fn panel(u: Ui@, n: i32) -> El`。库内需要精确表达回调关系的方法继续写 `Ui@r`、`El<@r>`。
- 如果 `El` 显式声明为 `struct El<@r> { … }`，不能假设使用处直接删掉 `<@r>` 仍然等价。保留 `fn panel<@r>(u: Ui@r, n: i32) -> El<@r>`。UI 和模型有独立域时也分别命名。
- **先定元素需要保存什么，再选签名。** [早期原型的元素](../v0.5.4/probes/zui_k2_reactive_proto.zil#L355-L359)只存根编号、槽位和代际。不能为了少写九个字符给每一项增加指针、扩大构造权限或删掉已有域约束。普通整数句柄也不自动提供域证明。

## 3　哪些简写值得语言承担

按上面同一段 `inspector` 源码计数，从 `fn` 或 `#view fn` 起，到函数末尾为止。保留相同缩进与内部换行，排除导入和末尾换行。数字只反映这一例的书写差异。

| 写法 | 源码字符 | 去掉空白 | 额外机制 |
|---|---:|---:|---|
| 完整域签名 + `u.` | 369 | 288 | 无 |
| **单域短签名 + `u.`** | **360** | **279** | 无，须满足第 2 节 |
| 短签名 + 仅本函数可用的 `#[context]` | 361 | 279 | 局部方法查找与同名处理 |
| 上一稿完整 `#view` 方案 | 343 | 264 | 声明模板、构造块、裸名解析和跨模块自动传参 |

这里有五个外层控件调用。`#[context] ` 连空格占 11 个字符，五个 `u.` 共 10 个。两处回调仍需独立取得上下文。`u => u.txt(…)` 本身还短于 `view { txt(…) }`。完整 `#view` 的实质收益是大段控件并排时更干净，本例仅少 17 个字符。代价是维护两种调用形式，处理同名函数、函数值、跨模块接口变更和编辑器定位。

**已有 `.name` 也有边界。** [组默认接收者](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/_zil_design.md#L274-L278)能缩短库内一组方法的声明。当前主线在缩例中接受 `self.txt(n)`，`.txt(n)` 则被当作字段查找。[现有接收者解析](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/crates/zil-typeck/src/infer/expr.rs#L366-L384)还允许闭包捕获外层 `self`，与延迟面板每次接收新参数的需求不同。无需把业务组件都挂到 `Ui` 上。

## 4　保留一个通用的备选方向

先用编辑器片段生成普通函数头。输入时可补全 `u.col` 等控件，保存的文件就是编译器读取的源码。没有额外预编译步骤，也不需要维护第二份控件清单。

若大型表单、绘图命令记录器和编码器都遇到重复前缀影响阅读的问题，再讨论**仅在函数体内省略单个接收者**。可沿用 `#[context]` 作为暂名，含义收窄如下。

1. 仅在当前函数体中把未被普通名字占用的裸调用 `col(…)` 解析为 `u.col(…)`。目标必须是这个参数上正常可见的方法。局部同名值不可调用时直接报错，不回退。
2. 限定调用 `panes.summary(u, m)`、函数值、普通参数列表保持原义。标记只影响函数体，不加入公开调用约定，不把首参传播给其他函数。
3. 普通闭包和任务不继承该简写。`u => …` 和 `move u => …` 沿用 ZIL 规则。工具仍需处理补全、遮蔽、重命名和增量失效。

当前没有足够收益推动这项扩展。若实际问题集中在多处重复的域参数，应单独评估通用域省略规则，避免把域推导和名字查找绑在一起。[实施顺序](zui-goal-v0.6.1.md)不变。

<details>
<summary>核验范围与复现入口 · ZIL 0.10.0（d1c6f78）</summary>

在 [d1c6f78](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/spec/scope.md) 上将以下文件放在同一目录，执行 `zil check main.zil` 得到 `verify`。示例刻意只验证跨模块短签名、同构子项数组、具名分支和显式捕获。`show` 为同步函数，不验证跨帧存储、完整布局或 GPU 行为。

`ui.zil`

```zil
pub struct @Ui { pub n: i32 }
pub struct El { u: Ui@, n: i32 }
impl Ui {
    pub fn txt<@r>(self: Ui@r, n: i32) -> El<@r> { El { u: self, n: n } }
    pub fn col<@r, #N: usize>(self: Ui@r, xs: [El<@r>; N]) -> El<@r> {
        self.txt(i32(N))
    }
    pub fn show<@r>(self: Ui@r, yes: bool, f: #Fn^(Ui@r) -> El<@r>) -> El<@r> {
        if yes { f(self) } else { self.txt(0) }
    }
}
```

`main.zil`

```zil
import ui as z;
fn label(u: z.Ui@, n: i32) -> z.El { u.txt(n) }
fn hint(u: z.Ui@) -> z.El { u.txt(1) }
fn panel(u: z.Ui@, n: i32) -> z.El {
    u.col([
        label(u, n),
        u.show(true, hint),
        u.show(true, move u => label(u, n)),
    ])
}
fn main() -> i32 {
    let u: z.Ui@ = z.Ui { n: 0 }@;
    let e = panel(u, 7);
    _ = e;
    0
}
```

另一个单文件对照如下。保存为 `panel.zil`，执行 `zil check panel.zil` 通过。以下改动各自从这个基线开始。

```zil
struct @Ui { n: i32 }
struct El { u: Ui@, n: i32 }
impl Ui {
    fn txt<@r>(self: Ui@r, n: i32) -> El<@r> { El { u: self, n: n } }
    fn show<@r>(self: Ui@r, yes: bool, f: #Fn^(Ui@r) -> El<@r>) -> El<@r> {
        if yes { f(self) } else { self.txt(0) }
    }
}
fn panel(u: Ui@, n: i32) -> El {
    u.show(true, u => u.txt(n))
}
fn main() -> i32 {
    let u: Ui@ = Ui { n: 0 }@;
    let e = panel(u, 7);
    e.n - 7
}
```

- 将第二行换为 `struct El<@r> { u: Ui@r, n: i32 }`，保留短签名，函数返回处报 `E-TYPE-MISMATCH`。再将 `panel` 换回完整域签名后通过。
- 仅将 `panel` 的函数体改为 `let temp: Ui@ = Ui { n: 0 }@; temp.txt(n)`，返回处报 `E-TYPE-MISMATCH`。短签名仍能在此例拒绝返回局部域内的值。
- 在完整域签名与显式域结构的版本中，用下面的方法组替换 `panel` 并将入口改成 `u.panel(7)`，通过。只把 `self.txt(n)` 改为 `.txt(n)` 得到 `E-UNKNOWN-FIELD`。

```zil
impl<@r> Ui(self: Ui@r) {
    fn panel(n: i32) -> El<@r> { self.txt(n) }
}
```

</details>
