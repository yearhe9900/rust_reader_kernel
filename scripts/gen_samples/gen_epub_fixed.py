#!/usr/bin/env python3
"""生成 Q3 最小固定版式 EPUB（rendition:layout=pre-paginated + viewport）。

模拟一本 1200×1600 画册，共 2 页：
- 第 1 页：纯 SVG <image> 覆盖整页（固定版式最常见的整页图形态）
- 第 2 页：SVG 整页图 + <foreignObject> 里的页内说明文字（验证文字是否被
  当普通重排正文抽出）

OPF 同时写入 EPUB3 标准固定版式元数据：
    <meta property="rendition:layout">pre-paginated</meta>
    <meta property="rendition:viewport">width=1200,height=1600</meta>
    spine itemref properties="rendition:layout-pre-paginated"
每页 XHTML head 也带 <meta name="viewport" content="width=1200,height=1600"/>。

用法：python3 scripts/gen_samples/gen_epub_fixed.py [输出目录]
输出：repro/samples/fixed_layout.epub
"""

import os
import zipfile

import sys
OUT_DIR = sys.argv[1] if len(sys.argv) > 1 else os.path.join(os.path.dirname(os.path.abspath(__file__)), "samples")

# 1×1 PNG（仅占位；内核在固定版式里不会把它当页图）
PNG_1X1 = bytes.fromhex(
    "89504e470d0a1a0a0000000d49484452000000010000000108060000001f15c489"
    "0000000d49444154789c6360000000020001e221bc330000000049454e44ae426082"
)


def page1():
    return (
        '<?xml version="1.0" encoding="utf-8"?>'
        '<html xmlns="http://www.w3.org/1999/xhtml"><head><title>Page 1</title>'
        '<meta name="viewport" content="width=1200,height=1600"/></head>'
        '<body style="margin:0">'
        '<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" '
        'viewBox="0 0 1200 1600" width="1200" height="1600">'
        '<image xlink:href="../images/page1.png" x="0" y="0" width="1200" height="1600"/>'
        '</svg></body></html>'
    )


def page2():
    return (
        '<?xml version="1.0" encoding="utf-8"?>'
        '<html xmlns="http://www.w3.org/1999/xhtml"><head><title>Page 2</title>'
        '<meta name="viewport" content="width=1200,height=1600"/></head>'
        '<body style="margin:0">'
        '<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" '
        'viewBox="0 0 1200 1600" width="1200" height="1600">'
        '<image xlink:href="../images/page1.png" x="0" y="0" width="1200" height="1600"/>'
        '<foreignObject x="100" y="120" width="1000" height="240">'
        '<div xmlns="http://www.w3.org/1999/xhtml"><p>画册第 2 页的说明文字（本应固定在 1200×1600 页内）</p></div>'
        '</foreignObject>'
        '</svg></body></html>'
    )


def build():
    os.makedirs(OUT_DIR, exist_ok=True)
    path = os.path.join(OUT_DIR, "fixed_layout.epub")
    container = (
        '<?xml version="1.0"?>'
        '<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">'
        '<rootfiles><rootfile full-path="OEBPS/content.opf" '
        'media-type="application/oebps-package+xml"/></rootfiles></container>'
    )
    opf = (
        '<?xml version="1.0" encoding="utf-8"?>'
        '<package xmlns="http://www.idpf.org/2007/opf" version="3.0" unique-identifier="id" '
        'prefix="rendition: http://www.idpf.org/vocab/rendition/#">'
        '<metadata xmlns:dc="http://purl.org/dc/elements/1.1/">'
        '<dc:identifier id="id">q3-fixed</dc:identifier>'
        '<dc:title>Q3 固定版式画册</dc:title><dc:language>zh</dc:language>'
        '<meta property="rendition:layout">pre-paginated</meta>'
        '<meta property="rendition:viewport">width=1200,height=1600</meta>'
        '</metadata>'
        '<manifest>'
        '<item id="p1" href="p1.xhtml" media-type="application/xhtml+xml" '
        'properties="rendition:layout-pre-paginated rendition:spread-none"/>'
        '<item id="p2" href="p2.xhtml" media-type="application/xhtml+xml" '
        'properties="rendition:layout-pre-paginated rendition:spread-none"/>'
        '<item id="img" href="images/page1.png" media-type="image/png"/>'
        '<item id="nav" href="nav.xhtml" media-type="application/xhtml+xml" properties="nav"/>'
        '</manifest>'
        '<spine><itemref idref="p1"/><itemref idref="p2"/></spine></package>'
    )
    nav = (
        '<?xml version="1.0" encoding="utf-8"?>'
        '<html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops">'
        '<head><title>nav</title></head><body><nav epub:type="toc"><ol>'
        '<li><a href="p1.xhtml">第 1 页</a></li><li><a href="p2.xhtml">第 2 页</a></li>'
        '</ol></nav></body></html>'
    )
    with zipfile.ZipFile(path, "w") as z:
        z.writestr(zipfile.ZipInfo("mimetype"), "application/epub+zip", compress_type=zipfile.ZIP_STORED)
        z.writestr("META-INF/container.xml", container, compress_type=zipfile.ZIP_DEFLATED)
        z.writestr("OEBPS/content.opf", opf, compress_type=zipfile.ZIP_DEFLATED)
        z.writestr("OEBPS/nav.xhtml", nav, compress_type=zipfile.ZIP_DEFLATED)
        z.writestr("OEBPS/p1.xhtml", page1(), compress_type=zipfile.ZIP_DEFLATED)
        z.writestr("OEBPS/p2.xhtml", page2(), compress_type=zipfile.ZIP_DEFLATED)
        z.writestr("OEBPS/images/page1.png", PNG_1X1, compress_type=zipfile.ZIP_STORED)
    print(f"{path}: {os.path.getsize(path)} bytes")


if __name__ == "__main__":
    build()
