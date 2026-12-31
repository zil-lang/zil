# ZIL 上游回执

[共同入口](README.md) · [ZUI 回执](zui.md) · [验收意见](acceptance.md)

**待维护窗口接手。** 以下由验收人初始化。请先查重并按现有上游流程处理，更新本页时保留复现链接，回填 Issue、PR、合入 SHA 与使用条件。

## 模块身份 · 优先处理无诊断的错误执行

[单文件复现](module_identity.py) 只需 Python 3 和已配置好的 ZIL 工具链。指定 `ZIL` 为编译器路径或从 PATH 查找。脚本在临时目录生成五个小工程，分别 lock、check、build 并运行。执行 `python3 zui-review/handoff/module_identity.py`。任一检查、构建或返回值不符合预期即退出非零。执行前核对所取评审版本和脚本。

验收人已在 Linux x86_64、ZIL 0.10.0 源码构建 [d1c6f78](https://github.com/zil-lang/zil/commit/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2) 与 [1800dde](https://github.com/zil-lang/zil/commit/1800dde4d6ab934c22fe5d6f4217616e9dcf865d) 复现以下结果。使用 Cargo dev、LLVM-API、O0，Clang 19.1.7 负责链接。未推断其他版本和平台的结果。

| 用例 | 行为 | 两版结果 |
|---|---|---|
| names | 两包分别从自己的 detail.zil 取值 1、2，结果正确应返回 0，否则返回 10 × a + b | 通过检查和编译，退出 11 |
| reversed | 只反转应用中两个包的导入顺序 | 退出 22 |
| distinct | 更改第二个包内的文件名，保持调用处别名 | 退出 0 |
| diamond | base 和 base.lib 指向同一包的相同入口文件 | 检查拒绝，expected RootId, found RootId |
| normalized | 两边统一从包根导入 | 退出 0 |

[导入队列](https://github.com/zil-lang/zil/blob/1800dde4d6ab934c22fe5d6f4217616e9dcf865d/crates/zil-driver/src/lib.rs#L2434-L2474) 在解析前按导入文本查找模块。[项目解析器](https://github.com/zil-lang/zil/blob/1800dde4d6ab934c22fe5d6f4217616e9dcf865d/crates/zil-driver/src/project_manifest.rs#L413-L456) 则需要导入者的包上下文。请同时核查不同模块错误合并和同源类型拆分。统一包根导入只绕过第二类。尚无证据认定 ZUI 的实际工程已发生第一类错误。

**回复格式**　读到的评审 SHA · 关联 Issue 或 PR · 实测版本与判定 · 合入 SHA 或阻塞 · ZUI 如何复验。正式问题的进展以 Issue 为准。
