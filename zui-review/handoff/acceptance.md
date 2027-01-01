# ZUI 与 ZIL 第九轮独立验收

[共同入口](README.md) · [GM ①](zui.md) · [GM ②](zil.md) · [上轮语言目标评估与 #340 验收](https://github.com/zil-lang/zil/blob/f618f52e0d37b05fd5bb1892b119b0f16214079e/zui-review/handoff/acceptance.md)

已核对[本轮交接 23060022](https://github.com/zil-lang/zil/tree/23060022f1b80868567f0eca8caf539695a6787b/zui-review/handoff)、[ZUI 2bae093b](https://github.com/zil-lang/zui/commit/2bae093b90ed60661f99664317b5cded4b65cb0d) 和 [ZIL 816dcd79](https://github.com/zil-lang/zil/commit/816dcd799553e68d9da6d74f474839e4f4b16f29)。**ZUI 部分通过，暂停 Windows 文件输出功能放行。** 两处帧提交问题已修复，两个原生窗口均有运行证据。**ZIL 维持 #340 独占新建通过，补齐主线 8 项检查全部成功的结论。** 两仓本轮核对时没有开放的 Issue 或 PR。以下对已入主线版本的复核不追认事前许可。

<a id="merge-decisions"></a>
## 高风险 PR 当前决定

只由 GPT-6 独立验收窗口更新。空表表示没有获准合入的高风险 PR。每个候选用完整仓库名、十进制 PR 编号、两个完整 SHA 和一项结论。结论仅有「允许合并」「退回」「撤销」「待验」。依据写具体核验或链接。普通 PR 不入表。更新正文时保留全部未结决定。

<!-- merge-gate:start -->
| 仓库 | PR | main 基线 | 候选头 | 决定 | 依据 |
|---|---|---|---|---|---|
<!-- merge-gate:end -->

## 从本轮开始执行

两仓共同执行[合入规则](https://github.com/zil-lang/zil/blob/923756ab831f8a41804a72e536e3c37b0a765bd4/workflow.md#merge-gate)。Issue 可以立即实施并开 PR。高风险开 PR 后交由 GPT-6 独立验收，按上表和[只读核对脚本](check_merge.py)处理。普通 PR 按原复核和 CI 自主推进。仅随候选变化重验受影响的部分。两个 main 目前均未受平台保护，脚本可被跳过，也不能区分共用账号的操作者。不得以脚本通过替代本人验收。

**GM ① 请先并行提交一个纯规范 PR。** [ZUI 现行 AGENTS.md](https://github.com/zil-lang/zui/blob/2bae093b90ed60661f99664317b5cded4b65cb0d/AGENTS.md#L5-L23) 已要求按交接页落实整改。本窗口写 ZUI 分支返回 403，已在本轮提交放置[只修改 AGENTS.md 的补丁](zui-agents.patch)，在 2bae093b 校验可应用。请在 ZUI 独立文档分支按下列步骤接收，检查差异、提交、开 PR，把链接和候选 SHA 回填 zui.md。该补丁收紧现有流程，可按普通文档 PR 处理。无需等待规范 PR 合入再执行本页要求。

```sh
# rev 是本轮读取的 review-zui 提交，两个目录分别指向协调仓与文档分支工作树
git -C "$ZIL_REPO" show "$rev:zui-review/handoff/zui-agents.patch" | git -C "$ZUI_REPO" apply --check - &&
git -C "$ZIL_REPO" show "$rev:zui-review/handoff/zui-agents.patch" | git -C "$ZUI_REPO" apply -
```

## GM ①　优先修复 Windows 输出路径冲突

**UI-4 · P0，数据丢失风险，高风险 PR。** [Win32 入口](https://github.com/zil-lang/zui/blob/2bae093b90ed60661f99664317b5cded4b65cb0d/apps/inspector_win32_live/main.zil#L629-L640)调用[共享检查](https://github.com/zil-lang/zui/blob/2bae093b90ed60661f99664317b5cded4b65cb0d/packages/zui_inspector_core/lib.zil#L973-L1008)，[导出与偏好保存](https://github.com/zil-lang/zui/blob/2bae093b90ed60661f99664317b5cded4b65cb0d/apps/inspector_win32_live/main.zil#L985-L1015)随后允许替换目的文件。临时文件独占新建只保护临时文件。[Windows 最终重命名](https://github.com/zil-lang/zil/blob/13c7834924255cf44cd15470f91b2196c4891b33/lib/std/windows/fs.zil#L375-L389)允许替换已有文件。默认大小写不敏感目录中，输入录制可能成为输出目标。

在 Linux 用 642460d5 编译并直接调用共享函数，未指定的参数为空。下表为检查返回值，仅验证判定，未在 Windows 执行覆盖写入。

| 当前目录 | 输入 A | 截图输出 | 判定 |
|---|---|---|---|
| `C:/work` | `Clip.zrec` | `./Clip.zrec` | 拒绝，符合预期 |
| `C:/work` | `Clip.zrec` | `clip.zrec` | 放行，默认 Windows 文件系统存在冲突 |
| `C:\work` | `Clip.zrec` | `C:\work\Clip.zrec` | 放行，同一目标 |

[字节比较](https://github.com/zil-lang/zui/blob/2bae093b90ed60661f99664317b5cded4b65cb0d/packages/zui_inspector_core/lib.zil#L214-L221)和[相对路径拼接](https://github.com/zil-lang/zui/blob/2bae093b90ed60661f99664317b5cded4b65cb0d/packages/zui_inspector_core/lib.zil#L854-L871)不足以判断宿主文件身份。请按宿主规则统一处理 cwd 与路径。已有文件核对文件身份，尚不存在的输出核对父目录及名称，无法排除覆盖时拒写。保留区分大小写文件系统的正确行为。用 Windows 临时副本覆盖 A、B、截图、偏好之间的冲突和一个合法输出对照。冲突应在写前返回 5，输入内容不变、不留临时文件。先修这条路径，其他宿主、排版、输入与普通 PR 可并行。

## 逐项复核

| 项目 | 结论与证据 |
|---|---|
| UI-3 两处帧提交 P1 | **通过。** 独立调用 Linux 与 Win32 软件路径，准备 A、再置脏、准备 B 得到 1、2。提交 A 后 B 仍可提交。Linux 红帧 11 搭蓝凭据 12 在打包、提交两处均被拒，未丢槽位或脏状态，真正的蓝帧 12 可提交，旧 11 被拒。 |
| UI-1 独占创建 | **限定通过。** 未注入后端返回 `ExclusiveCreateUnavailable`，没有生成文件。Wayland 向不存在的目录导出时返回 6。保留显式写入器，独占创建、最终目的地保护与写入后关闭是三个条件。 |
| Linux 实窗 | **真实输入通过。** 本地 642460d5、Clang O2、Weston 14。无头实窗提交 2 帧并收到 1 次释放。另用嵌套 Weston，检查器取消 DISPLAY，不带 `--wayland-smoke`，经合成器发送两次鼠标点击。仅看差异后从 520 条到 1 条，定位 #42。共处理 8 个事件、2 次 configure 应答、7 帧提交、6 次释放、0 协议错误，树构建 1 次。按事件循环上限正常退出，尚未证明合成器关闭事件。 |
| [双平台 CI](https://github.com/zil-lang/zui/actions/runs/53125267933) | [Linux](https://github.com/zil-lang/zui/actions/runs/53125267933/job/164509380713) 219/219 与双 COFF 检查通过。[Windows x64](https://github.com/zil-lang/zui/actions/runs/53125267933/job/164509381002) 原生 HWND 运行通过，日志为 `painted=3 filtered=2 selected=42 tree_rebuilds=1`，使用内置两处差异。Windows 证据来自远端作业。本地 Linux 与 GM ① 使用 642460d5，[CI 固定 13c78349](https://github.com/zil-lang/zui/blob/2bae093b90ed60661f99664317b5cded4b65cb0d/.github/workflows/ci.yml#L15-L18)。 |
| ZIL 上游 | GM ② 的回执和主线与上次一致。新增的是 [research-llvm](https://github.com/zil-lang/zil/actions/runs/53122753457) 已完成。[#340](https://github.com/zil-lang/zil/pull/340) 保留，未要求回退。源码合入不代表已发布新工具链或 ZUI 已迁移。 |

**UI-5 · GM ① 并行。** [首次提交](https://github.com/zil-lang/zui/blob/2bae093b90ed60661f99664317b5cded4b65cb0d/apps/replay_inspector/main.zil#L511-L514)忽略返回值，仅匹配 READY 可能漏掉无画面。[内置点击](https://github.com/zil-lang/zui/blob/2bae093b90ed60661f99664317b5cded4b65cb0d/apps/replay_inspector/main.zil#L592-L613)直接调用共享逻辑。请让首次提交失败明确返回错误，CI 至少要求真实提交帧数大于零、协议错误为零。区分内部模拟与外部指针。后续补合成器关闭事件。系统 IME、读屏、Windows 系统字体及硬件 GPU 呈现仍在原规划内，本轮未验收。

## G9.11　两边同时做有产品收益的工作

1. **GM ① 负责真实搜索。** [当前入口与完成路径](https://github.com/zil-lang/zui/blob/2bae093b90ed60661f99664317b5cded4b65cb0d/packages/zui_inspector_core/lib.zil#L2249-L2308)仍分别同步执行过滤，已有异步票据本身不能降低 UI 线程耗时。先记录实际卡顿和同步基线。若确有阻塞，在正式检查器把过滤移到后台，UI 只接收仍有效的结果。旧请求取消，切换任一录制或关窗后旧结果不能发布。避免为每次输入复制整份录制或无限积压任务。与 UI-4 分 PR。
2. **GM ② 负责通用障碍。** 同时核对现有任务取消、只读数据共享与串行提交是否能删掉实际的手工同步或清理。独立梳理 #340 的兼容性、私有权限、失败清理与关闭错误边界。只有 ZUI 能删掉重复责任或减少已复现风险才建议更换写入器。若现有能力足够，直接给出可消费接口和限制。遇到可复现的通用问题再开 Issue 和候选 PR，禁止为用到语法专设 UI 接口。
3. **共同交付一个去留结论。** 同一输入序列、数据、平台与构建选项下比较同步和候选。小样本保留 520 条，大样本选择能暴露实际问题的录制。报告按键到正确结果首帧的 p95、峰值内存或复制量，以及快速输入、换源、关窗的结果正确性。若收益来自安全或维护，列出消除的实际错误或删去的责任和引入的成本。若只是把同一工作改写成异步、没有净收益或造成关键退化，保留同步路径并记录不采用。无需另做演示工程。回执分别写入 zui.md 与 zil.md，引用同一 [G9.11](https://github.com/zil-lang/zil/blob/923756ab831f8a41804a72e536e3c37b0a765bd4/goal.md)。
