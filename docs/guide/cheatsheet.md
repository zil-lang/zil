# ZIL 0.10 一页语法速查（A4 横版 · 100% 单页可打印）

> 面向 `ZIL-0.10`（规范 [`_zil_design.md`](../../_zil_design.md) · 教程 [`language-tour.md`](language-tour.md)）。浏览器按 **A4 横版 · 100% 缩放** 即单页输出；底部代码由 CI 在 `O0`/`O2` 实跑校验。

### 1. 类型与指针速辨

| 写法 | 语义与关键规则 | 写法 | 语义与关键规则 |
| --- | --- | --- | --- |
| `T` | 拥有值（非 `Copy` 默认移动，出域确定性 `Drop`） | `Key<@p>` | `Pool<T>.put(v)` 池键；静态绑池 + 运行期代际校验 |
| `T^` / `T^a` | 共享只读借用（`x^`），可复制、多读并发 | `T?` | `Option<T>`（`Some(v)`/`None`），配 `??` `?.` `?[` `!` |
| `T~` / `T~a` | 独占可变借用（`x~`），写目标必写 `p.* = v;` | `T!E` | 错误联合（成功直返/ `.ok(v)`；错误必 `.err(e)`；`!` 传播） |
| `T@p` / `T@` | 一等域指针（`val@g`/`val@`），可成环、出域整组销毁 | `T^&` / `T~&` | 裸指针（`x.^&`/`x.~&`），解引用须在 `trust {}` 内 |

### 2. 三栏核心语法（左：骨架与控制流 · 中：所有权/域/池 · 右：错误/泛型/异步）

| 骨架 · 算术 · 控制流 | 所有权 · 一等域 · 池 · 清理 | 可选/错误 · 管道 · 泛型 · 闭包 · 无色异步 |
| --- | --- | --- |
| **入口**：`fn main() -> i32`（许 `()`/`i32`/`T!E`） | **写回**：`=` 写绑定；改目标写 `m.* = v;` | **传播 `!` vs `?`**：`!` 传播错/`None`；`?` 类型/模式/`?.` |
| **绑定**：`let` 只读 · `var` 可变 · `_ = f();` | **词法域**：`Node{v:1}@;` · `struct @G` | **后置 `match`**：`x match { Some(v) => v, None => 0 }` |
| **分号**：普通语句必写 `;`；块尾无 `;` 产值 | **并入与合同**：`@g { ... }` · `with @p~` | **管道与展开**：`x \|> f \|> g` · `f(...tup)` |
| **算术**：`+ - * / %` checked · `+% -% *%` 回绕 | **池**：`Pool.<T>.new()` / `.put` `.get` `.remove` | **泛型调用**：表达式位统一 `.<T>`（`Vec.<i32>.new()`） |
| **位/转**：`!x` 取反 · `\|^` 异或 · `x:>i64` | **清理**：`defer {}` 逆序 · `Drop` / `Linear` | **闭包**：`(x) => x+1` · `move` · `Fn^`/`Fn~`/`Fn` · `#T`/`dyn` |
| **控制**：`if`/`for`/`while`/`loop` · `trust {}` | **更新**：`S { ...base, x: 1 }`（禁 `Drop`） | **异步**：`go f()` · `.wait()` · `select` · `serial @w {}` · `with sync` |

### 3. 可运行示例（`zil run quick.zil --entry main`）与常用 CLI

```zil
enum Err { Zero }
struct Entry { val: i32 }
fn div_ok(a: i32, b: i32) -> i32!Err { if b == 0 { return .err(Err.Zero); } return a / b; }
fn eval<@p>(p: Pool<Entry>^p, k: Key<@p>, d: i32) -> i32!Err {
    let v = p.get(k) match { Some(e) => e.val, None => 0 }; return div_ok(v, d)!;
}
fn main() -> i32 {
    var p = Pool.<Entry>.new(); let k = p.put(Entry { val: 84 });
    defer { _ = p.remove(k); }
    let a = eval(p^, k, 2) match { .ok(v) => v, .err(_) => -1 };
    let b = eval(p^, k, 0) match { .ok(v) => v, .err(_) => 100 };
    if a + b == 142 { return 0; } else { return 1; }
}
```

`zil check app.zil --json`（安全核验） · `zil run app.zil --entry main`（运行） · `zil build app.zil -o app --opt O2`（原生） · `zil build mod.zil --target wasm32-unknown-unknown --entry f --opt O2 -o f.wasm`（Wasm32） · `zil test .` · `zil prove app.zil --mode smt`
