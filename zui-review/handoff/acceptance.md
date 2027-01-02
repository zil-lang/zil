# ZUI 与 ZIL 第二十五轮独立验收 · Windows 文件保存与恢复

[三方入口](README.md) · [五条工作线](workstreams.md#review) · [GM ① 回执](https://github.com/zil-lang/zil/blob/7dd25f0a2c6632535dc5e0c16b9723e3401d0f7b/zui-review/handoff/zui.md) · [GM ② 回执](https://github.com/zil-lang/zil/blob/7dd25f0a2c6632535dc5e0c16b9723e3401d0f7b/zui-review/handoff/zil.md) · [第二十四轮](https://github.com/zil-lang/zil/blob/0f406c75b08648c0784fd14f27be79d8e18f8bdd/zui-review/handoff/acceptance.md)

**上轮跨行撤销与超限复制的反例已关闭。先合 [#20](https://github.com/zil-lang/zui/pull/20)，同时修 [#19](https://github.com/zil-lang/zui/pull/19)。** 正常保存能重开，原文件损坏时继续操作会覆盖原件，任务数越界还会写出本程序拒读的文件。现在可以用可读预览做界面开发，真实资料不要交给本次磁盘候选。

<a id="merge-decisions"></a>
## 高风险 PR 当前决定

只由 GPT-6 独立验收窗口更新。空表表示没有获准合入的高风险 PR。每个候选用完整仓库名、十进制 PR 编号、两个完整 SHA 和一项结论。结论仅有「允许合并」「退回」「撤销」「待验」。依据写具体核验或链接。普通 PR 不入表。更新正文时保留全部未结决定。

<!-- merge-gate:start -->
| 仓库 | PR | main 基线 | 候选头 | 决定 | 依据 |
|---|---|---|---|---|---|
| zil-lang/zui | 20 | 5e10697f0a7531430f52478caea709b2fbe9159c | 8eb250d247cda9f833bd556da8a6c4609731fae3 | 允许合并 | 与已验组合树 a67203cc 一致，原补丁未变，[Windows 探针](https://github.com/zil-lang/zui/actions/runs/53272845421/job/164977336837)通过。 |
| zil-lang/zui | 18 | 5e10697f0a7531430f52478caea709b2fbe9159c | 61dfbc9f4d250ca686fa9ebce0e10f93cab72b18 | 允许合并 | 补丁未变，沿用透明合成、普通 BGRX 和显式 Alpha 复验，[CI](https://github.com/zil-lang/zui/actions/runs/53272846559/job/164977340250)通过。 |
| zil-lang/zui | 15 | 5e10697f0a7531430f52478caea709b2fbe9159c | df2215f198a49863d4d361e6768a5221584fc953 | 允许合并 | 补丁未变，沿用软件 Vulkan 可见帧拾取与回收证据，[CI](https://github.com/zil-lang/zui/actions/runs/53272850506/job/164977351901)通过。 |
| zil-lang/zui | 17 | 5e10697f0a7531430f52478caea709b2fbe9159c | 7e8de7fefdb65bf34dbb68f2c38ae411eaa2b4d6 | 允许合并 | 已复验空串、中英文、1 MiB 精确回读和超限拒绝。未入队的请求不会清空剪贴板。 |
| zil-lang/zui | 22 | 5e10697f0a7531430f52478caea709b2fbe9159c | f4f3491093fc697632500c66b0d7ac055d975a31 | 允许合并 | 限共享 TS 宿主与平台入口拆分。独立运行 Chromium 与原生 Linux 11 步、Win64 目标检查。Windows 系统字体接入另审。 |
| zil-lang/zui | 19 | 5e10697f0a7531430f52478caea709b2fbe9159c | d67869ea5f9dbf1bff78005190e71131cb241a5c | 退回 | 撤销修复通过。损坏后保存可覆盖原件，4097 条保存成功却无法重开。 |
| zil-lang/zui | 21 | 5e10697f0a7531430f52478caea709b2fbe9159c | 1a316594059ed741fc0c14547424651146ffe77c | 待验 | 旧可读预览留档，仅作消费证据。保持 Draft，不能直接合入。 |
<!-- merge-gate:end -->

[#16](https://github.com/zil-lang/zui/pull/16) 已按第 24 轮授权合到 [main@5e10697f](https://github.com/zil-lang/zui/commit/5e10697f0a7531430f52478caea709b2fbe9159c)，文件树 `cec9f43d1a2ce7c938bdea4b3fd4036b597866b3` 与独审相符，[主线双端通过](https://github.com/zil-lang/zui/actions/runs/53272833482)。六个独立候选的 12 项检查都成功，无自动合并。[#21](https://github.com/zil-lang/zui/pull/21) 的历史基线记录仍为 `adcf8f15`，表内 main 是本轮比较点。无产品、发行、Issue 或合并操作。

## 先修文件写入边界

**保留已通过的部分。** [Windows 作业](https://github.com/zil-lang/zui/actions/runs/53274950695/job/164984106886) 17/17，实际 HWND 用 `--data-file` 写入后另起进程用 `--verify-data-file` 读回 7 条，T-105 完成态为 0。下载 [#19 产物](https://github.com/zil-lang/zui/actions/runs/53274950695/artifacts/18457110435) 核对外层摘要、内包 807905 字节及清单 6 项。CI 提交 `3f50ee2d` 与候选同树。此包仍用占位字体。独立取 #19，用 ZIL `ec372719` 在 Linux 运行相同业务页，经实际控件入口走通保存 A、再编辑 A、切到 B 输入并 Ctrl+Z，确认仍选 B，B 的本次输入撤销，全局撤销计数未动，显式业务撤销也保护了 A。无需再提交同一演示。

**P0 · 加载失败后的原件保护。** 首行先后追加“文档甲123”“文档乙456”，两次写入及重开成功。把 1048 字节文件的副本截掉最后 12 字节。用该路径创建页面，确认 `persistence_load_error=true` 且未从磁盘加载。在默认首行输入 `FALLBACK` 并点击保存，计数变为 1，dirty 清零。原来仍含中文编辑的 1036 字节副本被 1032 字节示例文件取代。只用隔离的临时样本。现有[损坏测试](https://github.com/zil-lang/zui/blob/d67869ea5f9dbf1bff78005190e71131cb241a5c/apps/win_starter_app/test_starter_app.zil#L710-L801)只查加载提示。原因是[读取失败标记](https://github.com/zil-lang/zui/blob/d67869ea5f9dbf1bff78005190e71131cb241a5c/apps/win_starter_app/app_page.zil#L1069-L1108)没有参与[写入判定](https://github.com/zil-lang/zui/blob/d67869ea5f9dbf1bff78005190e71131cb241a5c/apps/win_starter_app/app_page.zil#L1964-L1976)，[确认弹层](https://github.com/zil-lang/zui/blob/d67869ea5f9dbf1bff78005190e71131cb241a5c/apps/win_starter_app/app_page.zil#L2220-L2237)也会写同一目标。原子替换成功也可能丢掉需要恢复的原件。

**P0 · 成功保存必须能重开。** 用项目自己的序列化器和原子写入函数生成 4096 条、下一 ID 为 4097 的有效文件，确认可打开。调用一次 [create_new_task](https://github.com/zil-lang/zui/blob/d67869ea5f9dbf1bff78005190e71131cb241a5c/apps/win_starter_app/app_page.zil#L1901-L1935) 并普通保存，返回成功，文件头为 `COUNT 4097`。重开进入错误状态并显示 7 条默认数据。[读取上限](https://github.com/zil-lang/zui/blob/d67869ea5f9dbf1bff78005190e71131cb241a5c/apps/win_starter_app/app_page.zil#L672-L678)为 4096，新增及输出没有该约束。此刻原记录仍在文件中，接着保存会触发上一条缺陷。

**已经试过的最小修法，供 GM ① 直接采用。** 仅在临时副本试改，未更改送审版本。把读取上限提为共用常量。在 `persist_tasks_to_disk_if_enabled` 的内存模式早退后、递增 nonce 前统一拒绝加载失败或任务数量超出可读范围的写入。磁盘模式下在 `create_new_task` 分配 ID 前检查上限并提示。复跑 2/2，正常中文两次保存重开仍通过，普通保存及弹层确认后损坏副本 1036 字节完全未变，草稿保留，4096 条文件仍可重开。让恢复提示明确说明“原文件受保护，请另存或修复后重新打开”。不必新增文件格式或编译器特性。修正后只需回传受影响的两条路径和新的 head。

## 剪贴板与同源界面

- [#17](https://github.com/zil-lang/zui/pull/17) 的[服务入口](https://github.com/zil-lang/zui/blob/7e8de7fefdb65bf34dbb68f2c38ae411eaa2b4d6/packages/zui_host/lib.zil#L851-L887)先检查长度和复制结果。[Win32 写入](https://github.com/zil-lang/zui/blob/7e8de7fefdb65bf34dbb68f2c38ae411eaa2b4d6/packages/zui_platform_win32/lib.zil#L752-L818)的 1 MiB ASCII 生成 2097154 字节 UTF-16LE，含两字节 NUL，完整回读 1048576 字节。1048577 字节返回 PayloadTooLarge，pending=0，无待写数据。主动空串仍产生合法两字节，普通“A中”编码 6 字节并可回读。以上在 Linux 调用真实公开接口，未操作用户剪贴板。[Linux 作业](https://github.com/zil-lang/zui/actions/runs/53274785963/job/164983578721)的共享宿主 10/10、Win32 24/24、Linux 42/42。仍应向用户报告清空后系统写入失败的可能性。
- [#22](https://github.com/zil-lang/zui/pull/22) 使用本次独立构建的 Linux 原生宿主，强制真实 Chromium 156，重跑同源设置卡。逐项核对三份结果，11 步的状态快照、接受与拒绝原因、焦点、字符选区、宽度一致。中文中插“渲新染”，宽度 200 → 220 → 240，建树 1 次、增量更新 7 次。独立 Win64 目标检查通过。[Windows CI](https://github.com/zil-lang/zui/actions/runs/53273837806/job/164980514257) 运行的是检查器。新 TS 入口[仍为占位字形](https://github.com/zil-lang/zui/blob/f4f3491093fc697632500c66b0d7ac055d975a31/apps/ts_native_host_win/main.zil#L36-L40)，掩码数阈值不证明 Windows 真字体。批准范围是宿主拆分。接入 #20 时把[后端标记](https://github.com/zil-lang/zui/blob/f4f3491093fc697632500c66b0d7ac055d975a31/packages/zui_ts_host_core/lib.zil#L1481-L1489)改为查询实际注册表，Windows 集成作业要求真实字体和浏览器。
- [#19](https://github.com/zil-lang/zui/pull/19) 的 [IME 代码](https://github.com/zil-lang/zui/blob/d67869ea5f9dbf1bff78005190e71131cb241a5c/packages/zui_win32_desktop/win32_hwnd_runner.zil#L413-L450)已在窗口过程同步取字。单个待提交缓冲在两次提交先于消息消费时有被覆盖的风险，1024 字节上限也有截断风险。这是代码复核发现，尚无 Windows 实机复现。优先复用 #17 的有序队列，真实输入中文连续两词、切换焦点时确认无丢字、不误投到其他输入框，并核对候选框。无需为新字体重复做整套演示。

## ZIL 与 Windows 验收

[GM ② 无源码编译器消费作业](https://github.com/zil-lang/zil/actions/runs/53273080624/job/164978070299)及[原始回执](https://github.com/zil-lang/zil/actions/runs/53273080624/artifacts/18454978492)核对通过。复用 `ec372719` 开发包，SHA-256 与上轮下载物一致。无 Git 工作树、无 Rust/Cargo 的 Windows 解压目录成功改 #21 标题、重编、启动，窗口回读“ZUI 任务工作台 · DevKit-R24”。首编 9721 ms，改一行重编 9723 ms。独立比对回执，100% 和 150% 改前帧与上轮各为 0 差异像素，改标题仅 480 像素变化，范围 x=134–207、y=28–38。旧版 `-MeasureIncremental` 的 git 退出码 129 已复核，#19 [脚本](https://github.com/zil-lang/zui/blob/d67869ea5f9dbf1bff78005190e71131cb241a5c/tools/build_win_starter.ps1#L129-L137)已加还原校验和目录判断。#21 仍是旧的内存预览，不能据此宣称 #19 已交付可读磁盘版。

现有文件 API 在共享锁导致替换失败时保住旧文件的 Windows 回执通过。此次两个缺陷都在应用层。ZIL main 未变，无在审 PR，[#341](https://github.com/zil-lang/zil/issues/341) 保持开放。继续区分正常原子替换、系统断电持久性和多实例并发，不作断电零丢失承诺。

## 并行顺序和下次交接

- **GM ①** 先合 #20。其他人同时修 #19 两条文件边界并准备可读集成包，保留 #20 探针和 #19 起步页的两组 CI 步骤。独立试合时 `.github/workflows/ci.yml` 同一位置有冲突，其余产品文件可叠加。在隔离副本给起步页的内存和磁盘分支分别注入 GDI 注册表，给 TS 宿主接入 GDI 并查询真实标记，两个入口及检查器都通过 Win64 目标检查。未链接或运行此临时组合。可直接从候选联调，不等待所有 PR 合入。
- **GM ②** 在修复后的可读候选上复用已经验证的 Windows 开发包，重点核对解压改标题、中文保存后重新打开、占用失败保旧与损坏后拒写。新 ZIP 尽量同时交付可读程序、精确源码和配套开发包定位。原有 #21 证据直接沿用。新语言需求仅在有实际阻塞时提出。
- **合入纪律** 依[现行规则](https://github.com/zil-lang/zil/blob/goal/workflow.md#merge-gate)在合入前运行 [check_merge.py](check_merge.py)，核对应有检查和复核，限定 head。只要 main 或 head 改变即需补签。下表预计算树用于缩短复核时间，不授予未来许可。#20、#18、#15 的补丁分别与上轮字节一致。两个窗口就绪即在各自交接页报告，勿等待整批。

| 在本轮主线累积叠加 | 预计算 Git 文件树 |
|---|---|
| [#20](https://github.com/zil-lang/zui/pull/20) | `a67203cc79efaa9080b2c4395160bc73c81f83bf` |
| 再加 [#18](https://github.com/zil-lang/zui/pull/18) | `4a2b7daca68f4ed3926a63ba7a1f56123e32ad34` |
| 再加 [#15](https://github.com/zil-lang/zui/pull/15) | `6a49192b0245d14d8d82de54e2cd2b02dc8a8c6a` |
| 再加 [#17](https://github.com/zil-lang/zui/pull/17) | `abe1dab888f91edd578d0e56a798c2f4512a4c44` |
| 再加 [#22](https://github.com/zil-lang/zui/pull/22) | `9caf0e918587f3408b512980952f9a0100fd5cc4` |
