//! rrk-source：内容源的**按需读取**抽象（深审 B1 ② / 路线表第 10 项）。
//!
//! 旧实现的形状是 `ContentSource::read_all() -> Arc<[u8]>`：整本书进堆。
//! 这在 2GB CBZ 上直接 OOM——**痛点是 `std::fs::read` 全量入堆，不是 Zip64**
//! （Zip64 门槛是 >4GB 或 >65535 条目，两件事别捆一起估工）。
//!
//! 这里引入 [`ByteSource`]：只承诺「按偏移读一段」+「总长度」，
//! 于是 zip 中央目录、pdf xref 这类**索引**可以常驻内存，而**正文/图片**
//! 按需读、读完即弃：
//!
//! - [`FileSource`]：路径源，`seek + read` 定位读，**不整包入堆**；
//! - [`MemSource`]：内存源（`rrk_open_bytes` / 已解密内容），切片零拷贝。
//!
//! ## 为什么不用 mmap
//!
//! mmap 是 OS 级映射，收益在「省一次拷贝」，代价是：Windows 上映射文件
//! 不能被另一进程截断写、映射页要驻留、以及额外的平台差异代码。
//! 本抽象**先做到「不整包驻留」**（真正的内存收益），mmap 留作后续可选
//! 实现——届时只要给 [`ByteSource`] 加一个 mmap 实现即可，上层不动。
//!
//! ## 与内容指纹的关系
//!
//! 小文件（≤ 4 MiB）缓存失效键需要「任意字节变动 → 指纹变」，此时
//! [`fingerprint_of`] 按块顺序读、增量哈希，峰值内存 = 一个块（默认 1 MiB）。
//! 大文件为避开整盘顺序读，只采样长度 + 头/中/尾各 64 KiB；采样区间由
//! [`rrk_model::fingerprint_sample_ranges`] 统一。
//! **Q6**：路径源大文件指纹额外混入打开时 mtime——同路径换文件（即使大小、
//! 采样窗全同）也必 miss；小文件仍走全量哈希，路径源/内存源同值不变。
//! 代价：大文件路径源与内存源指纹不再同值（同内容两条路开各缓存一份）。

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use rrk_model::{fnv1a64_update, RrkError, RrkResult, FNV_INIT};

/// 内容源：按需读取的字节序列。
///
/// 契约：
/// - `len()` 返回总字节数；
/// - `read_at(off, len)` 读 `[off, off+len)`；越界按「读到 EOF」处理
///   （返回**至多** `len` 字节，不报错）——与 `Read::read` 语义一致，
///   便于直接喂给 inflate 这类流式解码器；
/// - 实现必须**线程安全**（`Send + Sync`）：同一源可被多线程并发读
///   （如 EPUB 的章加载 + CBZ 的图片读并行）。
pub trait ByteSource: Send + Sync {
    /// 总字节数。
    fn len(&self) -> u64;

    /// 从 `off` 起读至多 `len` 字节（越界截断，不报错）。
    fn read_at(&self, off: u64, len: usize) -> RrkResult<Vec<u8>>;

    /// 快速指纹（用于大文件开书免全盘读；未提供时回退到流式全量哈希）。
    fn fast_fingerprint(&self) -> Option<u64> {
        None
    }

    /// 读全部字节（少数确需整包的场景用；优先用 [`fingerprint_of`] 增量哈希）。
    fn read_all(&self) -> RrkResult<Vec<u8>> {
        let n = self.len();
        let n = usize::try_from(n).map_err(|_| {
            RrkError::unsupported("内容源过大：单次读入超出地址空间")
                .with_context(format!("{n} 字节"))
        })?;
        self.read_at(0, n)
    }
}

/// 路径源：`seek + read` 定位读，**整包不驻留**。
///
/// 内部用 `Mutex<File>`：一次读只持锁做一次 seek+read（毫秒级 IO），
/// 换来实现简单 + 跨平台一致（Windows 上多句柄读同一文件也安全）。
/// 并发瓶颈可接受：读的是页缓存，且 zip 条目读取本就零星。
pub struct FileSource {
    path: PathBuf,
    file: Mutex<File>,
    len: u64,
    /// 打开时的 mtime（UNIX 纳秒）——大文件采样指纹混入，防同路径换文件误命中（Q6）。
    mtime_nanos: u64,
}

impl FileSource {
    /// 打开路径源（只读）。
    pub fn open(path: impl AsRef<Path>) -> RrkResult<Self> {
        let path = path.as_ref().to_path_buf();
        let file = File::open(&path).map_err(|e| {
            RrkError::io(format!("读取文件失败: {}", path.display())).with_context(e.to_string())
        })?;
        let meta = file
            .metadata()
            .map_err(|e| RrkError::io("读取文件元信息失败").with_context(e.to_string()))?;
        let len = meta.len();
        let mtime_nanos = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        Ok(Self {
            path,
            file: Mutex::new(file),
            len,
            mtime_nanos,
        })
    }

    /// 源路径（供日志/诊断）。
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl ByteSource for FileSource {
    fn len(&self) -> u64 {
        self.len
    }

    fn fast_fingerprint(&self) -> Option<u64> {
        // 小文件：sampled 返回 None → fingerprint_of 走全量流式哈希（任意字节变动必失效）。
        // 大文件：采样可能漏掉非采样区差异（Q6）；混入打开时 mtime——
        // 同路径换文件（mtime 变）→ 指纹变 → 缓存 miss。代价：大文件路径源
        // 与内存源指纹不再同值（同内容两条路开各缓存一份，正确性不受影响）。
        let base = sampled_fingerprint(self.len, |off, len| self.read_at(off, len).ok())?;
        Some(fnv1a64_update(base, &self.mtime_nanos.to_le_bytes()))
    }

    fn read_at(&self, off: u64, len: usize) -> RrkResult<Vec<u8>> {
        if len == 0 || off >= self.len {
            return Ok(Vec::new());
        }
        // 越界截断到 EOF（与 Read::read 语义一致）
        let want = (self.len - off).min(len as u64) as usize;
        let mut file = match self.file.lock() {
            Ok(g) => g,
            // 锁中毒（曾有 panic）：文件描述符状态仍一致，恢复继续用
            Err(p) => p.into_inner(),
        };
        file.seek(SeekFrom::Start(off)).map_err(|e| {
            RrkError::io(format!("定位失败: {}", self.path.display())).with_context(e.to_string())
        })?;
        let mut buf = vec![0u8; want];
        let mut filled = 0usize;
        while filled < want {
            match file.read(&mut buf[filled..]) {
                Ok(0) => break, // EOF
                Ok(n) => filled += n,
                Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    return Err(RrkError::io(format!("读取失败: {}", self.path.display()))
                        .with_context(e.to_string()))
                }
            }
        }
        buf.truncate(filled);
        Ok(buf)
    }
}

/// 内存源：整包已在内存（`rrk_open_bytes` / 解密后内容），切片零拷贝。
pub struct MemSource {
    data: Arc<[u8]>,
}

impl MemSource {
    pub fn new(data: Arc<[u8]>) -> Self {
        Self { data }
    }
}

impl ByteSource for MemSource {
    fn len(&self) -> u64 {
        self.data.len() as u64
    }

    fn fast_fingerprint(&self) -> Option<u64> {
        sampled_fingerprint(self.len(), |off, len| self.read_at(off, len).ok())
    }

    fn read_at(&self, off: u64, len: usize) -> RrkResult<Vec<u8>> {
        if len == 0 || off >= self.data.len() as u64 {
            return Ok(Vec::new());
        }
        let start = off as usize;
        let end = (start + len).min(self.data.len());
        Ok(self.data[start..end].to_vec())
    }
}

/// 顺序流式读取器：把 [`ByteSource`] 适配成 [`std::io::Read`]。
///
/// 用于流式解码（inflate / pdf 内容流）：解码器按需拉取，
/// 峰值内存 = 解码器缓冲 + 本读取器的块缓冲（**与源大小无关**）。
pub struct SourceReader {
    src: Arc<dyn ByteSource>,
    pos: u64,
    /// 单次拉取块大小（默认 64 KiB）。
    chunk: usize,
}

impl SourceReader {
    pub fn new(src: Arc<dyn ByteSource>) -> Self {
        Self {
            src,
            pos: 0,
            chunk: 64 * 1024,
        }
    }

    /// 设定拉取块大小（0 或过小 → 退回 64 KiB）。
    pub fn with_chunk(mut self, chunk: usize) -> Self {
        self.chunk = if chunk == 0 { 64 * 1024 } else { chunk };
        self
    }

    /// 当前读位置。
    pub fn position(&self) -> u64 {
        self.pos
    }

    /// 跳到指定偏移（读器复位）。
    pub fn seek_to(&mut self, off: u64) {
        self.pos = off;
    }
}

impl Read for SourceReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let want = buf.len().min(self.chunk);
        let data = self
            .src
            .read_at(self.pos, want)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e.to_string()))?;
        if data.is_empty() {
            return Ok(0); // EOF
        }
        let n = data.len().min(buf.len());
        buf[..n].copy_from_slice(&data[..n]);
        self.pos += n as u64;
        Ok(n)
    }
}

/// 内容指纹：小文件按块**顺序读 + 增量哈希**（峰值内存 = 一个块），大文件
/// 走长度 + 头/中/尾稀疏采样（`ByteSource::fast_fingerprint` 提供）。
///
/// **小文件（≤ 4 MiB）**：与 `rrk_format::content_fingerprint(&[u8])` **同值**
/// （全量流式哈希），路径源与内存源共享缓存键。
/// **大文件（> 4 MiB）**：路径源指纹额外混入打开时 mtime（Q6——同路径换文件
/// 即使大小、采样窗全同也必 miss）；内存源无 mtime。因此大文件路径源与
/// 内存源指纹**不再同值**：同内容两条路开各缓存一份，正确性不受影响。
///
/// 小文件块大小 1 MiB：IO 次数与内存占用折中（1 MiB 缓冲，顺序读几乎全命中页缓存）。
/// 大文件稀疏指纹：总大小 + 头/中/尾各 64 KiB（区间由 `rrk_model` 统一给出，
/// 保证路径源、内存源与整包 `content_fingerprint` 使用同一口径）。
fn sampled_fingerprint(
    total: u64,
    mut read: impl FnMut(u64, usize) -> Option<Vec<u8>>,
) -> Option<u64> {
    let ranges = rrk_model::fingerprint_sample_ranges(total)?;
    let mut h = fnv1a64_update(FNV_INIT, &total.to_le_bytes());
    for (off, len) in ranges {
        let block = read(off, len)?;
        h = fnv1a64_update(h, &block);
    }
    Some(h)
}

pub fn fingerprint_of(src: &dyn ByteSource) -> RrkResult<u64> {
    if let Some(fp) = src.fast_fingerprint() {
        return Ok(fp);
    }
    const CHUNK: usize = 1024 * 1024;
    let total = src.len();
    let mut h = fnv1a64_update(FNV_INIT, &total.to_le_bytes());
    let mut off = 0u64;
    while off < total {
        let want = ((total - off) as usize).min(CHUNK);
        let block = src
            .read_at(off, want)
            .map_err(|e| RrkError::io("流式哈希读取失败").with_context(e.to_string()))?;
        if block.is_empty() {
            break; // 源提前 EOF（截断文件）：按已读部分收尾
        }
        h = fnv1a64_update(h, &block);
        off += block.len() as u64;
    }
    Ok(h)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mem(data: &[u8]) -> MemSource {
        MemSource::new(Arc::from(data.to_vec().into_boxed_slice()))
    }

    #[test]
    fn mem_source_reads_ranges() {
        let s = mem(b"0123456789");
        assert_eq!(s.len(), 10);
        assert_eq!(s.read_at(0, 3).unwrap(), b"012");
        assert_eq!(s.read_at(7, 10).unwrap(), b"789"); // 越界截断
        assert_eq!(s.read_at(10, 5).unwrap(), b""); // EOF
        assert_eq!(s.read_at(0, 0).unwrap(), b"");
    }

    #[test]
    fn file_source_matches_mem_source() {
        let dir = std::env::temp_dir().join("rrk_source_test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("data.bin");
        let data: Vec<u8> = (0..5000u32).map(|i| (i % 251) as u8).collect();
        std::fs::write(&path, &data).unwrap();

        let fs = FileSource::open(&path).unwrap();
        let ms = mem(&data);
        assert_eq!(fs.len(), ms.len());
        for (off, len) in [(0usize, 10usize), (100, 500), (4990, 100), (0, 5000)] {
            assert_eq!(
                fs.read_at(off as u64, len).unwrap(),
                ms.read_at(off as u64, len).unwrap(),
                "off={off} len={len} 路径源与内存源应一致"
            );
        }
        std::fs::remove_file(&path).ok();
    }

    /// 大文件内存源指纹 = 长度前缀 + 头/中/尾采样（与整包同值）。
    /// 路径源另混 mtime（Q6），见 `path_fingerprint_includes_mtime`。
    #[test]
    fn streaming_fingerprint_equals_batch_fingerprint() {
        let dir = std::env::temp_dir().join("rrk_source_test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("fp.bin");
        // > 4 MiB：覆盖稀疏快速指纹与整包口径的一致性
        let data: Vec<u8> = (0..(5 * 1024 * 1024u32)).map(|i| (i % 97) as u8).collect();
        std::fs::write(&path, &data).unwrap();

        let mut batch = rrk_model::fnv1a64_update(
            rrk_model::FNV_INIT,
            &(data.len() as u64).to_le_bytes(),
        );
        for (off, len) in rrk_model::fingerprint_sample_ranges(data.len() as u64)
            .expect("5 MiB 应走稀疏采样")
        {
            let start = off as usize;
            batch = rrk_model::fnv1a64_update(batch, &data[start..start + len]);
        }
        assert_eq!(fingerprint_of(&mem(&data)).unwrap(), batch, "内存源指纹口径不一致");
        std::fs::remove_file(&path).ok();
    }

    /// Q6：路径源大文件指纹混入 mtime——同路径换文件必 miss，同文件重开稳定。
    #[test]
    fn path_fingerprint_includes_mtime() {
        use std::time::{Duration, SystemTime};
        let dir = std::env::temp_dir().join("rrk_source_test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("q6_mtime.bin");
        // > 4 MiB 走采样路径
        let data: Vec<u8> = (0..(5 * 1024 * 1024u32)).map(|i| (i % 97) as u8).collect();
        std::fs::write(&path, &data).unwrap();
        // 钉 mtime，保证两次打开可区分
        let f = std::fs::File::options().write(true).open(&path).unwrap();
        f.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000)).unwrap();
        drop(f);

        let fp1 = fingerprint_of(&FileSource::open(&path).unwrap()).unwrap();

        // 同文件重开（同 mtime）→ 指纹稳定
        let fp2 = fingerprint_of(&FileSource::open(&path).unwrap()).unwrap();
        assert_eq!(fp1, fp2, "同文件重开指纹应稳定");

        // 换文件（同内容、仅 mtime 变）→ 指纹必变（Q6 核心）
        std::fs::write(&path, &data).unwrap();
        let f = std::fs::File::options().write(true).open(&path).unwrap();
        f.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(2_000_000)).unwrap();
        drop(f);
        let fp3 = fingerprint_of(&FileSource::open(&path).unwrap()).unwrap();
        assert_ne!(fp1, fp3, "Q6: 同路径换文件（mtime 变）指纹必须变");

        std::fs::remove_file(&path).ok();
    }

    /// Q6：大文件路径源与内存源指纹不再同值（路径含 mtime）。
    #[test]
    fn large_path_and_mem_fingerprints_differ() {
        let dir = std::env::temp_dir().join("rrk_source_test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("q6_diff.bin");
        let data: Vec<u8> = (0..(5 * 1024 * 1024u32)).map(|i| (i % 97) as u8).collect();
        std::fs::write(&path, &data).unwrap();

        let path_fp = fingerprint_of(&FileSource::open(&path).unwrap()).unwrap();
        let mem_fp = fingerprint_of(&mem(&data)).unwrap();
        assert_ne!(path_fp, mem_fp, "大文件路径源应混 mtime，与内存源不同值");

        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn fingerprint_changes_with_any_byte() {
        let a: Vec<u8> = (0..1000u32).map(|i| (i % 251) as u8).collect();
        let mut b = a.clone();
        b[777] ^= 0x01;
        assert_ne!(
            fingerprint_of(&mem(&a)).unwrap(),
            fingerprint_of(&mem(&b)).unwrap()
        );
    }

    #[test]
    fn source_reader_streams_through_source() {
        let data: Vec<u8> = (0..10000u32).map(|i| (i % 251) as u8).collect();
        let src: Arc<dyn ByteSource> = Arc::new(mem(&data));
        let mut r = SourceReader::new(src).with_chunk(97); // 故意用非整除块长
        let mut out = Vec::new();
        r.read_to_end(&mut out).unwrap();
        assert_eq!(out, data, "顺序流式读须还原全部字节");
    }
}
