# ZIL 编辑器与 LSP 集成指南

`zil-lsp` 是 ZIL 官方语言服务器，直接复用与 `zil check` / `zil build` 完全一致的编译器前端与第一层安全独立核验器，**不存在第二套语义分析器**，且**不依赖第二层形式化证明器（`zil-prove`）或任何外部求解器（Lean、Z3、cvc5）**。

## 一、构建 `zil-lsp`

```sh
cargo build --locked --release -p zil-ide --features lsp --bin zil-lsp
```

构建产物位于 `target/release/zil-lsp`（Windows 为 `target/release/zil-lsp.exe`）。将其加入 `PATH` 或通过 `ZIL_LSP_BIN` 指定绝对路径即可，无需安装 Lean、Z3 或 cvc5。

## 二、支持能力一览

| 能力 | LSP 方法 | 行为说明 |
| --- | --- | --- |
| 实时多文件增量诊断 | `textDocument/publishDiagnostics` | 未保存缓冲区联合检查；语法快速反馈 + 完整第一层类型、所有权、借用、一等域、闭包、异步、FFI 与资源限制结构化核验；携带 `relatedInformation` 与修复提示 |
| 定义跳转与悬停 | `textDocument/definition` / `textDocument/hover` | 跨文件、跨模块、泛型实例化、一等域、闭包、Trait 与标准库导航；后台检查期间非阻塞 |
| 语义补全 | `textDocument/completion` | 词法作用域、成员字段/方法/静态方法、泛型特化过滤、可见性过滤与语法错误恢复 |
| 语义引用查找 | `textDocument/references` | 跨文件、跨入口语义符号解析（绝非文本搜索），区分遮蔽、字段、方法、Trait、一等域及关联契约引用 |
| 安全重命名 | `textDocument/prepareRename` / `textDocument/rename` | 预检冲突/关键字/入口 `main`/标准库/FFI 边界，处理简写展开，同步更新内联契约与 `.zilp` 伴随文件，通过公共契约绑定与前后一致性检查拒绝 `result`/量词捕获，使用带版本号的 `documentChanges` |
| 确定性快速修复 | `textDocument/codeAction` | 统一编译器建议与 `zil fix` 规则；每条修复均经临时快照差分验证，绝不自动扩大 `var`/域/`trust`/所有权权限 |
| `.zilp` 伴随文件编辑 | `textDocument/didOpen` / `didChange` / `didClose` | 保留 `.zilp` 作为源码关联文件的内存缓冲区编辑与安全重命名联动，不触发独立 `.zil` 编译或任何第二层证明求解 |

> 注：第二层显式形式化证明（`zil prove`）与普通编辑器服务解耦，需通过 CLI 显式调用；普通编辑、导航、重构与自动诊断路径始终零证明器依赖、零求解器调用。

## 三、Neovim 配置（无需第三方插件，Neovim >= 0.9）

仓库内置 [`editors/neovim/zil-lsp.lua`](../../editors/neovim/zil-lsp.lua)。在 `init.lua` 中加载即可：

```lua
dofile("/path/to/zil/editors/neovim/zil-lsp.lua").setup({
  cmd = { "/path/to/zil/target/release/zil-lsp" },
})
```

内置快捷键：
- `gd` 跳转定义、`K` 悬停、`gr` 查找引用、`<leader>rn` 安全重命名、`<leader>ca` 快速修复

## 四、VS Code 配置

仓库内置 [`editors/vscode/`](../../editors/vscode/README.md) 扩展骨架，注册了 `.zil` 与 `.zilp` 文件类型、工作区文件监听及 `zil-lsp` stdio 传输。

## 五、项目入口发现

- 根目录包含 `Zil.toml` 时，`zil-lsp` 自动加载清单入口与测试入口，支持多文件未保存联合检查。
- 也可通过 `initialize` 的 `initializationOptions.zil.entries` 显式传入入口文件 URI 列表。
- 打开 `.zilp` 伴随文件时，编辑内容会同步进入内存覆盖层以支撑精确跨文件契约重命名，不会误触发 `.zil` 独立编译或第二层证明。
