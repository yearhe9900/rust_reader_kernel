//! Q1 回归：大纯文 MOBI 能开、章表正确（内存峰值由 CI 外 `/usr/bin/time -l` 抽测）。
use rrk_format::{ContentSource, FormatAdapter};
use rrk_mobi::MobiAdapter;

#[test]
fn open_big_text_three_chapters() {
    let path = std::path::Path::new(
        "/Users/hzp/orca/workspaces/rust_reader_kernel/repro-q1q3/repro/samples/big_text.mobi",
    );
    if !path.exists() {
        eprintln!("skip: big_text.mobi sample missing");
        return;
    }
    let src = ContentSource::from_path(path);
    let book = MobiAdapter.open(&src).expect("open big_text");
    let chapters = book.chapters().expect("chapters");
    assert_eq!(chapters.len(), 3);
    let last = chapters.last().unwrap().byte_range.1;
    assert!(last > 20_000_000, "正文应 >20MiB, got {last}");
}
