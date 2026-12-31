# ZIL 快速开始

本页带你用最短路径从源码构建 `zil` CLI，并检查、编译和运行第一个 ZIL 程序。

- 一页纸核心速查：[`cheatsheet.md`](cheatsheet.md) · [A4 横版独立可打印 HTML](cheatsheet.html)
- 完整可运行语法教程：[`language-tour.md`](language-tour.md)
- 当前可用能力与边界：[`supported-language.md`](supported-language.md)
- 完整工具链与 LLVM 23 安装：[`build.md`](build.md)

## 1. 构建 CLI

确认已安装 `rust-toolchain.toml` 指定的 Rust 版本与系统 `clang` 链接器后，在仓库根目录运行：

```sh
cargo build --locked --no-default-features -p zil-cli
./target/debug/zil version
```

> `--no-default-features` 构建不依赖 `libLLVM-23.so`（同时关闭 `llvm-api` 与 `formal`），默认使用 Clang 后端。若已按 [`build.md`](build.md) 安装锁定版本的 LLVM 23.1.4 并设置 `ZIL_LLVM_LIB_DIR`，省略 `--no-default-features` 即可同时启用 LLVM C API 直连后端与 `zil prove`。

## 2. 运行你的第一个 ZIL 程序

将下面代码保存为 `hello_pool.zil`（本页代码块由 CI 在 `O0` 与 `O2` 下自动编译并实跑校验）：

```zil
struct TaskItem {
    id: i32,
    weight: i32,
}

fn sum_or_zero<@p>(pool: Pool<TaskItem>^p, key: Key<@p>) -> i32 {
    pool.get(key) match {
        Some(item) => item.id * 10 + item.weight,
        None => 0,
    }
}

fn main() -> i32 {
    var tasks = Pool.<TaskItem>.new();
    let k = tasks.put(TaskItem { id: 3, weight: 7 });
    let score = sum_or_zero(tasks^, k);
    let removed = tasks.remove(k);
    let again = tasks.remove(k);
    if score == 37 && removed.is_some() && again.is_none() {
        return 0;
    }
    return 1;
}
```

检查、构建并运行：

```sh
./target/debug/zil check hello_pool.zil --json
./target/debug/zil run hello_pool.zil --entry main
```

也可以直接运行仓库中自带的真实多模块工程：

```sh
./target/debug/zil check examples/everyday-apps/json-processor/main.zil --json
mkdir -p out
./target/debug/zil build examples/everyday-apps/json-processor -o out/json-processor --opt O2
./target/debug/zil run examples/modules/main.zil --entry main
```

## 3. 常用命令速查

| 命令 | 用途 |
| --- | --- |
| `zil check <path> [--json]` | 执行前端检查、安全求解与独立 `zil-check` 核验（`SafeReject` 表示安全拦截，不产出代码） |
| `zil build <path> -o <out> [--opt O0\|O2] [--target wasm32-unknown-unknown]` | 核验通过后生成原生可执行文件或实验性零导入 Wasm32 模块 |
| `zil run <path> [--entry main]` | 编译并立即运行原生目标入口 |
| `zil test <dir>` | 发现并执行项目内的 `#[test]` 用例 |
| `zil prove <path> [--mode smt\|lean]` | 对标注 `#spec`/`#proof`/`#model`/`#law` 的函数执行可选形式化验证（Z3/cvc5/Lean 4） |
| `zil fix <path> [--from-09]` | 执行安全自动修复或从 `0.9` 写法迁移至 `ZIL-0.10` |
| `zil lock <path>` | 校验或锁定语法扩展清单 |

更多完整多模块应用位于 [`examples/everyday-apps/`](../../examples/everyday-apps)（JSON、CSV、HTTP/1.1 服务与客户端、图依赖分析、异步任务调度器等 8 类应用）。
