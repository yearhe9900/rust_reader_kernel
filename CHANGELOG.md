# Changelog

本项目的所有重要变更都记录在此文件。

格式基于 [Keep a Changelog](https://keepachangelog.com/zh-CN/1.1.0/)，
版本号遵循 [语义化版本](https://semver.org/lang/zh-CN/)。

## [Unreleased]

**ABI 14 → 15**（**增量**：既有符号与语义不变，新增表格结构）：

- `Block::Table`：EPUB `<table>` 按行主序保留行列结构（`rows[r][c]` = 第 r 行
  第 c 格的行内序列），不再拍平成连续 Caption 段落。
- 部件流 JSON（`rrk_blocks_json`）新增 `"type":"table"` 块：`rows` 为格区间
  二维数组（与 `p`/`h` 同款 `[start,end]` / `["key"]` 编码），宿主可按行列
  渲染真表格。
- 扁平块 `PlainBlock::Table`：格文本拼接（格间 `\t`、行间 `\n`）进
  `search_text`（搜得到表里的字），`rows` 给出每格在拼接文本中的区间。
- 分页视图 v1：表格按段落行主序排版（读优先）；连续滚动主路径由宿主按
  行列渲染。内容缓存 codec 增表格标签（旧缓存自动失效重算）。

宿主侧：Dart 封装 `kRrkAbiVersion = 15`；`RkBlock` 增 `rows` 字段
（仅 `kind == "table"` 非空）。
C 头文件与预编译原生库必须同步升级。

**ABI 13 → 14**（**增量**：既有符号与语义不变，新增样式扩展/字体注册/选区矩形）：

- 新增 `rrk_style_set_para_spacing_em` / `rrk_style_set_letter_spacing` /
  `rrk_style_set_page_padding`（段落间距、字间距、页边距不再需要改排版出口签名）。
- 新增 `rrk_register_font_bytes`：宿主与内核加载同一份字体字节，消除
  Flutter/Parley 跨引擎字宽不一致。
- 新增 `rrk_rects_for_range`：章内 UTF-8 字节区间 → 页内高亮/选区矩形。
- `rrk_hit_test` JSON 增 `range` / `link` / `image`；`rrk_pages_json` 的页对象增
  `images`，run 对象增 `u`/`st`/`sup`/`sub` 样式位。
- 解析层：`<pre>` 保留原始空格/缩进/换行；`u/ins`、`s/strike/del`、`sup/sub`
  进入 `StyleFlags`；EPUB/MOBI 图片块自动补 `size_hint`。
- 大文件内容指纹改为稀疏采样（> 4 MiB：长度 + 头/中/尾各 64 KiB），
  `rrk_layout` RLAY schema 4、内容缓存 RRKM schema 3，旧缓存自动失效重算。
- `layout_pages_cached` 命中内容级缓存，避免重复解压清洗。

宿主侧：Dart 封装 `kRrkAbiVersion = 14`，新增 `RrkStyle` 间距/边距 setter、
`RrkEngine.registerFontBytes`、`RrkBook.hitTestInfo` / `rectsForRange`、
`openBookAsync` / `loadChapterAsync` / `pagesOfAsync`（Isolate）。
C 头文件与预编译原生库必须同步升级。

**ABI 12 → 13**（**破坏性**：四个排版出口签名改为只接样式/视口句柄）：

- `rrk_style_create` / `rrk_style_destroy` / `rrk_style_set_font_family` /
  `rrk_style_set_font_size` / `rrk_style_set_line_height` /
  `rrk_style_set_para_indent_em` / `rrk_style_set_align`
- `rrk_viewport_create` / `rrk_viewport_destroy` / `rrk_viewport_set_size` /
  `rrk_viewport_set_dpr`
- `rrk_pages_json` / `rrk_page_at` / `rrk_hit_test` / `rrk_prefetch`
  签名由「9 个排版参数」改为「(style, viewport) 两个句柄」

宿主侧：Dart 封装 `kRrkAbiVersion = 13`，新增 `RrkStyle` / `RrkViewport` 两个
不透明句柄类；`pagesOf` / `pageAt` / `hitTest` / `prefetch` 改为接句柄。
C 头文件与预编译原生库必须同步升级。

**ABI 11 → 12**（增量：新符号 `rrk_open_bytes` / `rrk_open_index_cache_configure` /
`rrk_cache_set_disk_limit`，既有符号与语义不变）：Dart 封装
（`kRrkAbiVersion = 12`）、C 头文件与预编译原生库必须同步升级。

批次 1 的三项是内部行为修复，布局与 open 索引缓存的 payload schema 未变；
但 `content_hash` 口径改变会让**已落盘的旧缓存自动失效重算一次**——
这是预期行为，无需宿主迁移。

**PDF 暂停、入口关闭**（核心能力下线，**无 ABI 变更**）：内核
`shared_registry()` 不再注册 `PdfAdapter`，inspect CLI 同步关闭——开 PDF 返回
`[1002] 无法识别的格式`，所有 PDF 能力（open / meta / toc / 页级视图 / 栅格化 /
资源封面）随之不可达。`rrk-pdf` crate 代码保留（**暂停非删除**），恢复时在
kernel `shared_registry()` 与 inspect `build_registry()` 重新 `register` 即可。
EPUB/TXT/MOBI/AZW3/CBZ 不受影响（CBZ 的 `as_paged()` 页级出口照常）。
CI 移除 `rrk-inspect fixtures/sample.pdf` 冒烟行。

### Added

- **内存开书（深审 B1）**：`rrk_open_bytes(data, len, name, name_len)` 把
  `ContentSource::Bytes` 暴露到 C ABI，解锁 Android `content://`/SAF、
  iOS security-scoped URL、网盘流、解密后字节等没有可用文件路径的接入场景。
  数据拷贝进内核自有 `Arc<[u8]>`，内核不持有宿主指针。路径与内存两个入口
  共用新的 `open_source` 内部函数，缓存口径 / 错误语义 / 句柄 generation
  逐字一致。Dart 侧 `RrkEngine.openBookBytes`；回归测试对拍 meta/章表并
  覆盖 name 省略。
- **open 索引缓存独立开关（深审 B4）**：`Kernel::open_index_cache()` 原先直接
  取 `content_cache` 的 store，导致关内容级缓存会连带关掉 open 索引、反之
  无法只开 open 索引。新增 `open_index_override` 三态（未配置 → 跟随旧行为、
  显式关闭、独立目录）与 `rrk_open_index_cache_configure`；**未配置的旧宿主
  行为不变**，`open_hits` 统计不受影响。Dart 侧 `configureOpenIndexCache`。
- **磁盘缓存配额（深审 B5）**：C2 原先只增不减（C1 早有 LRU + 保护窗口），
  用户改字号/转屏就产生新 key。新增 `rrk_cache::set_disk_limit`（进程级全局，
  0 = 关闭裁剪，默认零开销）与 `DiskStore::trim`（按 mtime 删最旧；跳过
  `.tmp` 中间文件；删除失败不致命），`save` 后惰性裁剪。用**新出口**
  `rrk_cache_set_disk_limit` 设置，不改 `rrk_cache_configure` 签名以免破 ABI。
  Dart 侧 `setCacheDiskLimit`。
- **Dart 启动时先查 ABI 再解析全部符号**：旧版原生库 + 新封装原先会在
  `_Bindings` 构造里因新符号不存在抛 `ArgumentError`；现在给出明确的
  `RrkException(1999, ABI 版本不匹配)`。
- **ABI 常量五处一致性门禁（深审 B3）**：`scripts/check-abi.sh` 比对
  `RRK_ABI_VERSION` / `kRrkAbiVersion` / `bindings/rrk.h` / CHANGELOG /
  ROADMAP，接在 CI 全量单测之前；漏同步即刻变红（`d40f59f` 曾漏过一次）。
- **规模化语料回归（深审 C4）**：`rrk-epub::corpus_scale` 用确定性生成的
  200 章 / 10 卷嵌套目录 / 逐章内链合成大书跑 `open → toc → 首中尾抽样
  load_chapter → 内链偏移与 UTF-8 边界对拍 → open 索引缓存往返 → 尾部改动
  失效`。有版权真书不入库；本地可用 `scripts/corpus_check.sh <书...>` 跑真书
  端到端，把书放进 `fixtures/corpus/`（已 gitignore）后 CI 也会自动执行。
- **模型变体普查（深审 C6）**：`Inline` / `Block` 新增无通配 `variant_name`；
  `rrk-layout::layout_inlines` 改穷举 `match`（行内图显式分支，不再被
  `if let` 静默丢弃）；新增单测钉住「每个变体至少被一条降维管线消费」。
- **按需读取抽象（深审 B1 ②，批次 5，无 ABI 变更）**：新增 `rrk-source` crate，
  定义 `ByteSource` trait（`len` + `read_at`）与两个实现——`FileSource`
  （`seek+read` 定位读，路径源不再 `std::fs::read` 整包入堆）与 `MemSource`
  （切片零拷贝）。`ContentSource::to_source()` 把路径/内存源统一转成按需源；
  `ContentSource::content_fingerprint()` 改走**流式**全量哈希——峰值内存只有
  1 MiB 块，与整包哈希**同值**（路径/内存源共享缓存键）。`ZipArchive` 从持有
  整包 `Arc<[u8]>` 改为**只驻留中央目录**，条目数据按需 `read_at` + inflate
  （读完即弃）。EPUB/CBZ 改走此路径：实测 37 MiB CBZ 开书 RSS 增量从 ≈100%
  （整包驻留）降到 0.72%（272 KiB），**约 137× 下降**；2GB CBZ 不再 OOM。
  **TXT 迁到此 IO 路径**（`to_source()` + 流式 `content_fingerprint`）——但 TXT
  解码必须全文驻留，故稳定态内存不变（= 解码后 text），价值在统一 IO/哈希口径
  （哈希峰值 1 MiB、路径/内存源共享缓存键）而非内存下降。
  **MOBI 深改 `MobiContainer` 按需持 `ByteSource`**：`parse::parse(src)` 只驻留
  header 字段，`record()` 改按偏移从源读、读完即弃，原始字节（含资源记录）不再
  整包驻留——实测 23 MiB 书开书 RSS 从 ≈200%（原始字节+装配全文双份）降到
  ≈100%（仅装配全文供章切片），**约 50% 下降**；AZW3 同理（209%→109%）。
  新增多个回归：按需读不整包拉取、路径/内存源指纹同值、路径/内存开书内容一致、
  计数源证明「开书+读 1 条」请求量远小于整包。

### Changed

- **`rrk_buf_free(ptr, len)` 的 `len` 不再参与释放（深审 C2）**：内核在数据区
  前自带 8 字节 header 记录长度，宿主传错/传 0/传旧值都不再造成错误布局释放
  （UB）。C 签名不变、Dart 侧不变，参数保留仅为源码兼容。
- **排版器池按空闲槽调度（深审 C3）**：从轮转起点 `try_lock` 找空闲槽，全忙
  才排队；旧实现按调用次数取模，两个请求落到同槽仍串行。
- **全 workspace 取锁统一 `rrk_model::lock_recover`（深审 C1）**：清掉 16 处
  `.lock().unwrap()`（含测试模块），新增源码扫描测试禁止回潮；`CONTRIBUTING`
  明确写清 **panic clippy 红线只作用于 `rrk-ffi`**，CI 另加全 workspace clippy
  （不启用 FFI 专属红线），消除门禁口径歧义。
- **`ContentSource::read_all` 降级为「整包驻留，仅小文件用」（批次 5）**：
  大文件（尤其 CBZ）必须由 `to_source()` + 按需读替代，否则整包入堆 OOM；
  `read_all` 调用点加 ⚠️ 注释。EPUB/CBZ/TXT/MOBI 已迁 `to_source()` 路径
  （TXT 解码仍需全文；MOBI 深改按需读，不再整包驻留）；PDF 暂保留整包
  （顺序扫全文件，留待后续批次）。

### Fixed

- **内容版本指纹全量化（深审 A1）**：`BookMeta::content_hash` 原先只取文件
  前 1MB（EPUB 更极端：只取 OPF 前 64KB），而它同时是内容级缓存与五格式
  open 索引磁盘缓存的 key → 修改书后半部分正文后重开会命中旧章表/旧章文本，
  用户读到旧内容。现由 `rrk_format::content_fingerprint`（全量字节 + 长度前缀）
  统一产出，EPUB/CBZ 也走同一口径（**不用** zip 中央目录 CRC：脏书可能不填或
  不更新 CRC，会把「改正文但指纹不变」带回来）。新增 3 个回归测试：尾部字节
  改动、长度歧义、「OPF 逐字节不变只改正文 → 指纹变且旧索引不命中」。
- **hit_test 不再返回非法 UTF-8 边界（深审 A2）**：`run_offset_at` 按字节比例
  插值会落在中文 3 字节 / emoji 4 字节字符中间，宿主拿去切字符串即 panic
  （被 guard 兜成 2001）。现经内容级缓存三段式取章文本，把落点向下吸附到
  `char boundary`；纯函数口径与 C ABI 均不变。新增中文/emoji 回归用例。
  这是过渡方案：RLAY 带 cluster 边界数组后可去掉这次载章。
- **EPUB/MOBI 正文首行缩进生效（深审 A3）**：`clean_xhtml` 的 flush 原先恒
  `indent:false`，默认 `para_indent_em=2.0` 对 EPUB/MOBI 是摆设（只有 TXT/PDF
  靠启发式猜出的块生效）。现正文块 `<p>/div/section/article` 带 `indent:true`，
  列表/引用/代码/表格不带；`<br>` 与行内 `<img>` 切出的后续段自动不重复缩进。
  不动 `Block` 模型（段落语义角色的彻底解留待 ABI 版本窗口）。

验证：`cargo test --workspace` 全绿（Unreleased 累计新增 16 个回归测试：
内存开书对拍 / 磁盘配额裁剪 / open 索引开关解绑 / 配额出口可调用 /
缓冲长度自记（2 例）/ 忙槽跳过 / 锁纪律与红线声明扫描（2 例）/
模型变体普查 / 200 章规模化语料 / 按需读不整包拉取 / 计数源证明按需读 /
路径-内存源指纹同值（2 例：EPUB+CBZ）/ 路径-内存开书内容一致（EPUB+CBZ））；
FFI clippy 红线、全 workspace clippy、`cbindgen --verify` 头文件漂移校验、
`dart analyze`、`bash scripts/check-abi.sh` 全部通过；`dart run example/smoke.dart`
在 Windows 上用 TXT / EPUB / CBZ 三种样张走通全链路，含 ABI 13 句柄 API
（`RrkStyle`/`RrkViewport` setter 与 `hitTest` 不载章）。`scripts/corpus_check.sh`
另在 7.1MB / 1152 章真实 EPUB 与本地生成的 37 MiB / 60 页大 CBZ 上实跑首 / 中 /
尾章抽样通过；`rrk-inspect --mem` 实测大 CBZ 开书 RSS 增量仅 272 KiB（占书 0.72%）。

## [0.4.0] - 2026-11-04

**ABI 10 → 11**（增量：新符号 `rrk_layout_cancel_book`，既有符号/语义不变）：
按书取消（多窗口不误杀）、并发契约加固（句柄 generation、锁中毒自恢复、
重活出锁）。Dart 封装（`kRrkAbiVersion = 11`）与预编译原生库必须同步升级。
另含：体验冲刺三批（PDF/EPUB/MOBI 目录与中文正确性）、渲染正确性第三批、
畸形输入加固、open 索引磁盘缓存、FFI panic 红线门禁与排版金样基建。

### Added

- **体验冲刺第一批（PDF/EPUB 目录正确性）**：PDF outline 递归 /First（两级
  书签不再压平）、命名 Dest（/Dests 字典与 /Names→/Dests 名字树，含数组
  Dest 页引用 resolve 后永远不命中的既有 bug）、/Encrypt 双路检测报
  UnsupportedFormat（与 EPUB DRM/MOBI 加密同口径）；EPUB nav 只吃
  epub:type="toc"，landmarks/page-list 不再混进目录。新增 3 个回归测试。

- **体验冲刺第二批（PDF 中文与 Form XObject）**：/Encoding→/Differences
  解码（code 重设语法 + 字形名→Unicode：uniXXXX/uXXXX + AGL 常用子集；
  解码顺序 ToUnicode → Differences → BOM → latin1）修中文乱码；Form
  XObject 递归在文本抽取层与光栅层双双落地（/Matrix 并 CTM、/Resources
  父级继承、q/Q 状态存取，深度上限 8）——包在 Form 里的页眉页脚不再整段
  缺失。新增 2 个回归测试。

- **体验冲刺第三批（MOBI/KF8 目录）**：EXTH 121 → NCX（DTB navMap）解析，
  navPoint 嵌套保留目录树深度、条目按 open 序输出；content src 支持
  `text.xhtml#0000000123` 锚点与整体纯数字两种形态；目录构建优先级
  NCX → filepos 回退（MOBI6）。此前 KF8/AZW3 书基本无目录。新增 2 个
  回归测试。

- **章级/页级缓存持久化扩展（ROADMAP）**：open 索引按内容 key 持久化——
  open 期重建的索引（EPUB entries+toc_raw / MOBI spans+章表+目录 / CBZ 页表+
  尺寸表 / PDF 页面表+章表+目录 / TXT 章表）落盘，重开命中免重建（免分章扫描、
  nav/NCX 解析、标题回填/正文前缀探测、页面树遍历、逐页尺寸头探测）：
  1. `rrk-format`：`IndexCache` 缓存句柄契约（缓存句柄下沉 adapter）+
     `FormatAdapter::open_cached`（新适配器方法带缓存入参，默认回退无缓存
     `open`）+ `NullIndexCache` / `MemIndexCache`（嵌入方/测试用）；
  2. `rrk-cache`：`CacheKind` 新增 `OpenEpub/OpenMobi/OpenCbz/OpenPdf/OpenTxt`；
  3. 五格式适配器各自 open 索引编解码（`rrk_model::payload` 共用写端/读端，
     自带 magic+schema，损坏/升级自动丢弃重算；载入前可信校验：EPUB 对拍
     spine href 序、CBZ 对拍 zip 条目存在性、PDF 对拍页源对象解析、MOBI/TXT
     对拍范围与文本/ spans 对齐）；
  4. `rrk-kernel`：`open` 自动走 C2 磁盘层（open 索引一次性使用，不占 C1 内存
     LRU）；`ContentCacheStats` 新增 `open_hits/open_misses`；
  5. `rrk-ffi`：`rrk_content_cache_stats` / `rrk_stats` JSON 增 `"open"` 命中段
     （additive，ABI 不变）。

  验证：cargo test --workspace 全绿（新增五格式缓存命中/损坏重建回环 +
  跨内核实例磁盘命中端到端测试）。

- **FFI 红线机器门禁**：`rrk-ffi` 生产代码 clippy 级禁用 `unwrap`/`expect`/
  `panic!`（`cfg_attr(not(test), deny(...))`）+ CI clippy 红线步；源码扫描回归
  测试 `every_ffi_export_is_guarded` 逐出口校验 catch_unwind 兜底——新增出口
  漏兜底即红；`guard_catches_panic_to_2001` 固化 panic → 2001 语义。

- **排版金样（golden）测试**：`rrk-layout` 新增确定性排版回归面——
  `Layouter::with_font_context`（注入 `FontContext`，可禁系统字体）+ 仓内
  金样字体 `tests/fonts/RRKGoldenSans.otf`（Noto Sans SC 子集 + OFL 改名，
  73 KB）；6 组用例（中文主排/中西文混排/边界样张 × 样式/视口）以人类可读
  文本金样固化断行、分页、游程坐标，升级 parley/调断行参数时 diff 即排版
  真相变化；`RRK_GOLDEN_BLESS=1` 再生成；用例内含纯函数口径对拍（同输入
  两次排版必须全等）。

### Fixed

- **渲染/排版正确性第三批（深审报告 §三）：用户每天看得见的问题**：
  1. **bold/italic 恒 false**（`rrk-layout`）：排版产物 `TextRun.bold/italic`
     原本硬编码 false——宿主按 flag 渲染字重失效，且与 parley 按 bold 计量
     不一致→字宽错位；现从排版 span 表逐字节覆盖回填（parley 的 Run 不暴露
     样式，用已知输入 span 判定，确定无歧义）；
  2. **`<meta>/<link>` 未闭合 → 整章静默丢弃**（`rrk-markup`）：非自闭合
     `<meta …>`（真实 EPUB/MOBI 常见写法）会永久开启 skip 栈，后续正文全丢
     （用户看到空章）——meta/link 是空元素，不再进 skip 栈；
  3. **行内标签边界空格丢失**（`rrk-markup`）：`Hello <em>world</em>` →
     "Helloworld" 英文书粘词——跨标签的段中空白归一为单个空格保留（段首
     仍不产生前导空格，CJK 无影响）；
  4. **ruby 注音混入正文**（`rrk-markup`）：`<ruby>漢<rt>かん</rt></ruby>`
     → "漢かん" 日文书硬伤——rt/rp 进 skip 栈只丢注音、保留基字；
  5. **hit_test 硬编码字宽**（`rrk-ffi`）：20px/字 + 3 字节/字——西文与非
     默认字号下选区落点全错；`TextRun` 新增 `width`（parley advance，
     RLAY schema 1→2，v1 旧缓存自动丢弃重算），定位改按真实 run 宽比例
     插值（纯函数抽取 + 单测钉住）；y 越界从静默返回 (0,0) 改为钳到末行、
     x 越右缘钳到行末；
  6. **demo 绘制字体不一致**（`flutter_reader`）：排版按所选字体断行、
     绘制用默认字体→切字体后行宽错位——fontFamily 贯通到绘制层。

  验证：新增 7 个回归测试（三红转绿口径），cargo test --workspace 全绿。

- **FFI 并发契约加固第二批（深审报告 §二）**：四处「App 一开多线程/多窗口
  就踩」的雷全部拆除，每个修复都先有确定性复现测试（红）后转回归（绿）：
  1. **panic → 锁中毒 → 引擎永久瘫痪**：内核锁/缓存锁/排版器锁/检索与 BM25
     会话锁全部改 `lock_recover`（`PoisonError::into_inner` 自恢复）——一次被
     2001 拦截的 panic 不再把引擎锁死；
  2. **书句柄 ABA**：句柄表加 generation（高 32 位）——关 A 开 B 复用槽位时
     旧句柄必报 `InvalidParam`，不再静默指向他书（落实契约文档 §3 承诺）；
  3. **全局取消令牌**：单个 `LAYOUT_CANCEL` + 起点 `swap(false)` 改为
     「在飞布局登记 + per-request `Arc<AtomicBool>`」——布局 B 的启动不再吞掉
     对 A 的取消；新增 `rrk_layout_cancel_book(handle)`（v11 增量 ABI，按书
     取消不误杀其它窗口）；`rrk_layout_cancel` 保持取消全部语义；
  4. **重活在全局内核锁内**：`rrk_open` / `rrk_load_chapter` /
     `rrk_search_chapter` 改「锁内取书源/查缓存 → 锁外干重活 → 锁内回填」
     三段式（内核新增 `open_index_cache`/`register_book`/`chapter_lookup`/
     `chapter_store` 与 `rrk_search::search_chapter_once`，issue #14 done 语义
     同源不变）——载章/开书/检索期间其它 FFI 调用（含取消）不再被阻塞。

  ABI v10 → v11（增量：新符号 `rrk_layout_cancel_book`，既有符号/语义不变）；
  头文件与 **Dart 封装常量 `kRrkAbiVersion` 已同步 11**；契约文档同步（句柄 generation、
  中毒自恢复、取消语义、锁范围表）；新增 9 个回归/时序测试，全工作区
  32 测试单元全绿。

- **畸形输入加固第一批（深审报告 §一）：MOBI 三连 + PDF 流闸 + ObjStm 死循环**，
  全部与「panic 不穿 ABI」红线对齐（abort/OOM/爆栈同样穿 `catch_unwind`）：
  1. **MOBI 头越界 panic**（`parse.rs`）：record0 只校验前 24 字节却直读到偏移
     240——扩展字段改 `opt32` 缺省读取（短头脏书按 0），封面偏移加法改饱和；
  2. **HUFF/CDIC 偏移表越界 panic**（`huffcdic.rs`）：`code_bits`/`total_entries`
     不可信——条目数夹紧到偏移表实际容量；
  3. **HUFF/CDIC 解压炸弹 + 递归爆栈**：单次 unpack 输出预算 32MB + 词典展开
     深度上限 64 层 + `assemble_text` 全书解压总量闸 256MB，超限报错而非 OOM；
  4. **PDF 流解码无输出上限**（`objects.rs`）：Flate/RunLength/LZW 全部改限长
     解码（新增 `decode_stream_limited` 可注入上限），与 zip 层 512MB 口径一致；
  5. **ObjStm 合并挂死**：`/N` 负数 `as usize` 变 `usize::MAX`，而 `parse_object`
     在 EOF 返回 `Ok(Null)` 不报错——夹紧 + 无进展即退出，另补偏移越界跳过；
  6. **MOBI 书名尾部 NUL**：真实书 `titleLength` 常含 `\0`，现剔除后再交 UI。

  测试/语料：`fuzz/seed-corpus/format_open/seed.mobi`（首个 MOBI 种子，之前
  `BOOKMOBI` 魔数纯变异几乎到不了解析面）+ `fuzz_seed_opens` 端到端回归 +
  6 个新增单测（短 record0 / 封面饱和 / CDIC 夹紧 / 深度上限 / 输出预算 /
  流上限 / ObjStm 负 N）；cargo test --workspace 32 单元全绿。

- **issue #14（bug）**：`Kernel::search_chapter` 的 `SearchPage.done` 恒 false
  （聚合循环未拷出内层 done）。修复采用 issue 备选方案 2（优于推荐方案 1）：
  `done = 扫描确实完成`——真正扫完为 true（含无命中章），命中被 maxHits
  截断时保持 false（契约字段如实告知结果不完整，调用方可增大上限重调——
  同步 API 下这不是死路）；三种语义均有自测钉住；Dart 文档同步。

- **FFI 红线加固（panic 不穿 C ABI）**：4 个未兜底出口（`rrk_abi_version` /
  `rrk_last_error_code` / `rrk_book_kind` / `rrk_layout_cancel`）统一接
  `guard`/`guard_val` 兜底；4 处内联 `catch_unwind`（`rrk_open` /
  `rrk_search_open` / `rrk_bm25_open` / `rrk_bm25_load`）收敛到同一
  `guard_val`；panic 记录路径自身再套 `catch_unwind`（线程退出期 TLS 二次
  panic 不得穿 ABI）。

## [0.3.0] - 2026-10-28

**ABI 8 → 10**：v8 = 稳定错误码/内容级缓存（issue #11、#12）；v9 = blocks
部件流等接入面扩充；v10 = `rrk_load_headings`（issue #13）。Dart 封装
（`kRrkAbiVersion = 10`）与预编译原生库必须同步升级。另含：fuzz 六轮实锤
的解析器防御加固系列（txt/markup/pdf/zip）、CI 基建（bench/fuzz/cbindgen/
GPG 签名 Release）与本地 fuzz 工具链落地。

### Fixed

- **fuzz pdf_open OOM 收官（CI 实锤，230 字节输入 → 24GiB realloc / 3GiB pixmap）**：
  1. Parser 三层防死循环：数组分支与 dict key/value 分支在“解析未推进游标”时
     强制前进一字节（根因：非法分隔符 `>` 处容错返回 Null 不报错不推进，
     循环无限压入 → Vec 无限增长）；关键字分支空词同样前进
  2. 光栅像素上限前置：Pixmap 尺寸（宽被 target 钳住但高 = page_h×scale 无界）
     超 1 亿像素直接 ResourceLimit 拒绝——原兕底只在真分配失败时触发，
     大内存机器上 3GB 分配会“成功”然后耗尽内存
  3. decode_image_rgba 尺寸防御（u32 乘法溢出 + 上限），超限回空向量由调用方跳图
  - 回归用例嵌入完整崩溃输入（fuzz_oom_huge_pixmap_rejected）
  4. **防御回打（CI 种子语料二轮命中）**：上条的防御性 `pos += 1` 可把游标推过
     末尾，dict 循环 `data[pos..]` 裸切片越界 panic（123 字节截断输入）——
     防御推进全部钳到 len + 四处裸切片改 `.get(..)` 安全访问；回归用例
     fuzz_crash_dict_slice_oob_terminated
  5. **循环页面树栈溢出（CI 三轮命中）**：Page 节点自带自指 `/Kids` 时
     walk_pages 无限递归——页面树深度上限 64 截断（真实文档树深≤十几层）；
     回归用例 fuzz_stackoverflow_page_tree_cycle_terminated
  6. **分支循环树超时（CI 四轮命中）**：自指 Pages + 宽 Kids 数组在 64 层深度内
     节点访问量指数爆炸——深度上限不足以约束总访问量；walk_pages 三重限制
     （深度 64 / 总访问 100 万 / 页数 10 万，同 pdfium·mupdf 口径）；
     回归用例 fuzz_timeout_branching_cycle_tree_terminated（含 10s 时限断言）
  7. **本地带种子 fuzz 收官（257 万次 ASAN 执行全净）**：
     - walk_pages 加**已访问对象号 memo**（主防线）——循环树退化为 O(对象数)：
       同类超时输入 79ms → 92µs，垃圾页 29682 → 2；预算收紧 20 万/5 万作兜底
     - rrk-zip 解压炸弹：头部虚报 uncomp_size 不再当预分配大小（预分配按流
       大小推导，deflate 比上界 1032:1）+ 解压输出 512MB 上限；1.7KB 输入
       诱导 OOM → 73µs 拒绝；回归用例 lying_uncomp_size_does_not_overalloc
     - 本地实测：五个 fuzz 目标 × 300s 全量种子扫描（257 万次 ASAN 执行）零命中

### Added

- **issue #13（无 TOC 书的章标题）**：
  1. **首选落地**：EPUB 无 nav/NCX 时，open 期用「限流前缀（64KB）+ 同一条
     清洗管线」提取正文首个**最小级**标题回填 `ChapterEntry.title`（不全量
     inflate；前缀内无标题回 None 由宿主回落占位）；有目录的书不受影响
     （backfill 只填空缺）。
  2. **轻量出口**：`rrk_load_headings`（JSON `[{"level","text"}]`）+
     `Kernel::chapter_headings` + Dart `loadHeadings`——走章内容级缓存，命中
     免解析；宿主的临时 `_resolvePlaceholderTitles` 逐章扫描可换到这里。
  3. **h 块排除**：v9 部件流已按 `type` 区分块型，宿主直接过滤 `type=="h"`
     即可（无需内核删块——块流保持完整，偏移坐标系不变）。
  - ABI 9 → 10；配套测试：TOC-less 回填/无标题回 None/有目录不覆盖/kernel
    标题块出口（含 CBZ 图片章空表）。

## [0.2.0] - 2026-10-28

**ABI 7 → 9**：本版含两轮破坏性变更（v8 = 稳定错误码/内容级缓存，v9 = blocks
部件流），Dart 封装（`kRrkAbiVersion = 9`）与预编译原生库必须同步升级。

### Changed

- **ABI 8 → 9（宿主必须同步升级原生库与 Dart 封装）**：
  1. **blocks JSON 改部件流**：`rrk_load_chapter` / `rrk_load_page_json` 的
     blocks 不再内嵌正文——文本给章文本的字节区间 `[start,end]`、行内图片给
     `["key"]`，宿主按序拼接（图片位插 `\u{FFFC}key\u{FFFC}`），与旧格式
     逐字节一致（rrk-model `block_parts_reconstruct_flatten_text` 单测钉死）；
     大章跨 FFI 带宽减半（实测样张 blocks 46B）；Dart 绑定已按字节区间重建。
  2. **排版器池**：`min(可用并行度, 4)` 台 parley FontContext 轮转取用，
     并行排版吞吐随池叠加（线程安全矩阵已更新）。

### Added

- **PDF 渲染深化**：图像 XObject 文档级解码缓存（同一图跨页/跨 Do 只
  inflate+解码一次，96MB 上限整表回收）；裁剪相交限定在路径包围盒内
  （免全页逐字节 min）。
- **cbindgen 接入**：`cbindgen.toml` + `bindings/rrk.h` 改为生成产物
  （文档注释从 Rust 源带入）；CI 新增 `cbindgen --verify` 漂移校验与
  `gcc -fsyntax-only` 头文件语法检查。
- **Release 自动化**：`.github/workflows/release.yml`——打 tag（v*）自动
  三平台构建 + SHA256SUMS + 附加到 GitHub Release（签名仍需证书托管，见 ROADMAP）。
- **FFI 出口基准 bench_ffi**（bench 盲区）：经 C ABI 实测载章/部件流体量/
  缓存命中/PDF 光栅化/stats，已挂 CI bench job。
- **Release GPG 签名**：release.yml 支持对 `SHA256SUMS.txt` 做 GPG 分离签名
  （仓库 Secrets 配 `GPG_PRIVATE_KEY`/`GPG_PASSPHRASE`，可选 `GPG_KEY_ID`；
  未配置自动跳过）；README 新增「Release 产物与验证」（宿主验证三步）。

- **清单剩余项批次（第三方接入面收尾）**：
  1. **轻量单章搜索**：`SearchSession::open_chapter`（与全书会话同源的扫描/坐标/
     snippet）+ `Kernel::search_chapter`（同步扫完不注册会话）+
     `rrk_search_chapter` + Dart `searchChapter`（`maxHits=0` 默认上限 1000）。
  2. **图片缩略图一条龙**：`rrk_image::thumbnail`（解码 → 等比缩 max_edge → RGBA；
     AVIF/HEIC 明确 1002、损坏 1003）+ `rrk_image_thumbnail` + Dart
     `RrkImage.thumbnail`；`image` 依赖转正式（与 workspace 同 feature 集）。
  3. **排版可取消**：`Layouter::layout_cancellable`（块粒度检查，Cancelled=1005）+
     `rrk_layout_cancel`（起点消费陈旧置位，无进行中布局时调用无副作用）+
     Dart `RrkEngine.cancelLayout`（任意线程可调）。
  4. **观测 API**：`rrk_stats`（open_books/searches/indexes/布局缓存 hits·misses/
     内容缓存计数）+ Dart `RrkEngine.statsJson`。
  5. **ROADMAP 文档**（docs/ROADMAP.md）：明确不做清单（DRM/PDF 表单签名/固定版式
     EPUB/Media Overlays/TTS 分句/内核落盘/闭源依赖）及理由、待办、语义承诺。
  6. **Bench 盲区补全 + CI 护栏**：`bench_markup`（1MB 合成 XHTML：tokenize 3.7ms /
     clean 7.8ms 实测）与 `bench_search`（全书/单章搜索 + BM25 构建）两个基准
     example，宽松预算断言；CI 新增 `bench` job（含 P1 排版判据）。
  7. **Fuzz（cargo-fuzz）**：`fuzz/` 独立包、5 个目标（zip_parse / format_open /
     markup_clean / image_probe / pdf_open，均带输入上界与契约断言）；CI 新增
     `fuzz` job（nightly + cargo-fuzz，每目标 90s，崩溃样例上传 artifact）。

- **第三方接入面批次（ABI 8 追加，符号只增）**：
  1. **进度 API**：`rrk_progress_of` / `rrk_locate`（kernel 同步提供）——按章权重的
     估算口径，供进度条与跨设备同步；Dart `progressOf/locateByPercent`。
  2. **UTF-16 偏移映射**：`rrk_map_offsets`（批量、单趟、代理对安全，方向可选）——
     Dart/JS/Java/Swift 字符串索引皆 UTF-16，标注/选区必经；Dart `mapOffsets`。
  3. **选区取文**：`rrk_slice_text`（夹到字符边界，免整章拉回）；Dart `sliceText`。
  4. **C 头文件 `bindings/rrk.h`**（38 个导出手工同步）与
     **《FFI 调用约定与线程安全》契约文档**（缓冲所有权 / 错误模型 / 线程安全
     矩阵 / 坐标系速查），README 文档索引已挂。
  5. **图片格式缺口修复（CBZ 白名单 vs 解码能力不对齐）**：`image` 启用纯 Rust
     `tiff` 解码 feature；`rrk-image` 头部探测新增 TIFF（IFD0）与 AVIF/HEIC
     （ISO-BMFF `ispe`）——这三类页尺寸不再为 0；`render_page` 对内核不可解码的
     AVIF/HEIC 明确报 UnsupportedFormat（1002，宿主回落模式 A 取原始字节），
     不再混入 CorruptData；`ImageFormat` 新增 Tiff/Avif/Heic（码值 5/6/7 只增）。
  - 验证：cargo test --workspace 119 通过；dart analyze 无问题；release DLL +
    Dart 端到端：进度往返、UTF-16 映射代理对往返、选区夹取、命中统计均正确。

- **稳定错误码透出 FFI（issue #11，ABI 7 → 8）**：新增 `rrk_last_error_code() -> u32`，
  返回与 `rrk_last_error()` 消息同源的 `RrkErrorKind::code()`（1001–1999 只增不改，
  panic=2001，0=尚无记录）；Dart 封装同步（`_lastError` 不再硬编码 1001），
  码值表写入 README。宿主可按码映射文案，不再对消息做字符串匹配。
- **内容级解析结果缓存（issue #12，ABI 8）**：`rrk-cache` 新增内容级 key
  （`CacheKey::content(content_hash, kind)`，kind = Toc / ChapterText / TxtOutline，
  style/viewport 恒 0）；`rrk-kernel` 新增 `toc_cached / chapters_cached /
  load_chapter_cached`（payload 为自研紧凑二进制，magic+schema 自校验，损坏自动
  重算）与命中统计（`content_cache_stats`）；FFI 暴露
  `rrk_content_cache_configure` / `rrk_content_cache_stats`，`rrk_toc_json` /
  `rrk_chapters_json` / `rrk_load_chapter` 自动走缓存——命中即免 inflate+清洗+分块，
  同文件重开命中磁盘、内容 hash 变了整本失效（与宿主原 Dart 三层缓存的
  mtime/size 判据等价，宿主侧 `structureCache/txtOutlineCache/chapterTextCache`
  可正式下线）。
- **全链路性能批次（`perf(core)` 6105ab1）**：FFI 锁范围收敛（排版/光栅/载章出锁）、
  page_at/hit_test/prefetch 直连结构化数据免整章 JSON、CBZ 开书限流读头、
  EPUB 章清洗 LRU、清洗层零拷贝（`Token<'a>`）、搜索免折叠副本、BM25 扁平 CSR、
  PDF 字体跨页缓存等（详见提交说明）。

### Fixed

- **CBZ 页表口径与宿主基线对齐（issue #10）**：`CbzBook::parse` 的页收集改为
  归一化 → 过滤 → 去重 → 自然序，四条对齐宿主 `CbzSource`：
  1. **条目名先归一化**（`\`→`/`、去 `./` 与前导 `/`、压 `//`、处理 `..`、去尾 `/`），
     过滤与 `chapters()` 的 `href` 都用归一化名；
  2. **过滤垃圾条目**：`__MACOSX/`（任意层级，Finder 压缩的 CBZ 必带
     `__MACOSX/._page1.jpg`）与 basename 以 `.` 开头的隐藏文件；
  3. **扩展名白名单补全**（`png,jpeg,jpg,jpe,gif,bmp,webp,apng,tif,tiff,avif,heic`）——
     原白名单缺 `.tif`/`.heic`/`.jpe`/`.apng`，这类页此前被内核**整页丢弃**（用户可见回归）；
  4. **大小写撞名去重**（`Page1.jpg` 与 `page1.jpg` 只收 zip 物理序首件），
     `natural_cmp` 改大小写不敏感 + 数值相同则前导零少者在前（`p7.jpg` < `p007.jpg`）。
  - 新增 `mime_of_name`：`tif/tiff → image/tiff`、`avif → image/avif`、`heic → image/heic`
    （此前一律回退 `image/jpeg`）。宿主侧适配层的临时过滤/重排可简化为纯透传。
  - 7 项 fixture 用例（自建最小 stored zip，不引新依赖）：白名单 / 垃圾过滤 / 去重 /
    排序 / 归一化 / 端到端页表。

## [0.1.2] - 2026-10-23

**ABI 6 → 7**：Dart 封装（`kRrkAbiVersion = 7`）与预编译原生库必须同步升级
（6 = 图像出口，7 = 检索/索引出口）。

### Added

- **检索与索引（issue #9）**：新增 `rrk-search` crate + 内核会话表 + FFI/Dart 出口。
  - **全书搜索**（`SearchSession`）：句柄级会话、**拉模式分块**（宿主按批取命中，
    进度随批返回 `scanned/total`）、`cancel` 置原子标志即真停（无后台线程、内存随
    引用释放）；每次只持有一章的扁平块，跨 FFI 只传批次小结构。
  - **BM25 索引**（`Bm25Builder`/`Bm25`）：以句柄为输入逐章投喂（`step` 分批、可随时
    放弃），产出**自描述序列化字节**（magic `RRKI` + LEB128 varint postings），
    内核不写盘；`Bm25::decode`/`rrk_bm25_load` 支持宿主落盘后跨启动复用。
  - **文本真值**：两者统一消费 `flatten_blocks_spans`（与 FFI `blocks_json` 同源），
    保证「搜到的 = 读到的」；`rrk-search::search_text` 去掉行内图片标记后喂索引。
  - **偏移坐标系**：命中偏移 = `ChapterContent.text` 的 UTF-8 字节偏移，与目录锚点
    (`TocNode.anchor`)、内链 (`link_ranges`)、进度 (`SemanticPos`) 同一坐标系；
    `rrk_model::PlainTextBlock::to_source` 负责「段落文本偏移 → 章正文偏移」回映。
  - **分词**：CJK 连续段取 bigram（单字退化为 unigram）、西文/数字按词块，
    仅做 ASCII 大小写折叠（不改变字节长度，故偏移映射不受影响）。
  - FFI：`rrk_search_open/next/cancel`、`rrk_bm25_open/load/step/pull/query/close`；
    Dart：`RrkBook.search()`/`buildIndex()`、`RrkSearchSession`、`RrkBm25Index`
    （含 `pullAll` 分块拉取与 `load` 往返）。
  - CLI：`rrk-inspect --search <词>` / `--bm25 <词>`。

- **图像工具（issue #8）**：新增 `rrk-image` crate，把宿主侧的纯字节图像算法下沉内核。
  - `rrk_image::dimensions`：**只读文件头**取尺寸 + 格式（PNG IHDR / JPEG SOFn 段链 /
    GIF / BMP `BITMAPINFOHEADER`·`BITMAPCOREHEADER` / WebP `VP8X`·`VP8 `·`VP8L`），
    不解码像素、畸形输入返回 `None`；CBZ 页尺寸表与本接口共用同一份实现（`rrk-cbz`
    原私有头解析已删除）。
  - `rrk_image::encode_png_bgra`：BGRA 位图 → PNG。逐行 BGRA→RGBA 后直接 deflate，
    **不分配整幅 RGBA 中间缓冲**（1080×1440 页位图峰值额外内存 ≈ 一行）；CRC32 自算，
    只产出字节不写盘。
  - FFI：`rrk_image_dimensions` / `rrk_encode_png_bgra`（位图缓冲零拷贝入参）；
    Dart：`RrkImage.dimensions` / `encodePngFromBgra`（含 `…Ptr` 零拷贝变体）。

## [0.1.1] - 2026-10-22

修复 GitHub issue #1–#7。**ABI 2 → 5**：Dart 封装（`kRrkAbiVersion = 5`）与预编译原生库必须同步升级。

### Added

- `BookMeta.description`：EPUB `dc:description` / MOBI EXTH 103·104（空白折叠、4000 字符截断）。
- `ChapterContent.link_ranges`：正文内链「文本区间 → href」；EPUB href 归一化为包内绝对路径并保留 `#frag`。
- `rrk_model::flatten_blocks`：块树 → 宿主段落的唯一降维口径（引用块摊平、分割线丢弃、行内图片以 `\u{FFFC}<key>\u{FFFC}` 内嵌）。
- 目录树：`TocNode.children` 保留 nav `<ol>/<li>` 与 NCX `navPoint` 嵌套；`TocNode.anchor` 惰性解析为章内字节偏移。
- 封面回退：EPUB 显式封面 → spine 首文档首图 → manifest 首个 `image/*`；MOBI EXTH 201 缺失时按图片魔数扫描资源记录。
- `BookKind`（Text / ImageGallery / Paged）+ `BookSource::as_paged`：CBZ/PDF 经统一句柄接入；
  FFI 新增 `rrk_book_kind` / `rrk_page_count` / `rrk_load_page_json` / `rrk_load_resource`。
- Dart：`BookMeta.description`、`ChapterContent.links`、`TocNode.anchor`、
  `RrkBook.kind/pageCount/loadPage/loadResource` 与 `PagedPage`。

### Fixed

- TXT：GBK 正文被 `chardetng` 在 64KB 采样窗口误判为 `windows-1252`，正文解成 `ÕâÐ©` 类拉丁乱码。
- 排版：`para_indent_em` / `align` 未被引擎消费——首行缩进在几何模式下丢失、对齐设置不生效；`align` 新增两端对齐。
- 封面：无显式封面的书 `cover()` 返回 `None`。
- 目录：层级被压平、`anchor` 恒 `None`、`fragment` 被丢弃。
- 内容出口：宿主桥与 `rrk-ffi` 重复实现「块 → 文本」映射，模型演进需多处同步。

## [0.1.0] - 2026-10-22

首个公开版本：六格式解析 → 高性能排版 → 双模式渲染 → FFI/Dart/Flutter 全链路。

### Added

- **统一数据模型**（`rrk-model`）：`BookMeta/ChapterEntry/ChapterContent(Block,Inline)/
  TocNode/LayoutPage/RenderResult`，解析与渲染分权；RLAY 布局二进制编解码（schema 校验）。
- **格式适配框架**（`rrk-format`）：`FormatAdapter` 嗅探注册表 + `BookSource`（重排）+
  `PagedSource`（页级）双契约。
- **格式适配器**：
  - `rrk-txt`：编码检测（chardetng/encoding_rs）+ 流式分章；
  - `rrk-epub`：自研 zip 随机读（`rrk-zip`）+ OPF/NCX + 清洗白名单（`rrk-markup`）；
  - `rrk-mobi`：自研 PalmDOC LZ77 + HUFF/CDIC 解压，MOBI/AZW3 全支持；
  - `rrk-pdf`：自研 L1 文本抽取/重排（对象扫描表 + ObjStm、五种流过滤器、
    文本算子、ToUnicode CMap、outline）+ L2 光栅（tiny-skia：路径/图像/CID 字形/
    裁剪/ExtGState 透明度/sh 渐变）；
  - `rrk-cbz`：数字自然序页索引、图片直出位图。
- **排版内核**（`rrk-layout`）：parley 引擎（测量/断行/BiDi/分页），纯函数布局、
  跨块分页、语义坐标单调；引擎对照基准（parley 13ms vs cosmic-text 261ms）。
- **缓存框架**（`rrk-cache`）：三要素 key、内存 LRU（保护窗口）、磁盘落盘
  （原子写 + 校验和 + 损坏隔离）；已接入 FFI 产品链路（命中免排版）。
- **内核与桥接**：`rrk-kernel` 书架/句柄/生命周期；`rrk-ffi` C ABI v2
  （open/meta/toc/chapters/load_chapter/pages_json/page_at/hit_test/prefetch/
  render_page/cache_configure）；`bindings/dart/rrk_reader` Dart 封装。
- **Flutter 阅读页 demo**（`demo/flutter_reader`）：几何自绘（PageView + run 定位）、
  字号/字体切换、进度保存恢复、PDF 原版页位图模式、Semantics 可访问性。
- **工具与工程**：`rrk-inspect` CLI 诊断工具；`fixtures/` 公开测试样本；
  GitHub Actions CI（单测 + Dart/Flutter 检查 + 三平台预编译产物）；
  性能基准报告（docs/性能-排版与解析基准.md）。

### Changed

- 排版引擎选型经基准数据终审锁定 parley（方案 §4.2）。
- 字体策略定案：重排类一律系统字体栈，书内嵌字体仅固定版式保真使用。

### Fixed

- 多行段落基线双重叠加导致坠行重叠（parley 累计坐标 → 行内基线换算）。
- PDF 对象扫描在二进制上下文误做 UTF-8 校验导致「无 Catalog」。
- CID 字体（Type0）字形取自 DescendantFonts 的 FontFile2；混合 gid 策略
  （ToUnicode→cmap 优先，CID→CIDToGIDMap 兜底）使中文上屏。

[Unreleased]: https://github.com/yearhe9900/rust_reader_kernel/compare/v0.4.0...HEAD
[0.4.0]: https://github.com/yearhe9900/rust_reader_kernel/releases/tag/v0.4.0
[0.3.0]: https://github.com/yearhe9900/rust_reader_kernel/releases/tag/v0.3.0
[0.2.0]: https://github.com/yearhe9900/rust_reader_kernel/releases/tag/v0.2.0
[0.1.2]: https://github.com/yearhe9900/rust_reader_kernel/releases/tag/v0.1.2
[0.1.1]: https://github.com/yearhe9900/rust_reader_kernel/releases/tag/v0.1.1
[0.1.0]: https://github.com/yearhe9900/rust_reader_kernel/releases/tag/v0.1.0
