# 第二轮实测 · 入口身份、返回值与 O2 残留分支

[复核结论](response.md) · [可执行探针](probes/test_entries.py) · [首轮对照](../v0.1/evidence.md#test)

Linux x86_64，ZIL [d1c6f78](https://github.com/zil-lang/zil/tree/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/)，Rust 1.100.0，LLVM/Clang 23.1.4。使用锁定依赖构建默认 `zil-cli`（dev）。以下命令从评审分支仓库根目录运行，`zil` 已加入 PATH。O0、O2 指生成程序的优化等级。未验证 Windows 或 Wasm。

<a id="matrix"></a>
## 1 · 十六组最小项目

```sh
python3 blood-review/v0.2/probes/test_entries.py --baseline
python3 blood-review/v0.2/probes/test_entries.py
```

每种模式各跑 16 个项目 × `llvm-api` / `clang` × O0 / O2。**历史模式 64 次均复现，退出 0。建议合同模式 64 次中 52 次有差异，退出 1。** 退出 2 表示实验无效。52 包含提议新增的诊断与取值规则，不能当作现有文档违约次数或独立缺陷数。每行四种配置结果一致。表内数字指测试子进程退出值，外层 `zil test` 有失败时退出 1。

| 脚本用例 | 输入 | 当前结果 | 建议结果 |
|---|---|---|---|
| `local` | 只有根测试，主动退出 23 | 23 | 23 |
| `import` | 根测试退出 23，导入的同名函数退出 37 | 37 | 23 |
| `silent` | 根测试退出 23，导入的同名函数为空 | **通过** | 23 |
| `reverse` | 根测试为空，导入的同名函数退出 37 | **37** | 通过 |
| `listed` | 根测试与清单附加文件同名，互不导入 | 各自 23、37 | 各自 23、37 |
| `extern` | 无标记的外部 `test_mode` 声明 | 空选 | 空选 |
| `marked-extern`、`parameter` | 标记外部声明、带参数的标记函数 | 均为空选 | 均报签名错误 |
| `generic` | 带标记的泛型零参函数 | 入选后链接失败，`E-CODEGEN`，缺 `main` | 提前报签名错误 |
| `error`、`ok` | `()!E` 分别返回 `.err(E.No)`、`.ok(())` | 1、通过 | 首版均报签名错误 |
| `ok-seven`、`byte`、`record` | `i32!E` 成功值 7、`u8` 值 7、记录值 | 均通过 | 均报签名错误 |
| `wide-positive`、`wide-negative` | `i32` 值 256、−256 | 均通过 | 均退出 1 |

**返回值。** [错误联合分支](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/crates/zil-backend-llvm/src/body_emit/mod.rs#L325-L385)先于[普通返回值处理](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/crates/zil-backend-llvm/src/body_emit/mod.rs#L477-L501)。错误路径[清理后返回 1](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/crates/zil-backend-llvm/src/body_emit/mod.rs#L418-L425)，所以不能仅凭最后的 `ret i32 0` 推断 `.err` 会通过。首版拒绝 `T!E` 是对[文档范围](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/docs/projects.md#L19)的选择。若决定支持 `()!E`，应保留本表已有的成功和失败对照。

**退出值宽度。** 本版自定义 `i32` 入口打印值后返回 0。另将 `fn main() -> i32 { return 256; }` 编译成普通程序直接运行，Linux 仍观察到退出码 0。这项独立对照说明即使去掉打印逻辑，直接转交任意 `i32` 仍会漏判。按非零值先判失败再编码进程状态，可避免依赖宿主截断规则。

<a id="binding"></a>
## 2 · 清单上的来源正确，实际调用了另一个函数

`import` 只比 `local` 多一个 `import helper;`，根函数带 `#[test]`，导入的 `pub fn test_same()` 无标记。双方用 `std.env.exit` 直接退出，排除布尔或整数返回包装的影响。JSON 仍报 `main.zil::test_same`，子进程却退出 37。以相同输入另跑 `zil build main.zil --entry test_same -o cross`，生成 IR 中 `main` 调用 `@__zil_fn_helper_test_same()`，其中传给 `env_exit` 的值为 37。

- [文件清单](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/crates/zil-cli/src/main.rs#L1044-L1061)逐文件发现。[发现器](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/crates/zil-driver/src/lib.rs#L6054-L6063)只看普通函数、名字前缀和空参数。[外部声明](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/crates/zil-syntax/src/parser/items.rs#L86-L100)是另一种语法节点，所以[仓库中的外部声明](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/tests/fixtures/buffered-io/short_io.zil#L3)可作负对照，未复现误收。
- [CLI](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/crates/zil-cli/src/main.rs#L1094-L1101)设置 `test_harness`，但[原生构建](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/crates/zil-driver/src/lib.rs#L4540-L4561)只传入口名。[后端](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/crates/zil-backend-llvm/src/body_emit/runtime.rs#L199-L217)循环覆盖匹配者，最后一次同名或后缀匹配决定入口和可达性。导入并非必然覆盖，结果依赖候选顺序。
- [核验表已有](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/crates/zil-check/src/fidelity/entries.rs#L44-L55) `is_root`、`module_path`、`decl_span` 与 `fn_id`。[原生解析](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/crates/zil-check/src/fidelity/entries.rs#L136-L159)在核验快照内先选根模块，未命中会回退。开启[异步部署检查](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/crates/zil-driver/src/lib.rs#L663-L669)时会用到这条路径。若测试代码生成继续另行选名，两处可能选中不同函数。这里是实现风险推断，本轮未实测部署策略分歧。
- [语义指纹](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/crates/zil-driver/src/semantic_cache.rs#L143-L171)受 `ide` 特性控制。[CLI 依赖](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/crates/zil-cli/Cargo.toml#L13-L22)及 `cargo tree --locked -p zil-cli -e features` 均未见默认启用该特性。[原生对象缓存键](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/crates/zil-backend-llvm/src/body_unit_hash.rs#L132-L150)已有入口符号和 `custom_entry`。若测试包装改变，缓存键也要能区分两种包装。

<a id="app"></a>
## 3 · 应用样例有三个独立问题

把 [ordinary-application](https://github.com/zil-lang/zil/tree/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/tests/language-readiness/ordinary-application/) 整体复制到临时目录。以下为默认配置的补充对照，未计入上述 64 次。

1. `zil lock app` 后，`zil test app --json` 报 `E-TEST-EMPTY`。[根文件](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/tests/language-readiness/ordinary-application/app/main.zil#L39-L40)和[附加文件](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/tests/language-readiness/ordinary-application/app/checks.zil#L2-L3)各有一个带标记、无前缀的测试。
2. 独立运行 `zil check app`，在 [records.zil](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/tests/language-readiness/ordinary-application/model/records.zil#L10-L13) 报 `E-ASSIGN-IMMUTABLE` 和 `E-TYPE-MISMATCH`。仅给两个函数增加 `test_` 前缀会进入编译失败。将局部 `let data` 改为 `var data`，保留 `reserve` 的错误判断，把返回 `()` 的 `push` 移出布尔表达式，更新依赖锁后 `check` 成功，原程序打印 `ABC` 并退出 0。
3. 修正容器用法并给两项加前缀，`zil test` 选中两项，均退出 1。再分别把各自文件作为根，用普通 `main` 调用对应函数，真值返回 0，假值返回 9（原应用 `main` 改名并同步调用处）。两次都退出 0，确认两个布尔值均为真。所有修改只在副本内进行。

<a id="o2"></a>
## 4 · 最终机器码中的静态分支

只取 `llvm-api`、O2，两个程序各完成一次核验，运行分别得到 `ZUI_INTEGRATED_HEADLESS_OK`、`VALID`。下面按最终可执行文件中的函数符号统计，`jo` 是溢出条件跳转，已计入条件跳转总数。

| 函数 | 文件大小（字节） | `call abort@plt` 位置数 | 直接跳到该指令的条件跳转 | 其中 `jo` |
|---|---:|---:|---:|---:|
| ZUI [`fill`](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/lib/std/ui_raster.zil#L23-L62) | 170960 | 1 | 33 | 8 |
| JSON [`load_document`](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/examples/everyday-apps/json-processor/main.zil#L45-L48) | 39928 | 1 | 19 | 7 |
| 同一 JSON 文件的 [`unescape_string`](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/examples/everyday-apps/json-processor/lexer.zil#L312-L330) | 39928 | 1 | 14 | 5 |

多个分支共享终止点。统计不含间接跳转、中转块和无条件跳转。其余条件跳转不能全部归为下标检查。[扫描函数](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/examples/everyday-apps/json-processor/lexer.zil#L170-L264) `scan_string`、`scan_number`、`tokenize` 未见独立符号，不能把整个 `load_document` 的分支都算到字节循环。尚未测动态执行次数、检查耗时、编译阶段占比或优化收益。

以下用 GNU objdump 复核。脚本依赖本次 x86_64 指令格式，换工具链需重新确认符号与跳转目标。

```sh
out=$(mktemp -d)
zil build examples/mainline/zui-integrated/main.zil -o "$out/zui-integrated" --backend llvm-api --opt O2 --json
zil build examples/everyday-apps/json-processor/main.zil -o "$out/json-processor" --backend llvm-api --opt O2 --json
cd "$out" || exit 2
./zui-integrated
printf '%s\n' '{"items":[true, false, 42, "ZIL", "中文"]}' > example.json
./json-processor validate example.json
stat -c '%n %s' zui-integrated json-processor
for spec in 'zui-integrated __zil_fn_std_ui_raster_fill' 'json-processor __zil_fn_load_document' 'json-processor __zil_fn_lexer_unescape_string'; do
  set -- $spec
  objdump -d --no-show-raw-insn --disassemble="$2" "$1" |
    awk -v name="$2" '
      $2=="call" && $4=="<abort@plt>" {sub(/:$/, "", $1); dest[$1]=1}
      $2~/^j/ && $2!="jmp" {edge[$3]++; if ($2=="jo") ov[$3]++}
      END {for (t in dest) {n++; k+=edge[t]; j+=ov[t]}
           if (!n) exit 2
           print name, n, k, j}' || exit 2
done
```
