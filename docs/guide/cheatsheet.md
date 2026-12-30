# ZIL 0.10 一页语法速查（Cheatsheet · A4 横版可打印）

> **打印提示**：在浏览器或 Markdown 预览中按 **A4 横版（Landscape）· 缩放到 1 页** 即可直接打印成桌面参考卡。本页底部完整程序由 CI 在 `O0` 与 `O2` 下实跑校验。完整教程见 [`language-tour.md`](language-tour.md)，权威规范见 [`_zil_design.md`](../../_zil_design.md)。

---

## 核心符号一眼分清（首次使用必看）

| 写法 | 含义 | 可复制？ | 典型用途 |
| --- | --- | :---: | --- |
| `T` | **拥有值**（内联布局） | 仅 `Copy` | 局部值、结构体、离开作用域确定性 `Drop` |
| `T^` / `T^a` | **共享只读借用**（表达式 `x^`） | ✅ | 零拷贝只读传参、多读并发 |
| `T~` / `T~a` | **独占可变借用**（表达式 `x~`） | ❌ | 原地修改、写回目标须显式 `p.* = v;` |
| `T@p` / `T@` | **一等域指针**（安置 `val@g` / `val@`） | ✅ | 图、树、缓存共享句柄；退出域时整组销毁 |
| `Key<@p>` | **池键**（来自 `Pool<T>.put(v)`） | ✅ | O(1) 独立删除；静态绑池实例 + 运行期代际校验 |
| `T?` | **可选值** `Option<T>`（`Some(v)` / `None`） | 视 `T` | 可缺省结果；配合 `??`、`?.`、`?[`、`!` |
| `T!E` | **错误联合**（成功在前 `.ok(v)` / `.err(e)`） | 视 `T`/`E` | 可恢复错误；错误必须显式 `.err(e)`，传播用后缀 `!` |
| `T^&` / `T~&` | **裸指针**（取址 `x.^&` / `x.~&`） | ✅ | C FFI 边界；解引用必须在 `trust { ... }` 内 |

---

## 三栏核心速查

### 左栏 · 程序骨架、绑定、分号、控制流与函数

| 主题 | 现行 `ZIL-0.10` 写法 | 关键规则 |
| --- | --- | --- |
| **入口** | `fn main() -> i32 { return 0; }` | 合法返回：`()`、`i32` 或 `T!E` |
| **绑定与弃值** | `let x = 1;` / `var n: i64 = 0;` / `_ = f();` | `let` 不可变、`var` 可变；无隐式数值转换 |
| **分号与块值** | 普通语句**必写 `;`**；块尾无 `;` 产值 | 换行仅作空白；`if`/`while`/`for`/`loop`/`defer`/`trust`/`serial` 闭合 `}` 后免 `;` |
| **算术与位运算** | `+ - * / %`（checked）；`+% -% *%`（回绕） | `!x` 统一取反；`\|^` 异或；`x:>i64` 或 `i64(x)` 显式转换 |
| **控制流** | `if c { ... } else { ... }` / `for i in 0..n { ... }` | `while c { ... }`；`outer: loop { break :outer val; }` |
| **函数与短写法** | `fn add(a: i32, b: i32) -> i32 => a + b;` | 禁止 `fn f() => { ... }`；默认返回 `()` |
| **信任边界** | `trust { ... }` / `fn f() with trust { ... }` | 替代旧 `unsafe`；`with trust` 不可被擦除 |

### 中栏 · 所有权、借用、一等域、`p.*` 写回与清理

| 主题 | 现行 `ZIL-0.10` 写法 | 关键规则 |
| --- | --- | --- |
| **移动与拷贝** | 非 `Copy` 值默认隐式移动；`Copy` 按位复制 | 移动后原位置不可再读，无隐式深拷贝 |
| **借用与写回** | `let r = x^;` / `let m = x~;` / `m.* = 9;` | `=` 永远写左侧绑定本身；改写借用目标必须写 `m.* = v;`（标量复合赋值 `m += 1;` 可直写） |
| **词法域与域类型** | `let n = Node { v: 1 }@;` / `struct @Graph { ... }` | 域内指针可自由复制成环，退出域时整组析构；紧凑域 `struct @G: u32` |
| **并入块与访问合同** | `@g { ... }` / `fn f<@p>(n: Node@p) with @p~` | `@g { ... }` 正常结束才提交，早退自动回滚；`with self{a^, b~}` 精确字段摘要 |
| **池与代际键** | `var p = Pool.<T>.new(); let k = p.put(v);` | `p.get(k)` / `p.get_mut(k)` / `p.remove(k)` 返回 `Option`；跨池混用编译期 `SafeReject` |
| **清理与线性协议** | `defer { cleanup(); }` / `impl Drop for T` | 局部构造逆序清理；`impl Linear for T` 正常路径必须显式消费，错误出口走 `abandon` |
| **记录更新** | `Point { ...base, x: 4 }` / `.{ x: 1, y: 2 }` | 仅适用于无 `Drop`/`Linear`/域的普通 `struct` |

### 右栏 · 可选值、错误联合、后置 `match`、泛型、闭包与无色异步

| 主题 | 现行 `ZIL-0.10` 写法 | 关键规则 |
| --- | --- | --- |
| **可选值 `T?`** | `Some(v)` / `None` / `opt ?? fallback` | 可选链 `a?.b?[i]?.m()`；判空赋默认 `x ??= 0;` |
| **错误联合 `T!E`** | `fn f() -> i32!Err { return .err(Err.Bad); }` | 成功可直返值或 `.ok(v)`；错误**必须**显式 `.err(e)` |
| **传播 `!` vs `?`** | `let v = parse(s)!;` | **后缀 `!`** 传播错误或 `None` 并触发清理；**`?`** 用于类型 `T?`、模式 `v?` 与可选链 `?.` |
| **后置 `match` 与管道** | `x \|> parse match { .ok(v) => v, .err(_) => 0 }` | 后置表达式可接链 `x match { ... }!`；块中间作语句须加 `;` |
| **泛型与 `.<T>`** | 声明 `fn id<T>(x: T) -> T`；调用 `Vec.<i32>.new()` | 表达式位统一用 `.<T>`（旧 `::<T>` 已退场）；静态匿名 `#Trait`；动态 `dyn Trait^`/`@p` |
| **闭包协议** | `(x) => x + 1` / `move () => use(v)` | `Fn^`（共享可重入）、`Fn~`（独占可变）、`Fn`（消费一次）；精准按字段捕获 |
| **无色异步与串行域** | `let t = go work(x); let r = t.wait();` | `select { v = ch.recv() => ... }`；`serial @w { ... }` 词法串行执行器；`with sync` 禁挂起 |

---

## 一段可直接复制运行的综合示例

保存为 `quick_tour.zil` 并运行 `zil run quick_tour.zil --entry main`（本代码块由 CI 在 `O0` 与 `O2` 下自动编译验证）：

```zil
enum CalcErr {
    ZeroDiv,
}

struct Entry {
    tag: i32,
    val: i32,
}

fn safe_div(a: i32, b: i32) -> i32!CalcErr {
    if b == 0 {
        return .err(CalcErr.ZeroDiv);
    }
    return a / b;
}

fn compute<@p>(pool: Pool<Entry>^p, k: Key<@p>, divisor: i32) -> i32!CalcErr {
    let base = pool.get(k) match {
        Some(e) => e.tag * 10 + e.val,
        None => 0,
    };
    let q = safe_div(base, divisor)!;
    return q;
}

fn main() -> i32 {
    var pool = Pool.<Entry>.new();
    let k = pool.put(Entry { tag: 8, val: 4 }); // 84
    var total: i32 = 0;
    defer {
        _ = pool.remove(k);
    }

    let ok_val = compute(pool^, k, 2) match {
        .ok(v) => v,
        .err(_) => -1,
    };
    let err_fallback = compute(pool^, k, 0) match {
        .ok(v) => v,
        .err(_) => 100,
    };
    total = ok_val + err_fallback; // 42 + 100 = 142
    if total == 142 {
        return 0;
    }
    return 1;
}
```

---

## 底部速查 · CLI 工作流

```sh
zil check  app.zil --json                          # 类型检查 + 安全求解 + 独立 zil-check 核验
zil run    app.zil --entry main                    # 核验、编译并直接运行原生入口
zil build  app.zil -o out/app --opt O2             # 生成原生 O2 可执行文件（可选 --backend clang|llvm-api）
zil build  mod.zil --target wasm32-unknown-unknown --entry check --opt O2 -o out.wasm  # 实验性 Wasm32（main）
zil test   .                                       # 发现并运行所有 #[test] 用例
zil prove  app.zil --mode smt                      # 对 #spec/#proof 运行可选形式化证明（smt / lean）
```

> **延伸阅读**：[快速开始](quickstart.md) · [语言导览](language-tour.md) · [域与所有权指南](scope-ownership-guide.md) · [无色异步指南](async-guide.md) · [标准库参考](stdlib-reference.md) · [支持范围](supported-language.md)
