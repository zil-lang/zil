# ZIL 0.10 一页语法速查

> 按上手顺序分为 **12 张代码卡片**：前 4 张写通程序，中 4 张掌握 ZIL 最具辨识度的**借用、一等域、池键与错误处理**，后 4 张覆盖**泛型闭包、无色异步、清理与信任边界**。
> 第 `01` 与第 `12` 张为完整可运行程序（CI 在 `O0`/`O2` 自动实跑）；其余卡片为可直接模仿的独立片段。
> 独立离线打印版（A4 横向单页，含一键复制/下载/打印）：[`cheatsheet.html`](cheatsheet.html) · 深入教程见 [`language-tour.md`](language-tour.md) · 权威规范见 [`_zil_design.md`](../../_zil_design.md)。

---

## 01 第一个程序
从零运行 · `zil run main.zil` → 输出 `42`

```zil
// expect-stdout: 42
import std.io;

fn twice(x: i64) -> i64 { x * 2 }

fn main() -> ()!io.Error {
    var sum: i64 = 0;
    for i in 1..7 { sum += i; }
    let n = twice(sum);
    io.println_i64(n)!;
}
```

普通语句必写 `;`；块尾表达式不写 `;` 直接产值；`()!io.Error` 表示可失败，`!` 传播错误。

## 02 绑定、数组与控制流
`let` 只读 · `var` 可变 · 无隐式 truthy

```zil-snippet
pub const LIMIT: usize = 64;
let nums = [10, 20, 42];
let x = nums[2];               // 42（下标受检）
var acc: i64 = 0;
let y = if x > 0 { x } else { 0 };
while acc < 10 { acc += 1; }
let hit = outer: loop { break :outer 42; };
```

条件必须为 `bool`；`if`/`while`/`for`/`loop`/`defer`/`trust`/`serial` 闭合 `}` 后免写 `;`。

## 03 算术、转换、管道与展开
默认溢出检查 · 显式转换 · 一元管道

```zil-snippet
let safe = a + b;              // 回绕用 +% -% *%
let bits = !flag;              // 统一取反；异或 |^
let wide = x:>i64;             // 范围受检显式转换
let n = 21i64 |> twice;        // 等同 twice(21i64)
let pair: (i32, i32) = (40, 2);
let total = add(...pair);      // 展开按从左到右求值
```

没有隐式数值提升；多参管道写 `x |> ((v) => f(v, a))`，不会自动补参。

## 04 结构、枚举与后置 `match`
固定值布局 · 穷尽模式匹配

```zil-snippet
struct Point { x: i64, y: i64 }
enum State { Idle, Ready(i64) }

let p = Point { x: 1, y: 2 };
let q = Point { ...p, x: 9 };  // 限无 Drop/域结构
let val = state match {        // match 写在值后
    State.Idle => 0,
    State.Ready(v) => v,
};
```

`struct` 内联按值存储，不隐式堆分配；`match` 静态检查穷尽性，可自然接管道或 `!`。

## 05 值、借用与原地写回
后缀区分访问权 · `p.*` 写目标

```zil-snippet
fn bump(p: i32~) { p.* += 1; } // T~ 独占可变借用
fn read(p: i32^) -> i32 { p.* }// T^ 共享只读借用

var n: i32 = 41;
bump(n~);                      // x~ 取独占借用
let got = read(n^);            // x^ 取共享借用 -> 42
```

非 `Copy` 值默认移动；`=` 改写绑定本身，改写借用目标必须写 `p.* = v;`。

## 06 一等域（Scope）
成组分配 · 自由成环 · 离域整体释放

```zil-snippet
struct Row { id: i32 }

scope: {
    let row = Row { id: 42 }@; // 置入当前词法域
    let alias = row;           // 可复制句柄，可成环
    let id = alias.id;         // 42
}                              // 离域整组析构，零 GC
```

自定义域写 `struct @Graph { ... }`（紧凑句柄 `: u32`/`: u16`）；事务并入 `@g { ... }`，权限 `with @p~`。

## 07 池与代际键（`Pool` / `Key`）
O(1) 独立删除 · 编译期绑池 · 运行期代际

```zil-snippet
var pool = Pool.<i32>.new();
let k = pool.put(42);          // k: Key<@pool>（编译期绑池）
let val = pool.remove(k) ?? 0; // 42
let old = pool.remove(k);      // Option.None（同池代际失效）
let miss = pool.get(k);        // Option.None（防复槽/无 UAF）
```

- **编译期静态拒绝**（求解器 + 独立 `zil-check`）：跨池使用键、替换池后复用旧池键、或键逃逸出池作用域等非法用法，在代码生成前直接静态拒绝；自有池字段写 `@self.pool`。
- **运行期代际检查**（同池逻辑失效）：同一池内 `remove` 删除条目后，再次对该键调用 `get` / `remove` 会安全返回 `Option.None`（无 UAF）。

## 08 可选值（`T?`）与错误联合（`T!E`）
缺省 ≠ 失败 · 错误显式 `.err` · `!` 传播

```zil-snippet
let v: i32? = Some(42);
let fallback = v ?? 0;         // 可选链 a?.b?[i]
enum Err { Zero }
fn div(a: i32, b: i32) -> i32!Err {
    if b == 0 { return .err(Err.Zero); }
    return a / b;
}
fn half(x: i32) -> i32!Err { return div(x, 2)!; }
```

`?` 仅用于 `T?`、模式与可选链 `?.`；`!` 专司传播错误或 `None`，并按逆序执行清理。

## 09 泛型、Trait 与闭包
声明 `<T>` · 调用 `.<T>` · 统一 `Fn` 协议

```zil-snippet
fn id<T>(x: T) -> T => x;      // 短函数；禁 => { }
let n = id.<i64>(42);          // 表达式位用 .<T>
let add = (a: i64, b: i64) => a + b;
let run = move () => drop_it(res);
fn apply(f: #Fn^(i64) -> i64) -> i64 { f(42) }
```

泛型与 `impl` 唯一解析，默认静态单态化无装箱；异构接口显式写 `dyn Trait^` / `dyn Trait@p`。

## 10 无色无栈异步与串行域
无需 `async`/`await` 染色 · `serial @w`

```zil-snippet
let t = go { 6 * 7 };          // 启动并发子任务
let r = t.wait();              // 42；多路用 select
serial @w {                    // 词法串行执行器
    ui.apply_chunk(batch);     // 挂起点协作交还
}
fn hot(x: i64) -> i64 with sync { x + 1 }
```

挂起能力自动推导，结构化任务作用域防泄露；底层热路径用 `with sync` 静态禁止挂起。

## 11 确定性清理与信任边界
`defer` / `Drop` / `Linear` · 显式 `trust`

```zil-snippet
defer { release_guard(); }     // 离块按构造逆序执行
// impl Drop for Handle { fn drop(self~) { ... } }
// impl Linear for Ticket { fn abandon(self) { ... } }

extern "C" fn c_abs(x: i32) -> i32;
let v = trust { c_abs(-42) };  // 裸指针与 FFI 必入
```

`with trust` 合同不可经函数指针、闭包或 `dyn` 被擦除；全部日常安全规则由独立 `zil-check` 核验。

## 12 组合实跑校验与常用 CLI
覆盖 `02–10` 核心特性的完整程序（CI 自动 O0 / O2 实跑）

```zil
struct Row { id: i32 }
enum Err { Zero }
fn twice(x: i64) -> i64 => x * 2;
fn bump(p: i32~) { p.* += 1; }
fn read(p: i32^) -> i32 { p.* }
fn div(a: i32, b: i32) -> i32!Err { if b == 0 { return .err(Err.Zero); } return a / b; }
fn half(x: i32) -> i32!Err { return div(x, 2)!; }

fn main() -> i32 {
    let a = [10, 20, 42]; let x = a[2]; let z = 21i64 |> twice;
    var n: i32 = 41; bump(n~);
    let row = Row { id: 42 }@; let alias = row;
    var pool = Pool.<i32>.new(); let k = pool.put(42);
    let item = pool.remove(k) ?? 0; let old = pool.remove(k); let miss = pool.get(k);
    let pair: (i32, i32) = (84, 2);
    let ans = div(...pair) match { .ok(v) => v, .err(_) => 0 };
    let h = half(84) match { .ok(v) => v, .err(_) => 0 };
    let t = go { 6 * 7 }; let r = t.wait();
    if x == 42 && z == 42 && read(n^) == 42 && alias.id == 42 && item == 42
        && old.is_none() && miss.is_none() && ans == 42 && h == 42 && r == 42 { return 0; }
    return 1;
}
```

```sh
zil check main.zil --json                          # 类型检查 + 安全求解 + 独立 zil-check 核验
zil run   main.zil                                 # 编译并直接运行原生程序
zil build main.zil --opt O2 -o app                 # 原生 O2 构建（--backend clang|llvm-api）
zil build mod.zil --target wasm32-unknown-unknown --entry f --opt O2 -o f.wasm  # 实验 Wasm32
zil test  .                                        # 运行全部 #[test] 用例
zil prove main.zil --mode smt                      # 对 #spec/#proof 运行可选形式化验证
```

---

> **四条核心边界**：① `struct` / `{...}` 不隐式堆分配 ② `x^`/`x~`/`x@`/`Key<@p>` 权限与来源由求解器与独立 `zil-check` 在编译期静态拒绝跨池/替换池/逃逸，同池删除后旧键经运行期代际检查安全返回 `Option.None` ③ `T?`（缺省）与 `T!E`（错误）严格区分，`!` 专司传播 ④ `go`/`serial` 无色协作不染色，禁挂起用 `with sync`，非安全边界必显式写 `trust`。
