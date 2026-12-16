//! rrk-ffi：C ABI 边界（方案 §5，Dart/Flutter 调用面）。
//!
//! 纪律（方案 §0.3-3 / §5.3）：
//! - **句柄化**：跨边界只传 `u64` 句柄与 `(ptr, len)` 缓冲，不传引用；
//! - **panic 不跨界**：全部 `catch_unwind`，内部错误转错误码；
//! - **错误传递**：函数返回 0 = 成功，非 0 = `RrkErrorKind` 错误码（+2001 = panic），
//!   详情走 `rrk_last_error`（线程局部）；
//! - **缓冲所有权**：内核分配、Dart 用完必须 `rrk_buf_free` 释放。
//!
//! 结构化数据（meta/toc/章节/块）以 JSON 字符串缓冲传递（自研转义，零新增依赖）；
//! 大块正文走原始 UTF-8 缓冲（零拷贝语义）。

// 红线（panic 不穿 C ABI）：生产代码禁 `unwrap`/`expect`/`panic!`，所有出口
// 一律 `guard`/`guard_val` 兜底。机器门禁双保险：
// 1. clippy deny（测试目标除外）；2. 源码扫描测试 `every_ffi_export_is_guarded`。
#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]

use std::cell::RefCell;
use std::fmt::Write as _;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use rrk_kernel::{shared_registry, Kernel, OpenIndexStore};

/// 书句柄（0 = 非法）。本地定义（与 `rrk_kernel::BookHandle` 透明等价）：
/// cbindgen `parse_deps=false` 看不到依赖 crate 里的别名，必须在本 crate 可见。
pub type BookHandle = u64;
/// 检索会话句柄（0 = 非法）。
pub type SearchId = u64;
/// BM25 索引会话句柄（0 = 非法）。
pub type IndexId = u64;
use rrk_model::{
    lock_recover, Block, BookMeta, ChapterEntry, LinkRange, PagedContent, ResourceKey, RrkError,
    RrkErrorKind, TocNode,
};

/// ABI 版本号（Dart 启动校验；只增不改语义）。
/// v8 = `rrk_last_error_code` / `rrk_content_cache_*`（issue #11、#12）；
/// v9 = blocks JSON 改**部件流**（文本区间+图片 key，不再内嵌正文）+
///      `rrk_search_chapter` / `rrk_image_thumbnail` / `rrk_layout_cancel` /
///      `rrk_stats` / 进度与坐标 API / 排版器池（并行排版）；
/// v10 = `rrk_load_headings`（issue #13：章标题块轻量出口，另 EPUB 无 TOC 书
///       open 期自动回填首个最小级标题）；
/// v11 = `rrk_layout_cancel_book`（按书取消在飞排版；并发契约加固：per-request
///       取消令牌、句柄 generation 防 ABA、锁中毒自恢复、重活出锁）；
/// v12 = `rrk_open_bytes`（内存开书）/ `rrk_open_index_cache_configure`
///       （open 索引缓存独立开关）/ `rrk_cache_set_disk_limit`（磁盘配额）；
/// v13 = 排版参数句柄化（`rrk_style_*` / `rrk_viewport_*`，四个排版出口
///       只接 style/viewport 句柄）+ blocks JSON 增语义角色；
/// v14 = 样式扩展（段落间距/字间距/页边距 setter）+ 字体字节注册 +
///       选区矩形 `rrk_rects_for_range` + hit_test 增 link/image 命中 +
///       pages JSON 增 images / 行内样式位。
pub const RRK_ABI_VERSION: u32 = 15;

/// panic 被捕获时的错误码。
pub const ERR_PANIC: u32 = 2001;

static KERNEL: Mutex<Option<Kernel>> = Mutex::new(None);
static REGISTERED_FONTS: OnceLock<Mutex<Vec<Vec<u8>>>> = OnceLock::new();

fn registered_fonts_list() -> &'static Mutex<Vec<Vec<u8>>> {
    REGISTERED_FONTS.get_or_init(|| Mutex::new(Vec::new()))
}

fn layout_pool() -> &'static [Mutex<Option<rrk_layout::Layouter>>] {
    static POOL: OnceLock<Vec<Mutex<Option<rrk_layout::Layouter>>>> = OnceLock::new();
    POOL.get_or_init(|| {
        let n = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(2)
            .min(4);
        (0..n).map(|_| Mutex::new(None)).collect()
    })
}

fn new_layouter_with_fonts() -> rrk_layout::Layouter {
    let mut l = rrk_layout::Layouter::new();
    let fonts = lock_recover(registered_fonts_list());
    for f in fonts.iter() {
        l.register_font_bytes(f.clone());
    }
    l
}

/// 排版器池（ROADMAP：多窗口并行排版）：每台独立 parley FontContext，
/// 惰性创建（每台 FontContext 数 MB，不预热）；池大小 = min(可用并行度, 4)。
///
/// 深审 C3：旧实现按调用次数取模轮转，而整章排版是**持槽锁跑完**的，
/// 两个请求落到同槽仍串行。现在从轮转起点开始 `try_lock` 找空闲槽，
/// 全忙才回退到起点排队（不自旋、不饿死；起点每次推进避免固定抢 0 号）。
fn acquire_layouter() -> MutexGuard<'static, Option<rrk_layout::Layouter>> {
    static RR: AtomicUsize = AtomicUsize::new(0);
    let pool = layout_pool();
    let start = RR.fetch_add(1, Ordering::Relaxed) % pool.len();
    acquire_free_slot(pool, start)
}

/// 从 `start` 起环形找第一个空闲槽（中毒槽就地恢复，不跳过）；全忙才阻塞。
fn acquire_free_slot<'a, T>(pool: &'a [Mutex<T>], start: usize) -> MutexGuard<'a, T> {
    debug_assert!(!pool.is_empty(), "排版器池至少 1 槽");
    for i in 0..pool.len() {
        let idx = (start + i) % pool.len();
        match pool[idx].try_lock() {
            Ok(g) => return g,
            Err(std::sync::TryLockError::Poisoned(p)) => return p.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => {}
        }
    }
    lock_recover(&pool[start % pool.len()])
}
/// 排版取消令牌：每次布局请求独立一个（同一请求 = 同一 `Arc`）。
///
/// 深审 §二.3：原实现是单个全局 `AtomicBool` + 布局起点 `swap(false)`
/// 消费，两个后果：布局 B 的启动会吞掉对在飞布局 A 的取消；
/// `rrk_layout_cancel` 无差别误杀所有在飞布局。改为「登记 + 独立令牌」：
/// 取消只置位登记在册的令牌，另一请求的启动不再影响别人。
type CancelToken = Arc<AtomicBool>;

/// 在飞布局登记表：(书句柄, 令牌)。
static LAYOUTS_ACTIVE: Mutex<Vec<(BookHandle, CancelToken)>> = Mutex::new(Vec::new());

/// 在飞布局登记（RAII：构造入表、drop 出表，panic 路径也不泄漏）。
/// 句柄随登记项存于 `LAYOUTS_ACTIVE`（scoped 取消按它匹配），本体只持令牌。
struct LayoutRun {
    token: CancelToken,
}

impl LayoutRun {
    fn begin(handle: BookHandle) -> Self {
        let token = CancelToken::new(AtomicBool::new(false));
        lock_recover(&LAYOUTS_ACTIVE).push((handle, token.clone()));
        Self { token }
    }
}

impl Drop for LayoutRun {
    fn drop(&mut self) {
        let mut v = lock_recover(&LAYOUTS_ACTIVE);
        v.retain(|(_, t)| !Arc::ptr_eq(t, &self.token));
    }
}
/// 排版布局缓存命中/未命中计数（`rrk_stats` 可观测性用）。
static LAYOUT_HITS: AtomicU64 = AtomicU64::new(0);
static LAYOUT_MISSES: AtomicU64 = AtomicU64::new(0);
/// 三要素缓存（C1 内存 LRU + C2 磁盘；`rrk_cache_configure` 后启用）。
static CACHE: Mutex<Option<(rrk_cache::DiskStore, rrk_cache::MemoryCache)>> = Mutex::new(None);

thread_local! {
    /// 最近一次错误：稳定错误码（0 = 尚无记录） + 消息。
    static LAST_ERROR: RefCell<(u32, String)> = RefCell::new((0, String::new()));
}

fn set_last_error(code: u32, msg: impl Into<String>) {
    LAST_ERROR.with(|e| *e.borrow_mut() = (code, msg.into()));
}

fn with_kernel<T>(f: impl FnOnce(&mut Kernel) -> Result<T, u32>) -> Result<T, u32> {
    let mut guard = lock_recover(&KERNEL);
    let kernel = guard.get_or_insert_with(Kernel::new);
    f(kernel)
}

fn set_err(e: RrkError, code: u32) -> u32 {
    set_last_error(code, e.to_string());
    code
}

fn set_kind(e: RrkError) -> u32 {
    let code = e.kind.code();
    set_err(e, code)
}

/// panic 记录：自身必须不 panic——线程退出期 TLS 访问可能二次 panic，
/// 二次 panic 绝不能穿 ABI，故再套一层 `catch_unwind` 吞掉。
fn record_panic() {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        set_last_error(ERR_PANIC, "内部 panic（已拦截）");
    }));
}

/// 任意返回值的统一 panic 兜底：panic → `fallback` + 2001 + 线程局部错误。
fn guard_val<T>(fallback: T, f: impl FnOnce() -> T) -> T {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(v) => v,
        Err(_) => {
            record_panic();
            fallback
        }
    }
}

/// 统一 panic 兜底（u32 出口）：任何 panic → 2001 + 线程局部错误。
fn guard(f: impl FnOnce() -> Result<u32, u32>) -> u32 {
    guard_val(ERR_PANIC, || f().unwrap_or_else(|code| code))
}

/// 统一 panic 兜底（u64 出口：句柄类）。句柄出口的失败约定是 **0 = 无效**
/// （错误详情仍经 `rrk_last_error` 取），故 panic 兜底也返回 0。
fn guard_handle(f: impl FnOnce() -> Result<u64, u32>) -> u64 {
    guard_val(0u64, || match f() {
        Ok(v) => v,
        Err(code) => {
            // 错误码已由 set_kind 写入 LAST_ERROR；句柄出口返回 0 表示无效
            let _ = code;
            0
        }
    })
}

// ---------------------------------------------------------------------------
// 缓冲管理
// ---------------------------------------------------------------------------

/// 自记长度缓冲的 header 字节数：紧跟 `u64` 小端的数据长度。
///
/// 深审 C2：原实现释放时靠宿主回传的 `len` 重建 `Box<[u8]>`，len 传错即
/// UB（内核无法防御）。现在把长度写在数据区前，`rrk_buf_free` 自己读回来，
/// 宿主传的 `len` 降级为**仅为源码兼容保留的忽略参数**。
const BUF_HEADER: usize = 8;

fn alloc_buf(bytes: Vec<u8>) -> (*mut u8, usize) {
    let len = bytes.len();
    let mut boxed: Box<[u8]> = vec![0u8; BUF_HEADER + len].into_boxed_slice();
    boxed[..BUF_HEADER].copy_from_slice(&(len as u64).to_le_bytes());
    boxed[BUF_HEADER..].copy_from_slice(&bytes);
    let base = Box::into_raw(boxed) as *mut u8;
    // wrapping_add 是安全的裸指针算术（不越界：boxed 长度 = HEADER + len）
    (base.wrapping_add(BUF_HEADER), len)
}

unsafe fn write_buf(bytes: Vec<u8>, out_ptr: *mut *mut u8, out_len: *mut usize) {
    let (p, n) = alloc_buf(bytes);
    *out_ptr = p;
    *out_len = n;
}

/// 释放内核分配的缓冲（Dart 侧用完必调）。
///
/// `ptr` 必须是本内核 `alloc_buf` 返回的数据区指针；`len` **被忽略**（保留
/// 参数只为不破 C ABI / 旧宿主源码兼容），长度由 ptr 前置 header 自记。
/// `rrk_buf_free(NULL, _)` 仍为安全空操作。
#[no_mangle]
pub unsafe extern "C" fn rrk_buf_free(ptr: *mut u8, len: usize) {
    let _ = len; // 仅为不破 C 签名 / 旧宿主源码兼容而保留
    if ptr.is_null() {
        return;
    }
    let _ = catch_unwind(AssertUnwindSafe(|| {
        let base = ptr.wrapping_sub(BUF_HEADER);
        let mut head = [0u8; BUF_HEADER];
        std::ptr::copy_nonoverlapping(base, head.as_mut_ptr(), BUF_HEADER);
        let len = u64::from_le_bytes(head) as usize;
        let Some(total) = BUF_HEADER.checked_add(len) else {
            return;
        };
        let raw = std::ptr::slice_from_raw_parts_mut(base, total);
        drop(Box::from_raw(raw));
    }));
}

/// 返回 ABI 版本号。
#[no_mangle]
pub extern "C" fn rrk_abi_version() -> u32 {
    // 即使纯常量出口也统一兜底：不留「此出口不必包」的例外，审计口径一刀切。
    guard(|| Ok(RRK_ABI_VERSION))
}

/// 取最近一次错误信息（UTF-8；调用方负责 `rrk_buf_free`）。
#[no_mangle]
pub unsafe extern "C" fn rrk_last_error(out_ptr: *mut *mut u8, out_len: *mut usize) -> u32 {
    guard(|| {
        if out_ptr.is_null() || out_len.is_null() {
            return Err(set_kind(RrkError::invalid("空指针")));
        }
        let msg = LAST_ERROR.with(|e| e.borrow().1.clone());
        write_buf(msg.into_bytes(), out_ptr, out_len);
        Ok(0)
    })
}

/// 取最近一次错误的**稳定错误码**（issue #11）：`RrkErrorKind::code()`
/// （1001–1999，只增不改，码值表见 README）；panic = 2001；0 = 本线程尚无错误。
/// 与 `rrk_last_error` 的消息来自同一次错误（设置时一并写入）。
#[no_mangle]
pub extern "C" fn rrk_last_error_code() -> u32 {
    // TLS 访问在线程退出期可能 panic，同样兜底。
    guard(|| Ok(LAST_ERROR.with(|e| e.borrow().0)))
}

// ---------------------------------------------------------------------------
// JSON 序列化（自研转义，零依赖）
// ---------------------------------------------------------------------------

/// JSON 字符串体转义：按「下一个需转义字符」批量拷安全段（旧实现逐字符
/// push，长文本慢且碎；控制字符仍逐个生成 \u00XX）。
fn esc(s: &str, out: &mut String) {
    let mut start = 0usize;
    for (pos, c) in s.char_indices() {
        let repl: &str = match c {
            '"' => "\\\"",
            '\\' => "\\\\",
            '\n' => "\\n",
            '\r' => "\\r",
            '\t' => "\\t",
            c if (c as u32) < 0x20 => {
                if pos > start {
                    out.push_str(&s[start..pos]);
                }
                let _ = write!(out, "\\u{:04x}", c as u32);
                start = pos + c.len_utf8();
                continue;
            }
            _ => continue,
        };
        if pos > start {
            out.push_str(&s[start..pos]);
        }
        out.push_str(repl);
        start = pos + c.len_utf8();
    }
    if start < s.len() {
        out.push_str(&s[start..]);
    }
}

fn json_str(s: &str, out: &mut String) {
    out.push('"');
    esc(s, out);
    out.push('"');
}

fn meta_json(meta: &BookMeta) -> Vec<u8> {
    let mut s = String::with_capacity(256);
    s.push_str("{\"title\":");
    json_str(&meta.title, &mut s);
    s.push_str(",\"authors\":[");
    for (i, a) in meta.authors.iter().enumerate() {
        if i > 0 {
            s.push(',');
        }
        json_str(a, &mut s);
    }
    s.push_str("],\"language\":");
    match &meta.language {
        Some(l) => json_str(l, &mut s),
        None => s.push_str("null"),
    }
    s.push_str(",\"description\":");
    match &meta.description {
        Some(d) => json_str(d, &mut s),
        None => s.push_str("null"),
    }
    s.push_str(",\"format\":");
    json_str(&meta.format.to_string(), &mut s);
    s.push_str(",\"contentHash\":\"");
    let _ = write!(s, "{:016x}\"}}", meta.content_hash);
    s.into_bytes()
}

/// 内链区间 → JSON（`[{"start","end","href"}]`）。
fn links_json(links: &[LinkRange]) -> Vec<u8> {
    let mut s = String::with_capacity(32 * links.len().max(1));
    s.push('[');
    for (i, l) in links.iter().enumerate() {
        if i > 0 {
            s.push(',');
        }
        s.push_str(&format!(
            "{{\"start\":{},\"end\":{},\"href\":",
            l.range.start, l.range.end
        ));
        json_str(&l.href, &mut s);
        s.push('}');
    }
    s.push(']');
    s.into_bytes()
}

/// 页内容 → JSON（图片页给 key/mime，文本页给 text/blocks）。
fn paged_json(content: &PagedContent) -> Vec<u8> {
    match content {
        PagedContent::Image(res) => {
            let mut s = String::with_capacity(128);
            s.push_str("{\"kind\":\"image\",\"key\":");
            json_str(&res.key.0, &mut s);
            s.push_str(",\"mime\":");
            json_str(&res.mime, &mut s);
            s.push('}');
            s.into_bytes()
        }
        PagedContent::Text(c) => {
            let blocks = blocks_json(&c.text, &c.blocks);
            let mut s = String::with_capacity(256 + c.text.len());
            s.push_str("{\"kind\":\"text\",\"text\":");
            json_str(&c.text, &mut s);
            s.push_str(",\"blocks\":");
            s.push_str(&String::from_utf8_lossy(&blocks));
            s.push('}');
            s.into_bytes()
        }
    }
}

fn toc_json(nodes: &[TocNode]) -> Vec<u8> {
    let mut s = String::with_capacity(256 * nodes.len().max(1));
    write_toc(nodes, &mut s);
    s.into_bytes()
}

/// 递归写目录 JSON（旧实现每层先序列化到独立 Vec 再 from_utf8_lossy 拷进父串：
/// 整棵子树被复制一次；现直写同一 String）。
fn write_toc(nodes: &[TocNode], s: &mut String) {
    s.push('[');
    for (i, n) in nodes.iter().enumerate() {
        if i > 0 {
            s.push(',');
        }
        s.push_str("{\"title\":");
        json_str(&n.title, s);
        s.push_str(",\"chapter\":");
        let _ = write!(s, "{}", n.chapter);
        s.push_str(",\"anchor\":");
        match n.anchor {
            Some(a) => {
                let _ = write!(s, "{a}");
            }
            None => s.push_str("null"),
        }
        s.push_str(",\"children\":");
        write_toc(&n.children, s);
        s.push('}');
    }
    s.push(']');
}

fn chapters_json(entries: &[ChapterEntry]) -> Vec<u8> {
    let mut s = String::with_capacity(256 * entries.len().max(1));
    s.push('[');
    for (i, e) in entries.iter().enumerate() {
        if i > 0 {
            s.push(',');
        }
        s.push_str(&format!("{{\"id\":{},\"title\":", e.id));
        match &e.title {
            Some(t) => json_str(t, &mut s),
            None => s.push_str("null"),
        }
        s.push_str(",\"href\":");
        json_str(&e.href, &mut s);
        s.push_str(&format!(
            ",\"charLen\":{},\"byteStart\":{},\"byteEnd\":{},\"part\":{},\"kind\":\"{}\"}}",
            e.char_len,
            e.byte_range.0,
            e.byte_range.1,
            e.part,
            match e.kind {
                rrk_model::ChapterKind::Text => "text",
                rrk_model::ChapterKind::ImageGallery => "image",
            }
        ));
    }
    s.push(']');
    s.into_bytes()
}

/// 块树 → JSON（**部件流**，v9 起）：文本给章文本的字节区间、行内图片给 key，
/// 不再内嵌正文——正文只跨 FFI 一次，大章带宽减半。宿主按序拼接（图片位插
/// `\u{FFFC}key\u{FFFC}` 标记），与旧格式的 `text` 逐字节一致（rrk-model 单测钉死）：
///
/// ```json
/// [{"type":"p","indent":true,"role":"body","parts":[[0,24],["img/a.png"],[24,36]]},
///  {"type":"h","level":2,"parts":[[0,10]]},
///  {"type":"img","key":"img/b.jpg","alt":null}]
/// ```
fn blocks_json(_text: &str, blocks: &[Block]) -> Vec<u8> {
    let parts = rrk_model::block_parts(blocks);
    let mut s = String::with_capacity(96 * parts.len().max(1));
    s.push('[');
    for (i, b) in parts.iter().enumerate() {
        if i > 0 {
            s.push(',');
        }
        match b {
            rrk_model::PartBlock::Heading { level, parts } => {
                s.push_str("{\"type\":\"h\",\"level\":");
                let _ = write!(s, "{level}");
                s.push_str(",\"parts\":");
                write_parts(parts, &mut s);
                s.push('}');
            }
            rrk_model::PartBlock::Paragraph { role, parts } => {
                // ABI 13：新增语义角色；`indent` 仍由排版层判定后透出，
                // 旧宿主读它不受影响（只增字段，不改语义）。
                s.push_str("{\"type\":\"p\",\"indent\":");
                s.push_str(if role.indentable() { "true" } else { "false" });
                s.push_str(",\"role\":");
                json_str(role.as_str(), &mut s);
                s.push_str(",\"parts\":");
                write_parts(parts, &mut s);
                s.push('}');
            }
            rrk_model::PartBlock::Image { key, alt } => {
                s.push_str("{\"type\":\"img\",\"key\":");
                json_str(&key.0, &mut s);
                s.push_str(",\"alt\":");
                match alt {
                    Some(a) => json_str(a, &mut s),
                    None => s.push_str("null"),
                }
                s.push('}');
            }
            rrk_model::PartBlock::Table { rows } => {
                // ABI 15：表格行主序 `rows[r][c]` = 格内 parts（与 p/h 同款
                // 区间编码）；分页视图按段落行主序消费，连续滚动由宿主渲染。
                s.push_str("{\"type\":\"table\",\"rows\":[");
                for (ri, row) in rows.iter().enumerate() {
                    if ri > 0 {
                        s.push(',');
                    }
                    s.push('[');
                    for (ci, cell) in row.iter().enumerate() {
                        if ci > 0 {
                            s.push(',');
                        }
                        write_parts(cell, &mut s);
                    }
                    s.push(']');
                }
                s.push_str("]}");
            }
        }
    }
    s.push(']');
    s.into_bytes()
}

/// 部件数组：文本 `[start,end]`；图片 `["key"]`（顺序即语义）。
fn write_parts(parts: &[rrk_model::TextPart], s: &mut String) {
    s.push('[');
    for (i, p) in parts.iter().enumerate() {
        if i > 0 {
            s.push(',');
        }
        match p {
            rrk_model::TextPart::Text { range } => {
                let _ = write!(s, "[{},{}]", range.start, range.end);
            }
            rrk_model::TextPart::Image { key } => {
                s.push('[');
                json_str(&key.0, s);
                s.push(']');
            }
        }
    }
    s.push(']');
}

// ---------------------------------------------------------------------------
// 书生命周期与查询
// ---------------------------------------------------------------------------

/// 开书公共段：锁外三段式（锁内取 open 索引缓存句柄 → 锁外嗅探/解析/索引
/// 重建 → 锁内登记句柄）。路径与内存字节两个入口共用，保证缓存口径、
/// 错误语义、句柄 generation 逐字一致。
fn open_source(src: rrk_format::ContentSource) -> u64 {
    let store = match with_kernel(|k| Ok::<_, u32>(k.open_index_cache())) {
        Ok(s) => s,
        Err(_) => return 0,
    };
    let idx = OpenIndexStore::new(store);
    let book: Arc<dyn rrk_format::BookSource> = match shared_registry().open_cached(&src, &idx) {
        Ok(b) => Arc::from(b),
        Err(e) => {
            set_kind(e);
            return 0;
        }
    };
    match with_kernel(|k| Ok(k.register_book(book, idx.hits(), idx.misses()))) {
        Ok(h) => h,
        Err(_) => 0,
    }
}

/// 打开一本书（UTF-8 路径）；成功返回句柄（≥1），失败返回 0。
#[no_mangle]
pub unsafe extern "C" fn rrk_open(path: *const u8, path_len: usize) -> u64 {
    guard_val(0, || {
        if path.is_null() {
            set_last_error(RrkErrorKind::InvalidParam.code(), "路径为空指针");
            return 0;
        }
        let bytes = std::slice::from_raw_parts(path, path_len);
        let path = match std::str::from_utf8(bytes) {
            Ok(s) => s.to_string(),
            Err(e) => {
                set_last_error(
                    RrkErrorKind::InvalidParam.code(),
                    format!("路径非 UTF-8: {e}"),
                );
                return 0;
            }
        };
        open_source(rrk_format::ContentSource::from_path(&path))
    })
}

/// 打开一本**内存中的书**（additive，ABI 12）。
///
/// 解锁 Android `content://`/SAF、iOS security-scoped URL、网盘流、
/// 解密后的内存字节等「没有可用文件路径」的接入场景——宿主不必先把书
/// 落盘。`data` 会被**拷贝**进内核自有的 `Arc<[u8]>`：内核不持有宿主指针，
/// 本调用返回后宿主即可释放传入缓冲。
///
/// `name` 仅用于格式嗅探（可传 NULL/长度 0）；建议带原始扩展名，
/// 例如 `"book.epub"`。其余语义与 [`rrk_open`] 完全一致。
#[no_mangle]
pub unsafe extern "C" fn rrk_open_bytes(
    data_ptr: *const u8,
    data_len: usize,
    name_ptr: *const u8,
    name_len: usize,
) -> u64 {
    guard_val(0, || {
        if data_ptr.is_null() || data_len == 0 {
            set_last_error(RrkErrorKind::InvalidParam.code(), "书数据为空");
            return 0;
        }
        let data = std::slice::from_raw_parts(data_ptr, data_len);
        let name = if name_ptr.is_null() || name_len == 0 {
            None
        } else {
            match std::str::from_utf8(std::slice::from_raw_parts(name_ptr, name_len)) {
                Ok(s) => Some(s.to_string()),
                Err(e) => {
                    set_last_error(
                        RrkErrorKind::InvalidParam.code(),
                        format!("书名非 UTF-8: {e}"),
                    );
                    return 0;
                }
            }
        };
        let src = rrk_format::ContentSource::from_bytes(name, Arc::<[u8]>::from(data));
        open_source(src)
    })
}

/// 关闭一本书；0 = 成功。
#[no_mangle]
pub extern "C" fn rrk_close(handle: BookHandle) -> u32 {
    guard(|| with_kernel(|k| k.close(handle).map_err(set_kind)).map(|_| 0))
}

/// 书目元数据 JSON；0 = 成功（缓冲由调用方 `rrk_buf_free` 释放）。
#[no_mangle]
pub unsafe extern "C" fn rrk_meta_json(
    handle: BookHandle,
    out_ptr: *mut *mut u8,
    out_len: *mut usize,
) -> u32 {
    guard(|| {
        if out_ptr.is_null() || out_len.is_null() {
            return Err(set_kind(RrkError::invalid("空指针")));
        }
        let book = with_kernel(|k| k.book_arc(handle).map_err(set_kind))?;
        let json = meta_json(book.meta());
        write_buf(json, out_ptr, out_len);
        Ok(0)
    })
}

/// 目录 JSON；0 = 成功。
#[no_mangle]
pub unsafe extern "C" fn rrk_toc_json(
    handle: BookHandle,
    out_ptr: *mut *mut u8,
    out_len: *mut usize,
) -> u32 {
    guard(|| {
        if out_ptr.is_null() || out_len.is_null() {
            return Err(set_kind(RrkError::invalid("空指针")));
        }
        with_kernel(|k| {
            let toc = k.toc_cached(handle).map_err(set_kind)?;
            write_buf(toc_json(&toc), out_ptr, out_len);
            Ok(0)
        })
    })
}

/// 章索引 JSON；0 = 成功。
#[no_mangle]
pub unsafe extern "C" fn rrk_chapters_json(
    handle: BookHandle,
    out_ptr: *mut *mut u8,
    out_len: *mut usize,
) -> u32 {
    guard(|| {
        if out_ptr.is_null() || out_len.is_null() {
            return Err(set_kind(RrkError::invalid("空指针")));
        }
        with_kernel(|k| {
            let chapters = k.chapters_cached(handle).map_err(set_kind)?;
            write_buf(chapters_json(&chapters), out_ptr, out_len);
            Ok(0)
        })
    })
}

/// 加载一章：正文 UTF-8 缓冲 + 块结构 JSON；0 = 成功。
///
/// `text_ptr/text_len` 与 `blocks_ptr/blocks_len` 都由调用方 `rrk_buf_free` 释放。
#[no_mangle]
pub unsafe extern "C" fn rrk_load_chapter(
    handle: BookHandle,
    chapter_id: u32,
    text_ptr: *mut *mut u8,
    text_len: *mut usize,
    blocks_ptr: *mut *mut u8,
    blocks_len: *mut usize,
    links_ptr: *mut *mut u8,
    links_len: *mut usize,
) -> u32 {
    guard(|| {
        if text_ptr.is_null()
            || text_len.is_null()
            || blocks_ptr.is_null()
            || blocks_len.is_null()
            || links_ptr.is_null()
            || links_len.is_null()
        {
            return Err(set_kind(RrkError::invalid("空指针")));
        }
        // 锁外载章三段式（§二.4）：段 1 查缓存（锁内，微秒级）→ miss 重活
        // 出锁（inflate+清洗+分块）→ 段 3 回填缓存（锁内）→ JSON/缓冲全程出锁。
        let (book, cached, key) =
            with_kernel(|k| k.chapter_lookup(handle, chapter_id).map_err(set_kind))?;
        let content = match cached {
            Some(c) => c,
            None => {
                let content = book.load_chapter(chapter_id).map_err(set_kind)?;
                with_kernel(|k| {
                    k.chapter_store(key, &content);
                    Ok(())
                })?;
                content
            }
        };
        let blocks = blocks_json(&content.text, &content.blocks);
        let links = links_json(&content.link_ranges);
        write_buf(content.text.as_bytes().to_vec(), text_ptr, text_len);
        write_buf(blocks, blocks_ptr, blocks_len);
        write_buf(links, links_ptr, links_len);
        Ok(0)
    })
}

/// 封面图（无封面返回 code=2 且不产出缓冲）；0 = 成功。
#[no_mangle]
pub unsafe extern "C" fn rrk_cover(
    handle: BookHandle,
    out_ptr: *mut *mut u8,
    out_len: *mut usize,
) -> u32 {
    guard(|| {
        if out_ptr.is_null() || out_len.is_null() {
            return Err(set_kind(RrkError::invalid("空指针")));
        }
        let book = with_kernel(|k| k.book_arc(handle).map_err(set_kind))?;
        match book.cover().map_err(set_kind)? {
            Some(res) => {
                write_buf(res.data.to_vec(), out_ptr, out_len);
                Ok(0)
            }
            None => {
                *out_ptr = std::ptr::null_mut();
                *out_len = 0;
                Ok(2) // 无封面（软结果，非错误）
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 深审 C3：忙槽必须被跳过——起点槽被占用时，`try_lock` 要拿到别的槽，
    /// 而不是像旧轮转那样阻塞在起点。用通道超时兜底，避免实现退化时测试挂死。
    #[test]
    fn layouter_pool_skips_busy_slot() {
        let pool: &'static [Mutex<u8>] =
            Box::leak(vec![Mutex::new(0), Mutex::new(0), Mutex::new(0)].into_boxed_slice());
        let busy = lock_recover(&pool[0]); // 占住 0 号槽
        let (tx, rx) = std::sync::mpsc::channel();
        let t = std::thread::spawn(move || {
            let mut g = acquire_free_slot(pool, 0); // 旧策略会卡在 0 号槽
            *g = 9;
            tx.send(()).unwrap();
        });
        rx.recv_timeout(std::time::Duration::from_secs(2))
            .expect("起点槽忙时应 try_lock 到空闲槽，而不是排队等待");
        t.join().unwrap();
        drop(busy);
        assert_eq!(*lock_recover(&pool[0]), 0, "不得占用起点槽");
        assert_eq!(
            *lock_recover(&pool[1]) + *lock_recover(&pool[2]),
            9,
            "应落到某个空闲槽"
        );
    }

    /// #4 对拍：blocks_json 与 flatten_blocks 同源——引用摊平、分割线不出现。
    #[test]
    fn blocks_json_uses_flatten_contract() {
        use rrk_model::{Inline, StyleFlags, TextRange};
        let text: std::sync::Arc<str> = std::sync::Arc::from("引用正文");
        let blocks = vec![
            Block::Quote {
                blocks: vec![Block::Paragraph {
                    inlines: vec![Inline::Text {
                        range: TextRange::new(0, 12),
                        style: StyleFlags(0),
                    }],
                    role: rrk_model::ParagraphRole::FirstOfSection,
                }],
            },
            Block::Divider,
        ];
        let json = String::from_utf8(blocks_json(&text, &blocks)).unwrap();
        assert!(json.contains("\"type\":\"p\""), "引用应摊平成段落: {json}");
        assert!(
            !json.contains("quote") && !json.contains("\"hr\""),
            "不应残留结构标记: {json}"
        );
    }

    /// ABI 15：表格出 `"type":"table"`，`rows` 为格区间二维数组（与 p/h 同款编码）。
    #[test]
    fn blocks_json_emits_table_rows() {
        use rrk_model::{Inline, StyleFlags, TextRange};
        let text: std::sync::Arc<str> = std::sync::Arc::from("姓名张三数学90");
        let cell = |s: u32, e: u32| Inline::Text {
            range: TextRange::new(s, e),
            style: StyleFlags(0),
        };
        let blocks = vec![Block::Table {
            rows: vec![
                vec![vec![cell(0, 6)], vec![cell(6, 12)]],
                vec![vec![cell(12, 18)], vec![cell(18, 20)]],
            ],
        }];
        let json = String::from_utf8(blocks_json(&text, &blocks)).unwrap();
        assert!(json.contains("\"type\":\"table\""), "应出表格类型: {json}");
        assert!(json.contains("\"rows\":[["), "应出行主序格区间: {json}");
        // 格编码与 p/h 同款：[start,end]
        assert!(json.contains("[0,6]"), "首格区间: {json}");
        assert!(json.contains("[18,20]"), "末格区间: {json}");
        // 不得混入段落类型
        assert!(!json.contains("\"type\":\"p\""), "表格不得拍成段落: {json}");
    }

    #[test]
    fn abi_version_and_errors() {
        assert_eq!(rrk_abi_version(), RRK_ABI_VERSION);
        // 打开不存在的文件 → 句柄 0 + 错误可读
        let code = unsafe { rrk_open(b"nope.txt\0".as_ptr(), 8) };
        assert_eq!(code, 0);
        let mut p: *mut u8 = std::ptr::null_mut();
        let mut n = 0usize;
        let rc = unsafe { rrk_last_error(&mut p, &mut n) };
        assert_eq!(rc, 0);
        assert!(n > 0);
        unsafe { rrk_buf_free(p, n) };
    }

    /// issue #11：`rrk_last_error_code` 与消息同源，返回稳定错误码。
    #[test]
    fn last_error_code_stable() {
        // 尚无记录 → 0（或上一个测试留下的码，但必是合法码）
        let c0 = rrk_last_error_code();
        assert!(c0 == 0 || (1001..=2001).contains(&c0), "非法码: {c0}");
        // 打开不存在的文件 → 非 0 稳定码（Io/InvalidParam 之一）
        let h = unsafe { rrk_open(b"definitely-missing.txt\0".as_ptr(), 23) };
        assert_eq!(h, 0);
        let c1 = rrk_last_error_code();
        assert!(c1 != 0, "失败后应有错误码");
        assert!(
            (1001..=1999).contains(&c1),
            "应是 RrkErrorKind 稳定码: {c1}"
        );
        // 空指针参数 → InvalidParam（1004）
        let mut n = 0usize;
        let rc = unsafe { rrk_meta_json(0, std::ptr::null_mut(), &mut n) };
        assert!(rc != 0);
        assert_eq!(rrk_last_error_code(), 1004, "空指针应为 InvalidParam");
    }

    #[test]
    fn json_escape() {
        let mut s = String::new();
        json_str("a\"b\\c\n", &mut s);
        assert_eq!(s, "\"a\\\"b\\\\c\\n\"");
    }

    // ------------------------------------------------------------------
    // 深审 §二（FFI 并发契约）复现测试：修复前红，修复后转正/由新 API 回归
    // ------------------------------------------------------------------

    /// 复现 §二.1：闭包内 panic 毒化内核锁 → 修复前后续所有调用报锁中毒、
    /// 引擎永久瘫痪（catch_unwind 兜住了异常也救不回锁）。
    #[test]
    fn poison_must_not_paralyze_engine() {
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ =
                with_kernel(|_k| -> Result<(), u32> { panic!("复现：内核闭包内 panic") });
        }));
        assert!(r.is_err(), "预期 panic 被测试内 catch_unwind 看到");
        let ok = with_kernel(|_k| Ok(7u32));
        assert_eq!(ok, Ok(7u32), "锁中毒后引擎不得永久瘫痪（必须自动恢复）");
    }

    /// 全局布局登记表的**测试串行锁**。
    ///
    /// `rrk_layout_cancel()` 是「取消全部」语义，会清掉登记表里**所有**在飞布局
    /// ——包括别的测试刚登记的。两个用例都碰这张表时，并发跑会互相误杀
    /// （`cancel_book_scoped_to_one_book` 的 B 会被另一用例的全局取消打掉），
    /// 表现为偶发红。故涉及该表的用例统一取这把锁串行执行。
    static LAYOUT_TABLE_TEST_LOCK: Mutex<()> = Mutex::new(());

    /// 回归 §二.3（转正）：另一布局的启动不得吞掉在飞布局 A 的取消——
    /// per-request 令牌下 B 的登记不影响 A（原全局 swap 复现已不存在）。
    #[test]
    fn cancel_token_not_eaten_by_other_layout_start() {
        let _g = lock_recover(&LAYOUT_TABLE_TEST_LOCK);
        let a = LayoutRun::begin(1);
        let _b = LayoutRun::begin(2); // B 启动（登记）
        rrk_layout_cancel(); // 宿主取消全部
        assert!(
            a.token.load(Ordering::Relaxed),
            "A 的取消不得被 B 的启动吞掉"
        );
        assert!(_b.token.load(Ordering::Relaxed), "B 也应在取消范围内");
    }

    /// 回归 §二.3（新增 scoped API）：cancel_book 只杀目标书的布局，
    /// 不误杀其它窗口/预取。
    #[test]
    fn cancel_book_scoped_to_one_book() {
        let _g = lock_recover(&LAYOUT_TABLE_TEST_LOCK);
        let a = LayoutRun::begin(11);
        let b = LayoutRun::begin(22);
        assert_eq!(rrk_layout_cancel_book(11), 0);
        assert!(
            a.token.load(Ordering::Relaxed),
            "cancel_book(11) 必须取消 A"
        );
        assert!(
            !b.token.load(Ordering::Relaxed),
            "cancel_book(11) 不得误杀他书布局"
        );
    }

    /// 回归 §三（hit_test 精度）：定位数学纯函数——查页内 cluster 边界表，
    /// 越界钳制正确（旧实现硬编码 20px/字、3 字节/字，西文/其它字号全错）。
    ///
    /// 深审 A2 彻底解后口径从「按字节比例插值」换成「查 cluster 表」：
    /// cluster 表本身就是合法 UTF-8 边界表，命中即精确，不再二次吸附。
    #[test]
    fn hit_test_run_offset_uses_cluster_table() {
        use rrk_model::TextRun;
        // ASCII 30 字节、每 10 字节一个 cluster（x 间隔 10px）
        let ascii_clusters: Vec<(u32, f32)> = (0..30).step_by(10).map(|i| (i, i as f32)).collect();
        let runs = vec![
            TextRun {
                line: 0,
                x: 0.0,
                baseline: 0.0,
                font_size: 16.0,
                bold: false,
                italic: false,
                underline: false,
                strikethrough: false,
                superscript: false,
                subscript: false,
                width: 100.0,
                range: (0, 30),
                clusters: ascii_clusters.clone(),
            },
            TextRun {
                line: 0,
                x: 100.0,
                baseline: 0.0,
                font_size: 16.0,
                bold: true,
                italic: false,
                underline: false,
                strikethrough: false,
                superscript: false,
                subscript: false,
                width: 50.0,
                range: (30, 60),
                clusters: vec![(30, 0.0), (45, 25.0), (60, 50.0)],
            },
            TextRun {
                line: 1,
                x: 0.0,
                baseline: 0.0,
                font_size: 16.0,
                bold: false,
                italic: false,
                underline: false,
                strikethrough: false,
                superscript: false,
                subscript: false,
                width: 100.0,
                range: (60, 90),
                clusters: vec![],
            },
        ];
        let line0 = (0, 60);
        // run 内：x=55 → 最后一个 cx<=55 的 cluster 是 (20, 50) → 偏移 20
        assert_eq!(run_offset_at(55.0, &runs, 0, line0), 20);
        // 跨 run：x=125 在第二 run（x=100 起）→ x_rel=25 → cluster (45,25) → 45
        assert_eq!(run_offset_at(125.0, &runs, 0, line0), 45);
        // x 在行首前 → 行首；x 超最右 run → 行末
        assert_eq!(run_offset_at(-5.0, &runs, 0, line0), 0);
        assert_eq!(run_offset_at(9999.0, &runs, 0, line0), 60);
        // 无 cluster 表（防御性路径）：退化为 run 起点，不 panic 不越界
        let w0 = vec![TextRun {
            line: 0,
            x: 0.0,
            baseline: 0.0,
            font_size: 16.0,
            bold: false,
            italic: false,
            underline: false,
            strikethrough: false,
            superscript: false,
            subscript: false,
            width: 0.0,
            range: (0, 30),
            clusters: vec![],
        }];
        assert_eq!(run_offset_at(15.0, &w0, 0, (0, 30)), 0);
    }

    /// 回归（深审 A2）：查 cluster 表不得把落点放在 UTF-8 字符中间。
    /// 中文 3 字节、emoji 4 字节——旧实现返回 5/16/29 这类非法边界，
    /// 宿主拿来切片会 panic（被 guard 兜成 2001）。
    #[test]
    fn hit_test_cluster_offsets_are_char_boundaries() {
        use rrk_model::TextRun;
        let text = "甲乙丙丁戊己庚辛壬癸"; // 10 个汉字 = 30 字节
        assert_eq!(text.len(), 30);
        // cluster 表：每个汉字一个边界（偏移 i*3，x = i*9，即每字 9px 宽）
        let clusters: Vec<(u32, f32)> = (0..10).map(|i| (i as u32 * 3, i as f32 * 9.0)).collect();
        let runs = vec![TextRun {
            line: 0,
            x: 0.0,
            baseline: 0.0,
            font_size: 16.0,
            bold: false,
            italic: false,
            underline: false,
            strikethrough: false,
            superscript: false,
            subscript: false,
            width: 90.0,
            range: (0, 30),
            clusters: clusters.clone(),
        }];
        // x=15 落在第 2 个字内（x 9..18）→ 落点左侧最近的合法边界 = 偏移 3
        assert_eq!(run_offset_at(15.0, &runs, 0, (0, 30)), 3);
        // x=45 正落在第 6 个字起点（x=45）→ 偏移 15
        assert_eq!(run_offset_at(45.0, &runs, 0, (0, 30)), 15);
        // 行末与越界钳制也必须合法
        assert_eq!(run_offset_at(9999.0, &runs, 0, (0, 30)), 30);

        // emoji 4 字节：任意落点都必须是合法边界
        let emoji = "😀😀😀😀😀";
        assert_eq!(emoji.len(), 20);
        let eclusters: Vec<(u32, f32)> = (0..5).map(|i| (i as u32 * 4, i as f32 * 20.0)).collect();
        let eruns = vec![TextRun {
            line: 0,
            x: 0.0,
            baseline: 0.0,
            font_size: 16.0,
            bold: false,
            italic: false,
            underline: false,
            strikethrough: false,
            superscript: false,
            subscript: false,
            width: 100.0,
            range: (0, 20),
            clusters: eclusters,
        }];
        for x in [1.0, 13.0, 27.0, 51.0, 77.0, 99.0] {
            let off = run_offset_at(x, &eruns, 0, (0, 20));
            assert!(
                emoji.is_char_boundary(off as usize),
                "x={x} → {off} 非字符边界"
            );
        }
    }

    /// ABI 14：字体字节注册——非法字节报错，合法字体成功并进入排版器池。
    #[test]
    fn register_font_bytes_validates_input() {
        let junk = [0u8; 32];
        assert_ne!(
            unsafe { rrk_register_font_bytes(junk.as_ptr(), junk.len()) },
            0,
            "非法字体字节应失败"
        );
        let font = include_bytes!("../../rrk-layout/tests/fonts/RRKGoldenSans.otf");
        assert_eq!(
            unsafe { rrk_register_font_bytes(font.as_ptr(), font.len()) },
            0,
            "合法字体应注册成功"
        );
    }

    /// ABI 14：选区矩形按 cluster 边界裁剪，并叠加页内 padding。
    #[test]
    fn rects_for_range_uses_cluster_edges_and_padding() {
        use rrk_model::{LayoutPage, LineEntry, SemanticPos, TextRun};
        let page = LayoutPage {
            index: 0,
            chapter: 0,
            start: SemanticPos {
                chapter: 0,
                char_offset: 0,
            },
            end: SemanticPos {
                chapter: 0,
                char_offset: 10,
            },
            lines: vec![LineEntry {
                start: 0,
                end: 10,
                height: 20.0,
                para_start: true,
            }],
            runs: vec![TextRun {
                line: 0,
                x: 10.0,
                baseline: 30.0,
                font_size: 16.0,
                bold: false,
                italic: false,
                underline: false,
                strikethrough: false,
                superscript: false,
                subscript: false,
                width: 90.0,
                range: (0, 10),
                clusters: vec![(0, 0.0), (5, 45.0), (10, 90.0)],
            }],
            images: vec![],
            height: 100.0,
        };
        // 前半段：cluster 0..5 → x=10, w=45；行顶 = padding.top
        let r = rects_for_range_on_page(&page, 0, 5, 12.0);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0], (10.0, 12.0, 45.0, 20.0, 0));
        // 后半段：cluster 5..10 → x=55, w=45
        let r = rects_for_range_on_page(&page, 5, 10, 0.0);
        assert_eq!(r[0], (55.0, 0.0, 45.0, 20.0, 0));
        // 起点落在 cluster 内部（6 在 5..10）→ 从该 cluster 起点开始，
        // 不得把前面的 cluster 一并涂上。
        let r = rects_for_range_on_page(&page, 6, 7, 0.0);
        assert_eq!(r[0], (55.0, 0.0, 45.0, 20.0, 0));
        // 反向区间自动纠正；跨整行 → 整个 run 宽度
        let r = rects_for_range_on_page(&page, 10, 0, 0.0);
        assert_eq!(r[0], (10.0, 0.0, 90.0, 20.0, 0));
        // 空区间 → 无矩形
        assert!(rects_for_range_on_page(&page, 5, 5, 0.0).is_empty());
    }

    /// 回归（深审 B2，ABI 13）：样式/视口句柄——
    /// 创建 → setter 改字段 → 排版出口读到改后的值 → 释放后句柄失效。
    #[test]
    fn style_and_viewport_handles_roundtrip() {
        // 创建：字号 18、行高 1.6、缩进 2em、Start 对齐
        let h = unsafe { rrk_style_create(std::ptr::null(), 0, 18.0, 1.6, 2.0, 0) };
        assert_ne!(h, 0, "样式句柄创建失败");
        let spec = style_spec_of(h).expect("句柄应可解析");
        assert_eq!(spec.font_size, 18.0);
        assert_eq!(spec.line_height, 1.6);
        assert_eq!(spec.para_indent_em, 2.0);
        assert_eq!(spec.align, rrk_model::Align::Start);

        // setter 生效（不重建句柄 = ABI 13 的核心收益）
        assert_eq!(rrk_style_set_font_size(h, 24.0), 0);
        assert_eq!(rrk_style_set_line_height(h, 2.0), 0);
        assert_eq!(rrk_style_set_para_indent_em(h, 0.0), 0);
        assert_eq!(rrk_style_set_align(h, 3), 0);
        // ABI 14：间距/边距 setter
        assert_eq!(rrk_style_set_para_spacing_em(h, 0.8), 0);
        assert_eq!(rrk_style_set_letter_spacing(h, 1.5), 0);
        assert_eq!(rrk_style_set_page_padding(h, 16.0, 24.0, 16.0, 32.0), 0);
        let spec = style_spec_of(h).expect("句柄应仍有效");
        assert_eq!(spec.font_size, 24.0);
        assert_eq!(spec.line_height, 2.0);
        assert_eq!(spec.para_indent_em, 0.0);
        assert_eq!(spec.align, rrk_model::Align::Justify);
        assert_eq!(spec.para_spacing_em, 0.8);
        assert_eq!(spec.letter_spacing, 1.5);
        assert_eq!(
            spec.page_padding,
            rrk_model::PagePadding {
                left: 16.0,
                top: 24.0,
                right: 16.0,
                bottom: 32.0
            }
        );

        // 视口句柄：创建 → 改尺寸/dpr
        let v = rrk_viewport_create(390.0, 842.0, 3.0);
        assert_ne!(v, 0, "视口句柄创建失败");
        assert_eq!(viewport_of(v).unwrap().width, 390.0);
        assert_eq!(rrk_viewport_set_size(v, 768.0, 500.0), 0);
        assert_eq!(rrk_viewport_set_dpr(v, 2.0), 0);
        let vp = viewport_of(v).unwrap();
        assert_eq!((vp.width, vp.height, vp.dpr), (768.0, 500.0, 2.0));

        // 释放后句柄失效（代数不匹配 → 报错，不是读到脏数据）
        assert_eq!(rrk_style_destroy(h), 0);
        assert!(style_spec_of(h).is_err(), "释放后的样式句柄必须失效");
        assert_eq!(rrk_viewport_destroy(v), 0);
        assert!(viewport_of(v).is_err(), "释放后的视口句柄必须失效");

        // 句柄 0 = 无效
        assert!(style_spec_of(0).is_err());
        assert!(viewport_of(0).is_err());
    }

    /// 回归（深审 B2）：销毁后复用槽位，旧句柄不得「复活」读到新样式
    /// （代数防 ABA）。
    #[test]
    fn style_handle_generation_prevents_stale_reuse() {
        let a = unsafe { rrk_style_create(std::ptr::null(), 0, 18.0, 1.6, 2.0, 0) };
        assert_ne!(a, 0);
        assert_eq!(rrk_style_destroy(a), 0);
        // 新句柄会复用同一槽位，但代数不同 → 旧句柄仍失效
        let b = unsafe { rrk_style_create(std::ptr::null(), 0, 30.0, 1.6, 2.0, 0) };
        assert_ne!(b, 0);
        assert_ne!(a, b, "代数不同 → 句柄值必不同");
        assert!(style_spec_of(a).is_err(), "旧句柄不得因槽位复用而复活");
        assert_eq!(style_spec_of(b).unwrap().font_size, 30.0);
        assert_eq!(rrk_style_destroy(b), 0);
    }

    /// 回归 §二.3：布局结束（drop）后从登记表移除，不泄漏。
    #[test]
    fn layout_run_unregisters_on_drop() {
        // 全局登记表的测试串行锁：本用例断言 len() 前后相等，并发的
        // LayoutRun::begin/drop 会改计数 → 偶发红（与 cancel_* 两用例同类）。
        let _g = lock_recover(&LAYOUT_TABLE_TEST_LOCK);
        let before = lock_recover(&LAYOUTS_ACTIVE).len();
        {
            let _r = LayoutRun::begin(33);
            assert_eq!(lock_recover(&LAYOUTS_ACTIVE).len(), before + 1);
        }
        assert_eq!(lock_recover(&LAYOUTS_ACTIVE).len(), before);
    }

    /// 写一个临时大 TXT（单章多段）。
    fn write_big_txt(tag: &str, paragraphs: usize, para_bytes: usize) -> std::path::PathBuf {
        let p = std::env::temp_dir().join(format!("rrk_repro_{tag}_{}.txt", std::process::id()));
        let para = "读者内核并发复现用文本".repeat(para_bytes / 33 + 1); // 11 字×3B
        let mut s = String::from("第1章 复现\n");
        for _ in 0..paragraphs {
            s.push_str(&para);
            s.push_str("\n\n");
        }
        std::fs::write(&p, s).expect("写临时书");
        p
    }

    /// 观测「重活进行中内核锁可用性」：工作线程用 `busy` 标记在飞的重活并
    /// 持续干活直到 `stop` 置位，观测方只在 `busy=true` 的窗口内尝试拿锁——
    /// 拿到即证明「重活期间锁可用」，随即置 `stop` 让工作线程收尾退出。
    ///
    /// 与旧实现（轮询到 `done` 即退出）不同，这里观测窗口由观测方主动关闭，
    /// 工作线程不会先跑完导致窗口落空（CI 上 3 次载章在 10ms sleep 内全部
    /// 完成 → `done` 已置位 → 轮询一次没做就返回 false 的假红）。
    /// 120s 内始终拿不到锁才返回 false（真违规：重活全程持锁）。
    fn poll_lock_free_while_busy(busy: &AtomicBool, stop: &AtomicBool) -> bool {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
        let got = loop {
            if busy.load(Ordering::Relaxed) {
                match KERNEL.try_lock() {
                    Ok(_g) => break true,
                    Err(std::sync::TryLockError::Poisoned(p)) => {
                        drop(p.into_inner());
                        break true;
                    }
                    Err(std::sync::TryLockError::WouldBlock) => {}
                }
            }
            if std::time::Instant::now() >= deadline {
                break false;
            }
            std::thread::sleep(std::time::Duration::from_micros(200));
        };
        stop.store(true, Ordering::Relaxed);
        got
    }

    /// 复现 §二.4（open）：rrk_open 重活（嗅探+解析+索引重建）期间内核锁
    /// 必须可用——契约文档已写「重活已移出该锁」，实现与文档不符。
    ///
    /// 工作线程持续开书（开完即关，防句柄累积）直到观测方拿到锁；只在
    /// `busy=true`（rrk_open 在飞）窗口内观测，杜绝「open 先跑完、观测
    /// 窗口落空」的假红，也杜绝线程未调度时的假绿。
    #[test]
    fn kernel_lock_free_during_open() {
        let path = write_big_txt("open", 150, 40_000);
        let bytes = path.to_str().unwrap().as_bytes().to_vec();
        let busy = std::sync::Arc::new(AtomicBool::new(false));
        let stop = std::sync::Arc::new(AtomicBool::new(false));
        let (b2, s2) = (busy.clone(), stop.clone());
        let t = std::thread::spawn(move || {
            let mut all_ok = true;
            let mut rounds = 0usize;
            while !s2.load(Ordering::Relaxed) && rounds < 10_000 {
                b2.store(true, Ordering::Relaxed);
                let h = unsafe { rrk_open(bytes.as_ptr(), bytes.len()) };
                if h == 0 {
                    all_ok = false;
                } else {
                    rrk_close(h);
                }
                b2.store(false, Ordering::Relaxed);
                rounds += 1;
            }
            all_ok
        });
        let got = poll_lock_free_while_busy(&busy, &stop);
        let all_ok = t.join().unwrap();
        let _ = std::fs::remove_file(&path);
        assert!(all_ok, "复现载体（临时大书）必须能打开");
        assert!(
            got,
            "rrk_open 重活期间内核锁被长期占用：其它 FFI 调用（含 cancel）全被阻塞"
        );
    }

    /// 复现 §二.4（载章）：rrk_load_chapter（inflate+清洗+分块+JSON）不得全程持锁。
    ///
    /// 载章循环持续到观测方拿到锁（旧实现只载 3 次，缓存命中时快于观测方
    /// 的 10ms sleep，`done` 提前置位让轮询空转返回 false——CI 假红根因）。
    #[test]
    fn kernel_lock_free_during_load_chapter() {
        let path = write_big_txt("load", 150, 40_000);
        let bytes = path.to_str().unwrap().as_bytes().to_vec();
        let h = unsafe { rrk_open(bytes.as_ptr(), bytes.len()) };
        assert_ne!(h, 0, "复现载体（临时大书）必须能打开");
        let busy = std::sync::Arc::new(AtomicBool::new(false));
        let stop = std::sync::Arc::new(AtomicBool::new(false));
        let (b2, s2) = (busy.clone(), stop.clone());
        let t = std::thread::spawn(move || {
            let mut codes = Vec::new();
            while !s2.load(Ordering::Relaxed) && codes.len() < 10_000 {
                b2.store(true, Ordering::Relaxed);
                let (mut tp, mut tn) = (std::ptr::null_mut::<u8>(), 0usize);
                let (mut bp, mut bn) = (std::ptr::null_mut::<u8>(), 0usize);
                let (mut lp, mut ln) = (std::ptr::null_mut::<u8>(), 0usize);
                let rc = unsafe {
                    rrk_load_chapter(h, 0, &mut tp, &mut tn, &mut bp, &mut bn, &mut lp, &mut ln)
                };
                codes.push(rc);
                unsafe {
                    rrk_buf_free(tp, tn);
                    rrk_buf_free(bp, bn);
                    rrk_buf_free(lp, ln);
                }
                b2.store(false, Ordering::Relaxed);
            }
            codes
        });
        let got = poll_lock_free_while_busy(&busy, &stop);
        let codes = t.join().unwrap();
        let _ = std::fs::remove_file(&path);
        assert!(!codes.is_empty(), "载章线程至少完成一轮");
        assert!(codes.iter().all(|&c| c == 0), "载章必须成功: {codes:?}");
        assert!(got, "rrk_load_chapter 重活期间内核锁被长期占用");
    }

    /// 红线回归：panic 必须被拦截为 2001 + 线程局部错误，绝不穿越 C ABI。
    #[test]
    fn guard_catches_panic_to_2001() {
        let code = guard(|| -> Result<u32, u32> { panic!("红线回归：故意 panic") });
        assert_eq!(code, ERR_PANIC);
        assert_eq!(rrk_last_error_code(), ERR_PANIC);
    }

    /// 深审 B1：`rrk_open_bytes` 与 `rrk_open` 必须走同一条链路
    ///（meta / 章表逐字一致），且 name 可省略。
    #[test]
    fn open_bytes_matches_open_path() {
        fn query(f: unsafe extern "C" fn(u64, *mut *mut u8, *mut usize) -> u32, h: u64) -> String {
            let mut p = std::ptr::null_mut::<u8>();
            let mut n = 0usize;
            assert_eq!(unsafe { f(h, &mut p, &mut n) }, 0);
            let s =
                unsafe { String::from_utf8_lossy(std::slice::from_raw_parts(p, n)).into_owned() };
            unsafe { rrk_buf_free(p, n) };
            s
        }

        let path = write_big_txt("bytes", 3, 90);
        let path_bytes = path.to_str().unwrap().as_bytes().to_vec();
        let data = std::fs::read(&path).unwrap();
        // 传与路径一致的文件名，避免 meta.title 因 src.name() 不同而失配
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let name_bytes = name.as_bytes();

        let h_path = unsafe { rrk_open(path_bytes.as_ptr(), path_bytes.len()) };
        let h_bytes = unsafe {
            rrk_open_bytes(
                data.as_ptr(),
                data.len(),
                name_bytes.as_ptr(),
                name_bytes.len(),
            )
        };
        assert_ne!(h_path, 0, "路径开书应成功");
        assert_ne!(h_bytes, 0, "内存开书应成功");
        assert_ne!(h_path, h_bytes, "两次 open 应拿到不同句柄");
        assert_eq!(query(rrk_meta_json, h_path), query(rrk_meta_json, h_bytes));
        assert_eq!(
            query(rrk_chapters_json, h_path),
            query(rrk_chapters_json, h_bytes)
        );

        let h_noname = unsafe { rrk_open_bytes(data.as_ptr(), data.len(), std::ptr::null(), 0) };
        assert_ne!(h_noname, 0, "name 可省略（TXT 靠内容嗅探）");
        rrk_close(h_path);
        rrk_close(h_bytes);
        rrk_close(h_noname);
        let _ = std::fs::remove_file(&path);
    }

    /// 深审 B5：磁盘配额出口可调用；设 0 = 关闭裁剪（默认，不改全局状态，
    /// 避免并行测试互相干扰）。裁剪逻辑本身的回归在 rrk-cache 单测。
    #[test]
    fn disk_limit_export_is_callable() {
        assert_eq!(rrk_cache_set_disk_limit(0), 0);
        assert_eq!(rrk_cache::disk_limit(), 0);
    }

    /// 深审 C2：缓冲长度自记——宿主回传的 len 不再参与释放布局。
    /// 旧实现 `Box::from_raw(slice(ptr, len))`，len 传错即 UB；现在 header
    /// 里记的长度才是唯一真值，传 0 / 传错 / 传超大值都不得影响释放。
    #[test]
    fn alloc_buf_self_records_length() {
        let (p, n) = alloc_buf(b"hello rrk".to_vec());
        assert_eq!(n, 9);
        assert!(!p.is_null());
        assert_eq!(unsafe { std::slice::from_raw_parts(p, n) }, b"hello rrk");
        unsafe { rrk_buf_free(p, 0) }; // 故意传错

        let (z, zn) = alloc_buf(Vec::new());
        assert_eq!(zn, 0);
        assert!(!z.is_null(), "零长缓冲也必须返回可释放的非空指针");
        unsafe { rrk_buf_free(z, usize::MAX) };
        unsafe { rrk_buf_free(std::ptr::null_mut(), usize::MAX) }; // NULL 仍安全
    }

    /// 深审 C2：真实 FFI 出口拿到的缓冲同样带 header，且数据区偏移正确。
    #[test]
    fn ffi_buffer_survives_wrong_host_len() {
        unsafe {
            assert_eq!(rrk_open_bytes(std::ptr::null(), 0, std::ptr::null(), 0), 0);
            let mut p = std::ptr::null_mut::<u8>();
            let mut n = 0usize;
            assert_eq!(rrk_last_error(&mut p, &mut n), 0);
            assert!(!p.is_null() && n > 0);
            let msg = String::from_utf8_lossy(std::slice::from_raw_parts(p, n)).into_owned();
            assert!(msg.contains("书数据为空"), "数据区偏移错位: {msg}");
            rrk_buf_free(p, n + 4096);
        }
    }

    /// 红线门禁：扫描本文件源码，逐个 C ABI 导出校验 catch_unwind 兜底存在——
    /// 新增出口漏兜底即红（人工 review 之外的机器门禁）。
    #[test]
    fn every_ffi_export_is_guarded() {
        let src = include_str!("lib.rs");
        let mut checked = 0usize;
        let mut seen: Vec<&str> = Vec::new();
        for (i, line) in src.lines().enumerate() {
            let sig = line
                .strip_prefix("pub unsafe extern \"C\" fn ")
                .or_else(|| line.strip_prefix("pub extern \"C\" fn "));
            let Some(sig) = sig else { continue };
            let name = sig
                .split(|c: char| !c.is_alphanumeric() && c != '_')
                .next()
                .unwrap_or("");
            seen.push(name);
            // 函数体 = 签名行起到首个顶格收尾括号（rustfmt 形态）为止
            let body: Vec<&str> = src.lines().skip(i).take_while(|l| *l != "}").collect();
            let body = body.join("\n");
            assert!(
                body.contains("guard(")
                    || body.contains("guard_val(")
                    || body.contains("guard_handle(")
                    || body.contains("catch_unwind"),
                "导出函数 {name}（第 {} 行）缺 catch_unwind 兜底",
                i + 1
            );
            checked += 1;
        }
        assert!(
            checked >= 40,
            "C ABI 导出扫描数异常（解析失效？）: {checked}"
        );
        assert!(
            seen.contains(&"rrk_open") && seen.contains(&"rrk_buf_free"),
            "关键出口未扫到"
        );
    }
}

// ---------------------------------------------------------------------------
// 排版出口（P1）：pagesOf / renderPage
// ---------------------------------------------------------------------------

fn pages_to_json(pages: &[rrk_model::LayoutPage]) -> Vec<u8> {
    let mut s = String::with_capacity(1024 * pages.len().max(1));
    s.push('[');
    for (i, p) in pages.iter().enumerate() {
        if i > 0 {
            s.push(',');
        }
        // write! 直写 String，免 format! 临时 String（每页/每行/每 run 一次）
        let _ = write!(
            s,
            "{{\"index\":{},\"start\":{},\"end\":{},\"height\":{},\"lines\":[",
            p.index, p.start.char_offset, p.end.char_offset, p.height
        );
        for (j, l) in p.lines.iter().enumerate() {
            if j > 0 {
                s.push(',');
            }
            let _ = write!(
                s,
                "{{\"s\":{},\"e\":{},\"h\":{},\"p\":{}}}",
                l.start, l.end, l.height, l.para_start
            );
        }
        s.push_str("],\"runs\":[");
        for (j, r) in p.runs.iter().enumerate() {
            if j > 0 {
                s.push(',');
            }
            let _ = write!(
                s,
                "{{\"l\":{},\"x\":{},\"y\":{},\"w\":{},\"fs\":{},\"b\":{},\"i\":{},\"u\":{},\"st\":{},\"sup\":{},\"sub\":{},\"s\":{},\"e\":{}}}",
                r.line,
                r.x,
                r.baseline,
                r.width,
                r.font_size,
                r.bold,
                r.italic,
                r.underline,
                r.strikethrough,
                r.superscript,
                r.subscript,
                r.range.0,
                r.range.1
            );
        }
        s.push_str("],\"images\":[");
        for (j, im) in p.images.iter().enumerate() {
            if j > 0 {
                s.push(',');
            }
            s.push_str("{\"key\":");
            json_str(&im.key.0, &mut s);
            let _ = write!(
                s,
                ",\"x\":{},\"y\":{},\"w\":{},\"h\":{}}}",
                im.x, im.y, im.w, im.h
            );
        }
        s.push_str("]}");
    }
    s.push(']');
    s.into_bytes()
}

/// 整页栅格化（PDF 原版页，模式 B）→ RGBA 缓冲 + 尺寸。0 = 成功。
#[no_mangle]
pub unsafe extern "C" fn rrk_render_page(
    handle: BookHandle,
    page_index: u32,
    target_width: u32,
    out_ptr: *mut *mut u8,
    out_len: *mut usize,
    out_w: *mut u32,
    out_h: *mut u32,
) -> u32 {
    guard(|| {
        if out_ptr.is_null() || out_len.is_null() || out_w.is_null() || out_h.is_null() {
            return Err(set_kind(RrkError::invalid("空指针")));
        }
        let book = with_kernel(|k| k.book_arc(handle).map_err(set_kind))?;
        match book
            .render_page(page_index, target_width)
            .map_err(set_kind)?
        {
            rrk_model::RenderResult::Bitmap {
                width,
                height,
                rgba,
            } => {
                *out_w = width;
                *out_h = height;
                write_buf(rgba, out_ptr, out_len);
                Ok(0)
            }
            _ => Err(set_kind(RrkError::unsupported("非位图渲染结果"))),
        }
    })
}

/// 书类型：0=Text 1=ImageGallery 2=Paged；非法句柄返回 u32::MAX。
#[no_mangle]
pub unsafe extern "C" fn rrk_book_kind(handle: BookHandle) -> u32 {
    guard(|| {
        Ok(
            match with_kernel(|k| k.kind(handle).map_err(set_kind).map(|b| b.code())) {
                Ok(c) => c,
                Err(_) => u32::MAX,
            },
        )
    })
}

/// 页数（仅页级格式；重排格式返回 Unsupported）。
#[no_mangle]
pub unsafe extern "C" fn rrk_page_count(handle: BookHandle, out: *mut u32) -> u32 {
    guard(|| {
        if out.is_null() {
            return Err(set_kind(RrkError::invalid("空指针")));
        }
        let book = with_kernel(|k| k.book_arc(handle).map_err(set_kind))?;
        let paged = book
            .as_paged()
            .ok_or_else(|| RrkError::unsupported("该书不是页级格式（无 PagedSource 视图）"))
            .map_err(set_kind)?;
        let pages = paged.pages().map_err(set_kind)?;
        *out = pages.len() as u32;
        Ok(0)
    })
}

/// 读一页（页级）：图片页 → {kind:"image",key,mime}；文本页 → {kind:"text",text,blocks}。
#[no_mangle]
pub unsafe extern "C" fn rrk_load_page_json(
    handle: BookHandle,
    index: u32,
    out_ptr: *mut *mut u8,
    out_len: *mut usize,
) -> u32 {
    guard(|| {
        if out_ptr.is_null() || out_len.is_null() {
            return Err(set_kind(RrkError::invalid("空指针")));
        }
        let book = with_kernel(|k| k.book_arc(handle).map_err(set_kind))?;
        let paged = book
            .as_paged()
            .ok_or_else(|| RrkError::unsupported("该书不是页级格式（无 PagedSource 视图）"))
            .map_err(set_kind)?;
        let content = paged.load_page(index).map_err(set_kind)?;
        write_buf(paged_json(&content), out_ptr, out_len);
        Ok(0)
    })
}

/// 按 key 取资源原始字节（CBZ 页图 / EPUB 图片等；mime 由宿主嗅探）。
#[no_mangle]
pub unsafe extern "C" fn rrk_load_resource(
    handle: BookHandle,
    key_ptr: *const u8,
    key_len: usize,
    out_ptr: *mut *mut u8,
    out_len: *mut usize,
) -> u32 {
    guard(|| {
        if out_ptr.is_null() || out_len.is_null() {
            return Err(set_kind(RrkError::invalid("空指针")));
        }
        let key = if key_ptr.is_null() || key_len == 0 {
            String::new()
        } else {
            match std::str::from_utf8(std::slice::from_raw_parts(key_ptr, key_len)) {
                Ok(s) => s.to_string(),
                Err(e) => {
                    return Err(set_kind(RrkError::invalid(format!(
                        "资源 key 非 UTF-8: {e}"
                    ))))
                }
            }
        };
        let book = with_kernel(|k| k.book_arc(handle).map_err(set_kind))?;
        let r = book.load_resource(&ResourceKey(key)).map_err(set_kind)?;
        write_buf(r.data.to_vec(), out_ptr, out_len);
        Ok(0)
    })
}

// ---------------------------------------------------------------------------
// A 批：缓存接线 + 进度/命中/预取
// ---------------------------------------------------------------------------

fn style_of(
    font_family: &str,
    font_size: f32,
    line_height: f32,
    para_indent_em: f32,
    align: u32,
) -> rrk_model::StyleSpec {
    let mut st = rrk_model::StyleSpec::default();
    if !font_family.is_empty() {
        st.font_family = font_family.to_string();
    }
    st.font_size = font_size;
    st.line_height = line_height;
    st.para_indent_em = para_indent_em.max(0.0);
    st.align = align_of(align);
    st
}

// ---------------------------------------------------------------------------
// 样式 / 视口句柄（ABI 13：排版参数句柄化）
// ---------------------------------------------------------------------------
//
// 深审 B2：旧版四个排版出口（pages_json / page_at / hit_test / prefetch）各自
// 重复 9 个排版参数（font_ptr/font_len/font_size/line_height/para_indent_em/
// align/width/height/dpr）。加一个样式字段（如 letter_spacing）要同步改
// 4 个 C 签名 + 头文件 + 全部宿主调用点——演进成本全压在边界上。
//
// 现在改成**不透明句柄**：
//   - `rrk_style_create(...)` → StyleHandle（宿主可复用同一份样式，免重复传参）
//   - `rrk_style_set_*(handle, ...)` → 以后加样式字段 = 加 setter，**签名不动**
//   - `rrk_viewport_create(...)` → ViewportHandle（视口随窗口尺寸变化，独立生命周期）
//   - 四个排版出口只接 (style, viewport) 两个句柄
//
// 句柄是**纯值**（u64 索引 + 代数防 ABA），不透明：宿主不解释其内部。

/// 样式句柄（0 = 无效）。
pub type StyleHandle = u64;
/// 视口句柄（0 = 无效）。
pub type ViewportHandle = u64;

/// 样式/视口句柄表（进程级；样式与视口都是小对象，宿主按需创建）。
struct StyleSlot {
    generation: u64,
    spec: rrk_model::StyleSpec,
}

struct ViewportSlot {
    generation: u64,
    vp: rrk_model::Viewport,
}

static STYLES: OnceLock<Mutex<Vec<StyleSlot>>> = OnceLock::new();
static VIEWPORTS: OnceLock<Mutex<Vec<ViewportSlot>>> = OnceLock::new();
static STYLE_NEXT_GEN: AtomicU64 = AtomicU64::new(1);
static VIEWPORT_NEXT_GEN: AtomicU64 = AtomicU64::new(1);

fn styles_table() -> &'static Mutex<Vec<StyleSlot>> {
    STYLES.get_or_init(|| Mutex::new(Vec::new()))
}

fn viewports_table() -> &'static Mutex<Vec<ViewportSlot>> {
    VIEWPORTS.get_or_init(|| Mutex::new(Vec::new()))
}

/// 句柄编码：低 32 位 = 槽位下标，高 32 位 = 代数（防 ABA：槽位复用后旧句柄失效）。
fn encode_slot(index: usize, generation: u64) -> u64 {
    ((generation as u64) << 32) | (index as u64 & 0xFFFF_FFFF)
}

/// 样式句柄 → StyleSpec（拷贝一份交给调用方，避免持锁跨排版）。
fn style_spec_of(handle: StyleHandle) -> Result<rrk_model::StyleSpec, u32> {
    if handle == 0 {
        return Err(set_kind(RrkError::invalid("样式句柄为 0")));
    }
    let index = (handle & 0xFFFF_FFFF) as usize;
    let generation = handle >> 32;
    let table = lock_recover(styles_table());
    let slot = table
        .get(index)
        .ok_or_else(|| set_kind(RrkError::invalid("样式句柄越界")))?;
    if slot.generation != generation {
        return Err(set_kind(RrkError::invalid("样式句柄已失效（代数不匹配）")));
    }
    Ok(slot.spec.clone())
}

/// 视口句柄 → Viewport（拷贝）。
fn viewport_of(handle: ViewportHandle) -> Result<rrk_model::Viewport, u32> {
    if handle == 0 {
        return Err(set_kind(RrkError::invalid("视口句柄为 0")));
    }
    let index = (handle & 0xFFFF_FFFF) as usize;
    let generation = handle >> 32;
    let table = lock_recover(viewports_table());
    let slot = table
        .get(index)
        .ok_or_else(|| set_kind(RrkError::invalid("视口句柄越界")))?;
    if slot.generation != generation {
        return Err(set_kind(RrkError::invalid("视口句柄已失效（代数不匹配）")));
    }
    Ok(slot.vp)
}

/// 创建样式句柄（一次性传全部初始字段；之后用 setter 改）。
#[no_mangle]
pub unsafe extern "C" fn rrk_style_create(
    font_ptr: *const u8,
    font_len: usize,
    font_size: f32,
    line_height: f32,
    para_indent_em: f32,
    align: u32,
) -> u64 {
    guard_handle(|| {
        let font_family = if font_ptr.is_null() || font_len == 0 {
            String::new()
        } else {
            match std::str::from_utf8(std::slice::from_raw_parts(font_ptr, font_len)) {
                Ok(s) => s.to_string(),
                Err(e) => return Err(set_kind(RrkError::invalid(format!("字体名非 UTF-8: {e}")))),
            }
        };
        let spec = style_of(&font_family, font_size, line_height, para_indent_em, align);
        let generation = STYLE_NEXT_GEN.fetch_add(1, Ordering::Relaxed);
        let mut table = lock_recover(styles_table());
        // 优先复用空槽（释放过的），否则追加
        let index = match table.iter().position(|s| s.generation == 0) {
            Some(i) => i,
            None => {
                table.push(StyleSlot {
                    generation: 0,
                    spec: spec.clone(),
                });
                table.len() - 1
            }
        };
        table[index] = StyleSlot { generation, spec };
        Ok(encode_slot(index, generation))
    })
}

/// 释放样式句柄（槽位标记代数 0 = 空闲，可复用）。
#[no_mangle]
pub extern "C" fn rrk_style_destroy(handle: StyleHandle) -> u32 {
    guard(|| {
        if handle == 0 {
            return Ok(0);
        }
        let index = (handle & 0xFFFF_FFFF) as usize;
        let generation = handle >> 32;
        let mut table = lock_recover(styles_table());
        if let Some(slot) = table.get_mut(index) {
            if slot.generation == generation {
                slot.generation = 0;
            }
        }
        Ok(0)
    })
}

/// 设置字体族（UTF-8；传空串 = 恢复默认系统字体栈）。
#[no_mangle]
pub unsafe extern "C" fn rrk_style_set_font_family(
    handle: StyleHandle,
    font_ptr: *const u8,
    font_len: usize,
) -> u32 {
    guard(|| {
        let font_family = if font_ptr.is_null() || font_len == 0 {
            String::new()
        } else {
            match std::str::from_utf8(std::slice::from_raw_parts(font_ptr, font_len)) {
                Ok(s) => s.to_string(),
                Err(e) => return Err(set_kind(RrkError::invalid(format!("字体名非 UTF-8: {e}")))),
            }
        };
        let mut table = lock_recover(styles_table());
        let index = (handle & 0xFFFF_FFFF) as usize;
        let generation = handle >> 32;
        let slot = table
            .get_mut(index)
            .ok_or_else(|| set_kind(RrkError::invalid("样式句柄越界")))?;
        if slot.generation != generation {
            return Err(set_kind(RrkError::invalid("样式句柄已失效（代数不匹配）")));
        }
        slot.spec.font_family = font_family;
        Ok(0)
    })
}

/// 设置字号（pt）。
#[no_mangle]
pub extern "C" fn rrk_style_set_font_size(handle: StyleHandle, font_size: f32) -> u32 {
    guard(|| {
        let mut table = lock_recover(styles_table());
        let index = (handle & 0xFFFF_FFFF) as usize;
        let generation = handle >> 32;
        let slot = table
            .get_mut(index)
            .ok_or_else(|| set_kind(RrkError::invalid("样式句柄越界")))?;
        if slot.generation != generation {
            return Err(set_kind(RrkError::invalid("样式句柄已失效（代数不匹配）")));
        }
        slot.spec.font_size = font_size;
        Ok(0)
    })
}

/// 设置行高倍数。
#[no_mangle]
pub extern "C" fn rrk_style_set_line_height(handle: StyleHandle, line_height: f32) -> u32 {
    guard(|| {
        let mut table = lock_recover(styles_table());
        let index = (handle & 0xFFFF_FFFF) as usize;
        let generation = handle >> 32;
        let slot = table
            .get_mut(index)
            .ok_or_else(|| set_kind(RrkError::invalid("样式句柄越界")))?;
        if slot.generation != generation {
            return Err(set_kind(RrkError::invalid("样式句柄已失效（代数不匹配）")));
        }
        slot.spec.line_height = line_height;
        Ok(0)
    })
}

/// 设置首行缩进 em 数（0 = 不缩进）。
#[no_mangle]
pub extern "C" fn rrk_style_set_para_indent_em(handle: StyleHandle, para_indent_em: f32) -> u32 {
    guard(|| {
        let mut table = lock_recover(styles_table());
        let index = (handle & 0xFFFF_FFFF) as usize;
        let generation = handle >> 32;
        let slot = table
            .get_mut(index)
            .ok_or_else(|| set_kind(RrkError::invalid("样式句柄越界")))?;
        if slot.generation != generation {
            return Err(set_kind(RrkError::invalid("样式句柄已失效（代数不匹配）")));
        }
        slot.spec.para_indent_em = para_indent_em.max(0.0);
        Ok(0)
    })
}

/// 设置对齐（0=Start 1=Center 2=End 3=Justify）。
#[no_mangle]
pub extern "C" fn rrk_style_set_align(handle: StyleHandle, align: u32) -> u32 {
    guard(|| {
        let mut table = lock_recover(styles_table());
        let index = (handle & 0xFFFF_FFFF) as usize;
        let generation = handle >> 32;
        let slot = table
            .get_mut(index)
            .ok_or_else(|| set_kind(RrkError::invalid("样式句柄越界")))?;
        if slot.generation != generation {
            return Err(set_kind(RrkError::invalid("样式句柄已失效（代数不匹配）")));
        }
        slot.spec.align = align_of(align);
        Ok(0)
    })
}

/// 设置段落间距 em 数（默认 0.35em）。
#[no_mangle]
pub extern "C" fn rrk_style_set_para_spacing_em(handle: StyleHandle, para_spacing_em: f32) -> u32 {
    guard(|| {
        let mut table = lock_recover(styles_table());
        let index = (handle & 0xFFFF_FFFF) as usize;
        let generation = handle >> 32;
        let slot = table
            .get_mut(index)
            .ok_or_else(|| set_kind(RrkError::invalid("样式句柄越界")))?;
        if slot.generation != generation {
            return Err(set_kind(RrkError::invalid("样式句柄已失效（代数不匹配）")));
        }
        slot.spec.para_spacing_em = para_spacing_em.max(0.0);
        Ok(0)
    })
}

/// 设置字间距（px，默认 0.0）。
#[no_mangle]
pub extern "C" fn rrk_style_set_letter_spacing(handle: StyleHandle, letter_spacing: f32) -> u32 {
    guard(|| {
        let mut table = lock_recover(styles_table());
        let index = (handle & 0xFFFF_FFFF) as usize;
        let generation = handle >> 32;
        let slot = table
            .get_mut(index)
            .ok_or_else(|| set_kind(RrkError::invalid("样式句柄越界")))?;
        if slot.generation != generation {
            return Err(set_kind(RrkError::invalid("样式句柄已失效（代数不匹配）")));
        }
        slot.spec.letter_spacing = letter_spacing;
        Ok(0)
    })
}

/// 设置页面四边内边距（逻辑像素 px；排版时视口扣除边距，导出坐标自动偏移）。
#[no_mangle]
pub extern "C" fn rrk_style_set_page_padding(
    handle: StyleHandle,
    left: f32,
    top: f32,
    right: f32,
    bottom: f32,
) -> u32 {
    guard(|| {
        let mut table = lock_recover(styles_table());
        let index = (handle & 0xFFFF_FFFF) as usize;
        let generation = handle >> 32;
        let slot = table
            .get_mut(index)
            .ok_or_else(|| set_kind(RrkError::invalid("样式句柄越界")))?;
        if slot.generation != generation {
            return Err(set_kind(RrkError::invalid("样式句柄已失效（代数不匹配）")));
        }
        slot.spec.page_padding = rrk_model::PagePadding {
            left: left.max(0.0),
            top: top.max(0.0),
            right: right.max(0.0),
            bottom: bottom.max(0.0),
        };
        Ok(0)
    })
}

/// 向内核排版器池注册自定义字体字节（TTF/OTF/TTC）：解决宿主（如 Flutter）与
/// 内核（Parley）跨引擎渲染字宽不一致的问题——两边同时加载同一份字体字节即可。
///
/// # Safety
/// `data_ptr` 必须指向至少 `data_len` 字节的可读缓冲；内核在返回前拷贝，
/// 调用返回后宿主可立即释放该缓冲。
#[no_mangle]
pub unsafe extern "C" fn rrk_register_font_bytes(data_ptr: *const u8, data_len: usize) -> u32 {
    guard(|| {
        if data_ptr.is_null() || data_len == 0 {
            return Err(set_kind(RrkError::invalid("字体字节为空")));
        }
        let bytes = std::slice::from_raw_parts(data_ptr, data_len).to_vec();
        // 先试注册一次校验合法性
        let mut probe = rrk_layout::Layouter::new();
        if probe.register_font_bytes(bytes.clone()) == 0 {
            return Err(set_kind(RrkError::corrupt("无法解析的字体字节")));
        }
        lock_recover(registered_fonts_list()).push(bytes.clone());
        for slot in layout_pool() {
            let mut guard = lock_recover(slot);
            if let Some(l) = guard.as_mut() {
                l.register_font_bytes(bytes.clone());
            }
        }
        Ok(0)
    })
}

/// 创建视口句柄（CSS 像素尺寸 + dpr）。
#[no_mangle]
pub extern "C" fn rrk_viewport_create(width: f32, height: f32, dpr: f32) -> u64 {
    guard_handle(|| {
        let vp = rrk_model::Viewport { width, height, dpr };
        let generation = VIEWPORT_NEXT_GEN.fetch_add(1, Ordering::Relaxed);
        let mut table = lock_recover(viewports_table());
        let index = match table.iter().position(|s| s.generation == 0) {
            Some(i) => i,
            None => {
                table.push(ViewportSlot { generation: 0, vp });
                table.len() - 1
            }
        };
        table[index] = ViewportSlot { generation, vp };
        Ok(encode_slot(index, generation))
    })
}

/// 释放视口句柄。
#[no_mangle]
pub extern "C" fn rrk_viewport_destroy(handle: ViewportHandle) -> u32 {
    guard(|| {
        if handle == 0 {
            return Ok(0);
        }
        let index = (handle & 0xFFFF_FFFF) as usize;
        let generation = handle >> 32;
        let mut table = lock_recover(viewports_table());
        if let Some(slot) = table.get_mut(index) {
            if slot.generation == generation {
                slot.generation = 0;
            }
        }
        Ok(0)
    })
}

/// 更新视口尺寸（窗口旋转 / 分屏；dpr 不变）。
#[no_mangle]
pub extern "C" fn rrk_viewport_set_size(handle: ViewportHandle, width: f32, height: f32) -> u32 {
    guard(|| {
        let mut table = lock_recover(viewports_table());
        let index = (handle & 0xFFFF_FFFF) as usize;
        let generation = handle >> 32;
        let slot = table
            .get_mut(index)
            .ok_or_else(|| set_kind(RrkError::invalid("视口句柄越界")))?;
        if slot.generation != generation {
            return Err(set_kind(RrkError::invalid("视口句柄已失效（代数不匹配）")));
        }
        slot.vp.width = width;
        slot.vp.height = height;
        Ok(0)
    })
}

/// 更新视口 dpr。
#[no_mangle]
pub extern "C" fn rrk_viewport_set_dpr(handle: ViewportHandle, dpr: f32) -> u32 {
    guard(|| {
        let mut table = lock_recover(viewports_table());
        let index = (handle & 0xFFFF_FFFF) as usize;
        let generation = handle >> 32;
        let slot = table
            .get_mut(index)
            .ok_or_else(|| set_kind(RrkError::invalid("视口句柄越界")))?;
        if slot.generation != generation {
            return Err(set_kind(RrkError::invalid("视口句柄已失效（代数不匹配）")));
        }
        slot.vp.dpr = dpr;
        Ok(0)
    })
}

/// FFI `align` 整数 → 模型枚举（0=Start 1=Center 2=End 3=Justify，越界按 Start）。
fn align_of(code: u32) -> rrk_model::Align {
    use rrk_model::Align;
    match code {
        1 => Align::Center,
        2 => Align::End,
        3 => Align::Justify,
        _ => Align::Start,
    }
}

fn cache_key(
    content_hash: u64,
    style: &rrk_model::StyleSpec,
    vp: &rrk_model::Viewport,
    chapter: u32,
) -> rrk_cache::CacheKey {
    rrk_cache::CacheKey::new(
        content_hash,
        rrk_model::style_hash(style),
        rrk_model::viewport_hash(vp),
        rrk_cache::CacheKind::Layout,
    )
    .with_part(chapter)
}

/// 配置三要素缓存（目录 + 内存上限字节；传空路径 = 关闭磁盘缓存）。
#[no_mangle]
pub unsafe extern "C" fn rrk_cache_configure(
    dir_ptr: *const u8,
    dir_len: usize,
    mem_bytes: usize,
) -> u32 {
    guard(|| {
        let dir = if dir_ptr.is_null() || dir_len == 0 {
            String::new()
        } else {
            match std::str::from_utf8(std::slice::from_raw_parts(dir_ptr, dir_len)) {
                Ok(s) => s.to_string(),
                Err(e) => {
                    return Err(set_kind(RrkError::invalid(format!(
                        "缓存目录非 UTF-8: {e}"
                    ))))
                }
            }
        };
        let mut guard = lock_recover(&CACHE);
        *guard = if dir.is_empty() {
            None
        } else {
            let store = rrk_cache::DiskStore::open(&dir).map_err(set_kind)?;
            Some((store, rrk_cache::MemoryCache::new(mem_bytes.max(1 << 20))))
        };
        Ok(0)
    })
}

/// 配置**内容级**缓存（issue #12：目录树 / 章文本 / 章大纲；命中免重新解析）。
///
/// key 只含 `content_hash`（不随样式/视口变）：内容变了整本失效，同文件重开
/// 命中；空路径 = 关闭。与布局缓存（`rrk_cache_configure`）互不干扰。
#[no_mangle]
pub unsafe extern "C" fn rrk_content_cache_configure(
    dir_ptr: *const u8,
    dir_len: usize,
    mem_bytes: usize,
) -> u32 {
    guard(|| {
        let dir = if dir_ptr.is_null() || dir_len == 0 {
            String::new()
        } else {
            match std::str::from_utf8(std::slice::from_raw_parts(dir_ptr, dir_len)) {
                Ok(s) => s.to_string(),
                Err(e) => {
                    return Err(set_kind(RrkError::invalid(format!(
                        "缓存目录非 UTF-8: {e}"
                    ))))
                }
            }
        };
        with_kernel(|k| {
            k.configure_content_cache(&dir, mem_bytes)
                .map_err(set_kind)?;
            Ok(0)
        })
    })
}

/// 独立配置 **open 索引缓存**（additive，ABI 12；深审 B4）。
///
/// 未调用本出口时，open 索引缓存跟随内容级缓存的目录（旧宿主行为不变）；
/// 调用后开关与目录完全独立——可只开 open 索引不缓存章文本，或关掉内容级
/// 缓存仍保留 open 索引。空路径 = 显式关闭 open 索引持久化。
/// open 索引只走 C2 磁盘层、不占 C1 内存 LRU，故没有 mem_bytes 参数。
#[no_mangle]
pub unsafe extern "C" fn rrk_open_index_cache_configure(dir_ptr: *const u8, dir_len: usize) -> u32 {
    guard(|| {
        let dir = if dir_ptr.is_null() || dir_len == 0 {
            String::new()
        } else {
            match std::str::from_utf8(std::slice::from_raw_parts(dir_ptr, dir_len)) {
                Ok(s) => s.to_string(),
                Err(e) => {
                    return Err(set_kind(RrkError::invalid(format!(
                        "缓存目录非 UTF-8: {e}"
                    ))))
                }
            }
        };
        with_kernel(|k| {
            k.configure_open_index_cache(&dir).map_err(set_kind)?;
            Ok(0)
        })
    })
}

/// 设置磁盘缓存配额（additive，ABI 12；深审 B5）。
///
/// `max_bytes = 0` = 关闭裁剪（默认，保持旧行为）。设置后每个 `DiskStore`
/// 在下次 `save` 时按自身目录独立裁剪到该上限（按 mtime 删最旧）。
/// **惰性生效**：已存在的超限目录在下一次写入时才裁剪。进程级全局，
/// 布局缓存 / 内容级缓存 / open 索引缓存同时受约束。
#[no_mangle]
pub extern "C" fn rrk_cache_set_disk_limit(max_bytes: u64) -> u32 {
    guard(|| {
        rrk_cache::set_disk_limit(max_bytes);
        Ok(0)
    })
}

/// 内容级缓存命中统计 JSON（issue #12：可观测性）：
/// `{"toc":{"hits","misses"},"chapter":{…},"outline":{…},"open":{…}}`。
/// `open` = open 索引（entries/pages/toc_raw）持久化命中（ROADMAP 章级/页级缓存持久化）。
#[no_mangle]
pub unsafe extern "C" fn rrk_content_cache_stats(
    out_ptr: *mut *mut u8,
    out_len: *mut usize,
) -> u32 {
    guard(|| {
        if out_ptr.is_null() || out_len.is_null() {
            return Err(set_kind(RrkError::invalid("空指针")));
        }
        let s = with_kernel(|k| Ok(k.content_cache_stats()))?;
        let mut out = String::with_capacity(220);
        let _ = write!(
            out,
            "{{\"toc\":{{\"hits\":{},\"misses\":{}}},\"chapter\":{{\"hits\":{},\"misses\":{}}},\"outline\":{{\"hits\":{},\"misses\":{}}},\"open\":{{\"hits\":{},\"misses\":{}}}}}",
            s.toc_hits, s.toc_misses, s.chapter_hits, s.chapter_misses, s.outline_hits, s.outline_misses,
            s.open_hits, s.open_misses
        );
        write_buf(out.into_bytes(), out_ptr, out_len);
        Ok(0)
    })
}

/// 汇总观测统计（第三方接入面）：
/// `{"open_books","searches","indexes","layout":{"hits","misses"},"content":{…}}`。
/// 排版计数为进程级累计（不随书关闭清零）；内容缓存计数见
/// [`rrk_content_cache_stats`]（可清零）。
#[no_mangle]
pub unsafe extern "C" fn rrk_stats(out_ptr: *mut *mut u8, out_len: *mut usize) -> u32 {
    guard(|| {
        if out_ptr.is_null() || out_len.is_null() {
            return Err(set_kind(RrkError::invalid("空指针")));
        }
        let (books, searches, indexes, content) = with_kernel(|k| {
            Ok((
                k.open_count(),
                k.search_count(),
                k.index_count(),
                k.content_cache_stats(),
            ))
        })?;
        let mut out = String::with_capacity(320);
        let _ = write!(
            out,
            "{{\"open_books\":{books},\"searches\":{searches},\"indexes\":{indexes},\"layout\":{{\"hits\":{},\"misses\":{}}},\"content\":{{\"toc\":{{\"hits\":{},\"misses\":{}}},\"chapter\":{{\"hits\":{},\"misses\":{}}},\"outline\":{{\"hits\":{},\"misses\":{}}},\"open\":{{\"hits\":{},\"misses\":{}}}}}}}",
            LAYOUT_HITS.load(Ordering::Relaxed),
            LAYOUT_MISSES.load(Ordering::Relaxed),
            content.toc_hits,
            content.toc_misses,
            content.chapter_hits,
            content.chapter_misses,
            content.outline_hits,
            content.outline_misses,
            content.open_hits,
            content.open_misses,
        );
        write_buf(out.into_bytes(), out_ptr, out_len);
        Ok(0)
    })
}

// ---------------------------------------------------------------------------
// 进度 / 坐标映射 / 选区取文（进度条、UTF-16 绑定、标注——第三方接入面）
// ---------------------------------------------------------------------------

/// 语义坐标 → 全书进度百分比 [0,1]（估算口径，见 `Kernel::progress_of`）。
#[no_mangle]
pub unsafe extern "C" fn rrk_progress_of(
    handle: BookHandle,
    chapter: u32,
    byte_offset: u32,
    out_percent: *mut f32,
) -> u32 {
    guard(|| {
        if out_percent.is_null() {
            return Err(set_kind(RrkError::invalid("空指针")));
        }
        with_kernel(|k| {
            *out_percent = k
                .progress_of(handle, chapter, byte_offset)
                .map_err(set_kind)?;
            Ok(0)
        })
    })
}

/// 进度百分比 [0,1] → `(chapter, 章内字节偏移)`（`rrk_progress_of` 的逆）。
#[no_mangle]
pub unsafe extern "C" fn rrk_locate(
    handle: BookHandle,
    percent: f32,
    out_chapter: *mut u32,
    out_offset: *mut u32,
) -> u32 {
    guard(|| {
        if out_chapter.is_null() || out_offset.is_null() {
            return Err(set_kind(RrkError::invalid("空指针")));
        }
        with_kernel(|k| {
            let (c, o) = k.locate(handle, percent).map_err(set_kind)?;
            *out_chapter = c;
            *out_offset = o;
            Ok(0)
        })
    })
}

/// 批量偏移映射：章文本 UTF-8 字节偏移 ↔ UTF-16 code unit 偏移。
///
/// `direction`：0 = 字节→UTF-16，1 = UTF-16→字节；输入 `in_ptr` 为 `count` 个
/// u32 小端，输出缓冲同样为 `count` 个 u32 小端（调用方 `rrk_buf_free`）。
#[no_mangle]
pub unsafe extern "C" fn rrk_map_offsets(
    handle: BookHandle,
    chapter: u32,
    direction: u32,
    in_ptr: *const u32,
    count: usize,
    out_ptr: *mut *mut u8,
    out_len: *mut usize,
) -> u32 {
    guard(|| {
        if out_ptr.is_null() || out_len.is_null() {
            return Err(set_kind(RrkError::invalid("空指针")));
        }
        if count == 0 {
            write_buf(Vec::new(), out_ptr, out_len);
            return Ok(0);
        }
        if in_ptr.is_null() {
            return Err(set_kind(RrkError::invalid("空指针")));
        }
        let offsets = std::slice::from_raw_parts(in_ptr, count);
        with_kernel(|k| {
            let mapped = k
                .map_offsets(handle, chapter, direction == 0, offsets)
                .map_err(set_kind)?;
            let mut bytes = Vec::with_capacity(mapped.len() * 4);
            for v in mapped {
                bytes.extend_from_slice(&v.to_le_bytes());
            }
            write_buf(bytes, out_ptr, out_len);
            Ok(0)
        })
    })
}

/// 选区取文：`[start, end)` 夹到字符边界后返回章文本切片（UTF-8 缓冲）。
#[no_mangle]
pub unsafe extern "C" fn rrk_slice_text(
    handle: BookHandle,
    chapter: u32,
    start: u32,
    end: u32,
    out_ptr: *mut *mut u8,
    out_len: *mut usize,
) -> u32 {
    guard(|| {
        if out_ptr.is_null() || out_len.is_null() {
            return Err(set_kind(RrkError::invalid("空指针")));
        }
        with_kernel(|k| {
            let s = k
                .slice_text(handle, chapter, start, end)
                .map_err(set_kind)?;
            write_buf(s.into_bytes(), out_ptr, out_len);
            Ok(0)
        })
    })
}

/// 章标题块（issue #13 轻量出口）：JSON `[{"level":n,"text":"..."}]`，
/// 走章内容级缓存（命中免解析）；无标题/图片章返回 `[]`。
#[no_mangle]
pub unsafe extern "C" fn rrk_load_headings(
    handle: BookHandle,
    chapter: u32,
    out_ptr: *mut *mut u8,
    out_len: *mut usize,
) -> u32 {
    guard(|| {
        if out_ptr.is_null() || out_len.is_null() {
            return Err(set_kind(RrkError::invalid("空指针")));
        }
        with_kernel(|k| {
            let hs = k.chapter_headings(handle, chapter).map_err(set_kind)?;
            let mut s = String::with_capacity(64 * hs.len().max(1));
            s.push('[');
            for (i, (level, text)) in hs.iter().enumerate() {
                if i > 0 {
                    s.push(',');
                }
                s.push_str("{\"level\":");
                let _ = write!(s, "{level},\"text\":");
                json_str(text, &mut s);
                s.push('}');
            }
            s.push(']');
            write_buf(s.into_bytes(), out_ptr, out_len);
            Ok(0)
        })
    })
}
/// 从 FFI 原始参数构造样式（字体名非 UTF-8 → Invalid 参数错误）。
/// 排版一章 → 结构化页（三要素缓存口径：C1 内存 → C2 磁盘 → 排版落盘 + 保护窗口）。
///
/// **锁纪律**：先取 `Arc<dyn BookSource>` 出内核锁再干活——载章（解压/清洗）、排版、
/// 磁盘缓存 IO 全在内核锁外进行，任何其它 FFI 调用不再被排版/光栅化阻塞。
/// `pages_json` / `page_at` / `hit_test` / `prefetch` 共用本函数，直连结构化数据。
fn layout_pages_cached(
    handle: BookHandle,
    chapter_id: u32,
    style: &rrk_model::StyleSpec,
    vp: &rrk_model::Viewport,
) -> Result<Vec<rrk_model::LayoutPage>, u32> {
    let book = with_kernel(|k| k.book_arc(handle).map_err(set_kind))?;
    let key = cache_key(book.meta().content_hash, style, vp, chapter_id);

    // C1 内存 → C2 磁盘（命中免排版）
    let cached = {
        let mut cache_guard = lock_recover(&CACHE);
        match cache_guard.as_mut() {
            Some((store, mem)) => {
                if let Some(bytes) = mem.get(&key) {
                    rrk_model::decode_pages(bytes)
                } else if let Some(bytes) = store.load(&key) {
                    let pages = rrk_model::decode_pages(&bytes);
                    if pages.is_some() {
                        mem.protect(key);
                        mem.put(key, bytes);
                    }
                    pages
                } else {
                    None
                }
            }
            None => None,
        }
    };
    if let Some(pages) = cached {
        LAYOUT_HITS.fetch_add(1, Ordering::Relaxed);
        return Ok(pages);
    }
    LAYOUT_MISSES.fetch_add(1, Ordering::Relaxed);

    // miss：载章（走内容级缓存三段式，免重复解压清洗） + 排版（内核锁外；排版器只在 layout 期间短暂持锁；
    // 取消走 per-request 令牌——本请求登记在册，别人启动不影响它）
    let (book, cached_chap, chap_key) =
        with_kernel(|k| k.chapter_lookup(handle, chapter_id).map_err(set_kind))?;
    let content = match cached_chap {
        Some(c) => c,
        None => {
            let c = book.load_chapter(chapter_id).map_err(set_kind)?;
            let _ = with_kernel(|k| {
                k.chapter_store(chap_key, &c);
                Ok(())
            });
            c
        }
    };
    let pages = {
        let run = LayoutRun::begin(handle);
        let mut guard = acquire_layouter();
        let layouter = guard.get_or_insert_with(new_layouter_with_fonts);
        layouter
            .layout_cancellable(&content, style, vp, &run.token)
            .map_err(set_kind)?
    };
    let payload = rrk_model::encode_pages(&pages);
    if let Some((store, mem)) = lock_recover(&CACHE).as_mut() {
        let _ = store.save(&key, &payload);
        mem.protect(key);
        mem.put(key, payload);
    }
    Ok(pages)
}

/// 排版一章 → 页 JSON（三要素缓存口径：命中免排版；miss 排完落盘 + 保护窗口）。
#[no_mangle]
pub unsafe extern "C" fn rrk_pages_json(
    handle: BookHandle,
    chapter_id: u32,
    style: StyleHandle,
    viewport: ViewportHandle,
    out_ptr: *mut *mut u8,
    out_len: *mut usize,
) -> u32 {
    guard(|| {
        if out_ptr.is_null() || out_len.is_null() {
            return Err(set_kind(RrkError::invalid("空指针")));
        }
        let style = style_spec_of(style)?;
        let vp = viewport_of(viewport)?;
        let pages = layout_pages_cached(handle, chapter_id, &style, &vp)?;
        write_buf(pages_to_json(&pages), out_ptr, out_len);
        Ok(0)
    })
}

/// 语义坐标 → 页下标（进度恢复；缓存命中免排版）。
#[no_mangle]
pub unsafe extern "C" fn rrk_page_at(
    handle: BookHandle,
    chapter_id: u32,
    char_offset: u32,
    style: StyleHandle,
    viewport: ViewportHandle,
    out_page: *mut u32,
) -> u32 {
    guard(|| {
        if out_page.is_null() {
            return Err(set_kind(RrkError::invalid("空指针")));
        }
        // 复用同一排版链路（含缓存），直连结构化数据——不再整章 JSON 序列化后再回扫
        let style = style_spec_of(style)?;
        let vp = viewport_of(viewport)?;
        let pages = layout_pages_cached(handle, chapter_id, &style, &vp)?;
        let idx = rrk_layout::page_at(
            &pages,
            rrk_model::SemanticPos {
                chapter: chapter_id,
                char_offset,
            },
        )
        .unwrap_or(0);
        *out_page = idx as u32;
        Ok(0)
    })
}

/// 页内 x → 字节偏移（纯函数，供 `rrk_hit_test` 与单测共用）。
///
/// **深审 A2 彻底解（RLAY schema 3）**：查页内 **cluster 边界表**——
/// 排版时把 parley 的字素边界连同其像素 x 一起写进 `TextRun.clusters`，
/// 落点直接命中最近的合法 UTF-8 边界（parley 的 cluster 本就是字素边界），
/// 因此**不再需要为吸附边界而载章**（旧实现每次 hit_test 都要过一次
/// 内容级缓存三段式，miss 时整章 inflate + 清洗只为吸附几个字节）。
///
/// 旧实现按字节比例插值：中文 3 字节 / emoji 4 字节会落在字符中间，
/// 宿主拿去切字符串即 panic（被 `guard` 兜成 2001）；比例插值在西文与
/// 非默认字号下也整体偏移。
///
/// 越界钳制：x 在行首前 → 行首；x 在最右 run 之后 → 行末；
/// y 越界由调用方钳行后传入。返回值恒为合法 UTF-8 字符边界。
fn run_offset_at(x: f32, runs: &[rrk_model::TextRun], hit_line: u32, hit_range: (u32, u32)) -> u32 {
    let mut right_edge = f32::NEG_INFINITY;
    let mut hit: Option<&rrk_model::TextRun> = None;
    for r in runs.iter() {
        if r.line != hit_line {
            continue;
        }
        // 未知宽度（v1 旧缓存）无法判右缘：视为延伸到无穷，避免误钄行末
        let edge = if r.width > 0.0 {
            r.x + r.width
        } else {
            f32::INFINITY
        };
        right_edge = right_edge.max(edge);
        if x >= r.x {
            hit = Some(r);
        }
    }
    // x 越到本行最右 run 之后 → 行末（不落到最后一个 cluster 起点）
    if x > right_edge {
        return hit_range.1;
    }
    let Some(r) = hit else {
        // x 在本行所有 run 之前 → 行首
        return hit_range.0;
    };
    let clamp = |v: u32| {
        v.clamp(r.range.0, r.range.1)
            .clamp(hit_range.0, hit_range.1)
    };
    if r.clusters.is_empty() {
        // 防御性：没有 cluster 表（旧 payload 已被 schema 丢弃，这里只防
        // 手工构造的 run）→ 退回 run 起点，恒为合法边界。
        return clamp(r.range.0);
    }
    // cluster 表按 x 升序：找最后一个 cx <= x_rel 的项 → 即落点左侧最近的
    // 合法字符边界。
    let x_rel = x - r.x;
    let idx = r.clusters.partition_point(|(_, cx)| *cx <= x_rel);
    let off = if idx == 0 {
        r.clusters[0].0
    } else {
        r.clusters[idx - 1].0
    };
    clamp(off)
}

/// 页内命中测试：(页内 x, y) → 语义偏移 + 命中内链/插图。
///
/// 文本落点走 `run_offset_at` 的 cluster 边界表（恒为合法 UTF-8 边界），
/// 再按章内链区间与页内插图矩形回填 `link` / `image`。
#[no_mangle]
pub unsafe extern "C" fn rrk_hit_test(
    handle: BookHandle,
    chapter_id: u32,
    page_index: u32,
    x: f32,
    y: f32,
    style: StyleHandle,
    viewport: ViewportHandle,
    out_ptr: *mut *mut u8,
    out_len: *mut usize,
) -> u32 {
    guard(|| {
        if out_ptr.is_null() || out_len.is_null() {
            return Err(set_kind(RrkError::invalid("空指针")));
        }
        let style = style_spec_of(style)?;
        let vp = viewport_of(viewport)?;
        let pages = layout_pages_cached(handle, chapter_id, &style, &vp)?;
        let page = pages
            .get(page_index as usize)
            .ok_or_else(|| set_kind(RrkError::invalid("页越界")))?;

        // 0) 先检查是否点中页内插图
        let hit_image = page
            .images
            .iter()
            .find(|im| x >= im.x && x <= im.x + im.w && y >= im.y && y <= im.y + im.h)
            .map(|im| im.key.0.clone());

        // 找目标页的行（按累计行高定位 y，扣除顶部 padding）：落到行间即归上一行，
        // 超出末行钳到最后一行（旧实现 y 越界静默返回 offset 0/line 0）。
        let mut y_cursor = style.page_padding.top;
        let mut hit_line = (page.lines.len().saturating_sub(1)) as u32;
        let mut hit_range = (0u32, 0u32);
        for (i, l) in page.lines.iter().enumerate() {
            if y < y_cursor + l.height || i + 1 == page.lines.len() {
                hit_line = i as u32;
                hit_range = (l.start, l.end);
                break;
            }
            y_cursor += l.height;
        }
        // 深审 A2 彻底解：查页内 cluster 边界表定位，**不载章**
        let best = run_offset_at(x, &page.runs, hit_line, hit_range);

        // 检查落点是否命中内链（走章内容缓存，若未缓存则锁外载入）
        let hit_link = {
            let (book, cached, key) =
                with_kernel(|k| k.chapter_lookup(handle, chapter_id).map_err(set_kind))?;
            let content = match cached {
                Some(c) => c,
                None => {
                    let c = book.load_chapter(chapter_id).map_err(set_kind)?;
                    let _ = with_kernel(|k| {
                        k.chapter_store(key, &c);
                        Ok(())
                    });
                    c
                }
            };
            content
                .link_ranges
                .iter()
                .find(|l| best >= l.range.start && best < l.range.end)
                .map(|l| l.href.clone())
        };

        let mut out = String::with_capacity(128);
        let _ = write!(
            out,
            "{{\"offset\":{},\"line\":{},\"range\":[{},{}],\"link\":",
            best, hit_line, hit_range.0, hit_range.1
        );
        match &hit_link {
            Some(href) => json_str(href, &mut out),
            None => out.push_str("null"),
        }
        out.push_str(",\"image\":");
        match &hit_image {
            Some(key) => json_str(key, &mut out),
            None => out.push_str("null"),
        }
        out.push('}');
        write_buf(out.into_bytes(), out_ptr, out_len);
        Ok(0)
    })
}

/// 计算页内给定字节区间 `[start_byte, end_byte)` 的高亮/选区矩形列表（纯函数）。
fn rects_for_range_on_page(
    page: &rrk_model::LayoutPage,
    start_byte: u32,
    end_byte: u32,
    pad_top: f32,
) -> Vec<(f32, f32, f32, f32, u32)> {
    let (s, e) = if start_byte <= end_byte {
        (start_byte, end_byte)
    } else {
        (end_byte, start_byte)
    };
    if s >= e {
        return Vec::new();
    }
    let mut line_tops = Vec::with_capacity(page.lines.len());
    let mut y_cur = pad_top;
    for l in &page.lines {
        line_tops.push((y_cur, l.height));
        y_cur += l.height;
    }

    let mut rects: Vec<(f32, f32, f32, f32, u32)> = Vec::new();
    for (line_idx, &(line_y, line_h)) in line_tops.iter().enumerate() {
        let line_u32 = line_idx as u32;
        let mut x_min = f32::INFINITY;
        let mut x_max = f32::NEG_INFINITY;
        for r in page.runs.iter().filter(|r| r.line == line_u32) {
            let rs = r.range.0.max(s);
            let re = r.range.1.min(e);
            if rs >= re {
                continue;
            }
            let (rx0, rx1) = if r.clusters.is_empty() {
                (r.x, r.x + r.width)
            } else {
                // clusters 按 x 升序：(offset, rel_x)。选区起点若落在某个 cluster
                // 内部，必须从**该 cluster 起点**开始（不能回退到 run 起点），
                // 否则 `[6,7)` 这类区间会把前面的字也涂上。
                let mut c_start: Option<f32> = None;
                let mut c_end = r.width;
                for (k, &(off, cx)) in r.clusters.iter().enumerate() {
                    let next_off = r.clusters.get(k + 1).map(|c| c.0).unwrap_or(r.range.1);
                    let next_cx = r.clusters.get(k + 1).map(|c| c.1).unwrap_or(r.width);
                    if off < re && next_off > rs {
                        c_start.get_or_insert(cx);
                        c_end = next_cx;
                    }
                }
                let c_start = c_start.unwrap_or(0.0);
                (r.x + c_start, r.x + c_end.max(c_start))
            };
            x_min = x_min.min(rx0);
            x_max = x_max.max(rx1);
        }
        if x_min < x_max {
            rects.push((x_min, line_y, x_max - x_min, line_h, line_u32));
        }
    }
    rects
}

/// 选区/搜索高亮/划线笔记矩形反查：给定章内 UTF-8 字节区间 `[start_byte, end_byte)`，
/// 返回它在目标页上的包围矩形列表 JSON：`[{"x":..,"y":..,"w":..,"h":..,"line":..}]`。
///
/// # Safety
/// `out_ptr` / `out_len` 必须是可写的有效指针；成功时写入内核分配的缓冲，
/// 调用方负责 `rrk_buf_free`。
#[no_mangle]
pub unsafe extern "C" fn rrk_rects_for_range(
    handle: BookHandle,
    chapter_id: u32,
    page_index: u32,
    start_byte: u32,
    end_byte: u32,
    style: StyleHandle,
    viewport: ViewportHandle,
    out_ptr: *mut *mut u8,
    out_len: *mut usize,
) -> u32 {
    guard(|| {
        if out_ptr.is_null() || out_len.is_null() {
            return Err(set_kind(RrkError::invalid("空指针")));
        }
        let style = style_spec_of(style)?;
        let vp = viewport_of(viewport)?;
        let pages = layout_pages_cached(handle, chapter_id, &style, &vp)?;
        let page = pages
            .get(page_index as usize)
            .ok_or_else(|| set_kind(RrkError::invalid("页越界")))?;
        let rects = rects_for_range_on_page(page, start_byte, end_byte, style.page_padding.top);
        let mut s = String::with_capacity(64 * rects.len().max(1));
        s.push('[');
        for (i, (x, y, w, h, line)) in rects.iter().enumerate() {
            if i > 0 {
                s.push(',');
            }
            let _ = write!(
                s,
                "{{\"x\":{x},\"y\":{y},\"w\":{w},\"h\":{h},\"line\":{line}}}"
            );
        }
        s.push(']');
        write_buf(s.into_bytes(), out_ptr, out_len);
        Ok(0)
    })
}

/// 请求取消进行中的排版（尽力取消，块粒度）：布局在块间检查令牌并以
/// `Cancelled`（1005）返回。只对**登记在册**的在飞布局生效，无进行中布局
/// 时置位无人可见、天然无副作用（不残留、不影响下一次布局）。
/// 取消**所有**在飞排版（尽力语义：只对已开始的布局生效，无进行中布局时
/// 无副作用）。多窗口只想取消单个窗口时用 `rrk_layout_cancel_book`。
#[no_mangle]
pub extern "C" fn rrk_layout_cancel() -> u32 {
    guard(|| {
        for (_, token) in lock_recover(&LAYOUTS_ACTIVE).iter() {
            token.store(true, Ordering::Relaxed);
        }
        Ok(0)
    })
}

/// 按书取消在飞排版（v11 增量 ABI）：只置位目标书的布局令牌，
/// 不误杀其它窗口/预取请求（`rrk_layout_cancel` 保持「取消全部」语义）。
#[no_mangle]
pub extern "C" fn rrk_layout_cancel_book(handle: BookHandle) -> u32 {
    guard(|| {
        for (h, token) in lock_recover(&LAYOUTS_ACTIVE).iter() {
            if *h == handle {
                token.store(true, Ordering::Relaxed);
            }
        }
        Ok(0)
    })
}

/// 远跳预取：预热本章布局 + 保护窗口（当前章 + 相邻章）。
#[no_mangle]
pub unsafe extern "C" fn rrk_prefetch(
    handle: BookHandle,
    chapter_id: u32,
    style: StyleHandle,
    viewport: ViewportHandle,
) -> u32 {
    guard(|| {
        // 当前章与相邻章各排一遍（走缓存链路自动落盘/保护；只排版，不产 JSON、不持内核锁）
        let style = style_spec_of(style)?;
        let vp = viewport_of(viewport)?;
        for target in [chapter_id.saturating_sub(1), chapter_id, chapter_id + 1] {
            let _ = layout_pages_cached(handle, target, &style, &vp);
        }
        Ok(0)
    })
}

// ---------------------------------------------------------------------------
// 图像工具（issue #8）：纯字节能力，与书句柄无关
// ---------------------------------------------------------------------------

/// 只读图片头取尺寸：成功 → `{"width","height","format","mime"}` + code 0；
/// 无法识别（含空指针/畸形）→ code 2，不产出缓冲。
///
/// **不解码像素**：只扫头部（PNG IHDR / JPEG SOFn / GIF / BMP / WebP chunk），
/// 供宿主做行内插图测量与页尺寸表，多 MB 图片也不产生分配。
#[no_mangle]
pub unsafe extern "C" fn rrk_image_dimensions(
    data: *const u8,
    len: usize,
    out_ptr: *mut *mut u8,
    out_len: *mut usize,
) -> u32 {
    guard(|| {
        if out_ptr.is_null() || out_len.is_null() {
            return Err(set_kind(RrkError::invalid("空指针")));
        }
        *out_ptr = std::ptr::null_mut();
        *out_len = 0;
        if data.is_null() || len == 0 {
            return Ok(2); // 空输入 = 无尺寸（软结果）
        }
        let bytes = std::slice::from_raw_parts(data, len);
        match rrk_image::dimensions(bytes) {
            Some(s) => {
                let mut json = String::with_capacity(96);
                json.push_str(&format!(
                    "{{\"width\":{},\"height\":{},\"format\":",
                    s.width, s.height
                ));
                json_str(s.format.name(), &mut json);
                json.push_str(",\"mime\":");
                json_str(s.format.mime(), &mut json);
                json.push('}');
                write_buf(json.into_bytes(), out_ptr, out_len);
                Ok(0)
            }
            None => Ok(2),
        }
    })
}

/// BGRA 原始位图 → PNG 字节（code 0 = 成功，缓冲由调用方 `rrk_buf_free` 释放）。
///
/// `src/src_len` 为**调用方持有**的位图缓冲（内核只读、不接管所有权，零拷贝入参）；
/// `stride` 传 0 = 紧凑 `width*4`。逐行 BGRA→RGBA 后直接 deflate，不打整幅中间缓冲。
#[no_mangle]
pub unsafe extern "C" fn rrk_encode_png_bgra(
    width: u32,
    height: u32,
    stride: usize,
    src: *const u8,
    src_len: usize,
    out_ptr: *mut *mut u8,
    out_len: *mut usize,
) -> u32 {
    guard(|| {
        if out_ptr.is_null() || out_len.is_null() {
            return Err(set_kind(RrkError::invalid("空指针")));
        }
        *out_ptr = std::ptr::null_mut();
        *out_len = 0;
        if src.is_null() || src_len == 0 {
            return Err(set_kind(RrkError::invalid("位图缓冲为空")));
        }
        let pixels = std::slice::from_raw_parts(src, src_len);
        let png = rrk_image::encode_png_bgra(width, height, stride, pixels).map_err(set_kind)?;
        write_buf(png, out_ptr, out_len);
        Ok(0)
    })
}

/// 解码整图并等比缩到 `max_edge`（长边）→ RGBA 缓冲 + 尺寸（第三方接入面）。
///
/// 原图已在 `max_edge` 内则不缩仅解码；AVIF/HEIC 等内核不解像素的格式报
/// `UnsupportedFormat`（1002，宿主取原始字节自行解码）。缓冲由 `rrk_buf_free` 释放。
#[no_mangle]
pub unsafe extern "C" fn rrk_image_thumbnail(
    data: *const u8,
    len: usize,
    max_edge: u32,
    out_ptr: *mut *mut u8,
    out_len: *mut usize,
    out_w: *mut u32,
    out_h: *mut u32,
) -> u32 {
    guard(|| {
        if out_ptr.is_null() || out_len.is_null() || out_w.is_null() || out_h.is_null() {
            return Err(set_kind(RrkError::invalid("空指针")));
        }
        if data.is_null() || len == 0 {
            return Err(set_kind(RrkError::invalid("空输入")));
        }
        let bytes = std::slice::from_raw_parts(data, len);
        let t = rrk_image::thumbnail(bytes, max_edge).map_err(set_kind)?;
        *out_w = t.width;
        *out_h = t.height;
        write_buf(t.rgba, out_ptr, out_len);
        Ok(0)
    })
}

// ---------------------------------------------------------------------------
// 检索（issue #9）：全书搜索（拉模式分块 + 可取消）与 BM25 索引
// ---------------------------------------------------------------------------

/// 读调用方传入的 UTF-8 串（空指针/零长 → 空串）。
unsafe fn read_utf8(ptr: *const u8, len: usize, what: &str) -> Result<String, u32> {
    if ptr.is_null() || len == 0 {
        return Ok(String::new());
    }
    match std::str::from_utf8(std::slice::from_raw_parts(ptr, len)) {
        Ok(s) => Ok(s.to_string()),
        Err(e) => Err(set_kind(RrkError::invalid(format!("{what}非 UTF-8: {e}")))),
    }
}

/// 检索批次 → JSON：
/// `{"hits":[{"chapter","offset","len","snippet","snippetOffset"}],"scanned","total","done"}`
fn search_page_json(page: &rrk_search::SearchPage) -> Vec<u8> {
    let mut s = String::with_capacity(96 * page.hits.len().max(1) + 64);
    s.push_str("{\"hits\":[");
    for (i, h) in page.hits.iter().enumerate() {
        if i > 0 {
            s.push(',');
        }
        s.push_str(&format!(
            "{{\"chapter\":{},\"offset\":{},\"len\":{},\"snippet\":",
            h.chapter, h.offset, h.len
        ));
        json_str(&h.snippet, &mut s);
        s.push_str(&format!(",\"snippetOffset\":{}}}", h.snippet_offset));
    }
    s.push_str(&format!(
        "],\"scanned\":{},\"total\":{},\"done\":{}}}",
        page.scanned,
        page.total,
        if page.done { "true" } else { "false" }
    ));
    s.into_bytes()
}

/// 索引进度 → JSON：`{"built","total","done","terms","bytes"}`
fn bm25_progress_json(p: &rrk_kernel::Bm25Progress) -> Vec<u8> {
    format!(
        "{{\"built\":{},\"total\":{},\"done\":{},\"terms\":{},\"bytes\":{}}}",
        p.built,
        p.total,
        if p.done { "true" } else { "false" },
        p.terms,
        p.bytes
    )
    .into_bytes()
}

/// BM25 命中 → JSON：`[{"chapter","score"}]`
fn scored_json(hits: &[rrk_search::ScoredHit]) -> Vec<u8> {
    let mut s = String::with_capacity(32 * hits.len().max(1) + 2);
    s.push('[');
    for (i, h) in hits.iter().enumerate() {
        if i > 0 {
            s.push(',');
        }
        s.push_str(&format!(
            "{{\"chapter\":{},\"score\":{:.4}}}",
            h.chapter, h.score
        ));
    }
    s.push(']');
    s.into_bytes()
}

/// 建立检索会话；成功返回 `search_id`（≥1），失败返回 0。
///
/// `case_sensitive` 非 0 = 区分大小写（仅 ASCII 折叠）；`context_chars` = 命中片段左右
/// 各取多少字节上下文（0 用默认 30）。
#[no_mangle]
pub unsafe extern "C" fn rrk_search_open(
    handle: BookHandle,
    query_ptr: *const u8,
    query_len: usize,
    case_sensitive: u32,
    context_chars: u32,
) -> u64 {
    guard_val(0, || {
        let query = match read_utf8(query_ptr, query_len, "检索词") {
            Ok(q) => q,
            Err(_) => return 0,
        };
        let opts = rrk_search::SearchOptions {
            case_sensitive: case_sensitive != 0,
            context_chars: if context_chars == 0 {
                30
            } else {
                context_chars
            },
        };
        with_kernel(|k| k.search_open(handle, &query, opts).map_err(set_kind)).unwrap_or(0)
    })
}

/// 拉取一批命中（**拉模式分块**）；批次 JSON 见 `search_page_json`。
///
/// 扫描在**会话锁**内进行、内核锁已提前释放，故另一线程的 `rrk_search_cancel`
/// 能立刻置位并让本调用在下一个检查点返回 `Cancelled`（1005）。
#[no_mangle]
pub unsafe extern "C" fn rrk_search_next(
    search_id: SearchId,
    max_hits: u32,
    out_ptr: *mut *mut u8,
    out_len: *mut usize,
) -> u32 {
    guard(|| {
        if out_ptr.is_null() || out_len.is_null() {
            return Err(set_kind(RrkError::invalid("空指针")));
        }
        *out_ptr = std::ptr::null_mut();
        *out_len = 0;
        let (session, _cancel) = with_kernel(|k| k.search_session(search_id).map_err(set_kind))?;
        let mut s = lock_recover(&session);
        let page = s.next(max_hits).map_err(set_kind)?;
        write_buf(search_page_json(&page), out_ptr, out_len);
        Ok(0)
    })
}

/// 取消检索（置标志 + 摘除会话；内存随最后一个引用释放，**不留后台线程**）。
#[no_mangle]
pub extern "C" fn rrk_search_cancel(search_id: SearchId) -> u32 {
    guard(|| with_kernel(|k| k.search_cancel(search_id).map_err(set_kind)).map(|_| 0))
}

/// 轻量**单章**搜索（第三方接入面）：不注册会话，同步扫完返回整页命中 JSON
/// （结构与 `rrk_search_next` 的批次一致，坐标同源）。
/// `max_hits = 0` 取内核默认上限（1000）。
#[no_mangle]
pub unsafe extern "C" fn rrk_search_chapter(
    handle: BookHandle,
    chapter: u32,
    query_ptr: *const u8,
    query_len: usize,
    case_sensitive: u32,
    context_chars: u32,
    max_hits: u32,
    out_ptr: *mut *mut u8,
    out_len: *mut usize,
) -> u32 {
    guard(|| {
        if out_ptr.is_null() || out_len.is_null() {
            return Err(set_kind(RrkError::invalid("空指针")));
        }
        let query = read_utf8(query_ptr, query_len, "检索词")?;
        let opts = rrk_search::SearchOptions {
            case_sensitive: case_sensitive != 0,
            context_chars: if context_chars == 0 {
                30
            } else {
                context_chars
            },
        };
        // 锁外检索（§二.4）：书源锁内取出（微秒级），扫描/清洗重活不持内核锁；
        // done/cap 语义与 Kernel::search_chapter 同源（rrk_search::search_chapter_once）
        let book = with_kernel(|k| k.book_arc(handle).map_err(set_kind))?;
        let page = rrk_search::search_chapter_once(book, chapter, &query, opts, max_hits)
            .map_err(set_kind)?;
        write_buf(search_page_json(&page), out_ptr, out_len);
        Ok(0)
    })
}

/// 开一个 BM25 索引会话；成功返回 `index_id`（≥1），失败返回 0。
#[no_mangle]
pub extern "C" fn rrk_bm25_open(handle: BookHandle) -> u64 {
    guard_val(0, || {
        with_kernel(|k| k.bm25_open(handle).map_err(set_kind)).unwrap_or(0)
    })
}

/// 从宿主落盘的索引字节载入（跨启动复用）；成功返回 `index_id`，失败返回 0。
#[no_mangle]
pub unsafe extern "C" fn rrk_bm25_load(data_ptr: *const u8, data_len: usize) -> u64 {
    guard_val(0, || {
        if data_ptr.is_null() || data_len == 0 {
            set_last_error(RrkErrorKind::InvalidParam.code(), "索引字节为空");
            return 0;
        }
        let bytes = std::slice::from_raw_parts(data_ptr, data_len);
        with_kernel(|k| k.bm25_load(bytes).map_err(set_kind)).unwrap_or(0)
    })
}

/// 分组推进索引构建（每次最多 `max_chapters` 章）；返回进度 JSON。
///
/// 宿主反复调用直到 `done=true`，期间可随时停手/放弃（`rrk_bm25_close`）。
#[no_mangle]
pub unsafe extern "C" fn rrk_bm25_step(
    index_id: IndexId,
    max_chapters: u32,
    out_ptr: *mut *mut u8,
    out_len: *mut usize,
) -> u32 {
    guard(|| {
        if out_ptr.is_null() || out_len.is_null() {
            return Err(set_kind(RrkError::invalid("空指针")));
        }
        *out_ptr = std::ptr::null_mut();
        *out_len = 0;
        let job = with_kernel(|k| k.bm25_job(index_id).map_err(set_kind))?;
        let mut j = lock_recover(&job);
        let progress = j.step(max_chapters).map_err(set_kind)?;
        write_buf(bm25_progress_json(&progress), out_ptr, out_len);
        Ok(0)
    })
}

/// 拉取序列化索引字节的分块：从 `offset` 起取至多 `max_bytes` 字节，
/// `out_next` 回填下一个 offset（== 总长即取完）。**内核不写盘，落盘归宿主。**
#[no_mangle]
pub unsafe extern "C" fn rrk_bm25_pull(
    index_id: IndexId,
    offset: u64,
    max_bytes: usize,
    out_ptr: *mut *mut u8,
    out_len: *mut usize,
    out_next: *mut u64,
) -> u32 {
    guard(|| {
        if out_ptr.is_null() || out_len.is_null() || out_next.is_null() {
            return Err(set_kind(RrkError::invalid("空指针")));
        }
        *out_ptr = std::ptr::null_mut();
        *out_len = 0;
        let job = with_kernel(|k| k.bm25_job(index_id).map_err(set_kind))?;
        let j = lock_recover(&job);
        j.index().map_err(set_kind)?; // 未建完则报错（中文原因带进度）
        let bytes = j.bytes();
        let start = (offset as usize).min(bytes.len());
        let end = start.saturating_add(max_bytes.max(1)).min(bytes.len());
        *out_next = end as u64;
        write_buf(bytes[start..end].to_vec(), out_ptr, out_len);
        Ok(0)
    })
}

/// BM25 查询：返回按得分降序的前 `top_k` 章 `[{"chapter","score"}]`。
#[no_mangle]
pub unsafe extern "C" fn rrk_bm25_query(
    index_id: IndexId,
    query_ptr: *const u8,
    query_len: usize,
    top_k: u32,
    out_ptr: *mut *mut u8,
    out_len: *mut usize,
) -> u32 {
    guard(|| {
        if out_ptr.is_null() || out_len.is_null() {
            return Err(set_kind(RrkError::invalid("空指针")));
        }
        *out_ptr = std::ptr::null_mut();
        *out_len = 0;
        let query = read_utf8(query_ptr, query_len, "查询词")?;
        if query.trim().is_empty() {
            return Err(set_kind(RrkError::invalid("查询词为空")));
        }
        let job = with_kernel(|k| k.bm25_job(index_id).map_err(set_kind))?;
        let j = lock_recover(&job);
        let hits = j
            .index()
            .map_err(set_kind)?
            .query(&query, top_k.max(1) as usize);
        write_buf(scored_json(&hits), out_ptr, out_len);
        Ok(0)
    })
}

/// 关闭索引会话（释放索引内存）。
#[no_mangle]
pub extern "C" fn rrk_bm25_close(index_id: IndexId) -> u32 {
    guard(|| with_kernel(|k| k.bm25_close(index_id).map_err(set_kind)).map(|_| 0))
}
