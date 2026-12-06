# ZIL 快速开始

本页带你用最短路径从源码构建 `zil` CLI，并检查、编译和运行仓库中的真实示例。

- 完整语法与特性教程：[`language-tour.md`](language-tour.md)
- 当前可用能力与边界：[`supported-language.md`](supported-language.md)
- 完整工具链与 LLVM 23 安装：[`build.md`](build.md)

## 1. 构建 CLI

确认已安装 `rust-toolchain.toml` 指定的 Rust 版本与系统 `clang` 链接器后，在仓库根目录运行：

```sh
cargo build --locked --no-default-features -p zil-cli
./target/debug/zil version
```

> 若本地已安装锁定版本的 `libLLVM-23.so` 并设置 `ZIL_LLVM_LIB_DIR`，可省略 `--no-default-features` 启用 LLVM C API 直连后端。

## 2. 检查、编译与运行示例

```sh
# 类型检查 + 静态安全求解 + 独立 Verify（输出 JSON 诊断）
./target/debug/zil check examples/everyday-apps/json-processor/main.zil --json

# 编译为原生可执行文件（O2 优化）
mkdir -p out
./target/debug/zil build examples/everyday-apps/json-processor -o out/json-processor --opt O2

# 直接运行单文件/多模块入口
./target/debug/zil run examples/modules/main.zil --entry main
```

## 3. 常用命令速查

| 命令 | 用途 |
| --- | --- |
| `zil check <path> [--json]` | 执行完整前端检查与独立安全核验（`SafeReject` 表示正确拦截非法程序） |
| `zil build <path> -o <out> [--opt O0\|O2]` | 核验通过后生成原生可执行文件 |
| `zil run <path> [--entry main]` | 编译并立即运行目标入口 |
| `zil test <dir>` | 发现并执行项目内的 `#[test]` 用例 |

更多完整多模块应用位于 [`examples/everyday-apps/`](../../examples/everyday-apps)（JSON、CSV、HTTP/1.1 服务与客户端、图依赖分析、异步任务调度器等 8 类应用）。
