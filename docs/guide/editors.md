# ZIL 编辑器与 LSP 集成指南

`zil-lsp` 是 ZIL 官方语言服务器，直接复用与 `zil check` / `zil build` / `zil prove` 完全一致的编译器管线与独立核验器，**不存在第二套语义分析器**。

## 一、构建 `zil-lsp`

```sh
cargo build --locked --release -p zil-ide --features lsp --bin zil-lsp
```

构建产物位于 `target/release/zil-lsp`（Windows 为 `target/release/zil-lsp.exe`）。将其加入 `PATH` 或通过 `ZIL_LSP_BIN` 指定绝对路径即可。

## 二、支持能力一览

| 能力 | LSP 方法 / 命令 | 行为说明 |
| --- | --- | --- |
| 实时多文件增量诊断 | `textDocument/publishDiagnostics` | 未保存缓冲区联合检查；语法快速反馈 + 完整 Layer-1 语义与内存安全核验；携带 `relatedInformation` 与修复提示 |
| 定义跳转与悬停 | `textDocument/definition` / `textDocument/hover` | 跨文件、跨模块、泛型实例化、一等域、闭包、Trait 与标准库导航；检查期间非阻塞 |
| 语义补全 | `textDocument/completion` | 词法作用域、成员字段/方法/静态方法、泛型特化过滤、可见性过滤与语法错误恢复 |
| 语义引用查找 | `textDocument/references` | 跨文件、跨入口语义符号解析（绝非文本搜索），区分遮蔽、字段、方法、Trait 与一等域 |
| 安全重命名 | `textDocument/prepareRename` / `textDocument/rename` | 预检冲突/关键字/标准库/FFI 边界，处理简写展开，使用带版本号的 `documentChanges` 并在临时快照上复核 |
| 确定性快速修复 | `textDocument/codeAction` | 统一编译器建议与 `zil fix` 规则；每条修复均经临时快照验证，绝不自动扩大 `var`/域/`trust`/所有权权限 |
| 一等形式化证明（显式触发） | `textDocument/codeLens` / `zil/prove` / `zil/cancelProve` / `workspace/executeCommand` | 仅在用户显式触发时执行；读取未保存 `.zil` + `.zilp`，独立线程可取消，返回反例、精准条款/程序点位置与诚实证明等级；普通编辑/保存/导航零求解器调用 |

## 三、Neovim 配置（无需第三方插件，Neovim >= 0.9）

仓库内置 [`editors/neovim/zil-lsp.lua`](../../editors/neovim/zil-lsp.lua)。在 `init.lua` 中加载即可：

```lua
dofile("/path/to/zil/editors/neovim/zil-lsp.lua").setup({
  cmd = { "/path/to/zil/target/release/zil-lsp" },
})
```

内置快捷键与命令：
- `gd` 跳转定义、`K` 悬停、`gr` 查找引用、`<leader>rn` 安全重命名、`<leader>ca` 快速修复、`<leader>cl` 刷新形式化 CodeLens
- `:ZilProve [bounded|smt|lean] [z3|cvc5]`（加 `!` 启用 `--strict`）显式触发证明；`:ZilCancelProve` 取消在途证明

## 四、VS Code 配置

仓库内置 [`editors/vscode/`](../../editors/vscode/README.md) 扩展骨架，注册了 `.zil` 与 `.zilp` 文件类型、`zil-lsp` stdio 传输以及 `ZIL: Prove` / `ZIL: Prove Strict` / `ZIL: Cancel Active Proof` 命令。

## 五、项目入口发现

- 根目录包含 `Zil.toml` 时，`zil-lsp` 自动加载清单入口与测试入口，支持多文件未保存联合检查。
- 也可通过 `initialize` 的 `initializationOptions.zil.entries` 显式传入入口文件 URI 列表。
- 打开 `.zilp` 形式化伴随文件时，编辑内容会同步进入内存覆盖层并立即失效旧证明结果，不会误触发 `.zil` 独立编译或自动求解。
