# ZIL 文档导航

ZIL 文档按四层清晰分离，避免语言规则、编译器内部实现与验收记录混写：

1. **语言规范与参考（权威）**
   - [`_zil_design.md`](../_zil_design.md)：当前现行语言规范（`ZIL-0.10`，含具名语义、Trait/闭包、域所有权模型与无色无栈异步）。
   - [`spec/README.md`](../spec/README.md)：文法（`grammar.ebnf`）、属性/诊断注册表与三份专题语言规范（`traits.md` / `scope.md` / `async.md`）索引。
2. **编译器架构与设计决定**
   - [`architecture/compiler.md`](architecture/compiler.md)：编译器架构、中段语义核、增量缓存与 LLVM 后端合同。
   - [`architecture/notes/`](architecture/notes/compiler-cost-contract.md)：专项实现笔记（编译优化边界、常驻缓存、增量类型、资源清理代码共享与分区策略）。
   - [`decisions/README.md`](decisions/README.md)：设计目标、信任边界与长期架构决策。
   - [`spec/semantic-kernel.md`](../spec/semantic-kernel.md) / [`spec/source-lowering.md`](../spec/source-lowering.md)：中段语义核与降低合同。
3. **开发者指南**
   - [快速开始](guide/quickstart.md)：5 分钟构建与运行第一个 ZIL 程序。
   - [一页语法速查（Cheatsheet）](guide/cheatsheet.md)（[A4 横版可打印 HTML](guide/cheatsheet.html)）：一页纸核心语法、所有权/域/池键、错误处理与 CLI 速查表。
   - [语言导览](guide/language-tour.md)：面向系统程序员的可运行 ZIL 实践教程（全部示例由 CI 实跑校验）。
   - [域与所有权示例指南](guide/scope-ownership-guide.md)：对应 `spec/scope.md` 的示例与 Rust 对照。
   - [无色异步示例指南](guide/async-guide.md)：对应 `spec/async.md` 的示例与 Rust/Go 对照。
   - [当前支持范围](guide/supported-language.md)：当前开发预览已支持与尚未开放的语言能力总览。
   - [标准库参考](guide/stdlib-reference.md)：从 `lib/std/` 源码自动抽取的公开 API 参考。
   - [编辑器与 LSP 集成](guide/editors.md)：`zil-lsp` 构建、Neovim / VS Code 配置与多文件诊断/导航/重构工作流。
   - [构建与工具链](guide/build.md)：Rust / LLVM 23 / Clang 工具链安装、缓存开关与回归测试。
4. **产品验证与符合性**
   - [`validation/README.md`](../validation/README.md) 与 [`validation/product-gates.json`](../validation/product-gates.json)：产品量化门禁、证据等级与真实输入资产。
   - [`conformance/index.json`](../conformance/index.json)：语言符合性用例索引。

任务排期、工作流与交付协调位于独立 [`goal` 分支](https://github.com/zil-lang/zil/blob/goal/goal.md)。历史施工与研究快照见主线提交 `28b3e37bb4d8a1fe8b146c72cf891fc99de32440`。
