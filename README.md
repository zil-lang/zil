# ZIL

**零 GC、无生命周期泥潭、无色无栈异步、带独立安全核验器的原生系统编程语言。**

> 当前规范：`ZIL-0.10` · 稳定发布预览：`v0.10.0`（Linux x86_64 / Windows x64）· `main` 含实验性零导入 `wasm32-unknown-unknown` 目标与 `zil prove` 形式化验证。

[**快速开始 →**](docs/guide/quickstart.md) · [**一页语法速查（可打印 A4）→**](docs/guide/cheatsheet.md) · [**语言导览 →**](docs/guide/language-tour.md) · [**支持范围 →**](docs/guide/supported-language.md)

---

## 30 秒看懂 ZIL

在 ZIL 里，**一等域（Scope）**让你不靠 GC 也不写生命周期标注就能构造图与组件树；**`Pool<T>` / `Key<@p>`** 为动态独立删除提供编译期来源隔离 + 运行期代际校验；**`go` / `serial @w {}`** 让普通函数即可挂起协作；每一次编译在进入 LLVM 前都必须通过独立安全核验器 **`zil-check`**。

下面是一个完整可运行的 ZIL 程序（由 CI 在 `O0` 与 `O2` 下自动编译并实跑校验）：

```zil
struct Node {
    weight: i32,
}

fn read_weight<@p>(pool: Pool<Node>^p, key: Key<@p>) -> i32 {
    pool.get(key) match {
        Some(n) => n.weight,
        None => 0,
    }
}

fn main() -> i32 {
    // 1. 词法域安置：成组分配，退出作用域自动整体释放，零 GC / 零引用计数
    let root = Node { weight: 10 }@;
    let alias = root; // 域指针可自由复制，读写权限由编译器静态核验

    // 2. Pool<T> + Key<@p>：支持 O(1) 独立删除，静态区分池实例 + 运行期代际防悬垂
    var items = Pool.<Node>.new();
    let k = items.put(Node { weight: 32 });

    // 3. 普通函数即可在任务中挂起，无需 async/await 染色
    let bg = go {
        return read_weight(items^, k) + alias.weight;
    };
    let total = bg.wait();

    // 删除后旧键再次删除安全返回 None
    let taken = items.remove(k);
    let stale = items.remove(k);
    if total == 42 && taken.is_some() && stale.is_none() {
        return 0;
    }
    return 1;
}
```

---

## 为什么做 ZIL：三个真实系统难题的直接解法

### 1. 图、UI 树与缓存对象，怎么既零 GC 又免于 `Rc<RefCell<...>>`？

传统系统语言往往逼你在“裸指针冒险”与“全链路生命周期标注 / 引用计数包裹”之间二选一。ZIL 将**内存组织单位从单个对象提升到一等域（`struct @S` 与词法域 `@`）**：

- 域内对象通过可复制句柄 `T@p` 自由互指（双向链表、AST、图、保留式 UI 场景树），离开域时整组确定性析构。
- 当业务确实需要 **O(1) 独立增删** 时，使用 `Pool<T>` 与绑定实例身份的 `Key<@p>`：静态核验阻止跨池混用与悬挂借用，运行期代际校验拦截已删除槽位和复用槽位访问。
- 深入阅读：[**域与所有权指南**](docs/guide/scope-ownership-guide.md) · [**`spec/scope.md`**](spec/scope.md)

### 2. 界面与事件循环如何响应后台任务，而不被 `async`/`await` 撕裂生态？

ZIL 采用**无色无栈异步（Colorless Stackless Async）**：

- 没有 `async fn` / 同步 `fn` 两套世界——普通函数只要内部触发挂起，编译器自动推导并降级为双 ABI 无栈状态机，运行在无锁 M:N 调度器之上；需要强制不挂起的底层路径用 `with sync` 一行锁死。
- 对 GUI / 事件循环状态，ZIL 提供词法串行执行器 **`serial @w { ... }`**：后台任务并发计算，状态回写自动串行化且在挂起点平滑交还执行权，避免界面状态加锁竞争与主线程阻塞。
- 真实源码入口：[**万条列表异步搜索 ZUI 示例 (`examples/mainline/zui-integrated/app.zil`)**](examples/mainline/zui-integrated/app.zil) · [**无色异步指南**](docs/guide/async-guide.md)

### 3. 编译器如何把“安全承诺”落到不可绕过的边界？

在 ZIL 中，前端求解器本身**不在可信计算基（TCB）内**。每次 `check` / `build` / `run` / `test` 生成原生或 Wasm 代码前，都会由独立的 **`zil-check`** 从第一性原理复核全部所有权、借用、域、复合 `PoolKey` 来源与清理顺序。

例如，把来自池 `a` 的键误传给同类型的池 `b`（即使两者都是 `Pool<i32>`），编译器在代码生成前即以 `SafeReject` 拒绝（以下反例由 CI 自动核验拦截）：

```zil-reject
// expect-diag: E-SAFETY-SOLVE
fn main() -> i32 {
    var a = Pool.<i32>.new();
    var b = Pool.<i32>.new();
    let k = a.put(42);
    // 安全拒绝：k 的静态来源绑定在池 a，不能用于同类型的池 b
    return b.remove(k) ?? 0;
}
```

- **显式信任边界**：裸指针解引用与未受契约约束的 C FFI 必须写在 `trust { ... }` 或 `with trust` 函数中；`with trust` 合同不可经函数指针、泛型、闭包、Trait、`dyn` 或跨包重导出被静默擦除。
- **三层验证清晰分离**（绝不混淆）：
  1. **常驻编译期安全核验（Layer-1 `zil-check`）**：每次编译无条件执行，直接内嵌于日常开发闭环。
  2. **可选程序级形式化验证（Layer-2 `zil prove`）**：对关键函数标注 `#spec` / `#proof` / `#model` / `#law`，按需调用 Z3 / cvc5（严格 Alethe 证明复检）或 Lean 4 核验，与普通 CLI / `zil-lsp` 完全隔离。
  3. **核心语义模型机械化证明（[`validation/lean/`](validation/lean)）**：针对一等域核心内存安全模型的 Lean 4.37.1 零 `sorry` 证明（不代表整个编译器实现已被形式化证明）。

---

## 平台、目标与版本状态

> 以下明确区分**已发布二进制归档（`v0.10.0`）**与**当前 `main` 主线**，以及实验目标边界。

| 目标 / 能力 | 宿主 / 运行时 | 当前状态 | 说明与边界 |
| --- | --- | --- | --- |
| **Linux x86_64 原生** | LLVM 23.1.4 + Clang 双后端（O0/O2） | **主力支持**（`v0.10.0` & `main`） | 完整语言、标准库、8 类多模块应用、`zil-lsp` 与独立 `zil-check` |
| **Windows x64 原生** | MSVC UCRT + LLVM-C.dll / Clang（O0/O2） | **主力支持**（`v0.10.0` & `main`） | 原生 PE 链接、Win32 ZUI 窗口宿主与 `zil-lsp` 跨平台验证 |
| **`wasm32-unknown-unknown`** | Linux x86_64 宿主，Node 22/24 & Bun 校验 | **Experimental**（仅 `main`） | 零导入无宿主子集（`scalar-v1` / `bytes-v1`、默认 128 KiB 栈大小、禁止动态 `memory.grow`，实测 `scalar` 128 KiB / `bytes` 192 KiB、独立 `wasmparser` 核验）；暂不含堆/异步/WASI |
| **ZUI 桌面界面核** | Linux / Win32 软件光栅 + 保留式 `WidgetHost` | **预览深化中** | 已打通 `ui_scene` + `ui_font` + `serial @w {}` 万条虚拟列表；不承诺完整 Web UI 或全量桌面控件库 |
| **ARM64 / macOS / WASI** | — | **规划中** | 多目标基建已就绪，按独立专项逐步开放 |

---

## 立即上手

先按 [**构建与工具链说明**](docs/guide/build.md) 准备锁定的 Rust（`1.100.0`）与 Clang / LLVM 23.1.4，再在仓库根目录执行：

```sh
# 1. 构建 CLI（无 libLLVM-23.so 环境可加 --no-default-features 启用纯 Clang 后端）
cargo build --locked -p zil-cli

# 2. 检查与运行示例
./target/debug/zil check examples/everyday-apps/json-processor/main.zil --json
./target/debug/zil run examples/modules/main.zil --entry main

# 3. 实验性零导入 Wasm32 构建（Linux x86_64 main）
./target/debug/zil build path/to/mod.zil --target wasm32-unknown-unknown --entry check --opt O2 -o out.wasm
```

---

## 学习路径与文档地图

推荐按以下顺序阅读，所有标注可运行的页面均由 CI 自动编译实跑：

1. [**快速开始**](docs/guide/quickstart.md) — 构建 CLI、运行首个 `Pool<T>` 程序与常用命令表。
2. [**一页语法速查（Cheatsheet）**](docs/guide/cheatsheet.md)（[**A4 横版可打印 HTML**](docs/guide/cheatsheet.html)）— 一页纸对照 `T^` / `T~` / `T@p` / `Key<@p>` / `T?` / `T!E` 与核心语法。
3. [**语言导览**](docs/guide/language-tour.md) — 从控制流、错误联合到域与并发的完整可运行教程。
4. **专题深入**：[**域与所有权指南**](docs/guide/scope-ownership-guide.md) · [**无色异步指南**](docs/guide/async-guide.md) · [**标准库参考**](docs/guide/stdlib-reference.md) · [**编辑器与 `zil-lsp`**](docs/guide/editors.md)。
5. **规范与验证**：[**语言规范 `_zil_design.md`**](_zil_design.md) · [**文档总导航**](docs/README.md) · [**产品门与验证依据**](validation/README.md) · [**独立 `goal` 看板**](https://github.com/zil-lang/zil/blob/goal/goal.md)（代理协作先读 [`AGENTS.md`](AGENTS.md)）。
