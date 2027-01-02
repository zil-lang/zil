# ZIL 标准库参考（Standard Library Reference）

> **文档性质**：本页由 [`tools/gen_stdlib_reference.py`](../../tools/gen_stdlib_reference.py) 直接从仓库 [`lib/std/`](../../lib/std) 真实源码确定性抽取生成，**不手写不存在的 API**。修改标准库公开声明后，请运行 `python3 tools/gen_stdlib_reference.py` 更新本页，并用 `python3 tools/gen_stdlib_reference.py --check` 校验零漂移。
>
> 语言教程见 [`docs/guide/language-tour.md`](language-tour.md)；当前开发预览边界见 [`docs/guide/supported-language.md`](supported-language.md)；规范权威见 [`_zil_design.md`](../../_zil_design.md)。

## 概览统计

- 跨平台 / Linux POSIX 标准库模块：**32** 个（`lib/std/*.zil`）
- Windows 平台适配模块：**7** 个（`lib/std/windows/*.zil`）
- 公开类型（`struct` / `package` / `resource` / `enum`）：**122** 个
- 公开 Trait：**10** 个
- 公开函数与方法：**650** 个

## 模块索引

### 核心标准库（`lib/std/*.zil`）

| 分类 | 模块 | 类型 | Trait | 函数/方法 | 职责说明 |
| --- | --- | ---: | ---: | ---: | --- |
| 基础协议、文本与数值 | [`std.cmp`](#std-cmp) | 1 | 3 | 3 | 标准名义协议 `Eq`、`Ord`、`Ordering` 与 `Hash` 及基础类型实现 |
| 基础协议、文本与数值 | [`std.utf8`](#std-utf8) | 2 | 0 | 5 | UTF-8 验证、标量定位与编码工具 |
| 基础协议、文本与数值 | [`std.string`](#std-string) | 6 | 0 | 59 | UTF-8 拥有字符串（`String`）、查找、分割与替换 |
| 基础协议、文本与数值 | [`std.int`](#std-int) | 2 | 0 | 20 | 十种整数的十进制解析与格式化 |
| 基础协议、文本与数值 | [`std.float`](#std-float) | 2 | 0 | 4 | IEEE 754 `f32`/`f64` 文本解析与格式化 |
| 基础协议、文本与数值 | [`std.text_edit`](#std-text_edit) | 2 | 0 | 3 | 纯文本缓冲与编辑操作原语 |
| 集合、存储与图 | [`std.collections`](#std-collections) | 5 | 0 | 12 | 通用集合与排序辅助函数 |
| 集合、存储与图 | [`std.pod_hash_map`](#std-pod_hash_map) | 3 | 0 | 15 | 可增长 POD 键值哈希表 |
| 集合、存储与图 | [`std.pod_hash_set`](#std-pod_hash_set) | 1 | 0 | 15 | 可增长 POD 哈希集合 |
| 集合、存储与图 | [`std.i64_hash_map`](#std-i64_hash_map) | 3 | 0 | 6 | `i64` 键专用哈希表 |
| 集合、存储与图 | [`std.i64_hash_set`](#std-i64_hash_set) | 1 | 0 | 6 | `i64` 键专用哈希集合 |
| 集合、存储与图 | [`std.string_map`](#std-string_map) | 4 | 0 | 9 | 字符串键哈希映射 |
| 集合、存储与图 | [`std.owning_entries`](#std-owning_entries) | 2 | 0 | 6 | 拥有型容器的条目抽象与转移载体 |
| 集合、存储与图 | [`std.owning_map`](#std-owning_map) | 1 | 1 | 9 | 拥有型有序/基础映射 |
| 集合、存储与图 | [`std.owning_hash_map`](#std-owning_hash_map) | 2 | 1 | 11 | 拥有型键值哈希表（支持 OOM 返还所有权） |
| 集合、存储与图 | [`std.owning_hash_set`](#std-owning_hash_set) | 1 | 0 | 10 | 拥有型哈希集合 |
| 集合、存储与图 | [`std.graph`](#std-graph) | 7 | 0 | 19 | 运行时尺寸拥有资源图（逻辑删除、回收与 ticket 复用） |
| 迭代与算法 | [`std.iter`](#std-iter) | 6 | 3 | 21 | Copy 迭代、`LendingIterator` 与拥有型 `Iterator`/`Map`/`Filter`/`Drain` |
| I/O、文件系统、网络与环境 | [`std.io`](#std-io) | 3 | 0 | 23 | 基础文件句柄、标准 I/O 错误类型、大块切片读（`read_into`/`read_to_end`）、64 位定位读（`read_at`/`read_at_full`）与打开句柄大小查询（`file_size`） |
| I/O、文件系统、网络与环境 | [`std.buffered_io`](#std-buffered_io) | 4 | 1 | 17 | 固定容量缓冲读写器（`BufReader` / `BufWriter`） |
| I/O、文件系统、网络与环境 | [`std.fs`](#std-fs) | 3 | 0 | 19 | 文件读写、目录遍历、元数据与重命名（`write_bytes*` 显式检查关闭；`StagedFile` / `create_staged_new` / `write_bytes_new*` 以 `O_PATH` 固定父目录以兼容 `0300` 目录，严格采用 Linux `O_TMPFILE`+`linkat(/proc/self/fd/N)` 匿名暂存并原子发布，写失败或未提交 Drop/`discard()` 由内核回收匿名 inode，零残片、零路径盲删、零 TOCTOU；不支持 `O_TMPFILE` 或 `/proc/self/fd` 时在创建目标前返回 `io.Error.Unsupported`，兼容路径请显式使用 `std.io.create_new` 或私有暂存目录；`linkat` 已发布后 `close(2)` 报错返回 `io.Error.CloseAfterPublish` 以区分发布前失败） |
| I/O、文件系统、网络与环境 | [`std.path`](#std-path) | 0 | 0 | 5 | 路径拼接、分割与扩展名操作 |
| I/O、文件系统、网络与环境 | [`std.env`](#std-env) | 0 | 0 | 6 | 命令行参数与进程环境访问 |
| I/O、文件系统、网络与环境 | [`std.time`](#std-time) | 0 | 0 | 2 | 单调时钟与墙上时间查询 |
| I/O、文件系统、网络与环境 | [`std.net`](#std-net) | 6 | 0 | 23 | IPv4 TCP 监听与连接（`TcpListener` / `TcpStream`） |
| 界面与图形基础 | [`std.ui_font`](#std-ui_font) | 0 | 0 | 10 | 5x7 可打印 ASCII 点阵字形图集、UTF-8 标量边界步进与零分配文本度量 |
| 界面与图形基础 | [`std.ui_input`](#std-ui_input) | 7 | 0 | 26 | UI 输入事件、命中测试与焦点管理 |
| 界面与图形基础 | [`std.ui_layout`](#std-ui_layout) | 8 | 0 | 30 | UI 布局几何、弹性布局与滚动视口计算 |
| 界面与图形基础 | [`std.ui_raster`](#std-ui_raster) | 5 | 0 | 30 | UI 软件光栅化、字形绘制、裁剪栈、脏矩形增量光栅化与绘制命令缓冲 |
| 界面与图形基础 | [`std.ui_scene`](#std-ui_scene) | 5 | 0 | 40 | 保留式 ZUI 架构原语：`DirtyTracker`、`ZOrderCache`、`Theme` 与 `Utf8TextBuffer` |
| 界面与图形基础 | [`std.ui_widget`](#std-ui_widget) | 9 | 1 | 67 | 作用域分配 UI 控件协议、标准控件与 `WidgetHost<@w>` 生命周期管理 |
| 其他 | [`std.task`](#std-task) | 7 | 0 | 37 | — |

### Windows 平台模块（`lib/std/windows/*.zil`）

| 模块 | 类型 | Trait | 函数/方法 | 职责说明 |
| --- | ---: | ---: | ---: | --- |
| [`std.windows.env`](#std-windows-env) | 0 | 0 | 6 | Windows 平台命令行与环境适配 |
| [`std.windows.float`](#std-windows-float) | 2 | 0 | 4 | Windows 平台浮点文本解析与格式化适配 |
| [`std.windows.fs`](#std-windows-fs) | 3 | 0 | 19 | Windows Win32 Unicode (`*W`) 文件系统适配（`write_bytes*` 显式检查关闭；`StagedFile` / `create_staged_new` / `write_bytes_new*` 采用 `CreateFileW(CREATE_NEW, GENERIC_WRITE|DELETE, dwShareMode=0)` 独占句柄，未提交 Drop/`discard()` 仅通过 `SetFileInformationByHandle` 按打开句柄标记删除、绝不调用 `DeleteFileW`；若 `FileDispositionInfoEx` 与 `FileDispositionInfo` 两次按句柄处置均失败则无法承诺零残片，需感知清理错误时显式调用 `discard()`；`CloseHandle` 失败返回 `io.Error.CloseAfterPublish`） |
| [`std.windows.io`](#std-windows-io) | 3 | 0 | 23 | Windows 平台基础 I/O、大块切片读（`read_into`/`read_to_end`）、64 位定位读（`ReadFile(OVERLAPPED)` `read_at`/`read_at_full`）与打开句柄大小查询（`GetFileSizeEx` `file_size`）适配 |
| [`std.windows.net`](#std-windows-net) | 6 | 0 | 23 | Windows Winsock2 TCP 网络适配 |
| [`std.windows.path`](#std-windows-path) | 0 | 0 | 5 | Windows 路径分隔符与前缀处理 |
| [`std.windows.time`](#std-windows-time) | 0 | 0 | 2 | Windows 高精度时钟适配 |

## 基础协议、文本与数值（Core Protocols, Text & Numerics）

<a id="std-cmp"></a>
### `std.cmp`

标准名义协议 `Eq`、`Ord`、`Ordering` 与 `Hash` 及基础类型实现。源码：[`lib/std/cmp.zil`](../../lib/std/cmp.zil)。

**公开类型（Types / Resources / Packages / Enums）**

- [`L2`](../../lib/std/cmp.zil#L2) `pub enum Ordering { Less, Equal, Greater, }`

**公开 Trait**

- [`L25`](../../lib/std/cmp.zil#L25) `pub trait Eq`
  - `fn eq(self: Self^, other: Self^) -> bool`
- [`L29`](../../lib/std/cmp.zil#L29) `pub trait Ord: Eq`
  - `fn cmp(self: Self^, other: Self^) -> Ordering`
- [`L33`](../../lib/std/cmp.zil#L33) `pub trait Hash`
  - `fn hash(self: Self^) -> i64`

**公开函数**

- [`L4`](../../lib/std/cmp.zil#L4) `pub fn is_less(order: Ordering) -> bool`
- [`L11`](../../lib/std/cmp.zil#L11) `pub fn is_equal(order: Ordering) -> bool`
- [`L18`](../../lib/std/cmp.zil#L18) `pub fn is_greater(order: Ordering) -> bool`

**Trait 实现**

- [`L44`](../../lib/std/cmp.zil#L44) `impl Eq for bool`
- [`L47`](../../lib/std/cmp.zil#L47) `impl Ord for bool`
- [`L54`](../../lib/std/cmp.zil#L54) `impl Hash for bool`
- [`L61`](../../lib/std/cmp.zil#L61) `impl Eq for i8`
- [`L64`](../../lib/std/cmp.zil#L64) `impl Ord for i8`
- [`L71`](../../lib/std/cmp.zil#L71) `impl Hash for i8`
- [`L75`](../../lib/std/cmp.zil#L75) `impl Eq for i16`
- [`L78`](../../lib/std/cmp.zil#L78) `impl Ord for i16`
- [`L85`](../../lib/std/cmp.zil#L85) `impl Hash for i16`
- [`L89`](../../lib/std/cmp.zil#L89) `impl Eq for i32`
- [`L92`](../../lib/std/cmp.zil#L92) `impl Ord for i32`
- [`L99`](../../lib/std/cmp.zil#L99) `impl Hash for i32`
- [`L103`](../../lib/std/cmp.zil#L103) `impl Eq for i64`
- [`L106`](../../lib/std/cmp.zil#L106) `impl Ord for i64`
- [`L113`](../../lib/std/cmp.zil#L113) `impl Hash for i64`
- [`L117`](../../lib/std/cmp.zil#L117) `impl Eq for isize`
- [`L120`](../../lib/std/cmp.zil#L120) `impl Ord for isize`
- [`L127`](../../lib/std/cmp.zil#L127) `impl Hash for isize`
- [`L131`](../../lib/std/cmp.zil#L131) `impl Eq for u8`
- [`L134`](../../lib/std/cmp.zil#L134) `impl Ord for u8`
- [`L141`](../../lib/std/cmp.zil#L141) `impl Hash for u8`
- [`L145`](../../lib/std/cmp.zil#L145) `impl Eq for u16`
- [`L148`](../../lib/std/cmp.zil#L148) `impl Ord for u16`
- [`L155`](../../lib/std/cmp.zil#L155) `impl Hash for u16`
- [`L159`](../../lib/std/cmp.zil#L159) `impl Eq for u32`
- [`L162`](../../lib/std/cmp.zil#L162) `impl Ord for u32`
- [`L169`](../../lib/std/cmp.zil#L169) `impl Hash for u32`
- [`L173`](../../lib/std/cmp.zil#L173) `impl Eq for u64`
- [`L176`](../../lib/std/cmp.zil#L176) `impl Ord for u64`
- [`L183`](../../lib/std/cmp.zil#L183) `impl Hash for u64`
- [`L187`](../../lib/std/cmp.zil#L187) `impl Eq for usize`
- [`L190`](../../lib/std/cmp.zil#L190) `impl Ord for usize`
- [`L197`](../../lib/std/cmp.zil#L197) `impl Hash for usize`

<a id="std-utf8"></a>
### `std.utf8`

UTF-8 验证、标量定位与编码工具。源码：[`lib/std/utf8.zil`](../../lib/std/utf8.zil)。

**公开类型（Types / Resources / Packages / Enums）**

- [`L2`](../../lib/std/utf8.zil#L2) `pub struct Bounds { pub first:i64, pub last:i64, pub count:i64, pub error:i64, }`
- [`L47`](../../lib/std/utf8.zil#L47) `pub struct Scalar { pub status:i32, pub value:i32, pub next:i64, }`

**公开函数**

- [`L28`](../../lib/std/utf8.zil#L28) `pub fn locate(bytes:[u8]^, begin:i64, end:i64)->Bounds`
- [`L48`](../../lib/std/utf8.zil#L48) `pub fn decode(bytes:[u8]^, at:i64)->Scalar`
- [`L64`](../../lib/std/utf8.zil#L64) `pub fn encoded_len(value:i32)->i64`
- [`L74`](../../lib/std/utf8.zil#L74) `pub fn encode(value:i32, output:[u8]~)->i64`
- [`L96`](../../lib/std/utf8.zil#L96) `pub fn is_valid(bytes:[u8]^)->bool`

<a id="std-string"></a>
### `std.string`

UTF-8 拥有字符串（`String`）、查找、分割与替换。源码：[`lib/std/string.zil`](../../lib/std/string.zil)。

**公开类型（Types / Resources / Packages / Enums）**

- [`L4`](../../lib/std/string.zil#L4) `pub enum Error { InvalidUtf8, Range, Capacity, Allocation, Internal, InvalidScalar, }`
- [`L6`](../../lib/std/string.zil#L6) `pub struct String { data: Vec<u8>, }`
- [`L10`](../../lib/std/string.zil#L10) `pub struct Str<@a> { bytes: [u8]^a, }`
- [`L426`](../../lib/std/string.zil#L426) `pub struct Lines<@a> { bytes: [u8]^a, pos: i64, }`
- [`L459`](../../lib/std/string.zil#L459) `pub struct Split<@a, @p> { bytes: [u8]^a, sep: [u8]^p, pos: i64, done: bool, empty_stage: i32, }`
- [`L514`](../../lib/std/string.zil#L514) `pub struct Scalars<@a> { bytes: [u8]^a, pos: i64, }`

**公开函数**

- [`L12`](../../lib/std/string.zil#L12) `pub fn empty() -> String`
- [`L87`](../../lib/std/string.zil#L87) `pub fn from_utf8(source: [u8]^, byte_limit: i64) -> String!Error`
- [`L92`](../../lib/std/string.zil#L92) `pub fn byte_len(value: String^) -> i64`
- [`L93`](../../lib/std/string.zil#L93) `pub fn scalar_len(value: String^) -> i64`
- [`L94`](../../lib/std/string.zil#L94) `pub fn capacity(value: String^) -> i64`
- [`L95`](../../lib/std/string.zil#L95) `pub fn as_bytes(value: String^) -> [u8]^`
- [`L96`](../../lib/std/string.zil#L96) `pub fn as_str<@a>(value: String^a) -> Str<@a>`
- [`L97`](../../lib/std/string.zil#L97) `pub fn into_bytes(value: String) -> Vec<u8>`
- [`L98`](../../lib/std/string.zil#L98) `pub fn clone(value: String^, byte_limit: i64) -> String!Error`
- [`L101`](../../lib/std/string.zil#L101) `pub fn str_from_utf8<@a>(source: [u8]^a) -> Str<@a>!Error`
- [`L106`](../../lib/std/string.zil#L106) `pub fn str_as_bytes<@a>(view: Str<@a>) -> [u8]^a`
- [`L107`](../../lib/std/string.zil#L107) `pub fn str_byte_len<@a>(view: Str<@a>) -> i64`
- [`L108`](../../lib/std/string.zil#L108) `pub fn str_is_empty<@a>(view: Str<@a>) -> bool`
- [`L109`](../../lib/std/string.zil#L109) `pub fn str_scalar_len<@a>(view: Str<@a>) -> i64`
- [`L110`](../../lib/std/string.zil#L110) `pub fn str_to_string<@a>(view: Str<@a>, byte_limit: i64) -> String!Error`
- [`L115`](../../lib/std/string.zil#L115) `pub fn replace(value: String~, begin: i64, end: i64, insertion: [u8]^, byte_limit: i64) -> ()!Error`
- [`L144`](../../lib/std/string.zil#L144) `pub fn append(value: String~, insertion: [u8]^, byte_limit: i64) -> ()!Error`
- [`L150`](../../lib/std/string.zil#L150) `pub fn clear(value: String~)`
- [`L151`](../../lib/std/string.zil#L151) `pub fn scalar_at(value: String^, byte_offset: i64) -> utf8.Scalar`
- [`L154`](../../lib/std/string.zil#L154) `pub fn scalar_at_index(value: String^, index: i64) -> i32!Error`
- [`L164`](../../lib/std/string.zil#L164) `pub fn is_empty(value: String^) -> bool`
- [`L180`](../../lib/std/string.zil#L180) `pub fn compare(left: String^, right: String^) -> i32`
- [`L184`](../../lib/std/string.zil#L184) `pub fn str_compare<@a, @b>(left: Str<@a>, right: Str<@b>) -> i32`
- [`L188`](../../lib/std/string.zil#L188) `pub fn str_eq<@a, @b>(left: Str<@a>, right: Str<@b>) -> bool`
- [`L233`](../../lib/std/string.zil#L233) `pub fn find_from(value: String^, needle: [u8]^, start: i64) -> i64!Error`
- [`L244`](../../lib/std/string.zil#L244) `pub fn find(value: String^, needle: [u8]^) -> i64!Error`
- [`L248`](../../lib/std/string.zil#L248) `pub fn reserve(value: String~, capacity: i64, byte_limit: i64) -> ()!Error`
- [`L254`](../../lib/std/string.zil#L254) `pub fn push_scalar(value: String~, scalar: i32, byte_limit: i64) -> ()!Error`
- [`L263`](../../lib/std/string.zil#L263) `pub fn truncate(value: String~, scalar_count: i64) -> ()!Error`
- [`L270`](../../lib/std/string.zil#L270) `pub fn substring(value: String^, begin: i64, end: i64, byte_limit: i64) -> String!Error`
- [`L320`](../../lib/std/string.zil#L320) `pub fn starts_with(value: String^, prefix: [u8]^) -> bool!Error`
- [`L326`](../../lib/std/string.zil#L326) `pub fn ends_with(value: String^, suffix: [u8]^) -> bool!Error`
- [`L333`](../../lib/std/string.zil#L333) `pub fn contains(value: String^, needle: [u8]^) -> bool!Error`
- [`L339`](../../lib/std/string.zil#L339) `pub fn str_starts_with<@a, @b>(view: Str<@a>, prefix: Str<@b>) -> bool`
- [`L343`](../../lib/std/string.zil#L343) `pub fn str_ends_with<@a, @b>(view: Str<@a>, suffix: Str<@b>) -> bool`
- [`L348`](../../lib/std/string.zil#L348) `pub fn str_find_byte<@a, @b>(view: Str<@a>, needle: Str<@b>) -> i64`
- [`L352`](../../lib/std/string.zil#L352) `pub fn str_contains<@a, @b>(view: Str<@a>, needle: Str<@b>) -> bool`
- [`L356`](../../lib/std/string.zil#L356) `pub fn str_find<@a, @b>(view: Str<@a>, needle: Str<@b>) -> i64`
- [`L363`](../../lib/std/string.zil#L363) `pub fn str_trim_start<@a>(view: Str<@a>) -> Str<@a>`
- [`L369`](../../lib/std/string.zil#L369) `pub fn str_trim_end<@a>(view: Str<@a>) -> Str<@a>`
- [`L375`](../../lib/std/string.zil#L375) `pub fn str_trim<@a>(view: Str<@a>) -> Str<@a>`
- [`L383`](../../lib/std/string.zil#L383) `pub fn str_strip_prefix<@a, @b>(view: Str<@a>, prefix: Str<@b>) -> Option<Str<@a>>`
- [`L390`](../../lib/std/string.zil#L390) `pub fn str_strip_suffix<@a, @b>(view: Str<@a>, suffix: Str<@b>) -> Option<Str<@a>>`
- [`L401`](../../lib/std/string.zil#L401) `pub fn str_split_once<@a, @b>(view: Str<@a>, sep: Str<@b>) -> Option<(Str<@a>, Str<@a>)>`
- [`L411`](../../lib/std/string.zil#L411) `pub fn str_slice_bytes<@a>(view: Str<@a>, begin: i64, end: i64) -> Str<@a>!Error`
- [`L419`](../../lib/std/string.zil#L419) `pub fn str_substring<@a>(view: Str<@a>, begin: i64, end: i64) -> Str<@a>!Error`
- [`L428`](../../lib/std/string.zil#L428) `pub fn str_lines<@a>(view: Str<@a>) -> Lines<@a>`
- [`L432`](../../lib/std/string.zil#L432) `pub fn lines_iter<@a>(value: String^a) -> Lines<@a>`
- [`L467`](../../lib/std/string.zil#L467) `pub fn str_split<@a, @p>(view: Str<@a>, sep: Str<@p>) -> Split<@a, @p>`
- [`L471`](../../lib/std/string.zil#L471) `pub fn str_split_bytes<@a, @p>(view: Str<@a>, sep: [u8]^p) -> Split<@a, @p>!Error`
- [`L476`](../../lib/std/string.zil#L476) `pub fn split_iter<@a, @p>(value: String^a, sep: Str<@p>) -> Split<@a, @p>`
- [`L516`](../../lib/std/string.zil#L516) `pub fn str_scalars<@a>(view: Str<@a>) -> Scalars<@a>`
- [`L520`](../../lib/std/string.zil#L520) `pub fn scalars<@a>(value: String^a) -> Scalars<@a>`
- [`L541`](../../lib/std/string.zil#L541) `pub fn trim_start(value: String^, byte_limit: i64) -> String!Error`
- [`L546`](../../lib/std/string.zil#L546) `pub fn trim_end(value: String^, byte_limit: i64) -> String!Error`
- [`L551`](../../lib/std/string.zil#L551) `pub fn trim(value: String^, byte_limit: i64) -> String!Error`
- [`L559`](../../lib/std/string.zil#L559) `pub fn split(value: String^, sep: [u8]^, byte_limit: i64) -> Vec<String>!Error`
- [`L597`](../../lib/std/string.zil#L597) `pub fn lines(value: String^, byte_limit: i64) -> Vec<String>!Error`
- [`L611`](../../lib/std/string.zil#L611) `pub fn replace_all(value: String^, from: [u8]^, to: [u8]^, byte_limit: i64) -> String!Error`

**Trait 实现**

- [`L436`](../../lib/std/string.zil#L436) `impl<@a> iter.Iterator for Lines<@a>`
- [`L480`](../../lib/std/string.zil#L480) `impl<@a, @p> iter.Iterator for Split<@a, @p>`
- [`L524`](../../lib/std/string.zil#L524) `impl<@a> iter.Iterator for Scalars<@a>`

<a id="std-int"></a>
### `std.int`

十种整数的十进制解析与格式化。源码：[`lib/std/int.zil`](../../lib/std/int.zil)。

**公开类型（Types / Resources / Packages / Enums）**

- [`L2`](../../lib/std/int.zil#L2) `pub enum ParseError { Empty, InvalidDigit, Overflow, }`
- [`L3`](../../lib/std/int.zil#L3) `pub struct Decimal { pub bytes:[u8;20], pub len:i64, }`

**公开函数**

- [`L5`](../../lib/std/int.zil#L5) `pub fn parse_i64(source:[u8]^)->i64!ParseError`
- [`L29`](../../lib/std/int.zil#L29) `pub fn format_i64(value:i64)->Decimal`
- [`L58`](../../lib/std/int.zil#L58) `pub fn parse_u64(source:[u8]^)->u64!ParseError`
- [`L75`](../../lib/std/int.zil#L75) `pub fn format_u64(value:u64)->Decimal`
- [`L92`](../../lib/std/int.zil#L92) `pub fn parse_u8(source:[u8]^)->u8!ParseError`
- [`L97`](../../lib/std/int.zil#L97) `pub fn parse_u16(source:[u8]^)->u16!ParseError`
- [`L102`](../../lib/std/int.zil#L102) `pub fn parse_usize(source:[u8]^)->usize!ParseError`
- [`L107`](../../lib/std/int.zil#L107) `pub fn format_u8(value:u8)->Decimal`
- [`L108`](../../lib/std/int.zil#L108) `pub fn format_u16(value:u16)->Decimal`
- [`L109`](../../lib/std/int.zil#L109) `pub fn format_usize(value:usize)->Decimal`
- [`L110`](../../lib/std/int.zil#L110) `pub fn parse_i32(source:[u8]^)->i32!ParseError`
- [`L115`](../../lib/std/int.zil#L115) `pub fn format_i32(value:i32)->Decimal`
- [`L117`](../../lib/std/int.zil#L117) `pub fn parse_u32(source:[u8]^)->u32!ParseError`
- [`L122`](../../lib/std/int.zil#L122) `pub fn parse_i8(source:[u8]^)->i8!ParseError`
- [`L127`](../../lib/std/int.zil#L127) `pub fn parse_i16(source:[u8]^)->i16!ParseError`
- [`L132`](../../lib/std/int.zil#L132) `pub fn parse_isize(source:[u8]^)->isize!ParseError`
- [`L138`](../../lib/std/int.zil#L138) `pub fn format_u32(value:u32)->Decimal`
- [`L139`](../../lib/std/int.zil#L139) `pub fn format_i8(value:i8)->Decimal`
- [`L140`](../../lib/std/int.zil#L140) `pub fn format_i16(value:i16)->Decimal`
- [`L141`](../../lib/std/int.zil#L141) `pub fn format_isize(value:isize)->Decimal`

<a id="std-float"></a>
### `std.float`

IEEE 754 `f32`/`f64` 文本解析与格式化。源码：[`lib/std/float.zil`](../../lib/std/float.zil)。

**公开类型（Types / Resources / Packages / Enums）**

- [`L14`](../../lib/std/float.zil#L14) `pub enum Error { Empty, Invalid, Range, Allocation, Locale, Format, }`
- [`L15`](../../lib/std/float.zil#L15) `pub struct Decimal { pub bytes: [u8; 64], pub len: i64, }`

**公开函数**

- [`L89`](../../lib/std/float.zil#L89) `pub fn parse_f64(source: [u8]^) -> f64!Error`
- [`L106`](../../lib/std/float.zil#L106) `pub fn parse_f32(source: [u8]^) -> f32!Error`
- [`L125`](../../lib/std/float.zil#L125) `pub fn format_f64(value: f64) -> Decimal!Error`
- [`L135`](../../lib/std/float.zil#L135) `pub fn format_f32(value: f32) -> Decimal!Error`

**Trait 实现**

- [`L17`](../../lib/std/float.zil#L17) `impl Drop for Errno`
- [`L24`](../../lib/std/float.zil#L24) `impl Drop for Locale`

<a id="std-text_edit"></a>
### `std.text_edit`

纯文本缓冲与编辑操作原语。源码：[`lib/std/text_edit.zil`](../../lib/std/text_edit.zil)。

**公开类型（Types / Resources / Packages / Enums）**

- [`L6`](../../lib/std/text_edit.zil#L6) `pub struct Edit { value: Vec<u8>, pub code: i32, pub source_error: i64, pub insert_error: i64, }`
- [`L58`](../../lib/std/text_edit.zil#L58) `pub struct Status { pub code: i32, pub source_error: i64, pub insert_error: i64, }`

**公开函数**

- [`L12`](../../lib/std/text_edit.zil#L12) `pub fn replace(source: [u8]^, begin: i64, end: i64, insertion: [u8]^, byte_limit: i64) -> Edit`
- [`L52`](../../lib/std/text_edit.zil#L52) `pub fn take(answer: Edit) -> Vec<u8>`
- [`L79`](../../lib/std/text_edit.zil#L79) `pub fn replace_in_place(value: Vec<u8>~, begin: i64, end: i64, insertion: [u8]^, byte_limit: i64) -> Status`

## 集合、存储与图（Collections, Storage & Graphs）

<a id="std-collections"></a>
### `std.collections`

通用集合与排序辅助函数。源码：[`lib/std/collections.zil`](../../lib/std/collections.zil)。

**公开类型（Types / Resources / Packages / Enums）**

- [`L3`](../../lib/std/collections.zil#L3) `pub enum Error { Capacity, Allocation, Internal, }`
- [`L4`](../../lib/std/collections.zil#L4) `pub struct Put { pub replaced: bool, pub previous: i64, }`
- [`L5`](../../lib/std/collections.zil#L5) `pub struct Removal { pub found: bool, pub value: i64, }`
- [`L7`](../../lib/std/collections.zil#L7) `pub struct I64Map { entries: Vec<Entry>, }`
- [`L8`](../../lib/std/collections.zil#L8) `pub struct I64Set { entries: Vec<i64>, }`

**公开函数**

- [`L49`](../../lib/std/collections.zil#L49) `pub fn map_new() -> I64Map`
- [`L50`](../../lib/std/collections.zil#L50) `pub fn map_len(value: I64Map^) -> i64`
- [`L51`](../../lib/std/collections.zil#L51) `pub fn map_capacity(value: I64Map^) -> i64`
- [`L53`](../../lib/std/collections.zil#L53) `pub fn map_get(value: I64Map^, key: i64) -> Option<i64>`
- [`L59`](../../lib/std/collections.zil#L59) `pub fn map_insert(value: I64Map~, key: i64, item: i64) -> Put!Error`
- [`L80`](../../lib/std/collections.zil#L80) `pub fn map_remove(value: I64Map~, key: i64) -> Removal!Error`
- [`L96`](../../lib/std/collections.zil#L96) `pub fn set_new() -> I64Set`
- [`L97`](../../lib/std/collections.zil#L97) `pub fn set_len(value: I64Set^) -> i64`
- [`L98`](../../lib/std/collections.zil#L98) `pub fn set_capacity(value: I64Set^) -> i64`
- [`L100`](../../lib/std/collections.zil#L100) `pub fn set_contains(value: I64Set^, key: i64) -> bool`
- [`L104`](../../lib/std/collections.zil#L104) `pub fn set_insert(value: I64Set~, key: i64) -> bool!Error`
- [`L120`](../../lib/std/collections.zil#L120) `pub fn set_remove(value: I64Set~, key: i64) -> bool!Error`

<a id="std-pod_hash_map"></a>
### `std.pod_hash_map`

可增长 POD 键值哈希表。源码：[`lib/std/pod_hash_map.zil`](../../lib/std/pod_hash_map.zil)。

**公开类型（Types / Resources / Packages / Enums）**

- [`L8`](../../lib/std/pod_hash_map.zil#L8) `pub struct PodHashMap<K: Copy, V: Copy> { entries: Vec<Entry<K, V>>, buckets: Vec<i64>, limit: i64, }`
- [`L9`](../../lib/std/pod_hash_map.zil#L9) `pub enum Error { Capacity, Allocation, Internal, }`
- [`L10`](../../lib/std/pod_hash_map.zil#L10) `pub struct Pair<K: Copy, V: Copy> { pub key: K, pub value: V, }`

**公开函数**

- [`L44`](../../lib/std/pod_hash_map.zil#L44) `pub fn with_capacity<K, V>(limit: i64) -> PodHashMap<K, V>!Error`
- [`L62`](../../lib/std/pod_hash_map.zil#L62) `pub fn len<K, V>(map: PodHashMap<K, V>^) -> i64`
- [`L63`](../../lib/std/pod_hash_map.zil#L63) `pub fn capacity<K, V>(map: PodHashMap<K, V>^) -> i64`
- [`L66`](../../lib/std/pod_hash_map.zil#L66) `pub fn at<K, V>(map: PodHashMap<K, V>^, index: i64) -> Option<Pair<K, V>>`
- [`L72`](../../lib/std/pod_hash_map.zil#L72) `pub fn get<K, V, E: Fn^(K, K) -> bool, H: Fn^(K) -> i64>(map: PodHashMap<K, V>^, key: K, equals: E^, hash: H^) -> Option<V>`
- [`L79`](../../lib/std/pod_hash_map.zil#L79) `pub fn insert<K, V, E: Fn^(K, K) -> bool, H: Fn^(K) -> i64>(map: PodHashMap<K, V>~, key: K, value: V, equals: E^, hash: H^) -> Option<V>!Error`
- [`L96`](../../lib/std/pod_hash_map.zil#L96) `pub fn remove<K, V, E: Fn^(K, K) -> bool, H: Fn^(K) -> i64>(map: PodHashMap<K, V>~, key: K, equals: E^, hash: H^) -> Option<V>!Error`
- [`L124`](../../lib/std/pod_hash_map.zil#L124) `pub fn reserve<K, V, E: Fn^(K, K) -> bool, H: Fn^(K) -> i64>(map: PodHashMap<K, V>~, capacity: i64, equals: E^, hash: H^) -> ()!Error`
- [`L146`](../../lib/std/pod_hash_map.zil#L146) `pub fn insert_growing<K, V, E: Fn^(K, K) -> bool, H: Fn^(K) -> i64>(map: PodHashMap<K, V>~, key: K, value: V, equals: E^, hash: H^) -> Option<V>!Error`
- [`L163`](../../lib/std/pod_hash_map.zil#L163) `pub fn get_eq<K: cmp.Eq + cmp.Hash, V>(map: PodHashMap<K, V>^, key: K) -> Option<V>`
- [`L169`](../../lib/std/pod_hash_map.zil#L169) `pub fn insert_eq<K: cmp.Eq + cmp.Hash, V>(map: PodHashMap<K, V>~, key: K, value: V) -> Option<V>!Error`
- [`L175`](../../lib/std/pod_hash_map.zil#L175) `pub fn remove_eq<K: cmp.Eq + cmp.Hash, V>(map: PodHashMap<K, V>~, key: K) -> Option<V>!Error`
- [`L181`](../../lib/std/pod_hash_map.zil#L181) `pub fn reserve_eq<K: cmp.Eq + cmp.Hash, V>(map: PodHashMap<K, V>~, capacity: i64) -> ()!Error`
- [`L187`](../../lib/std/pod_hash_map.zil#L187) `pub fn insert_growing_eq<K: cmp.Eq + cmp.Hash, V>(map: PodHashMap<K, V>~, key: K, value: V) -> Option<V>!Error`
- [`L194`](../../lib/std/pod_hash_map.zil#L194) `pub fn clear<K, V>(map: PodHashMap<K, V>~) -> i64`

<a id="std-pod_hash_set"></a>
### `std.pod_hash_set`

可增长 POD 哈希集合。源码：[`lib/std/pod_hash_set.zil`](../../lib/std/pod_hash_set.zil)。

**公开类型（Types / Resources / Packages / Enums）**

- [`L6`](../../lib/std/pod_hash_set.zil#L6) `pub struct PodHashSet<K: Copy> { state: pod_hash_map.PodHashMap<K, bool>, }`

**公开函数**

- [`L8`](../../lib/std/pod_hash_set.zil#L8) `pub fn with_capacity<K>(capacity: i64) -> PodHashSet<K>!pod_hash_map.Error`
- [`L13`](../../lib/std/pod_hash_set.zil#L13) `pub fn len<K>(set: PodHashSet<K>^) -> i64`
- [`L14`](../../lib/std/pod_hash_set.zil#L14) `pub fn capacity<K>(set: PodHashSet<K>^) -> i64`
- [`L16`](../../lib/std/pod_hash_set.zil#L16) `pub fn key_at<K>(set: PodHashSet<K>^, index: i64) -> Option<K>`
- [`L23`](../../lib/std/pod_hash_set.zil#L23) `pub fn contains<K, E: Fn^(K, K) -> bool, H: Fn^(K) -> i64>(set: PodHashSet<K>^, key: K, equals: E^, hash: H^) -> bool`
- [`L30`](../../lib/std/pod_hash_set.zil#L30) `pub fn insert<K, E: Fn^(K, K) -> bool, H: Fn^(K) -> i64>(set: PodHashSet<K>~, key: K, equals: E^, hash: H^) -> bool!pod_hash_map.Error`
- [`L38`](../../lib/std/pod_hash_set.zil#L38) `pub fn insert_growing<K, E: Fn^(K, K) -> bool, H: Fn^(K) -> i64>(set: PodHashSet<K>~, key: K, equals: E^, hash: H^) -> bool!pod_hash_map.Error`
- [`L46`](../../lib/std/pod_hash_set.zil#L46) `pub fn reserve<K, E: Fn^(K, K) -> bool, H: Fn^(K) -> i64>(set: PodHashSet<K>~, capacity: i64, equals: E^, hash: H^) -> ()!pod_hash_map.Error`
- [`L50`](../../lib/std/pod_hash_set.zil#L50) `pub fn remove<K, E: Fn^(K, K) -> bool, H: Fn^(K) -> i64>(set: PodHashSet<K>~, key: K, equals: E^, hash: H^) -> bool!pod_hash_map.Error`
- [`L59`](../../lib/std/pod_hash_set.zil#L59) `pub fn contains_eq<K: cmp.Eq + cmp.Hash>(set: PodHashSet<K>^, key: K) -> bool`
- [`L66`](../../lib/std/pod_hash_set.zil#L66) `pub fn insert_eq<K: cmp.Eq + cmp.Hash>(set: PodHashSet<K>~, key: K) -> bool!pod_hash_map.Error`
- [`L74`](../../lib/std/pod_hash_set.zil#L74) `pub fn insert_growing_eq<K: cmp.Eq + cmp.Hash>(set: PodHashSet<K>~, key: K) -> bool!pod_hash_map.Error`
- [`L82`](../../lib/std/pod_hash_set.zil#L82) `pub fn reserve_eq<K: cmp.Eq + cmp.Hash>(set: PodHashSet<K>~, capacity: i64) -> ()!pod_hash_map.Error`
- [`L86`](../../lib/std/pod_hash_set.zil#L86) `pub fn remove_eq<K: cmp.Eq + cmp.Hash>(set: PodHashSet<K>~, key: K) -> bool!pod_hash_map.Error`
- [`L94`](../../lib/std/pod_hash_set.zil#L94) `pub fn clear<K>(set: PodHashSet<K>~) -> i64`

<a id="std-i64_hash_map"></a>
### `std.i64_hash_map`

`i64` 键专用哈希表。源码：[`lib/std/i64_hash_map.zil`](../../lib/std/i64_hash_map.zil)。

**公开类型（Types / Resources / Packages / Enums）**

- [`L3`](../../lib/std/i64_hash_map.zil#L3) `pub struct I64HashMap { entries: Vec<Entry>, buckets: Vec<i64>, limit: i64, }`
- [`L4`](../../lib/std/i64_hash_map.zil#L4) `pub enum Error { Capacity, Allocation, Internal, }`
- [`L5`](../../lib/std/i64_hash_map.zil#L5) `pub struct Pair { pub key: i64, pub value: i64, }`

**公开函数**

- [`L39`](../../lib/std/i64_hash_map.zil#L39) `pub fn with_capacity(limit: i64) -> I64HashMap!Error`
- [`L57`](../../lib/std/i64_hash_map.zil#L57) `pub fn len(map: I64HashMap^) -> i64`
- [`L60`](../../lib/std/i64_hash_map.zil#L60) `pub fn at(map: I64HashMap^, index: i64) -> Option<Pair>`
- [`L66`](../../lib/std/i64_hash_map.zil#L66) `pub fn get(map: I64HashMap^, key: i64) -> Option<i64>`
- [`L73`](../../lib/std/i64_hash_map.zil#L73) `pub fn insert(map: I64HashMap~, key: i64, value: i64) -> Option<i64>!Error`
- [`L90`](../../lib/std/i64_hash_map.zil#L90) `pub fn remove(map: I64HashMap~, key: i64) -> Option<i64>!Error`

<a id="std-i64_hash_set"></a>
### `std.i64_hash_set`

`i64` 键专用哈希集合。源码：[`lib/std/i64_hash_set.zil`](../../lib/std/i64_hash_set.zil)。

**公开类型（Types / Resources / Packages / Enums）**

- [`L4`](../../lib/std/i64_hash_set.zil#L4) `pub struct I64HashSet { state: i64_hash_map.I64HashMap, }`

**公开函数**

- [`L6`](../../lib/std/i64_hash_set.zil#L6) `pub fn with_capacity(limit: i64) -> I64HashSet!i64_hash_map.Error`
- [`L11`](../../lib/std/i64_hash_set.zil#L11) `pub fn len(set: I64HashSet^) -> i64`
- [`L13`](../../lib/std/i64_hash_set.zil#L13) `pub fn key_at(set: I64HashSet^, index: i64) -> Option<i64>`
- [`L20`](../../lib/std/i64_hash_set.zil#L20) `pub fn contains(set: I64HashSet^, key: i64) -> bool`
- [`L27`](../../lib/std/i64_hash_set.zil#L27) `pub fn insert(set: I64HashSet~, key: i64) -> bool!i64_hash_map.Error`
- [`L40`](../../lib/std/i64_hash_set.zil#L40) `pub fn remove(set: I64HashSet~, key: i64) -> bool!i64_hash_map.Error`

<a id="std-string_map"></a>
### `std.string_map`

字符串键哈希映射。源码：[`lib/std/string_map.zil`](../../lib/std/string_map.zil)。

**公开类型（Types / Resources / Packages / Enums）**

- [`L5`](../../lib/std/string_map.zil#L5) `pub enum Failure { Capacity, Allocation, Internal, }`
- [`L6`](../../lib/std/string_map.zil#L6) `pub struct InsertError { pub key: string.String, pub reason: Failure, }`
- [`L7`](../../lib/std/string_map.zil#L7) `pub struct Put { pub replaced: bool, pub previous: i64, }`
- [`L8`](../../lib/std/string_map.zil#L8) `pub struct StringMap { keys: Vec<string.String>, values: Vec<i64>, }`

**公开函数**

- [`L57`](../../lib/std/string_map.zil#L57) `pub fn new() -> StringMap`
- [`L58`](../../lib/std/string_map.zil#L58) `pub fn len(map: StringMap^) -> i64`
- [`L60`](../../lib/std/string_map.zil#L60) `pub fn get(map: StringMap^, key: string.String^) -> Option<i64>`
- [`L66`](../../lib/std/string_map.zil#L66) `pub fn get_str<@a>(map: StringMap^, key: string.Str<@a>) -> Option<i64>`
- [`L72`](../../lib/std/string_map.zil#L72) `pub fn key_at<@a>(map: StringMap^a, index: i64) -> Option<string.Str<@a>>`
- [`L81`](../../lib/std/string_map.zil#L81) `pub fn key_clone_at(map: StringMap^, index: i64, byte_limit: i64) -> string.String!string.Error`
- [`L87`](../../lib/std/string_map.zil#L87) `pub fn value_at(map: StringMap^, index: i64) -> Option<i64>`
- [`L94`](../../lib/std/string_map.zil#L94) `pub fn insert(map: StringMap~, key: string.String, value: i64) -> Put!InsertError`
- [`L127`](../../lib/std/string_map.zil#L127) `pub fn remove(map: StringMap~, key: string.String^) -> Option<i64>!Failure`

<a id="std-owning_entries"></a>
### `std.owning_entries`

拥有型容器的条目抽象与转移载体。源码：[`lib/std/owning_entries.zil`](../../lib/std/owning_entries.zil)。

**公开类型（Types / Resources / Packages / Enums）**

- [`L4`](../../lib/std/owning_entries.zil#L4) `pub struct Entry<K, V> { pub key: K, pub value: V, }`
- [`L5`](../../lib/std/owning_entries.zil#L5) `pub struct OwningEntries<K, V> { items: Vec<Entry<K, V>>, }`

**公开函数**

- [`L53`](../../lib/std/owning_entries.zil#L53) `pub fn new<K, V>() -> OwningEntries<K, V>`
- [`L57`](../../lib/std/owning_entries.zil#L57) `pub fn len<K, V>(entries: OwningEntries<K, V>^) -> i64`
- [`L61`](../../lib/std/owning_entries.zil#L61) `pub fn reserve<K, V>(entries: OwningEntries<K, V>~, capacity: i64) -> bool`
- [`L66`](../../lib/std/owning_entries.zil#L66) `pub fn push<K, V>(entries: OwningEntries<K, V>~, entry: Entry<K, V>) -> ()!Entry<K, V>`
- [`L72`](../../lib/std/owning_entries.zil#L72) `pub fn insert_at<K, V>(entries: OwningEntries<K, V>~, index: i64, entry: Entry<K, V>) -> ()!Entry<K, V>`
- [`L80`](../../lib/std/owning_entries.zil#L80) `pub fn remove_at<K, V>(entries: OwningEntries<K, V>~, index: i64) -> Entry<K, V>!()`

<a id="std-owning_map"></a>
### `std.owning_map`

拥有型有序/基础映射。源码：[`lib/std/owning_map.zil`](../../lib/std/owning_map.zil)。

**公开类型（Types / Resources / Packages / Enums）**

- [`L6`](../../lib/std/owning_map.zil#L6) `pub struct OwningMap<K: KeyEq, V> { items: Vec<owning_entries.Entry<K, V>>, }`

**公开 Trait**

- [`L5`](../../lib/std/owning_map.zil#L5) `pub trait KeyEq`
  - `fn same(self: Self^, other: Self^) -> bool`

**公开函数**

- [`L35`](../../lib/std/owning_map.zil#L35) `pub fn new<K: KeyEq, V>() -> OwningMap<K, V>`
- [`L39`](../../lib/std/owning_map.zil#L39) `pub fn len<K: KeyEq, V>(map: OwningMap<K, V>^) -> i64`
- [`L44`](../../lib/std/owning_map.zil#L44) `pub fn find<K: KeyEq, V>(map: OwningMap<K, V>^, key: K^) -> i64`
- [`L55`](../../lib/std/owning_map.zil#L55) `pub fn contains<K: KeyEq, V>(map: OwningMap<K, V>^, key: K^) -> bool`
- [`L61`](../../lib/std/owning_map.zil#L61) `pub fn get_copy<K: KeyEq, V: Copy>(map: OwningMap<K, V>^, key: K^) -> Option<V>`
- [`L69`](../../lib/std/owning_map.zil#L69) `pub fn get<@s, K: KeyEq, V>(map: OwningMap<K, V>^s, key: K^) -> Option<V^s>`
- [`L80`](../../lib/std/owning_map.zil#L80) `pub fn insert_or_replace<K: KeyEq, V>(map: OwningMap<K, V>~, entry: owning_entries.Entry<K, V>) -> bool!owning_entries.Entry<K, V>`
- [`L100`](../../lib/std/owning_map.zil#L100) `pub fn replace_existing<K: KeyEq, V>(map: OwningMap<K, V>~, entry: owning_entries.Entry<K, V>, replaced: bool~) -> owning_entries.Entry<K, V>`
- [`L116`](../../lib/std/owning_map.zil#L116) `pub fn take<K: KeyEq, V>(map: OwningMap<K, V>~, key: K^) -> owning_entries.Entry<K, V>!()`

<a id="std-owning_hash_map"></a>
### `std.owning_hash_map`

拥有型键值哈希表（支持 OOM 返还所有权）。源码：[`lib/std/owning_hash_map.zil`](../../lib/std/owning_hash_map.zil)。

**公开类型（Types / Resources / Packages / Enums）**

- [`L7`](../../lib/std/owning_hash_map.zil#L7) `pub enum Error { Capacity, Allocation, Internal, }`
- [`L10`](../../lib/std/owning_hash_map.zil#L10) `pub struct OwningHashMap<K: owning_map.KeyEq + KeyHash, V> { entries: Vec<owning_entries.Entry<K, V>>, buckets: Vec<i64>, limit: i64, }`

**公开 Trait**

- [`L6`](../../lib/std/owning_hash_map.zil#L6) `pub trait KeyHash`
  - `fn hash(self: Self^) -> i64`

**公开函数**

- [`L41`](../../lib/std/owning_hash_map.zil#L41) `pub fn new<K: owning_map.KeyEq + KeyHash, V>() -> OwningHashMap<K, V>`
- [`L45`](../../lib/std/owning_hash_map.zil#L45) `pub fn len<K: owning_map.KeyEq + KeyHash, V>(map: OwningHashMap<K, V>^) -> i64`
- [`L46`](../../lib/std/owning_hash_map.zil#L46) `pub fn capacity<K: owning_map.KeyEq + KeyHash, V>(map: OwningHashMap<K, V>^) -> i64`
- [`L74`](../../lib/std/owning_hash_map.zil#L74) `pub fn contains<K: owning_map.KeyEq + KeyHash, V>(map: OwningHashMap<K, V>^, key: K^) -> bool`
- [`L79`](../../lib/std/owning_hash_map.zil#L79) `pub fn get<@s, K: owning_map.KeyEq + KeyHash, V>(map: OwningHashMap<K, V>^s, key: K^) -> Option<V^s>`
- [`L86`](../../lib/std/owning_hash_map.zil#L86) `pub fn key_at<@s, K: owning_map.KeyEq + KeyHash, V>(map: OwningHashMap<K, V>^s, index: i64) -> Option<K^s>`
- [`L94`](../../lib/std/owning_hash_map.zil#L94) `pub fn reserve<K: owning_map.KeyEq + KeyHash, V>(map: OwningHashMap<K, V>~, capacity: i64) -> ()!Error`
- [`L134`](../../lib/std/owning_hash_map.zil#L134) `pub fn take<K: owning_map.KeyEq + KeyHash, V>(map: OwningHashMap<K, V>~, key: K^) -> owning_entries.Entry<K, V>!()`
- [`L144`](../../lib/std/owning_hash_map.zil#L144) `pub fn insert<K: owning_map.KeyEq + KeyHash, V>(map: OwningHashMap<K, V>~, entry: owning_entries.Entry<K, V>) -> bool!owning_entries.Entry<K, V>`
- [`L175`](../../lib/std/owning_hash_map.zil#L175) `pub fn clear<K: owning_map.KeyEq + KeyHash, V>(map: OwningHashMap<K, V>~) -> i64`
- [`L185`](../../lib/std/owning_hash_map.zil#L185) `pub fn into_entries<K: owning_map.KeyEq + KeyHash, V>(map: OwningHashMap<K, V>) -> Vec<owning_entries.Entry<K, V>>`

<a id="std-owning_hash_set"></a>
### `std.owning_hash_set`

拥有型哈希集合。源码：[`lib/std/owning_hash_set.zil`](../../lib/std/owning_hash_set.zil)。

**公开类型（Types / Resources / Packages / Enums）**

- [`L5`](../../lib/std/owning_hash_set.zil#L5) `pub struct OwningHashSet<K: owning_map.KeyEq + owning_hash_map.KeyHash> { state: owning_hash_map.OwningHashMap<K, bool>, }`

**公开函数**

- [`L9`](../../lib/std/owning_hash_set.zil#L9) `pub fn new<K: owning_map.KeyEq + owning_hash_map.KeyHash>() -> OwningHashSet<K>`
- [`L13`](../../lib/std/owning_hash_set.zil#L13) `pub fn len<K: owning_map.KeyEq + owning_hash_map.KeyHash>(set: OwningHashSet<K>^) -> i64`
- [`L17`](../../lib/std/owning_hash_set.zil#L17) `pub fn capacity<K: owning_map.KeyEq + owning_hash_map.KeyHash>(set: OwningHashSet<K>^) -> i64`
- [`L21`](../../lib/std/owning_hash_set.zil#L21) `pub fn reserve<K: owning_map.KeyEq + owning_hash_map.KeyHash>(set: OwningHashSet<K>~, capacity: i64) -> ()!owning_hash_map.Error`
- [`L25`](../../lib/std/owning_hash_set.zil#L25) `pub fn contains<K: owning_map.KeyEq + owning_hash_map.KeyHash>(set: OwningHashSet<K>^, key: K^) -> bool`
- [`L29`](../../lib/std/owning_hash_set.zil#L29) `pub fn key_at<@s, K: owning_map.KeyEq + owning_hash_map.KeyHash>(set: OwningHashSet<K>^s, index: i64) -> Option<K^s>`
- [`L35`](../../lib/std/owning_hash_set.zil#L35) `pub fn insert<K: owning_map.KeyEq + owning_hash_map.KeyHash>(set: OwningHashSet<K>~, key: K) -> bool!K`
- [`L43`](../../lib/std/owning_hash_set.zil#L43) `pub fn take<K: owning_map.KeyEq + owning_hash_map.KeyHash>(set: OwningHashSet<K>~, key: K^) -> K!()`
- [`L48`](../../lib/std/owning_hash_set.zil#L48) `pub fn clear<K: owning_map.KeyEq + owning_hash_map.KeyHash>(set: OwningHashSet<K>~) -> i64`
- [`L54`](../../lib/std/owning_hash_set.zil#L54) `pub fn into_entries<K: owning_map.KeyEq + owning_hash_map.KeyHash>(set: OwningHashSet<K>) -> Vec<owning_entries.Entry<K, bool>>`

<a id="std-graph"></a>
### `std.graph`

运行时尺寸拥有资源图（逻辑删除、回收与 ticket 复用）。源码：[`lib/std/graph.zil`](../../lib/std/graph.zil)。

**公开类型（Types / Resources / Packages / Enums）**

- [`L10`](../../lib/std/graph.zil#L10) `pub enum Error { Capacity, Allocation, Invalid, }`
- [`L11`](../../lib/std/graph.zil#L11) `pub enum AddFailure { Capacity, Allocation, }`
- [`L12`](../../lib/std/graph.zil#L12) `pub struct AddError { payload: Vec<u8>, pub reason: AddFailure, }`
- [`L13`](../../lib/std/graph.zil#L13) `pub struct NodeKey { pub ticket: i64, }`
- [`L14`](../../lib/std/graph.zil#L14) `pub struct NodeSnapshot { pub key: NodeKey, pub value: i64, }`
- [`L15`](../../lib/std/graph.zil#L15) `pub struct EdgeSnapshot { pub from: NodeKey, pub to: NodeKey, }`
- [`L19`](../../lib/std/graph.zil#L19) `pub struct Graph { nodes: Vec<Node>, edges: Vec<Edge>, locations: Vec<i64>, next_ticket: i64, issued: i64, }`

**公开函数**

- [`L46`](../../lib/std/graph.zil#L46) `pub fn with_capacity(node_capacity: i64, edge_capacity: i64, ticket_capacity: i64) -> Graph!Error`
- [`L71`](../../lib/std/graph.zil#L71) `pub fn contains(graph: Graph^, key: NodeKey) -> bool`
- [`L73`](../../lib/std/graph.zil#L73) `pub fn get(graph: Graph^, key: NodeKey) -> Option<NodeSnapshot>`
- [`L80`](../../lib/std/graph.zil#L80) `pub fn physical_slot(graph: Graph^, key: NodeKey) -> Option<i64>`
- [`L86`](../../lib/std/graph.zil#L86) `pub fn node_count(graph: Graph^) -> i64`
- [`L96`](../../lib/std/graph.zil#L96) `pub fn issued_count(graph: Graph^) -> i64`
- [`L98`](../../lib/std/graph.zil#L98) `pub fn ticket_slots(graph: Graph^) -> i64`
- [`L100`](../../lib/std/graph.zil#L100) `pub fn add_with_payload(graph: Graph~, value: i64, payload: Vec<u8>) -> NodeKey!AddError`
- [`L128`](../../lib/std/graph.zil#L128) `pub fn add(graph: Graph~, value: i64) -> NodeKey!Error`
- [`L141`](../../lib/std/graph.zil#L141) `pub fn recover_payload(failed: AddError) -> Vec<u8>`
- [`L145`](../../lib/std/graph.zil#L145) `pub fn payload_len(graph: Graph^, key: NodeKey) -> Option<i64>`
- [`L152`](../../lib/std/graph.zil#L152) `pub fn payload_byte(graph: Graph^, key: NodeKey, index: i64) -> Option<u8>`
- [`L162`](../../lib/std/graph.zil#L162) `pub fn remove(graph: Graph~, key: NodeKey) -> bool`
- [`L174`](../../lib/std/graph.zil#L174) `pub fn collect(graph: Graph~) -> i64!Error`
- [`L235`](../../lib/std/graph.zil#L235) `pub fn link(graph: Graph~, from: NodeKey, to: NodeKey) -> i64!Error`
- [`L246`](../../lib/std/graph.zil#L246) `pub fn edge(graph: Graph^, index: i64) -> Option<EdgeSnapshot>`
- [`L255`](../../lib/std/graph.zil#L255) `pub fn edge_count(graph: Graph^) -> i64`
- [`L270`](../../lib/std/graph.zil#L270) `pub fn take_payload(graph: Graph~, key: NodeKey) -> Vec<u8>!Error`
- [`L292`](../../lib/std/graph.zil#L292) `pub fn clear(graph: Graph~) -> i64`

## 迭代与算法（Iteration）

<a id="std-iter"></a>
### `std.iter`

Copy 迭代、`LendingIterator` 与拥有型 `Iterator`/`Map`/`Filter`/`Drain`。源码：[`lib/std/iter.zil`](../../lib/std/iter.zil)。

**公开类型（Types / Resources / Packages / Enums）**

- [`L117`](../../lib/std/iter.zil#L117) `pub struct SliceIter<@a, T: Copy> { values: [T]^a, index: i64, }`
- [`L139`](../../lib/std/iter.zil#L139) `pub struct Drain<T> { items: Vec<T>, }`
- [`L156`](../../lib/std/iter.zil#L156) `pub struct IntoIter<T> { inner: VecIntoIter<T>, }`
- [`L177`](../../lib/std/iter.zil#L177) `pub struct Map<I: Iterator, F: Fn~(I.Item) -> _> { input: I, callback: F, }`
- [`L202`](../../lib/std/iter.zil#L202) `pub struct Filter<I: Iterator, F: Fn~(I.Item^) -> bool> { input: I, predicate: F, }`
- [`L233`](../../lib/std/iter.zil#L233) `pub struct Collected<T> { items: Vec<T>, }`

**公开 Trait**

- [`L87`](../../lib/std/iter.zil#L87) `pub trait LendingIterator`
  - `type Item`
  - `fn next<@a>(self: Self~a) -> Option<Self.Item^a>`
- [`L103`](../../lib/std/iter.zil#L103) `pub trait Close`
  - `fn close(self: Self)`
- [`L111`](../../lib/std/iter.zil#L111) `pub trait Iterator`
  - `type Item`
  - `fn next(self: Self~) -> Option<Self.Item>`

**公开函数**

- [`L4`](../../lib/std/iter.zil#L4) `pub fn for_each<T: Copy, F: Fn~(T) -> ()>(values: [T]^, callback: F~)`
- [`L9`](../../lib/std/iter.zil#L9) `pub fn fold<T: Copy, F: Fn~(T, T) -> T>(values: [T]^, initial: T, callback: F~) -> T`
- [`L16`](../../lib/std/iter.zil#L16) `pub fn any<T: Copy, F: Fn~(T) -> bool>(values: [T]^, predicate: F~) -> bool`
- [`L22`](../../lib/std/iter.zil#L22) `pub fn all<T: Copy, F: Fn~(T) -> bool>(values: [T]^, predicate: F~) -> bool`
- [`L28`](../../lib/std/iter.zil#L28) `pub fn position<T: Copy, F: Fn~(T) -> bool>(values: [T]^, predicate: F~) -> i64?`
- [`L34`](../../lib/std/iter.zil#L34) `pub fn find<T: Copy, F: Fn~(T) -> bool>(values: [T]^, predicate: F~) -> T?`
- [`L42`](../../lib/std/iter.zil#L42) `pub fn sort_unstable_by<T: Copy, F: Fn~(T, T) -> bool>(values: [T]~, less: F~)`
- [`L81`](../../lib/std/iter.zil#L81) `pub fn sort_unstable<T: Copy + cmp.Ord>(values: [T]~)`
- [`L93`](../../lib/std/iter.zil#L93) `pub fn next_copy<I: LendingIterator>(cursor: I~) -> Option<I.Item> where I.Item: Copy`
- [`L122`](../../lib/std/iter.zil#L122) `pub fn slice_iter<@a, T>(values: [T]^a) -> SliceIter<@a, T>`
- [`L141`](../../lib/std/iter.zil#L141) `pub fn drain<T>(items: Vec<T>) -> Drain<T>`
- [`L158`](../../lib/std/iter.zil#L158) `pub fn into_iter<T>(items: Vec<T>) -> IntoIter<T>`
- [`L162`](../../lib/std/iter.zil#L162) `pub fn into_iter_len<T>(cursor: IntoIter<T>^) -> i64`
- [`L179`](../../lib/std/iter.zil#L179) `pub fn map<I, F>(input: I, callback: F) -> Map<I, F>`
- [`L204`](../../lib/std/iter.zil#L204) `pub fn filter<I, F>(input: I, predicate: F) -> Filter<I, F>`
- [`L231`](../../lib/std/iter.zil#L231) `pub fn next<I: Iterator>(cursor: I~) -> Option<I.Item>`
- [`L237`](../../lib/std/iter.zil#L237) `pub fn collect<I: Iterator>(input: I) -> Collected<I.Item>!()`
- [`L256`](../../lib/std/iter.zil#L256) `pub fn for_each_owned<I: Iterator, F: Fn~(I.Item) -> ()>(cursor: I~, callback: F~)`
- [`L262`](../../lib/std/iter.zil#L262) `pub fn for_each_lent<I: LendingIterator, F: for<@a> Fn~(I.Item^a) -> ()>(cursor: I~, callback: F~)`
- [`L272`](../../lib/std/iter.zil#L272) `pub fn into_vec<T>(values: Collected<T>) -> Vec<T>`
- [`L276`](../../lib/std/iter.zil#L276) `pub fn fold_owned<I: Iterator, A, F: Fn~(A, I.Item) -> A>(input: I, initial: A, callback: F~) -> A`

**Trait 实现**

- [`L126`](../../lib/std/iter.zil#L126) `impl<@a, T> Iterator for SliceIter<@a, T>`
- [`L145`](../../lib/std/iter.zil#L145) `impl<T> Iterator for Drain<T>`
- [`L166`](../../lib/std/iter.zil#L166) `impl<T> Iterator for IntoIter<T>`
- [`L183`](../../lib/std/iter.zil#L183) `impl<I, F> Iterator for Map<I, F>`
- [`L196`](../../lib/std/iter.zil#L196) `impl<I, F> Close for Map<I, F> where I: Close`
- [`L208`](../../lib/std/iter.zil#L208) `impl<I, F> Iterator for Filter<I, F>`
- [`L225`](../../lib/std/iter.zil#L225) `impl<I, F> Close for Filter<I, F> where I: Close`

## I/O、文件系统、网络与环境（I/O, Filesystem, Network & System）

<a id="std-io"></a>
### `std.io`

基础文件句柄、标准 I/O 错误类型、大块切片读（`read_into`/`read_to_end`）、64 位定位读（`read_at`/`read_at_full`）与打开句柄大小查询（`file_size`）。源码：[`lib/std/io.zil`](../../lib/std/io.zil)。

**公开类型（Types / Resources / Packages / Enums）**

- [`L14`](../../lib/std/io.zil#L14) `pub enum Error { Duplicate, Open, InvalidPath, Capacity, Allocation, Read, Write, NoProgress, InvalidResult, AlreadyExists, Unsupported, CloseAfterPublish, }`
- [`L15`](../../lib/std/io.zil#L15) `pub struct ReadResult { pub count: i64, pub eof: bool, }`
- [`L16`](../../lib/std/io.zil#L16) `pub struct File { fd: i32, }`

**方法（`impl File`，[`L25`](../../lib/std/io.zil#L25)）**

- [`L28`](../../lib/std/io.zil#L28) `pub fn close(self: Self) -> ()!Error`

**公开函数**

- [`L43`](../../lib/std/io.zil#L43) `pub fn duplicate(fd: i32) -> File!Error`
- [`L49`](../../lib/std/io.zil#L49) `pub fn stdin() -> File!Error`
- [`L50`](../../lib/std/io.zil#L50) `pub fn stdout() -> File!Error`
- [`L51`](../../lib/std/io.zil#L51) `pub fn stderr() -> File!Error`
- [`L80`](../../lib/std/io.zil#L80) `pub fn open_read(path: [u8]^) -> File!Error`
- [`L88`](../../lib/std/io.zil#L88) `pub fn create_write(path: [u8]^, mode: i32) -> File!Error`
- [`L100`](../../lib/std/io.zil#L100) `pub fn create_new(path: [u8]^, mode: i32) -> File!Error`
- [`L125`](../../lib/std/io.zil#L125) `pub fn empty_buffer() -> [u8; 64]`
- [`L140`](../../lib/std/io.zil#L140) `pub fn read_into(file: File^, buffer: [u8]~) -> ReadResult!Error`
- [`L166`](../../lib/std/io.zil#L166) `pub fn read_chunk(file: File^, buffer: [u8; 64]~) -> ReadResult!Error`
- [`L176`](../../lib/std/io.zil#L176) `pub fn read_at(file: File^, offset: i64, buffer: [u8]~) -> ReadResult!Error`
- [`L221`](../../lib/std/io.zil#L221) `pub fn read_at_full(file: File^, offset: i64, buffer: [u8]~) -> i64!Error`
- [`L240`](../../lib/std/io.zil#L240) `pub fn file_size(file: File^) -> i64!Error`
- [`L261`](../../lib/std/io.zil#L261) `pub fn read_to_end(file: File^, byte_limit: i64) -> Vec<u8>!Error`
- [`L345`](../../lib/std/io.zil#L345) `pub fn write_all(file: File^, source: [u8]^) -> ()!Error`
- [`L349`](../../lib/std/io.zil#L349) `pub fn print(bytes: [u8]^) -> ()!Error`
- [`L353`](../../lib/std/io.zil#L353) `pub fn println(bytes: [u8]^) -> ()!Error`
- [`L358`](../../lib/std/io.zil#L358) `pub fn eprint(bytes: [u8]^) -> ()!Error`
- [`L362`](../../lib/std/io.zil#L362) `pub fn eprintln(bytes: [u8]^) -> ()!Error`
- [`L367`](../../lib/std/io.zil#L367) `pub fn print_i64(value: i64) -> ()!Error`
- [`L388`](../../lib/std/io.zil#L388) `pub fn println_i64(value: i64) -> ()!Error`
- [`L396`](../../lib/std/io.zil#L396) `pub fn write_chunk(file: File^, buffer: [u8; 64]^, count: i64) -> i64!Error`

**Trait 实现**

- [`L17`](../../lib/std/io.zil#L17) `impl Drop for File`

<a id="std-buffered_io"></a>
### `std.buffered_io`

固定容量缓冲读写器（`BufReader` / `BufWriter`）。源码：[`lib/std/buffered_io.zil`](../../lib/std/buffered_io.zil)。

**公开类型（Types / Resources / Packages / Enums）**

- [`L5`](../../lib/std/buffered_io.zil#L5) `pub struct Reader { file: io.File, block: [u8; 64], begin: i64, end: i64, eof: bool, }`
- [`L6`](../../lib/std/buffered_io.zil#L6) `pub struct Writer { file: io.File, block: [u8; 64], used: i64, }`
- [`L66`](../../lib/std/buffered_io.zil#L66) `pub struct Finished { file: io.File, }`
- [`L115`](../../lib/std/buffered_io.zil#L115) `pub struct MemoryBufReader<@m> { data: [u8]^m, pos: i64, filled_end: i64, max_chunk: i64, }`

**公开 Trait**

- [`L77`](../../lib/std/buffered_io.zil#L77) `pub trait BufSource`
  - `fn fill<@a>(self: Self~a) -> [u8]^a!io.Error`
  - `fn consume(self: Self~, n: i64) with sync`

**公开函数**

- [`L7`](../../lib/std/buffered_io.zil#L7) `pub fn reader(file: io.File) -> Reader`
- [`L8`](../../lib/std/buffered_io.zil#L8) `pub fn writer(file: io.File) -> Writer`
- [`L9`](../../lib/std/buffered_io.zil#L9) `pub fn pending(value: Writer^) -> i64`
- [`L10`](../../lib/std/buffered_io.zil#L10) `pub fn buffered(value: Reader^) -> i64`
- [`L11`](../../lib/std/buffered_io.zil#L11) `pub fn read_byte(value: Reader~) -> Option<u8>!io.Error`
- [`L26`](../../lib/std/buffered_io.zil#L26) `pub fn read(value: Reader~, output: [u8]~) -> i64!io.Error`
- [`L37`](../../lib/std/buffered_io.zil#L37) `pub fn flush(value: Writer~) -> ()!io.Error`
- [`L46`](../../lib/std/buffered_io.zil#L46) `pub fn write_byte(value: Writer~, byte: u8) -> ()!io.Error`
- [`L55`](../../lib/std/buffered_io.zil#L55) `pub fn write(value: Writer~, source: [u8]^) -> i64!io.Error`
- [`L67`](../../lib/std/buffered_io.zil#L67) `pub fn into_file(value: Finished) -> io.File`
- [`L68`](../../lib/std/buffered_io.zil#L68) `pub fn finish(value: Writer) -> Finished!Writer`
- [`L122`](../../lib/std/buffered_io.zil#L122) `pub fn memory_reader<@m>(data: [u8]^m) -> MemoryBufReader<@m> with sync`
- [`L126`](../../lib/std/buffered_io.zil#L126) `pub fn memory_reader_chunked<@m>(data: [u8]^m, max_chunk: i64) -> MemoryBufReader<@m> with sync`
- [`L130`](../../lib/std/buffered_io.zil#L130) `pub fn memory_remaining<@m>(value: MemoryBufReader<@m>^) -> i64 with sync`
- [`L170`](../../lib/std/buffered_io.zil#L170) `pub fn for_each_chunk<S: BufSource, F: for<@a> Fn~([u8]^a) -> bool>( source: S~, callback: F~, ) -> i64!io.Error`
- [`L194`](../../lib/std/buffered_io.zil#L194) `pub fn read_until_byte<S: BufSource>( source: S~, delim: u8, byte_limit: i64, ) -> Vec<u8>!io.Error`
- [`L265`](../../lib/std/buffered_io.zil#L265) `pub fn read_all<S: BufSource>(source: S~, byte_limit: i64) -> Vec<u8>!io.Error`

**Trait 实现**

- [`L82`](../../lib/std/buffered_io.zil#L82) `impl BufSource for Reader`
- [`L134`](../../lib/std/buffered_io.zil#L134) `impl<@m> BufSource for MemoryBufReader<@m>`

<a id="std-fs"></a>
### `std.fs`

文件读写、目录遍历、元数据与重命名（`write_bytes*` 显式检查关闭；`StagedFile` / `create_staged_new` / `write_bytes_new*` 以 `O_PATH` 固定父目录以兼容 `0300` 目录，严格采用 Linux `O_TMPFILE`+`linkat(/proc/self/fd/N)` 匿名暂存并原子发布，写失败或未提交 Drop/`discard()` 由内核回收匿名 inode，零残片、零路径盲删、零 TOCTOU；不支持 `O_TMPFILE` 或 `/proc/self/fd` 时在创建目标前返回 `io.Error.Unsupported`，兼容路径请显式使用 `std.io.create_new` 或私有暂存目录；`linkat` 已发布后 `close(2)` 报错返回 `io.Error.CloseAfterPublish` 以区分发布前失败）。源码：[`lib/std/fs.zil`](../../lib/std/fs.zil)。

**公开类型（Types / Resources / Packages / Enums）**

- [`L21`](../../lib/std/fs.zil#L21) `pub enum RemoveError { InvalidPath, Allocation, InvalidResult, Remove, }`
- [`L22`](../../lib/std/fs.zil#L22) `pub struct Metadata { pub size: i64, pub is_dir: bool, pub is_file: bool, }`
- [`L30`](../../lib/std/fs.zil#L30) `pub struct StagedFile { fd: i32, dirfd: i32, leaf: Vec<u8>, }`

**方法（`impl StagedFile`，[`L210`](../../lib/std/fs.zil#L210)）**

- [`L214`](../../lib/std/fs.zil#L214) `pub fn write_all(self: Self^, data: [u8]^) -> ()!io.Error`
- [`L244`](../../lib/std/fs.zil#L244) `pub fn commit(self: Self) -> ()!io.Error`
- [`L291`](../../lib/std/fs.zil#L291) `pub fn discard(self: Self) -> ()!io.Error`

**公开函数**

- [`L163`](../../lib/std/fs.zil#L163) `pub fn read_to_bytes(path: [u8]^) -> Vec<u8>!io.Error`
- [`L169`](../../lib/std/fs.zil#L169) `pub fn write_bytes(path: [u8]^, data: [u8]^) -> ()!io.Error`
- [`L313`](../../lib/std/fs.zil#L313) `pub fn create_staged_new(path: [u8]^, mode: i32) -> StagedFile!io.Error`
- [`L426`](../../lib/std/fs.zil#L426) `pub fn write_bytes_new_mode(path: [u8]^, data: [u8]^, mode: i32) -> ()!io.Error`
- [`L434`](../../lib/std/fs.zil#L434) `pub fn write_bytes_new(path: [u8]^, data: [u8]^) -> ()!io.Error`
- [`L439`](../../lib/std/fs.zil#L439) `pub fn exists(path: [u8]^) -> bool`
- [`L452`](../../lib/std/fs.zil#L452) `pub fn remove_file(path: [u8]^) -> ()!RemoveError`
- [`L463`](../../lib/std/fs.zil#L463) `pub fn metadata(path: [u8]^) -> Metadata!io.Error`
- [`L481`](../../lib/std/fs.zil#L481) `pub fn is_dir(path: [u8]^) -> bool`
- [`L489`](../../lib/std/fs.zil#L489) `pub fn is_file(path: [u8]^) -> bool`
- [`L497`](../../lib/std/fs.zil#L497) `pub fn file_size(path: [u8]^) -> i64!io.Error`
- [`L503`](../../lib/std/fs.zil#L503) `pub fn mkdir(path: [u8]^) -> ()!io.Error`
- [`L515`](../../lib/std/fs.zil#L515) `pub fn mkdir_all(path: [u8]^) -> ()!io.Error`
- [`L551`](../../lib/std/fs.zil#L551) `pub fn remove_dir(path: [u8]^) -> ()!io.Error`
- [`L561`](../../lib/std/fs.zil#L561) `pub fn rename(from: [u8]^, to: [u8]^) -> ()!io.Error`
- [`L574`](../../lib/std/fs.zil#L574) `pub fn read_dir(path: [u8]^) -> Vec<Vec<u8>>!io.Error`

**Trait 实现**

- [`L35`](../../lib/std/fs.zil#L35) `impl Drop for StagedFile`
- [`L49`](../../lib/std/fs.zil#L49) `impl Drop for DirStream`

<a id="std-path"></a>
### `std.path`

路径拼接、分割与扩展名操作。源码：[`lib/std/path.zil`](../../lib/std/path.zil)。

**公开函数**

- [`L41`](../../lib/std/path.zil#L41) `pub fn join(base: [u8]^, child: [u8]^) -> Vec<u8>!io.Error`
- [`L81`](../../lib/std/path.zil#L81) `pub fn file_name(path: [u8]^) -> [u8]^`
- [`L91`](../../lib/std/path.zil#L91) `pub fn parent(path: [u8]^) -> [u8]^`
- [`L105`](../../lib/std/path.zil#L105) `pub fn extension(path: [u8]^) -> [u8]^`
- [`L120`](../../lib/std/path.zil#L120) `pub fn normalize(path: [u8]^) -> Vec<u8>!io.Error`

<a id="std-env"></a>
### `std.env`

命令行参数与进程环境访问。源码：[`lib/std/env.zil`](../../lib/std/env.zil)。

**公开函数**

- [`L79`](../../lib/std/env.zil#L79) `pub fn get(name: [u8]^) -> Option<Vec<u8>>`
- [`L96`](../../lib/std/env.zil#L96) `pub fn arg_count() -> i64`
- [`L105`](../../lib/std/env.zil#L105) `pub fn arg(index: i64) -> Option<Vec<u8>>`
- [`L116`](../../lib/std/env.zil#L116) `pub fn args() -> Vec<Vec<u8>>!io.Error`
- [`L144`](../../lib/std/env.zil#L144) `pub fn current_dir() -> Vec<u8>!io.Error`
- [`L177`](../../lib/std/env.zil#L177) `pub fn exit(code: i32)`

<a id="std-time"></a>
### `std.time`

单调时钟与墙上时间查询。源码：[`lib/std/time.zil`](../../lib/std/time.zil)。

**公开函数**

- [`L11`](../../lib/std/time.zil#L11) `pub fn monotonic_ns()->u64`
- [`L20`](../../lib/std/time.zil#L20) `pub fn sleep_ms(ms:u64)`

<a id="std-net"></a>
### `std.net`

IPv4 TCP 监听与连接（`TcpListener` / `TcpStream`）。源码：[`lib/std/net.zil`](../../lib/std/net.zil)。

**公开类型（Types / Resources / Packages / Enums）**

- [`L38`](../../lib/std/net.zil#L38) `pub struct Ipv4Addr { pub a: u8, pub b: u8, pub c: u8, pub d: u8, }`
- [`L45`](../../lib/std/net.zil#L45) `pub struct UdpRecv { pub len: i64, pub ip: Ipv4Addr, pub port: i32, }`
- [`L115`](../../lib/std/net.zil#L115) `pub struct TcpStream { fd: i32, }`
- [`L379`](../../lib/std/net.zil#L379) `pub struct TcpListener { fd: i32, }`
- [`L492`](../../lib/std/net.zil#L492) `pub struct UdpSocket { fd: i32, }`
- [`L636`](../../lib/std/net.zil#L636) `pub struct NetBufReader { stream: TcpStream, block: [u8; 256], begin: i64, end: i64, eof: bool, }`

**方法（`impl TcpStream`，[`L210`](../../lib/std/net.zil#L210)）**

- [`L211`](../../lib/std/net.zil#L211) `pub fn connect(addr: Ipv4Addr, port: i32) -> TcpStream!io.Error`
- [`L253`](../../lib/std/net.zil#L253) `pub fn close(self: TcpStream~) -> ()!io.Error`
- [`L268`](../../lib/std/net.zil#L268) `pub fn read(self: TcpStream~, buf: [u8]~) -> i64!io.Error`
- [`L272`](../../lib/std/net.zil#L272) `pub fn read_to_end(self: TcpStream~, byte_limit: i64) -> Vec<u8>!io.Error`
- [`L324`](../../lib/std/net.zil#L324) `pub fn write(self: TcpStream~, data: [u8]^) -> i64!io.Error`
- [`L328`](../../lib/std/net.zil#L328) `pub fn write_all(self: TcpStream~, data: [u8]^) -> ()!io.Error`
- [`L342`](../../lib/std/net.zil#L342) `pub fn flush(self: TcpStream~) -> ()!io.Error`
- [`L349`](../../lib/std/net.zil#L349) `pub fn set_nodelay(self: TcpStream~, enabled: bool) -> ()!io.Error`
- [`L365`](../../lib/std/net.zil#L365) `pub fn shutdown_write(self: TcpStream~) -> ()!io.Error`

**方法（`impl TcpListener`，[`L394`](../../lib/std/net.zil#L394)）**

- [`L395`](../../lib/std/net.zil#L395) `pub fn bind(addr: Ipv4Addr, port: i32) -> TcpListener!io.Error`
- [`L429`](../../lib/std/net.zil#L429) `pub fn local_port(self: TcpListener^) -> i32!io.Error`
- [`L443`](../../lib/std/net.zil#L443) `pub fn accept(self: TcpListener^) -> TcpStream!io.Error`
- [`L476`](../../lib/std/net.zil#L476) `pub fn close(self: TcpListener~) -> ()!io.Error`

**方法（`impl UdpSocket`，[`L507`](../../lib/std/net.zil#L507)）**

- [`L508`](../../lib/std/net.zil#L508) `pub fn bind(addr: Ipv4Addr, port: i32) -> UdpSocket!io.Error`
- [`L528`](../../lib/std/net.zil#L528) `pub fn local_port(self: UdpSocket^) -> i32!io.Error`
- [`L542`](../../lib/std/net.zil#L542) `pub fn send_to(self: UdpSocket^, data: [u8]^, addr: Ipv4Addr, port: i32) -> i64!io.Error`
- [`L579`](../../lib/std/net.zil#L579) `pub fn recv_from(self: UdpSocket^, buf: [u8]~) -> UdpRecv!io.Error`
- [`L617`](../../lib/std/net.zil#L617) `pub fn close(self: UdpSocket~) -> ()!io.Error`

**方法（`impl NetBufReader`，[`L654`](../../lib/std/net.zil#L654)）**

- [`L655`](../../lib/std/net.zil#L655) `pub fn buffered(self: NetBufReader^) -> i64 with sync`
- [`L659`](../../lib/std/net.zil#L659) `pub fn into_inner(self: NetBufReader) -> TcpStream with sync`

**公开函数**

- [`L51`](../../lib/std/net.zil#L51) `pub fn ipv4(a: u8, b: u8, c: u8, d: u8) -> Ipv4Addr`
- [`L55`](../../lib/std/net.zil#L55) `pub fn localhost() -> Ipv4Addr`
- [`L644`](../../lib/std/net.zil#L644) `pub fn buf_reader(stream: TcpStream) -> NetBufReader`

**Trait 实现**

- [`L119`](../../lib/std/net.zil#L119) `impl Drop for TcpStream`
- [`L383`](../../lib/std/net.zil#L383) `impl Drop for TcpListener`
- [`L496`](../../lib/std/net.zil#L496) `impl Drop for UdpSocket`
- [`L664`](../../lib/std/net.zil#L664) `impl buffered_io.BufSource for NetBufReader`

## 界面与图形基础（UI Foundations）

<a id="std-ui_font"></a>
### `std.ui_font`

5x7 可打印 ASCII 点阵字形图集、UTF-8 标量边界步进与零分配文本度量。源码：[`lib/std/ui_font.zil`](../../lib/std/ui_font.zil)。

**公开函数**

- [`L10`](../../lib/std/ui_font.zil#L10) `pub fn glyph_width() -> i64`
- [`L14`](../../lib/std/ui_font.zil#L14) `pub fn glyph_height() -> i64`
- [`L18`](../../lib/std/ui_font.zil#L18) `pub fn glyph_advance(scale: i64) -> i64`
- [`L23`](../../lib/std/ui_font.zil#L23) `pub fn line_height(scale: i64) -> i64`
- [`L129`](../../lib/std/ui_font.zil#L129) `pub fn glyph_row_bits(code: u8, row: i64) -> u8`
- [`L137`](../../lib/std/ui_font.zil#L137) `pub fn glyph_pixel(code: u8, col: i64, row: i64) -> bool`
- [`L147`](../../lib/std/ui_font.zil#L147) `pub fn next_utf8_codepoint_end(bytes: [u8]^, start: i64) -> i64`
- [`L164`](../../lib/std/ui_font.zil#L164) `pub fn prev_utf8_codepoint_start(bytes: [u8]^, end: i64) -> i64`
- [`L183`](../../lib/std/ui_font.zil#L183) `pub fn count_codepoints(text: [u8]^) -> i64`
- [`L194`](../../lib/std/ui_font.zil#L194) `pub fn measure_text_width(text: [u8]^, scale: i64) -> i64`

<a id="std-ui_input"></a>
### `std.ui_input`

UI 输入事件、命中测试与焦点管理。源码：[`lib/std/ui_input.zil`](../../lib/std/ui_input.zil)。

**公开类型（Types / Resources / Packages / Enums）**

- [`L7`](../../lib/std/ui_input.zil#L7) `pub enum Status { Done, Inactive, Stale, }`
- [`L8`](../../lib/std/ui_input.zil#L8) `pub struct Composition { text: string.String, active: bool, begin: i64, end: i64, cursor: i64, revision: u64, }`
- [`L59`](../../lib/std/ui_input.zil#L59) `pub struct Modifiers { pub shift: bool, pub ctrl: bool, pub alt: bool, }`
- [`L79`](../../lib/std/ui_input.zil#L79) `pub enum KeyCode { Tab, Enter, Escape, Backspace, ArrowUp, ArrowDown, ArrowLeft, ArrowRight, Space, Char(u8), }`
- [`L92`](../../lib/std/ui_input.zil#L92) `pub enum InputEvent { KeyDown(KeyCode, Modifiers), PointerMove(i64, i64), PointerDown(i64, i64, i32), PointerUp(i64, i64, i32), Wheel(i64, i64, i64), }`
- [`L100`](../../lib/std/ui_input.zil#L100) `pub struct HitRegion { pub widget_id: i64, pub bounds: layout.Rect, pub clip: layout.Rect, pub z_order: i32, pub enabled: bool, }`
- [`L149`](../../lib/std/ui_input.zil#L149) `pub struct FocusManager { order: Vec<i64>, focused: Option<i64>, changes: i64, }`

**方法（`impl Modifiers`，[`L65`](../../lib/std/ui_input.zil#L65)）**

- [`L66`](../../lib/std/ui_input.zil#L66) `pub fn none() -> Modifiers`
- [`L70`](../../lib/std/ui_input.zil#L70) `pub fn shift_only() -> Modifiers`
- [`L74`](../../lib/std/ui_input.zil#L74) `pub fn new(shift: bool, ctrl: bool, alt: bool) -> Modifiers`

**方法（`impl HitRegion`，[`L108`](../../lib/std/ui_input.zil#L108)）**

- [`L109`](../../lib/std/ui_input.zil#L109) `pub fn new(widget_id: i64, bounds: layout.Rect, clip: layout.Rect, z_order: i32) -> HitRegion`

**方法（`impl FocusManager`，[`L155`](../../lib/std/ui_input.zil#L155)）**

- [`L156`](../../lib/std/ui_input.zil#L156) `pub fn new() -> FocusManager`
- [`L164`](../../lib/std/ui_input.zil#L164) `pub fn len(self^) -> i64`
- [`L168`](../../lib/std/ui_input.zil#L168) `pub fn focused_id(self^) -> Option<i64>`
- [`L172`](../../lib/std/ui_input.zil#L172) `pub fn change_count(self^) -> i64`
- [`L176`](../../lib/std/ui_input.zil#L176) `pub fn is_focused(self^, widget_id: i64) -> bool`
- [`L196`](../../lib/std/ui_input.zil#L196) `pub fn register(self~, widget_id: i64) -> bool`
- [`L207`](../../lib/std/ui_input.zil#L207) `pub fn unregister(self~, widget_id: i64) -> bool`
- [`L232`](../../lib/std/ui_input.zil#L232) `pub fn clear(self~)`
- [`L244`](../../lib/std/ui_input.zil#L244) `pub fn set_focus(self~, widget_id: i64) -> bool`
- [`L256`](../../lib/std/ui_input.zil#L256) `pub fn blur(self~) -> bool`
- [`L270`](../../lib/std/ui_input.zil#L270) `pub fn focus_next(self~) -> Option<i64>`
- [`L293`](../../lib/std/ui_input.zil#L293) `pub fn focus_prev(self~) -> Option<i64>`
- [`L316`](../../lib/std/ui_input.zil#L316) `pub fn handle_key(self~, key: KeyCode, mods: Modifiers) -> bool`

**公开函数**

- [`L13`](../../lib/std/ui_input.zil#L13) `pub fn new() -> Composition`
- [`L17`](../../lib/std/ui_input.zil#L17) `pub fn active(session: Composition^) -> bool`
- [`L18`](../../lib/std/ui_input.zil#L18) `pub fn cursor(session: Composition^) -> i64`
- [`L19`](../../lib/std/ui_input.zil#L19) `pub fn preedit(session: Composition^) -> [u8]^`
- [`L22`](../../lib/std/ui_input.zil#L22) `pub fn begin(session: Composition~, document: string.String^, first: i64, last: i64, revision: u64) -> Status!string.Error`
- [`L32`](../../lib/std/ui_input.zil#L32) `pub fn update(session: Composition~, text: [u8]^, cursor: i64, byte_limit: i64) -> Status!string.Error`
- [`L43`](../../lib/std/ui_input.zil#L43) `pub fn cancel(session: Composition~) -> Status`
- [`L51`](../../lib/std/ui_input.zil#L51) `pub fn commit(session: Composition~, document: string.String~, revision: u64, text: [u8]^, byte_limit: i64) -> Status!string.Error`
- [`L120`](../../lib/std/ui_input.zil#L120) `pub fn hit_test(regions: [HitRegion]^, x: i64, y: i64) -> Option<i64>`

<a id="std-ui_layout"></a>
### `std.ui_layout`

UI 布局几何、弹性布局与滚动视口计算。源码：[`lib/std/ui_layout.zil`](../../lib/std/ui_layout.zil)。

**公开类型（Types / Resources / Packages / Enums）**

- [`L3`](../../lib/std/ui_layout.zil#L3) `pub struct Rect { pub x:i64, pub y:i64, pub width:i64, pub height:i64, }`
- [`L4`](../../lib/std/ui_layout.zil#L4) `pub struct Track { pub min:i64, pub max:i64, pub flex:bool, }`
- [`L5`](../../lib/std/ui_layout.zil#L5) `pub enum Error { Invalid, Space, Output, }`
- [`L171`](../../lib/std/ui_layout.zil#L171) `pub struct Insets { pub top: i64, pub right: i64, pub bottom: i64, pub left: i64, }`
- [`L200`](../../lib/std/ui_layout.zil#L200) `pub enum Align { Start, Center, End, Stretch, }`
- [`L201`](../../lib/std/ui_layout.zil#L201) `pub enum FlexAxis { Row, Column, }`
- [`L203`](../../lib/std/ui_layout.zil#L203) `pub struct FlexItem { pub min: i64, pub max: i64, pub grow: i64, pub basis: i64, pub cross_size: i64, }`
- [`L493`](../../lib/std/ui_layout.zil#L493) `pub struct ScrollViewport { pub viewport: Rect, pub content_height: i64, pub scroll_y: i64, pub max_scroll_y: i64, }`

**方法（`impl Insets`，[`L178`](../../lib/std/ui_layout.zil#L178)）**

- [`L179`](../../lib/std/ui_layout.zil#L179) `pub fn zero() -> Insets`
- [`L183`](../../lib/std/ui_layout.zil#L183) `pub fn all(value: i64) -> Insets`
- [`L187`](../../lib/std/ui_layout.zil#L187) `pub fn symmetric(horizontal: i64, vertical: i64) -> Insets`
- [`L191`](../../lib/std/ui_layout.zil#L191) `pub fn new(top: i64, right: i64, bottom: i64, left: i64) -> Insets`
- [`L195`](../../lib/std/ui_layout.zil#L195) `pub fn is_valid(self^) -> bool`

**方法（`impl FlexItem`，[`L211`](../../lib/std/ui_layout.zil#L211)）**

- [`L212`](../../lib/std/ui_layout.zil#L212) `pub fn fixed(size: i64) -> FlexItem`
- [`L216`](../../lib/std/ui_layout.zil#L216) `pub fn fixed_with_cross(size: i64, cross_size: i64) -> FlexItem`
- [`L220`](../../lib/std/ui_layout.zil#L220) `pub fn flexible(min: i64, max: i64, grow: i64, basis: i64) -> FlexItem`
- [`L224`](../../lib/std/ui_layout.zil#L224) `pub fn with_cross(self, cross_size: i64) -> FlexItem`

**方法（`impl Rect`，[`L235`](../../lib/std/ui_layout.zil#L235)）**

- [`L236`](../../lib/std/ui_layout.zil#L236) `pub fn empty() -> Rect`
- [`L240`](../../lib/std/ui_layout.zil#L240) `pub fn new(x: i64, y: i64, width: i64, height: i64) -> Rect`
- [`L244`](../../lib/std/ui_layout.zil#L244) `pub fn is_valid(self^) -> bool`
- [`L248`](../../lib/std/ui_layout.zil#L248) `pub fn is_empty(self^) -> bool`
- [`L252`](../../lib/std/ui_layout.zil#L252) `pub fn right(self^) -> i64`
- [`L256`](../../lib/std/ui_layout.zil#L256) `pub fn bottom(self^) -> i64`
- [`L260`](../../lib/std/ui_layout.zil#L260) `pub fn contains(self^, x: i64, y: i64) -> bool`
- [`L264`](../../lib/std/ui_layout.zil#L264) `pub fn intersect(self^, other: Rect) -> Rect!Error`
- [`L268`](../../lib/std/ui_layout.zil#L268) `pub fn inset(self^, insets: Insets) -> Rect!Error`

**方法（`impl ScrollViewport`，[`L500`](../../lib/std/ui_layout.zil#L500)）**

- [`L501`](../../lib/std/ui_layout.zil#L501) `pub fn new(viewport: Rect, content_height: i64, scroll_y: i64) -> ScrollViewport!Error`
- [`L515`](../../lib/std/ui_layout.zil#L515) `pub fn scroll_to(self~, y: i64) -> i64`
- [`L520`](../../lib/std/ui_layout.zil#L520) `pub fn scroll_by(self~, delta_y: i64) -> i64`
- [`L525`](../../lib/std/ui_layout.zil#L525) `pub fn visible_range(self^, row_height: i64, total_items: i64) -> (i64, i64)`
- [`L536`](../../lib/std/ui_layout.zil#L536) `pub fn item_rect(self^, index: i64, row_height: i64) -> Rect`

**公开函数**

- [`L8`](../../lib/std/ui_layout.zil#L8) `pub fn valid(rect:Rect)->bool`
- [`L11`](../../lib/std/ui_layout.zil#L11) `pub fn contains(rect:Rect,x:i64,y:i64)->bool`
- [`L14`](../../lib/std/ui_layout.zil#L14) `pub fn intersect(a:Rect,b:Rect)->Rect!Error`
- [`L82`](../../lib/std/ui_layout.zil#L82) `pub fn row(bounds:Rect,tracks:[Track]^,gap:i64,output:[Rect]~)->()!Error`
- [`L83`](../../lib/std/ui_layout.zil#L83) `pub fn column(bounds:Rect,tracks:[Track]^,gap:i64,output:[Rect]~)->()!Error`
- [`L282`](../../lib/std/ui_layout.zil#L282) `pub fn layout_flex( bounds: Rect, axis: FlexAxis, items: [FlexItem]^, gap: i64, main_align: Align, cross_align: Align, output: [Rect]~, ) -> ()!Error`
- [`L546`](../../lib/std/ui_layout.zil#L546) `pub fn compute_scrollbar_thumb( track: Rect, viewport_extent: i64, content_extent: i64, scroll_offset: i64, min_thumb: i64, ) -> Rect!Error`

<a id="std-ui_raster"></a>
### `std.ui_raster`

UI 软件光栅化、字形绘制、裁剪栈、脏矩形增量光栅化与绘制命令缓冲。源码：[`lib/std/ui_raster.zil`](../../lib/std/ui_raster.zil)。

**公开类型（Types / Resources / Packages / Enums）**

- [`L5`](../../lib/std/ui_raster.zil#L5) `pub struct Color { pub r:u8, pub g:u8, pub b:u8, pub a:u8, }`
- [`L6`](../../lib/std/ui_raster.zil#L6) `pub enum Error { Invalid, Buffer, }`
- [`L110`](../../lib/std/ui_raster.zil#L110) `pub struct Surface { pub width: i64, pub height: i64, pub stride: i64, pub pixels: Vec<u8>, }`
- [`L177`](../../lib/std/ui_raster.zil#L177) `pub enum PaintCmd { FillRect(layout.Rect, Color, bool), StrokeRect(layout.Rect, Color, i64, bool), DrawText(layout.Rect, string.String, Color), PushClip(layout.Rect), PopClip, FocusRing(layout.Rect, Color, i64), }`
- [`L186`](../../lib/std/ui_raster.zil#L186) `pub struct PaintList { commands: Vec<PaintCmd>, }`

**方法（`impl Color`，[`L65`](../../lib/std/ui_raster.zil#L65)）**

- [`L66`](../../lib/std/ui_raster.zil#L66) `pub fn rgba(r: u8, g: u8, b: u8, a: u8) -> Color`
- [`L70`](../../lib/std/ui_raster.zil#L70) `pub fn rgb(r: u8, g: u8, b: u8) -> Color`
- [`L74`](../../lib/std/ui_raster.zil#L74) `pub fn transparent() -> Color`
- [`L78`](../../lib/std/ui_raster.zil#L78) `pub fn eq(self^, other: Color) -> bool`

**方法（`impl Surface`，[`L117`](../../lib/std/ui_raster.zil#L117)）**

- [`L118`](../../lib/std/ui_raster.zil#L118) `pub fn new(width: i64, height: i64) -> Surface!Error`
- [`L146`](../../lib/std/ui_raster.zil#L146) `pub fn bounds(self^) -> layout.Rect`
- [`L150`](../../lib/std/ui_raster.zil#L150) `pub fn clear(self~, color: Color) -> ()!Error`
- [`L155`](../../lib/std/ui_raster.zil#L155) `pub fn pixel(self^, x: i64, y: i64) -> Color!Error`
- [`L169`](../../lib/std/ui_raster.zil#L169) `pub fn checksum(self^) -> u64`

**方法（`impl PaintList`，[`L190`](../../lib/std/ui_raster.zil#L190)）**

- [`L191`](../../lib/std/ui_raster.zil#L191) `pub fn new() -> PaintList`
- [`L195`](../../lib/std/ui_raster.zil#L195) `pub fn clear(self~)`
- [`L199`](../../lib/std/ui_raster.zil#L199) `pub fn len(self^) -> i64`
- [`L203`](../../lib/std/ui_raster.zil#L203) `pub fn is_empty(self^) -> bool`
- [`L207`](../../lib/std/ui_raster.zil#L207) `pub fn commands(self^) -> [PaintCmd]^`
- [`L211`](../../lib/std/ui_raster.zil#L211) `pub fn push_cmd(self~, cmd: PaintCmd)`
- [`L215`](../../lib/std/ui_raster.zil#L215) `pub fn fill_rect(self~, rect: layout.Rect, color: Color, blend: bool)`
- [`L219`](../../lib/std/ui_raster.zil#L219) `pub fn stroke_rect(self~, rect: layout.Rect, color: Color, thickness: i64, blend: bool)`
- [`L223`](../../lib/std/ui_raster.zil#L223) `pub fn draw_text(self~, rect: layout.Rect, text: string.String, color: Color)`
- [`L227`](../../lib/std/ui_raster.zil#L227) `pub fn draw_text_bytes(self~, rect: layout.Rect, bytes: [u8]^, color: Color)`
- [`L234`](../../lib/std/ui_raster.zil#L234) `pub fn push_clip(self~, rect: layout.Rect)`
- [`L238`](../../lib/std/ui_raster.zil#L238) `pub fn pop_clip(self~)`
- [`L242`](../../lib/std/ui_raster.zil#L242) `pub fn focus_ring(self~, rect: layout.Rect, color: Color, thickness: i64)`

**公开函数**

- [`L23`](../../lib/std/ui_raster.zil#L23) `pub fn fill(data:[u8]~,width:i64,height:i64,stride:i64,rect:layout.Rect,color:Color,blend:bool)->()!Error`
- [`L89`](../../lib/std/ui_raster.zil#L89) `pub fn buffer_checksum(data: [u8]^, width: i64, height: i64, stride: i64) -> u64!Error`
- [`L428`](../../lib/std/ui_raster.zil#L428) `pub fn draw_text_scaled( surface: Surface~, x: i64, y: i64, text: [u8]^, color: Color, clip: layout.Rect, scale: i64, ) -> ()!Error`
- [`L451`](../../lib/std/ui_raster.zil#L451) `pub fn rasterize_paint_list_into( data: [u8]~, width: i64, height: i64, stride: i64, list: PaintList^, ) -> u64!Error`
- [`L502`](../../lib/std/ui_raster.zil#L502) `pub fn rasterize_paint_list(surface: Surface~, list: PaintList^) -> u64!Error`
- [`L512`](../../lib/std/ui_raster.zil#L512) `pub fn rasterize_dirty_into( data: [u8]~, width: i64, height: i64, stride: i64, cmds: [PaintCmd]^, dirty_rect: layout.Rect, ) -> i64!Error`
- [`L583`](../../lib/std/ui_raster.zil#L583) `pub fn rasterize_dirty( surface: Surface~, cmds: [PaintCmd]^, dirty_rect: layout.Rect, ) -> i64!Error`
- [`L598`](../../lib/std/ui_raster.zil#L598) `pub fn rasterize_paint_list_no_checksum(surface: Surface~, list: PaintList^) -> i64!Error`

<a id="std-ui_scene"></a>
### `std.ui_scene`

保留式 ZUI 架构原语：`DirtyTracker`、`ZOrderCache`、`Theme` 与 `Utf8TextBuffer`。源码：[`lib/std/ui_scene.zil`](../../lib/std/ui_scene.zil)。

**公开类型（Types / Resources / Packages / Enums）**

- [`L57`](../../lib/std/ui_scene.zil#L57) `pub struct DirtyTracker { empty: bool, min_x: i64, min_y: i64, max_x: i64, max_y: i64, generation: i64, }`
- [`L186`](../../lib/std/ui_scene.zil#L186) `pub struct ZEntry { pub id: i64, pub mount_index: i64, pub z_order: i64, }`
- [`L199`](../../lib/std/ui_scene.zil#L199) `pub struct ZOrderCache { entries: Vec<ZEntry>, sorted_order: Vec<i64>, dirty: bool, sort_count: i64, next_mount_index: i64, }`
- [`L369`](../../lib/std/ui_scene.zil#L369) `pub struct Theme { pub bg: raster.Color, pub surface: raster.Color, pub surface_alt: raster.Color, pub border: raster.Color, pub border_focus: raster.Color, pub text: raster.Color, pub text_muted: raster.Color, pub accent: raster.Color, pub accent_hover: raster.Color, pub danger: raster.Color, pub padding: i64, pub gap: i64, pub radius: i64, pub font_scale: i64, }`
- [`L462`](../../lib/std/ui_scene.zil#L462) `pub struct Utf8TextBuffer { bytes: Vec<u8>, cursor: i64, anchor: i64, }`

**方法（`impl DirtyTracker`，[`L66`](../../lib/std/ui_scene.zil#L66)）**

- [`L67`](../../lib/std/ui_scene.zil#L67) `pub fn new() -> DirtyTracker`
- [`L78`](../../lib/std/ui_scene.zil#L78) `pub fn is_dirty(self^) -> bool`
- [`L82`](../../lib/std/ui_scene.zil#L82) `pub fn dirty_rect(self^) -> layout.Rect`
- [`L94`](../../lib/std/ui_scene.zil#L94) `pub fn generation(self^) -> i64`
- [`L98`](../../lib/std/ui_scene.zil#L98) `pub fn clear(self~)`
- [`L106`](../../lib/std/ui_scene.zil#L106) `pub fn mark_dirty(self~, r: layout.Rect)`
- [`L131`](../../lib/std/ui_scene.zil#L131) `pub fn mark_full(self~, w: i64, h: i64)`
- [`L143`](../../lib/std/ui_scene.zil#L143) `pub fn take_dirty(self~) -> Option<layout.Rect>`
- [`L152`](../../lib/std/ui_scene.zil#L152) `pub fn take_clamped(self~, bounds: layout.Rect) -> Option<layout.Rect>`

**方法（`impl ZOrderCache`，[`L207`](../../lib/std/ui_scene.zil#L207)）**

- [`L208`](../../lib/std/ui_scene.zil#L208) `pub fn new() -> ZOrderCache`
- [`L218`](../../lib/std/ui_scene.zil#L218) `pub fn len(self^) -> i64`
- [`L222`](../../lib/std/ui_scene.zil#L222) `pub fn is_empty(self^) -> bool`
- [`L226`](../../lib/std/ui_scene.zil#L226) `pub fn is_dirty(self^) -> bool`
- [`L230`](../../lib/std/ui_scene.zil#L230) `pub fn sort_runs(self^) -> i64`
- [`L246`](../../lib/std/ui_scene.zil#L246) `pub fn clear(self~)`
- [`L254`](../../lib/std/ui_scene.zil#L254) `pub fn register(self~, id: i64, z_order: i64) -> bool`
- [`L272`](../../lib/std/ui_scene.zil#L272) `pub fn unregister(self~, id: i64) -> bool`
- [`L287`](../../lib/std/ui_scene.zil#L287) `pub fn set_z_order(self~, id: i64, z_order: i64) -> bool`
- [`L305`](../../lib/std/ui_scene.zil#L305) `pub fn ensure_sorted(self~)`
- [`L348`](../../lib/std/ui_scene.zil#L348) `pub fn draw_order(self~) -> [i64]^`
- [`L355`](../../lib/std/ui_scene.zil#L355) `pub fn hit_order_at(self~, rank: i64) -> i64`

**方法（`impl Theme`，[`L386`](../../lib/std/ui_scene.zil#L386)）**

- [`L387`](../../lib/std/ui_scene.zil#L387) `pub fn dark() -> Theme`
- [`L406`](../../lib/std/ui_scene.zil#L406) `pub fn light() -> Theme`

**方法（`impl Utf8TextBuffer`，[`L468`](../../lib/std/ui_scene.zil#L468)）**

- [`L469`](../../lib/std/ui_scene.zil#L469) `pub fn new() -> Utf8TextBuffer`
- [`L477`](../../lib/std/ui_scene.zil#L477) `pub fn from_bytes(src: [u8]^) -> Utf8TextBuffer`
- [`L487`](../../lib/std/ui_scene.zil#L487) `pub fn len_bytes(self^) -> i64`
- [`L491`](../../lib/std/ui_scene.zil#L491) `pub fn len_chars(self^) -> i64`
- [`L495`](../../lib/std/ui_scene.zil#L495) `pub fn cursor_byte(self^) -> i64`
- [`L499`](../../lib/std/ui_scene.zil#L499) `pub fn anchor_byte(self^) -> i64`
- [`L503`](../../lib/std/ui_scene.zil#L503) `pub fn has_selection(self^) -> bool`
- [`L507`](../../lib/std/ui_scene.zil#L507) `pub fn as_bytes(self^) -> [u8]^`
- [`L565`](../../lib/std/ui_scene.zil#L565) `pub fn insert_bytes(self~, s: [u8]^)`
- [`L581`](../../lib/std/ui_scene.zil#L581) `pub fn backspace(self~) -> bool`
- [`L596`](../../lib/std/ui_scene.zil#L596) `pub fn delete_forward(self~) -> bool`
- [`L611`](../../lib/std/ui_scene.zil#L611) `pub fn move_left(self~, extend_selection: bool)`
- [`L625`](../../lib/std/ui_scene.zil#L625) `pub fn move_right(self~, extend_selection: bool)`
- [`L639`](../../lib/std/ui_scene.zil#L639) `pub fn move_home(self~, extend_selection: bool)`
- [`L646`](../../lib/std/ui_scene.zil#L646) `pub fn move_end(self~, extend_selection: bool)`
- [`L653`](../../lib/std/ui_scene.zil#L653) `pub fn select_all(self~)`
- [`L658`](../../lib/std/ui_scene.zil#L658) `pub fn clear(self~)`

<a id="std-ui_widget"></a>
### `std.ui_widget`

作用域分配 UI 控件协议、标准控件与 `WidgetHost<@w>` 生命周期管理。源码：[`lib/std/ui_widget.zil`](../../lib/std/ui_widget.zil)。

**公开类型（Types / Resources / Packages / Enums）**

- [`L15`](../../lib/std/ui_widget.zil#L15) `pub struct Size { pub width: i64, pub height: i64, }`
- [`L26`](../../lib/std/ui_widget.zil#L26) `pub struct WidgetLifecycle { pub mounted: i64, pub unmounted: i64, }`
- [`L53`](../../lib/std/ui_widget.zil#L53) `pub struct EventOutcome<@w> { pub handled: bool, pub needs_repaint: bool, pub request_focus: bool, pub deferred_callback: Option<(dyn Fn^() -> ())@w>, }`
- [`L147`](../../lib/std/ui_widget.zil#L147) `pub struct ButtonWidget<@w> { pub id: i64, pub label: string.String, pub bounds: layout.Rect, pub hovered: bool, pub pressed: bool, pub focused: bool, pub mounted: bool, pub clicks: i64, pub on_click: Option<(dyn Fn^() -> ())@w>, }`
- [`L327`](../../lib/std/ui_widget.zil#L327) `pub struct CheckboxWidget<@w> { pub id: i64, pub label: string.String, pub bounds: layout.Rect, pub checked: bool, pub hovered: bool, pub focused: bool, pub mounted: bool, pub toggles: i64, pub on_toggle: Option<(dyn Fn^() -> ())@w>, }`
- [`L531`](../../lib/std/ui_widget.zil#L531) `pub struct TextInputWidget<@w> { pub id: i64, pub text: string.String, pub buffer: scene.Utf8TextBuffer, pub cursor: i64, pub byte_limit: i64, pub bounds: layout.Rect, pub focused: bool, pub mounted: bool, pub edits: i64, }`
- [`L838`](../../lib/std/ui_widget.zil#L838) `pub struct ListViewWidget<@w> { pub id: i64, pub total_items: i64, pub row_height: i64, pub scroll_y: i64, pub selected: i64, pub first_visible: i64, pub last_visible: i64, pub bounds: layout.Rect, pub focused: bool, pub mounted: bool, pub scroll_events: i64, pub bound_ids: Vec<i64>, pub bound_labels: Vec<string.String>, }`
- [`L1206`](../../lib/std/ui_widget.zil#L1206) `pub struct MountedWidgetMeta { pub clip: layout.Rect, pub has_custom_clip: bool, pub has_container_clip: bool, pub z_order: i32, pub has_custom_z: bool, pub enabled: bool, }`
- [`L1215`](../../lib/std/ui_widget.zil#L1215) `pub struct WidgetHost<@w> { pub widgets: Vec<dyn UiWidget<@w>@w>, pub widget_meta: Vec<MountedWidgetMeta>, pub focus: input.FocusManager, pub paint_list: raster.PaintList, pub hit_regions: Vec<input.HitRegion>, pub lifecycle: WidgetLifecycle, pub hovered_id: i64, pub captured_id: i64, pub needs_repaint: bool, pub z_cache: scene.ZOrderCache, pub dirty: scene.DirtyTracker, pub next_default_z: i64, paint_order_indices: Vec<i64>, paint_order_dirty: bool, }`

**公开 Trait**

- [`L105`](../../lib/std/ui_widget.zil#L105) `pub trait UiWidget<@w>`
  - `fn widget_id(self^) -> i64 with sync`
  - `fn bounds(self^) -> layout.Rect with sync`
  - `fn is_focusable(self^) -> bool with sync`
  - `fn is_mounted(self^) -> bool with sync`
  - `fn set_focused(self~, focused: bool) with sync`
  - `fn mount(self~) -> bool with sync`
  - `fn unmount(self~) -> bool with sync`
  - `fn measure(self^, available: Size) -> Size with sync`
  - `fn layout(self~, bounds: layout.Rect) with sync`
  - `fn paint(self^, list: raster.PaintList~, focused: bool) with sync`
  - `fn handle_event(self~, event: input.InputEvent, focused: bool) -> EventOutcome<@w> with sync`

**方法（`impl Size`，[`L20`](../../lib/std/ui_widget.zil#L20)）**

- [`L21`](../../lib/std/ui_widget.zil#L21) `pub fn new(width: i64, height: i64) -> Size`

**方法（`impl WidgetLifecycle`，[`L31`](../../lib/std/ui_widget.zil#L31)）**

- [`L32`](../../lib/std/ui_widget.zil#L32) `pub fn new() -> WidgetLifecycle`
- [`L36`](../../lib/std/ui_widget.zil#L36) `pub fn record_mount(self~)`
- [`L40`](../../lib/std/ui_widget.zil#L40) `pub fn record_unmount(self~)`
- [`L44`](../../lib/std/ui_widget.zil#L44) `pub fn live(self^) -> i64`
- [`L48`](../../lib/std/ui_widget.zil#L48) `pub fn is_balanced(self^) -> bool`

**方法（`impl<@w> EventOutcome<@w>`，[`L60`](../../lib/std/ui_widget.zil#L60)）**

- [`L61`](../../lib/std/ui_widget.zil#L61) `pub fn ignored() -> EventOutcome<@w>`
- [`L70`](../../lib/std/ui_widget.zil#L70) `pub fn handled_only(needs_repaint: bool, request_focus: bool) -> EventOutcome<@w>`
- [`L79`](../../lib/std/ui_widget.zil#L79) `pub fn with_callback( needs_repaint: bool, request_focus: bool, cb: Option<(dyn Fn^() -> ())@w>, ) -> EventOutcome<@w>`
- [`L92`](../../lib/std/ui_widget.zil#L92) `pub fn run_callback(self) -> bool`

**方法（`impl<@w> ButtonWidget<@w>`，[`L159`](../../lib/std/ui_widget.zil#L159)）**

- [`L160`](../../lib/std/ui_widget.zil#L160) `pub fn new(id: i64, label: [u8]^) -> ButtonWidget<@w>`
- [`L174`](../../lib/std/ui_widget.zil#L174) `pub fn with_callback( id: i64, label: [u8]^, on_click: (dyn Fn^() -> ())@w, ) -> ButtonWidget<@w>`

**方法（`impl<@w> CheckboxWidget<@w>`，[`L339`](../../lib/std/ui_widget.zil#L339)）**

- [`L340`](../../lib/std/ui_widget.zil#L340) `pub fn new(id: i64, label: [u8]^, checked: bool) -> CheckboxWidget<@w>`
- [`L354`](../../lib/std/ui_widget.zil#L354) `pub fn with_callback( id: i64, label: [u8]^, checked: bool, on_toggle: (dyn Fn^() -> ())@w, ) -> CheckboxWidget<@w>`

**方法（`impl<@w> TextInputWidget<@w>`，[`L543`](../../lib/std/ui_widget.zil#L543)）**

- [`L544`](../../lib/std/ui_widget.zil#L544) `pub fn new(id: i64, initial: [u8]^, byte_limit: i64) -> TextInputWidget<@w>`
- [`L578`](../../lib/std/ui_widget.zil#L578) `pub fn text_bytes(self^) -> [u8]^`
- [`L582`](../../lib/std/ui_widget.zil#L582) `pub fn cursor_pos(self^) -> i64`
- [`L586`](../../lib/std/ui_widget.zil#L586) `pub fn text_len(self^) -> i64`
- [`L590`](../../lib/std/ui_widget.zil#L590) `pub fn len_chars(self^) -> i64`
- [`L594`](../../lib/std/ui_widget.zil#L594) `pub fn cursor_byte(self^) -> i64`
- [`L598`](../../lib/std/ui_widget.zil#L598) `pub fn has_selection(self^) -> bool`
- [`L602`](../../lib/std/ui_widget.zil#L602) `pub fn insert_text(self~, s: [u8]^) -> bool with sync`
- [`L619`](../../lib/std/ui_widget.zil#L619) `pub fn backspace(self~) -> bool with sync`
- [`L628`](../../lib/std/ui_widget.zil#L628) `pub fn delete_forward(self~) -> bool with sync`
- [`L637`](../../lib/std/ui_widget.zil#L637) `pub fn move_left(self~, extend_selection: bool) -> bool with sync`
- [`L646`](../../lib/std/ui_widget.zil#L646) `pub fn move_right(self~, extend_selection: bool) -> bool with sync`
- [`L655`](../../lib/std/ui_widget.zil#L655) `pub fn move_home(self~, extend_selection: bool) with sync`
- [`L661`](../../lib/std/ui_widget.zil#L661) `pub fn move_end(self~, extend_selection: bool) with sync`
- [`L667`](../../lib/std/ui_widget.zil#L667) `pub fn select_all(self~) with sync`
- [`L673`](../../lib/std/ui_widget.zil#L673) `pub fn clear_text(self~) with sync`

**方法（`impl<@w> ListViewWidget<@w>`，[`L854`](../../lib/std/ui_widget.zil#L854)）**

- [`L855`](../../lib/std/ui_widget.zil#L855) `pub fn new(id: i64, total_items: i64, row_height: i64) -> ListViewWidget<@w>`
- [`L875`](../../lib/std/ui_widget.zil#L875) `pub fn bind_rows(self~, ids: Vec<i64>, labels: Vec<string.String>)`
- [`L894`](../../lib/std/ui_widget.zil#L894) `pub fn append_bound_rows(self~, ids: Vec<i64>, labels: Vec<string.String>)`
- [`L932`](../../lib/std/ui_widget.zil#L932) `pub fn clear_bound_rows(self~)`
- [`L937`](../../lib/std/ui_widget.zil#L937) `pub fn bound_row_count(self^) -> i64`
- [`L943`](../../lib/std/ui_widget.zil#L943) `pub fn row_item_id(self^, row_idx: i64) -> i64`
- [`L953`](../../lib/std/ui_widget.zil#L953) `pub fn row_label_bytes<@a>(self^a, row_idx: i64) -> Option<[u8]^a>`
- [`L960`](../../lib/std/ui_widget.zil#L960) `pub fn row_label<@a>(self^a, row_idx: i64) -> Option<string.Str<@a>>`
- [`L967`](../../lib/std/ui_widget.zil#L967) `pub fn selected_item_id(self^) -> i64`
- [`L974`](../../lib/std/ui_widget.zil#L974) `pub fn visible_window(self^) -> (i64, i64)`
- [`L978`](../../lib/std/ui_widget.zil#L978) `pub fn visible_count(self^) -> i64`
- [`L982`](../../lib/std/ui_widget.zil#L982) `pub fn selected_index(self^) -> i64`
- [`L986`](../../lib/std/ui_widget.zil#L986) `pub fn scroll_offset(self^) -> i64`

**方法（`impl<@w> WidgetHost<@w>`，[`L1232`](../../lib/std/ui_widget.zil#L1232)）**

- [`L1233`](../../lib/std/ui_widget.zil#L1233) `pub fn new() -> WidgetHost<@w>`
- [`L1252`](../../lib/std/ui_widget.zil#L1252) `pub fn widget_count(self^) -> i64`
- [`L1256`](../../lib/std/ui_widget.zil#L1256) `pub fn paint_sort_runs(self^) -> i64`
- [`L1260`](../../lib/std/ui_widget.zil#L1260) `pub fn mark_dirty(self~, r: layout.Rect)`
- [`L1267`](../../lib/std/ui_widget.zil#L1267) `pub fn mark_all_dirty(self~, width: i64, height: i64)`
- [`L1274`](../../lib/std/ui_widget.zil#L1274) `pub fn has_dirty(self^) -> bool`
- [`L1372`](../../lib/std/ui_widget.zil#L1372) `pub fn mount_widget(self~, widget: dyn UiWidget<@w>@w) -> bool`
- [`L1410`](../../lib/std/ui_widget.zil#L1410) `pub fn set_widget_clip(self~, widget_id: i64, clip: layout.Rect) -> bool`
- [`L1428`](../../lib/std/ui_widget.zil#L1428) `pub fn clear_widget_clip(self~, widget_id: i64) -> bool`
- [`L1448`](../../lib/std/ui_widget.zil#L1448) `pub fn set_widget_enabled(self~, widget_id: i64, enabled: bool) -> bool`
- [`L1490`](../../lib/std/ui_widget.zil#L1490) `pub fn set_widget_z_index(self~, widget_id: i64, z_index: i32) -> bool`
- [`L1511`](../../lib/std/ui_widget.zil#L1511) `pub fn set_widget_bounds(self~, widget_id: i64, bounds: layout.Rect) -> bool`
- [`L1530`](../../lib/std/ui_widget.zil#L1530) `pub fn sync_hit_regions(self~)`
- [`L1535`](../../lib/std/ui_widget.zil#L1535) `pub fn unmount_widget(self~, widget_id: i64) -> bool`
- [`L1602`](../../lib/std/ui_widget.zil#L1602) `pub fn unmount_all(self~)`
- [`L1837`](../../lib/std/ui_widget.zil#L1837) `pub fn layout_stack( self~, bounds: layout.Rect, axis: layout.FlexAxis, gap: i64, cross_align: layout.Align, ) -> ()!layout.Error`
- [`L1902`](../../lib/std/ui_widget.zil#L1902) `pub fn layout_flex_items( self~, bounds: layout.Rect, axis: layout.FlexAxis, items: Vec<layout.FlexItem>, gap: i64, main_align: layout.Align, cross_align: layout.Align, ) -> ()!layout.Error`
- [`L1959`](../../lib/std/ui_widget.zil#L1959) `pub fn dispatch_event(self~, event: input.InputEvent) -> bool`
- [`L2229`](../../lib/std/ui_widget.zil#L2229) `pub fn route_scoped(host: WidgetHost<@w>@w, event: input.InputEvent) -> EventOutcome<@w> with sync`
- [`L2534`](../../lib/std/ui_widget.zil#L2534) `pub fn dispatch_scoped(host: WidgetHost<@w>@w, event: input.InputEvent) -> bool`
- [`L2540`](../../lib/std/ui_widget.zil#L2540) `pub fn paint(self~, clip_bounds: layout.Rect)`
- [`L2572`](../../lib/std/ui_widget.zil#L2572) `pub fn paint_dirty<@s>(self~, surface: raster.Surface~s, bg_color: raster.Color) -> i64`
- [`L2617`](../../lib/std/ui_widget.zil#L2617) `pub fn rasterize<@s>(self^, surface: raster.Surface~s) -> u64!raster.Error`

**公开函数**

- [`L119`](../../lib/std/ui_widget.zil#L119) `pub fn measure_widget<@w>(widget: #UiWidget<@w>^, available: Size) -> Size with sync`

**Trait 实现**

- [`L193`](../../lib/std/ui_widget.zil#L193) `impl<@w> UiWidget<@w> for ButtonWidget<@w>`
- [`L374`](../../lib/std/ui_widget.zil#L374) `impl<@w> UiWidget<@w> for CheckboxWidget<@w>`
- [`L688`](../../lib/std/ui_widget.zil#L688) `impl<@w> UiWidget<@w> for TextInputWidget<@w>`
- [`L1025`](../../lib/std/ui_widget.zil#L1025) `impl<@w> UiWidget<@w> for ListViewWidget<@w>`

## 其他核心模块

<a id="std-task"></a>
### `std.task`

源码：[`lib/std/task.zil`](../../lib/std/task.zil)。

**公开类型（Types / Resources / Packages / Enums）**

- [`L44`](../../lib/std/task.zil#L44) `pub struct Signal { fired: AtomicI32, }`
- [`L74`](../../lib/std/task.zil#L74) `pub struct Limit { avail: AtomicI64, }`
- [`L78`](../../lib/std/task.zil#L78) `pub struct Permit<@l> { limit: Limit^l, }`
- [`L166`](../../lib/std/task.zil#L166) `pub struct Chan<T> { slots: Vec<ChanSlot<T>>, cap: i64, mask: i64, is_pow2: bool, _pad0: [i64; 3], enq_pos: AtomicI64, _pad1: [i64; 7], deq_pos: AtomicI64, _pad2: [i64; 7], recv_waiters: AtomicI64, recv_epoch: AtomicI32, _pad3: [i64; 6], send_waiters: AtomicI64, send_epoch: AtomicI32, _pad4: [i64; 6], }`
- [`L630`](../../lib/std/task.zil#L630) `pub struct TaskSet<@s, T> { tasks: Vec<Task<@s, T>>, }`
- [`L746`](../../lib/std/task.zil#L746) `pub struct Mutex<T> { locked: AtomicI32, data: T, }`
- [`L751`](../../lib/std/task.zil#L751) `pub struct MutexGuard<@m, T> { release: AsyncLockRelease<@m>, data: T^m, }`

**方法（`impl Signal`，[`L48`](../../lib/std/task.zil#L48)）**

- [`L49`](../../lib/std/task.zil#L49) `pub fn new() -> Signal`
- [`L55`](../../lib/std/task.zil#L55) `pub fn fire(self^)`
- [`L60`](../../lib/std/task.zil#L60) `pub fn is_fired(self^) -> bool`
- [`L64`](../../lib/std/task.zil#L64) `pub fn wait(self^)`

**方法（`impl Limit`，[`L89`](../../lib/std/task.zil#L89)）**

- [`L90`](../../lib/std/task.zil#L90) `pub fn new(n: i64) -> Limit`
- [`L97`](../../lib/std/task.zil#L97) `pub fn available(self^) -> i64`
- [`L101`](../../lib/std/task.zil#L101) `pub fn try_take<@l>(self^l) -> Option<Permit<@l>>`
- [`L120`](../../lib/std/task.zil#L120) `pub fn take<@l>(self^l) -> Permit<@l>`

**方法（`impl<T> Chan<T>`，[`L184`](../../lib/std/task.zil#L184)）**

- [`L185`](../../lib/std/task.zil#L185) `pub fn new(capacity: i64) -> Chan<T>`
- [`L547`](../../lib/std/task.zil#L547) `pub fn try_send(self^, val: T) -> Option<T>`
- [`L557`](../../lib/std/task.zil#L557) `pub fn send(self^, val: T) -> bool`
- [`L566`](../../lib/std/task.zil#L566) `pub fn try_recv(self^) -> Option<T>`
- [`L576`](../../lib/std/task.zil#L576) `pub fn recv(self^) -> Option<T>`
- [`L585`](../../lib/std/task.zil#L585) `pub fn close(self^)`
- [`L609`](../../lib/std/task.zil#L609) `pub fn is_closed(self^) -> bool`
- [`L613`](../../lib/std/task.zil#L613) `pub fn len(self^) -> i64`

**方法（`impl<@s, T> TaskSet<@s, T>`，[`L634`](../../lib/std/task.zil#L634)）**

- [`L635`](../../lib/std/task.zil#L635) `pub fn new() -> TaskSet<@s, T>`
- [`L641`](../../lib/std/task.zil#L641) `pub fn len(self^) -> i64`
- [`L645`](../../lib/std/task.zil#L645) `pub fn is_empty(self^) -> bool`
- [`L649`](../../lib/std/task.zil#L649) `pub fn add(self~, t: Task<@s, T>)`
- [`L655`](../../lib/std/task.zil#L655) `pub fn next(self~) -> Option<T>`
- [`L690`](../../lib/std/task.zil#L690) `pub fn cancel_all(self~)`

**方法（`impl<@m, T> MutexGuard<@m, T>`，[`L756`](../../lib/std/task.zil#L756)）**

- [`L757`](../../lib/std/task.zil#L757) `pub fn get(self^) -> T^`
- [`L761`](../../lib/std/task.zil#L761) `pub fn get_mut(self~) -> T~`

**方法（`impl<T> Mutex<T>`，[`L770`](../../lib/std/task.zil#L770)）**

- [`L771`](../../lib/std/task.zil#L771) `pub fn new(value: T) -> Mutex<T>`
- [`L778`](../../lib/std/task.zil#L778) `pub fn try_lock<@m>(self^m) -> Option<MutexGuard<@m, T>>`
- [`L795`](../../lib/std/task.zil#L795) `pub fn lock<@m>(self^m) -> MutexGuard<@m, T>`

**公开函数**

- [`L11`](../../lib/std/task.zil#L11) `pub fn now_ns() -> u64`
- [`L17`](../../lib/std/task.zil#L17) `pub fn sleep_until_ns(deadline_ns: u64)`
- [`L22`](../../lib/std/task.zil#L22) `pub fn sleep_ns(ns: u64)`
- [`L28`](../../lib/std/task.zil#L28) `pub fn sleep_ms(ms: u64)`
- [`L33`](../../lib/std/task.zil#L33) `pub fn sleep(ms: u64)`
- [`L38`](../../lib/std/task.zil#L38) `pub fn sleep_until(deadline_ns: u64)`
- [`L705`](../../lib/std/task.zil#L705) `pub fn timeout_ns<T, F: Fn() -> T>(ns: u64, f: F) -> Option<T>`
- [`L714`](../../lib/std/task.zil#L714) `pub fn timeout_ms<T, F: Fn() -> T>(ms: u64, f: F) -> Option<T>`
- [`L719`](../../lib/std/task.zil#L719) `pub fn timeout<T, F: Fn() -> T>(ms: u64, f: F) -> Option<T>`
- [`L727`](../../lib/std/task.zil#L727) `pub fn try_join<A, B, E, FA: Fn() -> A!E, FB: Fn() -> B!E>(fa: FA, fb: FB) -> (A, B)!E`

**Trait 实现**

- [`L82`](../../lib/std/task.zil#L82) `impl<@l> Drop for Permit<@l>`
- [`L736`](../../lib/std/task.zil#L736) `impl<@m> Drop for AsyncLockRelease<@m>`

## Windows 平台模块（`lib/std/windows/`）

Windows 目标编译时，`std.env` / `std.float` / `std.fs` / `std.io` / `std.net` / `std.path` / `std.time` 的底层实现由下列 Win32/UCRT/Winsock2 模块提供，保持与跨平台接口契约一致。

<a id="std-windows-env"></a>
### `std.windows.env`

Windows 平台命令行与环境适配。源码：[`lib/std/windows/env.zil`](../../lib/std/windows/env.zil)。

**公开函数**

- [`L191`](../../lib/std/windows/env.zil#L191) `pub fn get(name: [u8]^) -> Option<Vec<u8>>`
- [`L206`](../../lib/std/windows/env.zil#L206) `pub fn current_dir() -> Vec<u8>!io.Error`
- [`L332`](../../lib/std/windows/env.zil#L332) `pub fn args() -> Vec<Vec<u8>>!io.Error`
- [`L338`](../../lib/std/windows/env.zil#L338) `pub fn arg_count() -> i64`
- [`L346`](../../lib/std/windows/env.zil#L346) `pub fn arg(index: i64) -> Option<Vec<u8>>`
- [`L371`](../../lib/std/windows/env.zil#L371) `pub fn exit(code: i32)`

<a id="std-windows-float"></a>
### `std.windows.float`

Windows 平台浮点文本解析与格式化适配。源码：[`lib/std/windows/float.zil`](../../lib/std/windows/float.zil)。

**公开类型（Types / Resources / Packages / Enums）**

- [`L13`](../../lib/std/windows/float.zil#L13) `pub enum Error { Empty, Invalid, Range, Allocation, Locale, Format, }`
- [`L14`](../../lib/std/windows/float.zil#L14) `pub struct Decimal { pub bytes: [u8; 64], pub len: i64, }`

**公开函数**

- [`L104`](../../lib/std/windows/float.zil#L104) `pub fn parse_f64(source: [u8]^) -> f64!Error`
- [`L128`](../../lib/std/windows/float.zil#L128) `pub fn parse_f32(source: [u8]^) -> f32!Error`
- [`L152`](../../lib/std/windows/float.zil#L152) `pub fn format_f64(value: f64) -> Decimal!Error`
- [`L163`](../../lib/std/windows/float.zil#L163) `pub fn format_f32(value: f32) -> Decimal!Error`

**Trait 实现**

- [`L17`](../../lib/std/windows/float.zil#L17) `impl Drop for Errno`
- [`L25`](../../lib/std/windows/float.zil#L25) `impl Drop for Locale`

<a id="std-windows-fs"></a>
### `std.windows.fs`

Windows Win32 Unicode (`*W`) 文件系统适配（`write_bytes*` 显式检查关闭；`StagedFile` / `create_staged_new` / `write_bytes_new*` 采用 `CreateFileW(CREATE_NEW, GENERIC_WRITE|DELETE, dwShareMode=0)` 独占句柄，未提交 Drop/`discard()` 仅通过 `SetFileInformationByHandle` 按打开句柄标记删除、绝不调用 `DeleteFileW`；若 `FileDispositionInfoEx` 与 `FileDispositionInfo` 两次按句柄处置均失败则无法承诺零残片，需感知清理错误时显式调用 `discard()`；`CloseHandle` 失败返回 `io.Error.CloseAfterPublish`）。源码：[`lib/std/windows/fs.zil`](../../lib/std/windows/fs.zil)。

**公开类型（Types / Resources / Packages / Enums）**

- [`L53`](../../lib/std/windows/fs.zil#L53) `pub enum RemoveError { InvalidPath, Allocation, InvalidResult, Remove, }`
- [`L54`](../../lib/std/windows/fs.zil#L54) `pub struct Metadata { pub size: i64, pub is_dir: bool, pub is_file: bool, }`
- [`L70`](../../lib/std/windows/fs.zil#L70) `pub struct StagedFile { h: c_handle, }`

**方法（`impl StagedFile`，[`L315`](../../lib/std/windows/fs.zil#L315)）**

- [`L319`](../../lib/std/windows/fs.zil#L319) `pub fn write_all(self: Self^, data: [u8]^) -> ()!io.Error`
- [`L341`](../../lib/std/windows/fs.zil#L341) `pub fn commit(self: Self) -> ()!io.Error`
- [`L357`](../../lib/std/windows/fs.zil#L357) `pub fn discard(self: Self) -> ()!io.Error`

**公开函数**

- [`L298`](../../lib/std/windows/fs.zil#L298) `pub fn read_to_bytes(path: [u8]^) -> Vec<u8>!io.Error`
- [`L304`](../../lib/std/windows/fs.zil#L304) `pub fn write_bytes(path: [u8]^, data: [u8]^) -> ()!io.Error`
- [`L374`](../../lib/std/windows/fs.zil#L374) `pub fn create_staged_new(path: [u8]^, mode: i32) -> StagedFile!io.Error`
- [`L409`](../../lib/std/windows/fs.zil#L409) `pub fn write_bytes_new_mode(path: [u8]^, data: [u8]^, mode: i32) -> ()!io.Error`
- [`L417`](../../lib/std/windows/fs.zil#L417) `pub fn write_bytes_new(path: [u8]^, data: [u8]^) -> ()!io.Error`
- [`L422`](../../lib/std/windows/fs.zil#L422) `pub fn exists(path: [u8]^) -> bool`
- [`L436`](../../lib/std/windows/fs.zil#L436) `pub fn remove_file(path: [u8]^) -> ()!RemoveError`
- [`L446`](../../lib/std/windows/fs.zil#L446) `pub fn metadata(path: [u8]^) -> Metadata!io.Error`
- [`L472`](../../lib/std/windows/fs.zil#L472) `pub fn is_dir(path: [u8]^) -> bool`
- [`L480`](../../lib/std/windows/fs.zil#L480) `pub fn is_file(path: [u8]^) -> bool`
- [`L488`](../../lib/std/windows/fs.zil#L488) `pub fn file_size(path: [u8]^) -> i64!io.Error`
- [`L494`](../../lib/std/windows/fs.zil#L494) `pub fn mkdir(path: [u8]^) -> ()!io.Error`
- [`L505`](../../lib/std/windows/fs.zil#L505) `pub fn mkdir_all(path: [u8]^) -> ()!io.Error`
- [`L540`](../../lib/std/windows/fs.zil#L540) `pub fn remove_dir(path: [u8]^) -> ()!io.Error`
- [`L550`](../../lib/std/windows/fs.zil#L550) `pub fn rename(from: [u8]^, to: [u8]^) -> ()!io.Error`
- [`L563`](../../lib/std/windows/fs.zil#L563) `pub fn read_dir(path: [u8]^) -> Vec<Vec<u8>>!io.Error`

**Trait 实现**

- [`L85`](../../lib/std/windows/fs.zil#L85) `impl Drop for StagedFile`
- [`L96`](../../lib/std/windows/fs.zil#L96) `impl Drop for FindHandle`

<a id="std-windows-io"></a>
### `std.windows.io`

Windows 平台基础 I/O、大块切片读（`read_into`/`read_to_end`）、64 位定位读（`ReadFile(OVERLAPPED)` `read_at`/`read_at_full`）与打开句柄大小查询（`GetFileSizeEx` `file_size`）适配。源码：[`lib/std/windows/io.zil`](../../lib/std/windows/io.zil)。

**公开类型（Types / Resources / Packages / Enums）**

- [`L29`](../../lib/std/windows/io.zil#L29) `pub enum Error { Duplicate, Open, InvalidPath, Capacity, Allocation, Read, Write, NoProgress, InvalidResult, AlreadyExists, Unsupported, CloseAfterPublish, }`
- [`L30`](../../lib/std/windows/io.zil#L30) `pub struct ReadResult { pub count: i64, pub eof: bool, }`
- [`L31`](../../lib/std/windows/io.zil#L31) `pub struct File { fd: i32, }`

**方法（`impl File`，[`L40`](../../lib/std/windows/io.zil#L40)）**

- [`L43`](../../lib/std/windows/io.zil#L43) `pub fn close(self: Self) -> ()!Error`

**公开函数**

- [`L57`](../../lib/std/windows/io.zil#L57) `pub fn duplicate(fd: i32) -> File!Error`
- [`L65`](../../lib/std/windows/io.zil#L65) `pub fn stdin() -> File!Error`
- [`L66`](../../lib/std/windows/io.zil#L66) `pub fn stdout() -> File!Error`
- [`L67`](../../lib/std/windows/io.zil#L67) `pub fn stderr() -> File!Error`
- [`L105`](../../lib/std/windows/io.zil#L105) `pub fn open_read(path: [u8]^) -> File!Error`
- [`L117`](../../lib/std/windows/io.zil#L117) `pub fn create_write(path: [u8]^, _mode: i32) -> File!Error`
- [`L132`](../../lib/std/windows/io.zil#L132) `pub fn create_new(path: [u8]^, mode: i32) -> File!Error`
- [`L155`](../../lib/std/windows/io.zil#L155) `pub fn empty_buffer() -> [u8; 64]`
- [`L178`](../../lib/std/windows/io.zil#L178) `pub fn read_into(file: File^, buffer: [u8]~) -> ReadResult!Error`
- [`L204`](../../lib/std/windows/io.zil#L204) `pub fn read_chunk(file: File^, buffer: [u8; 64]~) -> ReadResult!Error`
- [`L215`](../../lib/std/windows/io.zil#L215) `pub fn read_at(file: File^, offset: i64, buffer: [u8]~) -> ReadResult!Error`
- [`L252`](../../lib/std/windows/io.zil#L252) `pub fn read_at_full(file: File^, offset: i64, buffer: [u8]~) -> i64!Error`
- [`L271`](../../lib/std/windows/io.zil#L271) `pub fn file_size(file: File^) -> i64!Error`
- [`L284`](../../lib/std/windows/io.zil#L284) `pub fn read_to_end(file: File^, byte_limit: i64) -> Vec<u8>!Error`
- [`L370`](../../lib/std/windows/io.zil#L370) `pub fn write_all(file: File^, source: [u8]^) -> ()!Error`
- [`L374`](../../lib/std/windows/io.zil#L374) `pub fn print(bytes: [u8]^) -> ()!Error`
- [`L378`](../../lib/std/windows/io.zil#L378) `pub fn println(bytes: [u8]^) -> ()!Error`
- [`L383`](../../lib/std/windows/io.zil#L383) `pub fn eprint(bytes: [u8]^) -> ()!Error`
- [`L387`](../../lib/std/windows/io.zil#L387) `pub fn eprintln(bytes: [u8]^) -> ()!Error`
- [`L392`](../../lib/std/windows/io.zil#L392) `pub fn print_i64(value: i64) -> ()!Error`
- [`L413`](../../lib/std/windows/io.zil#L413) `pub fn println_i64(value: i64) -> ()!Error`
- [`L418`](../../lib/std/windows/io.zil#L418) `pub fn write_chunk(file: File^, buffer: [u8; 64]^, count: i64) -> i64!Error`

**Trait 实现**

- [`L32`](../../lib/std/windows/io.zil#L32) `impl Drop for File`

<a id="std-windows-net"></a>
### `std.windows.net`

Windows Winsock2 TCP 网络适配。源码：[`lib/std/windows/net.zil`](../../lib/std/windows/net.zil)。

**公开类型（Types / Resources / Packages / Enums）**

- [`L55`](../../lib/std/windows/net.zil#L55) `pub struct Ipv4Addr { pub a: u8, pub b: u8, pub c: u8, pub d: u8, }`
- [`L62`](../../lib/std/windows/net.zil#L62) `pub struct UdpRecv { pub len: i64, pub ip: Ipv4Addr, pub port: i32, }`
- [`L167`](../../lib/std/windows/net.zil#L167) `pub struct TcpStream { sock: i64, wsa_active: bool, }`
- [`L453`](../../lib/std/windows/net.zil#L453) `pub struct TcpListener { sock: i64, wsa_active: bool, }`
- [`L593`](../../lib/std/windows/net.zil#L593) `pub struct UdpSocket { sock: i64, wsa_active: bool, }`
- [`L762`](../../lib/std/windows/net.zil#L762) `pub struct NetBufReader { stream: TcpStream, block: [u8; 256], begin: i64, end: i64, eof: bool, }`

**方法（`impl TcpStream`，[`L276`](../../lib/std/windows/net.zil#L276)）**

- [`L277`](../../lib/std/windows/net.zil#L277) `pub fn connect(addr: Ipv4Addr, port: i32) -> TcpStream!io.Error`
- [`L320`](../../lib/std/windows/net.zil#L320) `pub fn close(self: TcpStream~) -> ()!io.Error`
- [`L342`](../../lib/std/windows/net.zil#L342) `pub fn read(self: TcpStream~, buf: [u8]~) -> i64!io.Error`
- [`L346`](../../lib/std/windows/net.zil#L346) `pub fn read_to_end(self: TcpStream~, byte_limit: i64) -> Vec<u8>!io.Error`
- [`L398`](../../lib/std/windows/net.zil#L398) `pub fn write(self: TcpStream~, data: [u8]^) -> i64!io.Error`
- [`L402`](../../lib/std/windows/net.zil#L402) `pub fn write_all(self: TcpStream~, data: [u8]^) -> ()!io.Error`
- [`L416`](../../lib/std/windows/net.zil#L416) `pub fn flush(self: TcpStream~) -> ()!io.Error`
- [`L423`](../../lib/std/windows/net.zil#L423) `pub fn set_nodelay(self: TcpStream~, enabled: bool) -> ()!io.Error`
- [`L439`](../../lib/std/windows/net.zil#L439) `pub fn shutdown_write(self: TcpStream~) -> ()!io.Error`

**方法（`impl TcpListener`，[`L473`](../../lib/std/windows/net.zil#L473)）**

- [`L474`](../../lib/std/windows/net.zil#L474) `pub fn bind(addr: Ipv4Addr, port: i32) -> TcpListener!io.Error`
- [`L511`](../../lib/std/windows/net.zil#L511) `pub fn local_port(self: TcpListener^) -> i32!io.Error`
- [`L525`](../../lib/std/windows/net.zil#L525) `pub fn accept(self: TcpListener^) -> TcpStream!io.Error`
- [`L570`](../../lib/std/windows/net.zil#L570) `pub fn close(self: TcpListener~) -> ()!io.Error`

**方法（`impl UdpSocket`，[`L613`](../../lib/std/windows/net.zil#L613)）**

- [`L614`](../../lib/std/windows/net.zil#L614) `pub fn bind(addr: Ipv4Addr, port: i32) -> UdpSocket!io.Error`
- [`L639`](../../lib/std/windows/net.zil#L639) `pub fn local_port(self: UdpSocket^) -> i32!io.Error`
- [`L653`](../../lib/std/windows/net.zil#L653) `pub fn send_to(self: UdpSocket^, data: [u8]^, addr: Ipv4Addr, port: i32) -> i64!io.Error`
- [`L694`](../../lib/std/windows/net.zil#L694) `pub fn recv_from(self: UdpSocket^, buf: [u8]~) -> UdpRecv!io.Error`
- [`L736`](../../lib/std/windows/net.zil#L736) `pub fn close(self: UdpSocket~) -> ()!io.Error`

**方法（`impl NetBufReader`，[`L780`](../../lib/std/windows/net.zil#L780)）**

- [`L781`](../../lib/std/windows/net.zil#L781) `pub fn buffered(self: NetBufReader^) -> i64 with sync`
- [`L785`](../../lib/std/windows/net.zil#L785) `pub fn into_inner(self: NetBufReader) -> TcpStream with sync`

**公开函数**

- [`L68`](../../lib/std/windows/net.zil#L68) `pub fn ipv4(a: u8, b: u8, c: u8, d: u8) -> Ipv4Addr`
- [`L72`](../../lib/std/windows/net.zil#L72) `pub fn localhost() -> Ipv4Addr`
- [`L770`](../../lib/std/windows/net.zil#L770) `pub fn buf_reader(stream: TcpStream) -> NetBufReader`

**Trait 实现**

- [`L172`](../../lib/std/windows/net.zil#L172) `impl Drop for TcpStream`
- [`L458`](../../lib/std/windows/net.zil#L458) `impl Drop for TcpListener`
- [`L598`](../../lib/std/windows/net.zil#L598) `impl Drop for UdpSocket`
- [`L790`](../../lib/std/windows/net.zil#L790) `impl buffered_io.BufSource for NetBufReader`

<a id="std-windows-path"></a>
### `std.windows.path`

Windows 路径分隔符与前缀处理。源码：[`lib/std/windows/path.zil`](../../lib/std/windows/path.zil)。

**公开函数**

- [`L67`](../../lib/std/windows/path.zil#L67) `pub fn join(base: [u8]^, child: [u8]^) -> Vec<u8>!io.Error`
- [`L108`](../../lib/std/windows/path.zil#L108) `pub fn file_name(path: [u8]^) -> [u8]^`
- [`L120`](../../lib/std/windows/path.zil#L120) `pub fn parent(path: [u8]^) -> [u8]^`
- [`L141`](../../lib/std/windows/path.zil#L141) `pub fn extension(path: [u8]^) -> [u8]^`
- [`L157`](../../lib/std/windows/path.zil#L157) `pub fn normalize(path: [u8]^) -> Vec<u8>!io.Error`

<a id="std-windows-time"></a>
### `std.windows.time`

Windows 高精度时钟适配。源码：[`lib/std/windows/time.zil`](../../lib/std/windows/time.zil)。

**公开函数**

- [`L7`](../../lib/std/windows/time.zil#L7) `pub fn monotonic_ns() -> u64`
- [`L27`](../../lib/std/windows/time.zil#L27) `pub fn sleep_ms(ms: u64)`
