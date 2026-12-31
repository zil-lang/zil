# 第一轮实测与复现

[返回索引](../README.md) · [逐项判断](review.md) · [讨论题](discussion.md)

**范围。** Linux x86_64，ZIL [d1c6f78](https://github.com/zil-lang/zil/tree/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/)，Rust 1.100.0，LLVM/Clang 23.1.4。按 [构建说明](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/docs/guide/build.md) 使用锁定依赖构建默认 `zil-cli`，编译器自身为 dev 构建。O0 和 O2 指生成程序的优化等级。未测试 Windows、Wasm 或两门语言的相对速度。

在本分支仓库根目录运行，脚本只在临时目录写项目和产物。以下命令假定 `zil`、`objdump` 和 `z3` 在 PATH 中，或将环境变量 `ZIL` 指向 CLI 绝对路径。第一项脚本检查项目文档合同，第二项核对特定版本的现状，二者用途不同。

```sh
python3 blood-review/v0.1/probes/test_contract.py
python3 blood-review/v0.1/probes/capabilities.py
```

<a id="test"></a>
## 1. 先查用例有没有被运行，再查运行结果

[项目合同](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/docs/projects.md#L19)、[属性表](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/spec/attributes.json#L95-L105) 和 [快速开始](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/docs/guide/quickstart.md#L74) 指向 `#[test]`。最小复现只需一个项目。

```sh
project=$(mktemp -d)
printf '[package]\nroot = "suite.zil"\n' > "$project/Zil.toml"
cat > "$project/suite.zil" <<'ZIL'
#[test]
fn missing() -> i32 { return 7; }
#[test]
fn test_ok() -> i32 { return 0; }
ZIL
zil lock "$project"
zil test "$project" --json
```

**预期两项，至少一项失败。实际只报告 `test_ok`，`passed=1, total=1`，命令成功。** 单独将首个函数改名为 `test_missing` 只能让它被选中，返回 7 仍会被误判。

[合同脚本](probes/test_contract.py) 分开编译九个小项目变体，各跑 `llvm-api` 与 `clang` 的 O0 和 O2。表内每行四种配置得到相同结果。

| 独立输入 | 按文档预期 | 实测 |
|---|---|---|
| 只有无标记 `helper` | 空集合拒绝 | `E-TEST-EMPTY` |
| 只有 `#[test] inventory`，返回 0 | 通过 1 项 | `E-TEST-EMPTY` |
| 只有无标记 `test_helper`，返回 0 | 按标记选取时为空 | 通过 1 项 |
| 上述混合项目 | 运行 2 项，失败 1 项 | 仅运行 1 项，整体通过 |
| `#[test] test_case`，返回 unit | 通过 | 通过 |
| 同名，返回 `true` | 通过 | `Fail`，子进程退出 1 |
| 同名，返回 `false` | 失败 | `Pass` |
| 同名，返回 `i32` 的 0 | 通过 | 通过 |
| 同名，返回 `i32` 的 7 | 失败，子进程退出 7 | `Pass`，非 JSON 模式打印 7 |

**计数口径。** 共 36 次 `zil test` 命令，按仅使用属性的口径有 24 次差异。若保留前缀兼容，仍有 20 次差异。空选没有实际执行，数字不代表 36 个缺陷或随机失败率。当前基线脚本退出 1，合同全部符合才退出 0，实验无效退出 2。

**原因可定位到三个位置。**

- [发现函数](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/crates/zil-driver/src/lib.rs#L6054-L6063) 只检查 `test_` 和零形参。[发布标签源码](https://github.com/zil-lang/zil/blob/fd29a73fab30b3db5ef5bb7c1d7c00a719c77cdc/crates/zil-driver/src/lib.rs#L2227-L2241) 也有前缀判断。该标签没有重跑，不能据此判断其全部行为。
- [执行器](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/crates/zil-cli/src/main.rs#L1087-L1155) 逐例设置 `test_harness` 和自定义入口，按子进程退出码判断。[入口选择](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/crates/zil-backend-llvm/src/body_emit/runtime.rs#L195-L205) 将非 `main` 视为自定义入口。
- [原生包装](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/crates/zil-backend-llvm/src/body_emit/mod.rs#L477-L501) 将 `i1` 零扩展为进程码，故真值为 1。自定义 `i32` 路径打印结果后返回 0。用 `zil build … --entry test_code` 的生成 IR 也观察到 `printf` 后 `ret i32 0`。

**建议验收。** 单独定义测试入口，普通 `run --entry` 语义保持原样。除上表外覆盖清单附加文件、同名跨文件、错误签名、超时、中止、编译失败。检验完整名称集合及各项结果。多例混跑时确保失败个数与总退出码一致。上述事实只针对用户项目 `zil test`，不能外推到 Rust 的 `cargo test` 或 Lean 审计。

<a id="lean"></a>
## 2. Lean、程序证明与真实应用分别验证

| 验证对象 | 实测 | 能说明什么 |
|---|---|---|
| [域模型及公理审计](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/validation/lean/Domain.lean#L13-L52) | 在干净的 `validation/lean` 副本以 Lean 4.37.1 执行 `lake build`，53 个构建任务完成，`Axiom audit passed for 992 theorem declarations` | 模型含 Publication，按声明审查定理依赖。允许 `propext`、`Quot.sound`、`Classical.choice`。992 为声明数，不能解读为整个编译器已机械化证明 |
| [算术程序](probes/capabilities.py) | Z3 5.5.0，`zil prove --policy bounded --solver z3`。`add(x)` 在 `x < 2147483647` 时才加一，其他情况返回 x，判 `BoundedPass`。去掉保护后 `Refuted`，反例 2147483647 | 有界策略也会调用求解器。这里有具体反例，成功侧的结论仍受界限限制 |
| [ZUI 无窗口集成](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/examples/mainline/zui-integrated/main.zil) | `zil run examples/mainline/zui-integrated/main.zil --opt O2 --json`，默认 LLVM API 返回 0，匹配数 111 → 28 → 10000，8 个任务全部结束，其中 2 个取消，挂载/卸载均为 5 | [现有场景](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/examples/mainline/zui-integrated/main.zil#L295-L324) 已主动注入旧代次数据，断言丢弃且未应用。单次调度成功无法证明所有交错正确 |

**保证边界。** 一等域模型明确保留 Rust 实现对应、实际执行器、外部调用及 LLVM 降低等义务。可选程序证明、常驻 `zil-check` 和编译器模型证明各有独立意义。[发布标签的 crates](https://github.com/zil-lang/zil/tree/fd29a73fab30b3db5ef5bb7c1d7c00a719c77cdc/crates) 与 [当前支持范围](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/docs/guide/supported-language.md#L65-L69) 可用于核对版本差异。

<a id="zui"></a>
### ZUI 负对照能否找到故障原因

在临时副本仅移除 [apply_search_chunk 的代次检查](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/examples/mainline/zui-integrated/app.zil#L1338-L1347)，保留关闭检查。编译与独立核验成功，程序退出 17，先命中[绑定行或像素检查](https://github.com/zil-lang/zil/blob/d1c6f781b3dea21c3d3bc7a135e2e3d98abd35d2/examples/mainline/zui-integrated/main.zil#L339-L346)，没有走到末尾的旧代次断言。这说明现有项目能发现错误。下一步可把“哪次投递违反了代次条件”直接记录在投递点，缩减时保留这项失败身份。单次结果不保证并发场景每次都先命中相同检查。

```bash
sample_dir=$(mktemp -d)
cp examples/mainline/zui-integrated/{app,main}.zil "$sample_dir/"
sed -i 's/if app.closing || gen != app.query_gen {/if app.closing {/' "$sample_dir/app.zil"
zil run "$sample_dir/main.zil" --opt O2 --json
```

<a id="arithmetic"></a>
## 3. 泛型、预算、生成与优化的对照

[能力脚本](probes/capabilities.py) 在本基线退出 0。它检验的包括当前预期拒绝，后续实现能力时需要更新对应预期。

| 问题 | 对照结果 |
|---|---|
| 能否不用新语法替换时钟？ | [clock.zil](probes/clock.zil) 用两个不同的 `Clock` 实现调用同一泛型函数，覆盖到期前和到期点，`--no-heap` 下双后端 × O0/O2 均退出 0。只验证显式传参，未证明跨层自动传播或机器码零开销 |
| 全局预算是否真的工作？ | `Vec.push` 样例正常检查成功，加入 `--no-heap` 后被 `E-ASYNC-NO-HEAP` 拒绝。函数内分配次数、拷贝字节另需计量 |
| 派生是否已能用？ | `#(6 * 7)` 实跑成功。`#emit`、`#splice`、`#for` 的最小样例在类型阶段返回 `Unsupported`。[派生例](probes/derive.zil.in) 删除消费点后检查成功，放回 `T: cmp.Eq` 消费点报 `E-GENERIC-ARGUMENT`，改成手写 `impl` 则运行成功。仅看注册表或能解析会误判 |
| 有运行期检查是否意味着 O2 仍有开销？ | 另用 `getchar()` 避免常量折叠，编译两种加一函数，各跑带与不带 `#spec` 的版本。16 个原生程序输入字节 A 均退出 66。每组以相同源文件名、产物名比较，8 对可执行文件逐字节相同，普通编译均不调用证明器 |

| 加一函数 | 两后端生成的旁置 IR | O0 反汇编 | O2 反汇编 |
|---|---|---|---|
| 有上界分支 | `llvm.sadd.with.overflow.i32` | 有 `abort` 调用 | 两后端均见 `cmovo`，无 `abort` 调用 |
| 直接加一 | 同上 | 有 `abort` 调用 | 两后端均保留溢出跳转和 `abort` |

该例说明 LLVM 已可移除部分陷阱路径。`cmovo` 仍有指令成本。`getchar` 的输入不能覆盖整个 `i32` 区间，极值反例由上节的纯函数单独验证。没有测全应用加速，也没有用一例排除更复杂循环的优化机会。

<a id="blood"></a>
## 4. Blood 交互实测

[官方 Linux x86_64 v0.0.28 包](https://github.com/anomalyco/blood/releases/tag/v0.0.28) 经发布校验和核对，`blood --version` 输出 `blood 0.0.28 (#de7e0ab5, store vintage #b6a0044a)`。实测结果限定于此二进制，文中的源码链接固定到另行审阅的 `dev` 提交。使用空临时目录，新建项目保留自动生成的 `greets` 测试。

```sh
sample="$PWD/blood-review/v0.1/probes/review_tests.blood.in"
cd "$(mktemp -d)"
blood new checks
cd checks
cp "$sample" review_tests.blood
blood check
blood test --list
blood test -k 'clock and data'
blood test -k 'clock and data' --engine native
blood show --callers checks.expired
blood test --list checks.expired
blood test -k intentional --seeds 8
blood test --replay 'bt1_33_checks.intentional counterexample_0_5' --engine vm
```

- 列出 3 项。`clock and data` 在默认模式及指定原生模式均通过，覆盖 `Clock.Fixed`、`@derive(Eq)` 和 `Month.check(12/13)`。`show --callers` 指向这个用例，`--list checks.expired` 只选中该项，列举时执行数为 0。
- 末两条都是故意失败的负例，退出 1。原例 `seed=0`，抽取 35，断言 `n < 5`。缩减器用了 18 次尝试，输出 5。用令牌重放仍为 `5 >= 5`。更名、变更抽取序列或升级版本时需要重新核对令牌。
- 连续两次指定原生引擎筛选时均报告 `executed=1`。不能由此断言所有调用一定会跳过，亦不能否定其他模式的缓存。关于缓存资格、虚拟调度和磁盘模型的结论来自[源码](https://github.com/anomalyco/blood/blob/03f90ef65fbce6504c8c228bbe2aff2d3cd956c2/compiler/drive/test_run/replay.blood#L1-L18)与[官方指南](https://github.com/anomalyco/blood/blob/03f90ef65fbce6504c8c228bbe2aff2d3cd956c2/docs/guide/testing.md)，没有进行系统级崩溃扫描。
