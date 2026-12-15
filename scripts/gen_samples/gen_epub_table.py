#!/usr/bin/env python3
"""生成 Q2 最小 EPUB：3 列 × 5 行简单表格。

表格每个单元格只有一个短文本（便于观察块序列）。另含一个 h1 标题，
方便确认表格前后的块类型。文件为合法 EPUB3（mimetype 首条且 stored）。

用法：python3 scripts/gen_samples/gen_epub_table.py [输出目录]
输出：repro/samples/table3x5.epub
"""

import os
import zipfile

import sys
OUT_DIR = sys.argv[1] if len(sys.argv) > 1 else os.path.join(os.path.dirname(os.path.abspath(__file__)), "samples")

ROWS = [
    ["姓名", "科目", "分数"],
    ["张三", "数学", "90"],
    ["李四", "语文", "85"],
    ["王五", "英语", "88"],
    ["赵六", "物理", "92"],
]


def build():
    os.makedirs(OUT_DIR, exist_ok=True)
    path = os.path.join(OUT_DIR, "table3x5.epub")
    container = (
        '<?xml version="1.0"?>'
        '<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">'
        '<rootfiles><rootfile full-path="OEBPS/content.opf" '
        'media-type="application/oebps-package+xml"/></rootfiles></container>'
    )
    opf = (
        '<?xml version="1.0" encoding="utf-8"?>'
        '<package xmlns="http://www.idpf.org/2007/opf" version="3.0" unique-identifier="id">'
        '<metadata xmlns:dc="http://purl.org/dc/elements/1.1/">'
        '<dc:identifier id="id">q2-table</dc:identifier>'
        '<dc:title>Q2 表格样本</dc:title><dc:language>zh</dc:language></metadata>'
        '<manifest>'
        '<item id="c1" href="c1.xhtml" media-type="application/xhtml+xml"/>'
        '<item id="nav" href="nav.xhtml" media-type="application/xhtml+xml" properties="nav"/>'
        '</manifest><spine><itemref idref="c1"/></spine></package>'
    )
    nav = (
        '<?xml version="1.0" encoding="utf-8"?>'
        '<html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops">'
        '<head><title>nav</title></head><body>'
        '<nav epub:type="toc"><ol><li><a href="c1.xhtml">表格</a></li></ol></nav>'
        '</body></html>'
    )
    rows = "\n".join(
        "<tr>" + "".join(f"<td>{cell}</td>" for cell in row) + "</tr>"
        for row in ROWS
    )
    chapter = (
        '<?xml version="1.0" encoding="utf-8"?>'
        '<html xmlns="http://www.w3.org/1999/xhtml"><head><title>表格</title></head><body>'
        '<h1>成绩表</h1>'
        f'<table border="1">\n{rows}\n</table>'
        '<p>表格之后的普通段落。</p>'
        '</body></html>'
    )
    with zipfile.ZipFile(path, "w") as z:
        # mimetype 必须是第一条、不压缩、无 extra field
        z.writestr(zipfile.ZipInfo("mimetype"), "application/epub+zip", compress_type=zipfile.ZIP_STORED)
        z.writestr("META-INF/container.xml", container, compress_type=zipfile.ZIP_DEFLATED)
        z.writestr("OEBPS/content.opf", opf, compress_type=zipfile.ZIP_DEFLATED)
        z.writestr("OEBPS/nav.xhtml", nav, compress_type=zipfile.ZIP_DEFLATED)
        z.writestr("OEBPS/c1.xhtml", chapter, compress_type=zipfile.ZIP_DEFLATED)
    print(f"{path}: {os.path.getsize(path)} bytes")


if __name__ == "__main__":
    build()
