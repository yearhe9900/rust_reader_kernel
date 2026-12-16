//! XHTML → Block 清洗管线（方案 §3.3-4）：标签白名单 + CSS 最小集，
//! 产出干净 `Block` 流 + UTF-8 正文（`Inline` 偏移基于清洗后文本）。

use std::borrow::Cow;
use std::collections::BTreeMap;

use rrk_model::{Block, Inline, LinkRange, ResourceKey, StyleFlags, TextRange};

use crate::markup::{attr, local_name, tokenize, Token};

/// 清洗结果：规整后的正文 + 块列表 + 正文内链区间 + 元素 id 锚点。
#[derive(Debug, Default)]
pub struct CleanResult {
    pub text: String,
    pub blocks: Vec<Block>,
    /// 正文内链区间（`<a href>` → 清洗后文本字节区间）。
    pub links: Vec<LinkRange>,
    /// 元素 id → 清洗后文本字节偏移（章内锚点，供 TOC `anchor` 兑现）。
    pub anchors: BTreeMap<String, u32>,
}

/// 空白折叠（XHTML 缩进空白不进正文；CJK 无空格语义不受影响）。
/// 无空白时零拷贝借用（CJK 正文常态）。
fn collapse_ws(s: &str) -> Cow<'_, str> {
    if !s.chars().any(|c| c.is_whitespace()) {
        return Cow::Borrowed(s);
    }
    let mut out = String::with_capacity(s.len());
    let mut in_ws = false;
    for c in s.chars() {
        if c.is_whitespace() {
            in_ws = true;
        } else {
            if in_ws {
                if !out.is_empty() {
                    out.push(' ');
                }
                in_ws = false;
            }
            out.push(c);
        }
    }
    Cow::Owned(out)
}

struct Cleaner {
    out: CleanResult,
    pending: Vec<Inline>,
    heading_level: Option<u8>,
    bold_depth: u32,
    italic_depth: u32,
    underline_depth: u32,
    strike_depth: u32,
    sup_depth: u32,
    sub_depth: u32,
    pre_depth: u32,
    skip_depth: u32,
    /// 段内是否已有非空白内容。
    has_content: bool,
    /// 段内已产出文本的末字符是否为空白（用于跨标签边界的空格归一）。
    last_was_ws: bool,
    /// 未闭合 `<a href>` 栈：(href, 起始字节偏移)。
    link_stack: Vec<(String, u32)>,
    /// 当前块是否允许首行缩进（正文 `<p>/div/section/article` 为 true；
    /// 列表/引用/代码/表格为 false）。**flush 一次即清零**：`<br>` 与行内
    /// `<img>` 会把同一段切成多个 Paragraph，后续切片不得重复缩进。
    /// 当前块的语义角色（`flush` 一次后归 FirstOfSection，避免续段重复缩进）。
    block_role: rrk_model::ParagraphRole,
    /// 表格收集深度（0 = 不在表格内）。仅最外层（depth==1）收集行列；
    /// 嵌套 `<table>` 的文本并入当前格（v1：不产嵌套 Table 块）。
    table_depth: u32,
    /// 已完成的行（仅最外层 table 存活；`</table>` 时产出 `Block::Table`）。
    table_rows: Vec<Vec<Vec<Inline>>>,
    /// 当前行已完成的格。
    table_row: Option<Vec<Vec<Inline>>>,
    /// 当前格进行中的行内序列。
    table_cell: Option<Vec<Inline>>,
}

impl Cleaner {
    fn style(&self) -> StyleFlags {
        let mut f = 0u8;
        if self.bold_depth > 0 {
            f |= StyleFlags::BOLD;
        }
        if self.italic_depth > 0 {
            f |= StyleFlags::ITALIC;
        }
        if self.underline_depth > 0 {
            f |= StyleFlags::UNDERLINE;
        }
        if self.strike_depth > 0 {
            f |= StyleFlags::STRIKETHROUGH;
        }
        if self.sup_depth > 0 {
            f |= StyleFlags::SUPERSCRIPT;
        }
        if self.sub_depth > 0 {
            f |= StyleFlags::SUBSCRIPT;
        }
        StyleFlags(f)
    }

    fn push_text(&mut self, raw: &str) {
        if self.skip_depth > 0 {
            return;
        }
        if self.pre_depth > 0 {
            // `<pre>` 预格式化块：保留原始空格与缩进，按换行切分为独立 Pre 行段落
            let normalized = raw.replace("\r\n", "\n");
            let mut parts = normalized.split('\n').peekable();
            while let Some(part) = parts.next() {
                if !part.is_empty() {
                    let start = self.out.text.len() as u32;
                    self.out.text.push_str(part);
                    let end = self.out.text.len() as u32;
                    self.pending.push(Inline::Text {
                        range: TextRange::new(start, end),
                        style: self.style(),
                    });
                    self.has_content = true;
                }
                if parts.peek().is_some() {
                    self.flush();
                    self.block_role = rrk_model::ParagraphRole::Pre;
                }
            }
            return;
        }
        let t = collapse_ws(raw);
        let t = t.as_ref();
        if t.is_empty() {
            // 纯空白文本节点（如 `Hello <em>world</em>` 中 `Hello` 与 `<em>`
            // 之间、或标签独占一行的缩进空白）：置「待补空格」标记。下一段非空
            // 文本若非段首，则补一个空格——否则英文书按标签边界粘词
            // （旧实现直接丢弃，产出 "Helloworld"）。段首空白不补（无前导空格）。
            if self.has_content {
                self.last_was_ws = true;
            }
            return;
        }
        if t.trim().is_empty() && !self.has_content {
            return;
        }
        let start = self.out.text.len() as u32;
        // 跨标签边界的空格归一：段中且前一节点以空白收尾（或本节点自带前导空白）
        let need_space =
            self.has_content && (self.last_was_ws || raw.starts_with(char::is_whitespace));
        if need_space {
            self.out.text.push(' ');
        }
        self.out.text.push_str(t);
        let end = self.out.text.len() as u32;
        self.pending.push(Inline::Text {
            range: TextRange::new(start, end),
            style: self.style(),
        });
        self.has_content = true;
        self.last_was_ws = raw.ends_with(char::is_whitespace);
    }

    fn flush(&mut self) {
        self.last_was_ws = false;
        // 一个块只声明一次语义角色；`<br>` / 行内 `<img>` 切出的续段
        // 归 FirstOfSection，排版层据此不再二次缩进。
        let role = self.block_role;
        self.block_role = rrk_model::ParagraphRole::FirstOfSection;
        if self.pending.is_empty() {
            self.has_content = false;
            return;
        }
        let mut inlines = std::mem::take(&mut self.pending);
        self.has_content = false;
        // 去掉段尾空白（Pre 预格式化块保留原始尾随空格）。
        // ⚠️ 裁剪后必须回写最后一条 inline 的 range——否则 range.end 越过
        // text.len()（fuzz markup_clean「inline 区间越界」根因：`<pre>` 内
        // 触发的 flush 可能按非 Pre 角色裁掉整段空白，text 变空而 range 仍在）。
        if role != rrk_model::ParagraphRole::Pre {
            if let Some(Inline::Text { range, .. }) = inlines.last() {
                let r = *range;
                let end = self.out.text.len() as u32;
                if end == r.end {
                    let trimmed = self.out.text.trim_end();
                    let new_len = trimmed.len() as u32;
                    self.out.text.truncate(new_len as usize);
                    if let Some(Inline::Text { range, .. }) = inlines.last_mut() {
                        if range.end > new_len {
                            let start = range.start.min(new_len);
                            *range = rrk_model::TextRange::new(start, new_len);
                        }
                    }
                    // 整段被裁空的尾部 inline 丢弃（start == end）。
                    if matches!(
                        inlines.last(),
                        Some(Inline::Text { range, .. }) if range.start >= range.end
                    ) {
                        inlines.pop();
                    }
                }
            }
        }
        // 裁剪后整块无可见内容 → 不产出空段落（text 已无对应字节）。
        if inlines.is_empty() && self.out.text.is_empty() {
            self.has_content = false;
            return;
        }
        // 表格格内 flush：并入当前格（格内不产段落块；标题残级一并丢弃）。
        if let Some(cell) = &mut self.table_cell {
            self.heading_level.take();
            cell.extend(inlines);
            return;
        }
        let block = match self.heading_level.take() {
            Some(level) => Block::Heading { level, inlines },
            None => Block::Paragraph { inlines, role },
        };
        self.out.blocks.push(block);
    }

    /// 收尾当前格（`</td>` / 换行前容错）。
    fn end_table_cell(&mut self) {
        if let Some(cell) = self.table_cell.take() {
            self.table_row.get_or_insert_with(Vec::new).push(cell);
        }
    }

    /// 收尾当前行（`</tr>` / `</table>` 前容错）；空行（无格）不入表。
    fn end_table_row(&mut self) {
        if let Some(row) = self.table_row.take() {
            if !row.is_empty() {
                self.table_rows.push(row);
            }
        }
    }
}

/// 清洗一段 XHTML/HTML 为统一 Block 流。
///
/// 白名单块级：p / h1..h6 / div / section / li / blockquote / pre / hr / br / img；
/// 行内样式：strong/b（加粗）、em/i（斜体）、u/ins（下划线）、s/strike/del
/// （删除线）、sup/sub（上下标）；`pre` 保留原始空格、缩进与换行。
/// 其余标签丢弃但保留文本内容。`head`/`script`/`style` 整体跳过。
/// blockquote 内文 P0 平铺为段落（Quote 嵌套后置）。
pub fn clean_xhtml(html: &str) -> CleanResult {
    let mut c = Cleaner {
        out: CleanResult::default(),
        pending: Vec::new(),
        heading_level: None,
        bold_depth: 0,
        italic_depth: 0,
        underline_depth: 0,
        strike_depth: 0,
        sup_depth: 0,
        sub_depth: 0,
        pre_depth: 0,
        skip_depth: 0,
        has_content: false,
        last_was_ws: false,
        link_stack: Vec::new(),
        block_role: rrk_model::ParagraphRole::FirstOfSection,
        table_depth: 0,
        table_rows: Vec::new(),
        table_row: None,
        table_cell: None,
    };

    for token in tokenize(html) {
        match token {
            Token::Text(t) => c.push_text(&t),
            Token::Open {
                name,
                attrs,
                self_closing,
            } => {
                // 章内锚点：记录元素 id（或 `<a name>`）→ 当前文本偏移
                if c.skip_depth == 0 {
                    let anchor_id = attr(&attrs, "id")
                        .map(|s| s.trim())
                        .filter(|s| !s.is_empty())
                        .or_else(|| {
                            (local_name(&name) == "a")
                                .then(|| attr(&attrs, "name").map(|s| s.trim()))
                                .flatten()
                                .filter(|s| !s.is_empty())
                        });
                    if let Some(id) = anchor_id {
                        let off = c.out.text.len() as u32;
                        c.out.anchors.entry(id.to_string()).or_insert(off);
                    }
                }
                // 标签名借用匹配（免 to_string 分配）
                let n = local_name(&name);
                match n {
                    // head/script/style/title：空元素，跳过其内容直到对应闭合标签。
                    // meta/link/ruby/rt/rp：**空元素或纯注音**，绝不进 skip 栈——
                    // 真实 EPUB/MOBI 常写成「<meta …>」（无闭合、非自闭合），
                    // 旧实现对非自闭合 meta/link 无条件 skip_depth += 1，闭合分支
                    // 又不减，导致整章后续正文被永久丢弃（用户看到空章）。
                    "head" | "script" | "style" | "title" => {
                        if !self_closing {
                            c.skip_depth += 1;
                        }
                    }
                    // ruby 注音（<ruby>漢<rt>かん</rt></ruby>）：只保留 ruby 基字，
                    // 丢 rt/rp 注音文本（日文书硬伤：旧实现把注音混入正文成「漢かん」）。
                    "rt" | "rp" => {
                        if !self_closing {
                            c.skip_depth += 1;
                        }
                    }
                    "meta" | "link" => {}
                    "br" => c.flush(),
                    "hr" => {
                        c.flush();
                        c.out.blocks.push(Block::Divider);
                    }
                    "img" => {
                        c.flush();
                        // MOBI 的图片引用是 recindex（记录号），EPUB 是 src 路径
                        let key = attr(&attrs, "src")
                            .filter(|s| !s.is_empty())
                            .map(String::from)
                            .or_else(|| {
                                attr(&attrs, "recindex")
                                    .and_then(|s| s.parse::<u32>().ok())
                                    .map(|n| format!("rec:{}", n.saturating_sub(1)))
                            })
                            .unwrap_or_default();
                        if !key.is_empty() {
                            let size_hint = match (
                                attr(&attrs, "width").and_then(|w| w.parse().ok()),
                                attr(&attrs, "height").and_then(|h| h.parse().ok()),
                            ) {
                                (Some(w), Some(h)) => Some((w, h)),
                                _ => None,
                            };
                            c.out.blocks.push(Block::Image {
                                key: ResourceKey(key),
                                alt: attr(&attrs, "alt").map(String::from),
                                size_hint,
                            });
                        }
                    }
                    "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                        c.flush();
                        c.heading_level = Some(n[1..2].parse().unwrap_or(1));
                        c.block_role = rrk_model::ParagraphRole::FirstOfSection;
                    }
                    // 正文块：只声明「Body」，是否首行缩进由排版层按
                    // StyleSpec.para_indent_em 决定（深审 C5）。
                    "p" | "div" | "section" | "article" => {
                        c.flush();
                        c.block_role = rrk_model::ParagraphRole::Body;
                    }
                    // 列表/引用/代码：各自带语义角色，排版层默认不缩进。
                    "li" | "blockquote" | "header" | "footer" | "pre" | "ul" | "ol" => {
                        c.flush();
                        if n == "pre" && !self_closing {
                            c.pre_depth += 1;
                        }
                        c.block_role = match n {
                            "li" | "ul" | "ol" => rrk_model::ParagraphRole::List,
                            "blockquote" => rrk_model::ParagraphRole::Quote,
                            "pre" => rrk_model::ParagraphRole::Pre,
                            _ => rrk_model::ParagraphRole::Caption,
                        };
                    }
                    // 表格：行主序收集格行内序列，仅最外层 table 产出
                    // `Block::Table`（嵌套 table 的文本并入当前格，v1 口径）。
                    "table" => {
                        c.flush();
                        if c.table_depth == 0 {
                            c.table_rows.clear();
                            c.table_row = None;
                            c.table_cell = None;
                        }
                        c.table_depth += 1;
                    }
                    "tr" => {
                        c.flush();
                        if c.table_depth == 1 {
                            c.end_table_cell();
                            c.end_table_row();
                            c.table_row = Some(Vec::new());
                        }
                    }
                    "td" | "th" => {
                        c.flush();
                        if c.table_depth == 1 {
                            c.end_table_cell();
                            c.table_cell = Some(Vec::new());
                        }
                    }
                    "strong" | "b" => c.bold_depth += 1,
                    "em" | "i" => c.italic_depth += 1,
                    "u" | "ins" => c.underline_depth += 1,
                    "s" | "strike" | "del" => c.strike_depth += 1,
                    "sup" => c.sup_depth += 1,
                    "sub" => c.sub_depth += 1,
                    "a" => {
                        // 内链旁路：记录 href 与区间起点（跳过 head/script 等忽略区）
                        if c.skip_depth == 0 {
                            if let Some(href) = attr(&attrs, "href") {
                                if !href.trim().is_empty() {
                                    c.link_stack
                                        .push((href.trim().to_string(), c.out.text.len() as u32));
                                }
                            }
                        }
                    }
                    _ => {}
                }
                if self_closing {
                    // 自闭合回滚 skip 计数（meta/link 不再进栈，无需回滚）
                    if matches!(n, "head" | "script" | "style" | "title" | "rt" | "rp")
                        && c.skip_depth > 0
                    {
                        c.skip_depth -= 1;
                    }
                }
            }
            Token::Close(name) => {
                let n = local_name(&name);
                match n {
                    "head" | "script" | "style" | "title" | "rt" | "rp" => {
                        if c.skip_depth > 0 {
                            c.skip_depth -= 1;
                        }
                    }
                    "p" | "div" | "section" | "article" | "li" | "blockquote"
                    | "header" | "footer" | "pre" | "ul" | "ol" => {
                        if n == "pre" && c.pre_depth > 0 {
                            c.pre_depth -= 1;
                        }
                        c.flush();
                    }
                    "td" | "th" => {
                        c.flush();
                        if c.table_depth == 1 {
                            c.end_table_cell();
                        }
                    }
                    "tr" => {
                        c.flush();
                        if c.table_depth == 1 {
                            c.end_table_cell();
                            c.end_table_row();
                        }
                    }
                    "table" => {
                        c.flush();
                        if c.table_depth == 1 {
                            c.end_table_cell();
                            c.end_table_row();
                            if !c.table_rows.is_empty() {
                                let rows = std::mem::take(&mut c.table_rows);
                                c.out.blocks.push(Block::Table { rows });
                            }
                        }
                        if c.table_depth > 0 {
                            c.table_depth -= 1;
                        }
                    }
                    "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => c.flush(),
                    "strong" | "b" => {
                        if c.bold_depth > 0 {
                            c.bold_depth -= 1;
                        }
                    }
                    "em" | "i" => {
                        if c.italic_depth > 0 {
                            c.italic_depth -= 1;
                        }
                    }
                    "u" | "ins" => {
                        if c.underline_depth > 0 {
                            c.underline_depth -= 1;
                        }
                    }
                    "s" | "strike" | "del" => {
                        if c.strike_depth > 0 {
                            c.strike_depth -= 1;
                        }
                    }
                    "sup" => {
                        if c.sup_depth > 0 {
                            c.sup_depth -= 1;
                        }
                    }
                    "sub" => {
                        if c.sub_depth > 0 {
                            c.sub_depth -= 1;
                        }
                    }
                    "a" => {
                        if let Some((href, start)) = c.link_stack.pop() {
                            let end = c.out.text.len() as u32;
                            if end > start {
                                c.out.links.push(LinkRange {
                                    range: TextRange::new(start, end),
                                    href,
                                });
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    c.flush();
    // 段尾空白裁剪可能让已记录的内链 / inline 区间越界：夹到文本长度并丢弃空区间。
    let len = c.out.text.len() as u32;
    for l in &mut c.out.links {
        if l.range.end > len {
            l.range = TextRange::new(l.range.start.min(len), len);
        }
    }
    c.out.links.retain(|l| l.range.end > l.range.start);
    for b in &mut c.out.blocks {
        match b {
            Block::Paragraph { inlines, .. } | Block::Heading { inlines, .. } => {
                clamp_inlines(inlines, len);
            }
            Block::Table { rows } => {
                for row in rows {
                    for cell in row {
                        clamp_inlines(cell, len);
                    }
                }
            }
            _ => continue,
        }
    }
    c.out
}

/// 把行内区间夹到章文本长度内，丢弃空区间（段落/标题/表格格共用）。
fn clamp_inlines(inlines: &mut Vec<Inline>, len: u32) {
    for i in inlines.iter_mut() {
        if let Inline::Text { range, .. } = i {
            if range.end > len {
                let start = range.start.min(len);
                *range = TextRange::new(start, len);
            }
        }
    }
    inlines.retain(|i| match i {
        Inline::Text { range, .. } => range.start < range.end,
        _ => true,
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn para_texts(r: &CleanResult) -> Vec<String> {
        r.blocks
            .iter()
            .map(|b| match b {
                Block::Paragraph { inlines, .. } | Block::Heading { inlines, .. } => inlines
                    .iter()
                    .map(|i| match i {
                        Inline::Text { range, .. } => range.slice(&r.text).to_string(),
                        Inline::Image { key } => format!("<img:{}>", key.0),
                    })
                    .collect::<String>(),
                Block::Image { key, .. } => format!("<img:{}>", key.0),
                Block::Divider => "<hr>".into(),
                Block::Quote { .. } => "<quote>".into(),
                Block::Table { rows } => format!(
                    "<table {}x{}>",
                    rows.len(),
                    rows.first().map(|r| r.len()).unwrap_or(0)
                ),
            })
            .collect()
    }

    #[test]
    fn cleans_basic_chapter() {
        let html = r#"<?xml version="1.0"?>
<html><head><title>忽略</title><style>p{}</style></head>
<body>
<h1>第一章 测试</h1>
<p>　　<strong>加粗</strong>正文 &amp; 实体。</p>
<p>第二段<br/>换行后。</p>
<img src="images/a.jpg" alt="封面" width="100" height="50"/>
</body></html>"#;
        let r = clean_xhtml(html);
        let texts = para_texts(&r);
        assert_eq!(texts[0], "第一章 测试");
        assert_eq!(texts[1], "加粗正文 & 实体。");
        assert_eq!(texts[2], "第二段");
        assert_eq!(texts[3], "换行后。");
        assert_eq!(texts[4], "<img:images/a.jpg>");
        assert!(!r.text.contains("忽略"));
        assert!(!r.text.contains("p{}"));
    }

    #[test]
    fn heading_level_and_style() {
        let html = "<h2>节</h2><p><em>斜</em>体</p>";
        let r = clean_xhtml(html);
        assert!(matches!(&r.blocks[0], Block::Heading { level: 2, .. }));
        if let Block::Paragraph { inlines, .. } = &r.blocks[1] {
            match &inlines[0] {
                Inline::Text { style, .. } => assert!(style.is_italic()),
                _ => panic!(),
            }
        } else {
            panic!()
        }
    }

    /// #1：`<a href>` 必须产出「文本区间 → href」映射，区间正好覆盖链接文字。
    #[test]
    fn captures_link_ranges() {
        let html = r#"<p>前文<a href="ch2.xhtml#s1">链接文字</a>后文</p>"#;
        let r = clean_xhtml(html);
        assert_eq!(r.links.len(), 1, "应捕获一条内链");
        let l = &r.links[0];
        assert_eq!(l.href, "ch2.xhtml#s1");
        let slice = &r.text[l.range.start as usize..l.range.end as usize];
        assert_eq!(slice, "链接文字");
    }

    /// 无 href 的锚点（`<a name="x">`）不产生内链；`head`/`script` 内的 `<a>` 也不产生。
    #[test]
    fn link_ranges_ignore_anchor_and_skipped_blocks() {
        let html = r#"<a name="top"></a><script><a href="x">坏</a></script><p><a>纯锚</a></p>"#;
        let r = clean_xhtml(html);
        assert!(r.links.is_empty(), "不应捕获：{:?}", r.links);
    }

    /// 回归（深审 §三）：未闭合的 `<meta>`/`<link>`（非自闭合，真实 EPUB/MOBI
    /// 常见写法）不得永久开启 skip 栈，导致整章正文被静默丢弃（用户看到空章）。
    #[test]
    fn unclosed_meta_link_keeps_body() {
        let html =
            "<html><head><meta charset=\"utf-8\"><link rel=\"stylesheet\" href=\"a.css\"></head>\
                    <body><p>正文第一段</p><p>第二段</p></body></html>";
        let r = clean_xhtml(html);
        let texts = para_texts(&r);
        assert!(
            texts.iter().any(|t| t.contains("正文第一段")),
            "meta 未闭合不应丢正文: {texts:?}"
        );
        assert!(
            texts.iter().any(|t| t.contains("第二段")),
            "link 未闭合不应丢正文: {texts:?}"
        );
    }

    /// 回归（深审 §三）：行内标签边界的空格不得丢失，否则英文书按标签粘词
    /// （`Hello <em>world</em>` → "Helloworld"）。
    #[test]
    fn inline_boundary_space_preserved() {
        let r = clean_xhtml("<p>Hello <em>world</em> and <strong>big bold</strong> end</p>");
        let texts = para_texts(&r);
        assert_eq!(texts[0], "Hello world and big bold end");
        // CJK 不受影响（本就无空格）；段首不产生前导空格
        let cjk = clean_xhtml("<p>前文 <em>强调</em> 后文</p>");
        assert_eq!(para_texts(&cjk)[0], "前文 强调 后文");
    }

    /// 回归（深审 §三）：ruby 注音文本不得混入正文（日文书硬伤）。
    #[test]
    fn ruby_annotation_not_in_body() {
        let r = clean_xhtml("<p><ruby>漢<rt>かん</rt></ruby>字</p>");
        assert_eq!(r.text.trim(), "漢字", "注音不得混入正文: {:?}", r.text);
    }

    /// 回归（深审 A3）：EPUB/MOBI **共用本清洗层**，正文段落必须带
    /// `indent` 标记，`StyleSpec::para_indent_em` 才真生效；`<br>` / 行内
    /// `<img>` 切出的后续段不得重复缩进（否则段中换行会再凹一次）。
    #[test]
    fn body_paragraphs_carry_indent() {
        fn indents(html: &str) -> Vec<bool> {
            clean_xhtml(html)
                .blocks
                .iter()
                .filter_map(|b| match b {
                    Block::Paragraph { role, .. } => Some(role.indentable()),
                    _ => None,
                })
                .collect()
        }
        assert_eq!(
            indents("<h1>第一章</h1><p>第一段。</p><p>第二段。</p>"),
            vec![true, true]
        );
        // EPUB 章节典型结构：标题 + 正文段 + 行内插图
        assert_eq!(
            indents("<html><body><h1>第一章</h1><p>正文<img src=\"a.png\"/>续</p></body></html>"),
            vec![true, false]
        );
        assert_eq!(
            indents("<p>甲<br/>乙</p>"),
            vec![true, false],
            "段中换行不应二次缩进"
        );
        assert_eq!(
            indents("<p>前<img src=\"a.png\"/>后</p>"),
            vec![true, false],
            "行内图片切段不应二次缩进"
        );
        assert_eq!(
            indents(
                "<ul><li>列表项</li></ul><blockquote>引用</blockquote><pre>代码</pre><p>正文</p>"
            ),
            vec![false, false, false, true],
            "列表/引用/代码不缩进，正文缩进"
        );
    }

    #[test]
    fn pre_preserves_lines_and_indentation() {
        let html = "<pre>fn main() {\n    let x = 1;\n    println!(\"{}\", x);\n}</pre>";
        let r = clean_xhtml(html);
        let texts = para_texts(&r);
        assert_eq!(
            texts,
            vec![
                "fn main() {",
                "    let x = 1;",
                "    println!(\"{}\", x);",
                "}"
            ],
            "pre 块应保留逐行与前导缩进"
        );
    }

    #[test]
    fn inline_extended_style_flags() {
        let html = "<p>普通<sup>[1]</sup><sub>2</sub><u>下划</u><s>删除</s></p>";
        let r = clean_xhtml(html);
        let Block::Paragraph { inlines, .. } = &r.blocks[0] else {
            panic!()
        };
        assert_eq!(inlines.len(), 5);
        if let Inline::Text { style, .. } = &inlines[1] {
            assert!(style.is_superscript());
        } else {
            panic!();
        }
        if let Inline::Text { style, .. } = &inlines[2] {
            assert!(style.is_subscript());
        } else {
            panic!();
        }
        if let Inline::Text { style, .. } = &inlines[3] {
            assert!(style.is_underline());
        } else {
            panic!();
        }
        if let Inline::Text { style, .. } = &inlines[4] {
            assert!(style.is_strikethrough());
        } else {
            panic!();
        }
    }
}

#[cfg(test)]
mod fuzz_regress {
    use super::*;

    /// fuzz markup_clean「inline 区间越界」回归：段尾空白裁剪后
    /// 最后一条 inline 的 range 必须跟着收，不得越过 text.len()。
    #[test]
    fn inline_range_not_past_text_after_trailing_trim() {
        // 真根因：`<pre>` 首行在 flush 时 block_role 尚未置 Pre，
        // 走了非 Pre 的段尾裁剪却不回写 inline range → 越界。
        let r = clean_xhtml("<pre>line1 \nline2</pre>");
        let len = r.text.len() as u32;
        for b in &r.blocks {
            if let Block::Paragraph { inlines, .. } | Block::Heading { inlines, .. } = b {
                for i in inlines {
                    if let Inline::Text { range, .. } = i {
                        assert!(
                            range.end <= len,
                            "inline 区间越界: {:?} > {} (text={:?})",
                            range,
                            len,
                            r.text
                        );
                    }
                }
            }
        }
        // 链接同口径
        for l in &r.links {
            assert!(l.range.end <= len, "link 区间越界");
        }
    }

    /// brute-force 最小复现集（fuzz markup_clean 真实崩溃形态）：
    /// `<pre>` 内立刻闭合/换行触发 flush → 按非 Pre 角色裁掉整段空白，
    /// text 变空而 inline range 仍指旧 end。
    #[test]
    fn pre_flush_trim_keeps_inline_in_bounds() {
        for html in [
            "<pre><p> ",
            "<pre><p>&nbsp;",
            "<pre></p> ",
            "<pre><br> ",
            "a<pre><p> ",
        ] {
            let r = clean_xhtml(html);
            let len = r.text.len() as u32;
            for b in &r.blocks {
                if let Block::Paragraph { inlines, .. } | Block::Heading { inlines, .. } = b {
                    for i in inlines {
                        if let Inline::Text { range, .. } = i {
                            assert!(
                                range.end <= len && range.start <= range.end,
                                "html={:?} range={:?} len={} text={:?}",
                                html,
                                range,
                                len,
                                r.text
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn trailing_space_only_paragraph_no_oob() {
        // need_space 路径：前段以空白收尾标记 + 下一段实体空格
        let r = clean_xhtml("<p>foo <span> </span>bar&nbsp;</p>");
        let len = r.text.len() as u32;
        for b in &r.blocks {
            if let Block::Paragraph { inlines, .. } | Block::Heading { inlines, .. } = b {
                for i in inlines {
                    if let Inline::Text { range, .. } = i {
                        assert!(range.end <= len, "OOB {:?} > {}", range, len);
                        assert!(range.start <= range.end);
                    }
                }
            }
        }
    }

    /// Q2：`<table>` 保留为 `Block::Table`（行主序），不拍平成 Caption 段落；
    /// 表格前后的正文段落独立成块；格内行内样式与文本保留。
    #[test]
    fn table_preserves_rows_and_cells() {
        let html = r#"<p>前文</p>
<table border="1">
<tr><td>姓名</td><td><b>分数</b></td></tr>
<tr><td>张三</td><td>90</td></tr>
</table>
<p>后文</p>"#;
        let r = clean_xhtml(html);
        let tables: Vec<_> = r
            .blocks
            .iter()
            .filter_map(|b| match b {
                Block::Table { rows } => Some(rows),
                _ => None,
            })
            .collect();
        assert_eq!(tables.len(), 1, "应恰好一个表格块: {:?}", r.blocks);
        let rows = tables[0];
        assert_eq!(rows.len(), 2, "应有 2 行");
        assert_eq!(rows[0].len(), 2, "首行应有 2 格");
        assert_eq!(rows[1].len(), 2, "次行应有 2 格");

        let cell_text = |cell: &[Inline]| -> String {
            cell.iter()
                .map(|i| match i {
                    Inline::Text { range, .. } => range.slice(&r.text).to_string(),
                    Inline::Image { key } => format!("<img:{}>", key.0),
                })
                .collect()
        };
        assert_eq!(cell_text(&rows[0][0]), "姓名");
        assert_eq!(cell_text(&rows[0][1]), "分数");
        assert_eq!(cell_text(&rows[1][0]), "张三");
        assert_eq!(cell_text(&rows[1][1]), "90");

        // 格内行内样式保留（<b> → BOLD）
        if let Inline::Text { style, .. } = &rows[0][1][0] {
            assert!(style.is_bold(), "格内加粗应保留");
        } else {
            panic!("格内首元素应为文本");
        }

        // 前后正文独立成块，不并入表格
        assert!(
            r.blocks
                .iter()
                .any(|b| matches!(b, Block::Paragraph { .. })),
            "前后段落应保留"
        );
        // 不得残留 Caption 段落（旧实现把格文本拍成 Caption）
        assert!(
            !r.blocks.iter().any(|b| matches!(
                b,
                Block::Paragraph {
                    role: rrk_model::ParagraphRole::Caption,
                    ..
                }
            )),
            "表格不得产出 Caption 段落"
        );
    }

    /// Q2：thead/tbody 透明穿过；无 `<tr>` 直接 `<td>` 也收进行；
    /// 空表不产出块。
    #[test]
    fn table_structure_edge_cases() {
        // thead/tbody 穿过
        let r = clean_xhtml(
            "<table><thead><tr><th>头</th></tr></thead><tbody><tr><td>体</td></tr></tbody></table>",
        );
        let Block::Table { rows } = &r.blocks[0] else {
            panic!("应为表格块: {:?}", r.blocks);
        };
        assert_eq!(rows.len(), 2, "thead/tbody 各一行");
        assert_eq!(rows[0].len(), 1);
        assert_eq!(rows[1].len(), 1);

        // th 与 td 同格处理
        let cell0: String = rows[0][0]
            .iter()
            .map(|i| match i {
                Inline::Text { range, .. } => range.slice(&r.text),
                Inline::Image { .. } => "",
            })
            .collect();
        assert_eq!(cell0, "头");

        // 空表不产出块
        let r2 = clean_xhtml("<p>x</p><table></table><p>y</p>");
        assert!(
            !r2.blocks.iter().any(|b| matches!(b, Block::Table { .. })),
            "空表不应产出块"
        );
        assert_eq!(
            r2.blocks
                .iter()
                .filter(|b| matches!(b, Block::Paragraph { .. }))
                .count(),
            2,
            "空表前后的段落保留"
        );
    }
}
