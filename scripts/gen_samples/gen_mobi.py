#!/usr/bin/env python3
"""生成两个结构合法的最小 MOBI 样本（Q1 内存取证）。

- big_image.mobi  : 正文约 24 KB + 1 个 23 MiB 资源记录（贴近「图片占大头」的真实 MOBI）
- big_text.mobi   : 正文约 24 MiB（图片为 0），用于量化「装配全文」本身的内存

两者均为 PalmDOC 无压缩（compression=1）、UTF-8、3 章（pagebreak 切分），
带 EXTH 121（NCX 目录）与 EXTH 503（书名）。不依赖任何第三方库。

用法：
    python3 scripts/gen_samples/gen_mobi.py [输出目录]
输出写入 argv[1] 或脚本旁 samples/。
"""

import os
import struct
import sys

OUT_DIR = sys.argv[1] if len(sys.argv) > 1 else os.path.join(os.path.dirname(os.path.abspath(__file__)), "samples")
TITLE = "Q1 大 MOBI 样本"


def be16(v):
    return struct.pack(">H", v)


def be32(v):
    return struct.pack(">I", v)


def exth_record(ty, payload):
    return be32(ty) + be32(len(payload) + 8) + payload


def build_record0(text_record_count, ncx_index, resource_start):
    """PalmDOC 16B + MOBI 头 232B + EXTH + 书名，返回 record0 字节。"""
    header_len = 232
    exth_items = (
        exth_record(503, TITLE.encode("utf-8"))
        + exth_record(121, be32(ncx_index))
    )
    exth = b"EXTH" + be32(12 + len(exth_items)) + be32(2) + exth_items
    title_off = 16 + header_len + len(exth)
    # 16 字节对齐，避免偏移落在奇怪位置
    title_off = (title_off + 15) & ~15
    title = TITLE.encode("utf-8")
    r0_len = title_off + len(title) + 16

    r0 = bytearray(r0_len)
    # PalmDOC header
    struct.pack_into(">H", r0, 0, 1)                  # compression = none
    struct.pack_into(">I", r0, 4, 0)                  # textLength（稍后回填）
    struct.pack_into(">H", r0, 8, text_record_count)  # textRecordCount
    struct.pack_into(">H", r0, 10, 4096)              # recordSize
    struct.pack_into(">H", r0, 12, 0)                 # encryption = none
    # MOBI header @16
    r0[16:20] = b"MOBI"
    struct.pack_into(">I", r0, 20, header_len)
    struct.pack_into(">I", r0, 24, 2)                 # mobiType = book
    struct.pack_into(">I", r0, 28, 65001)             # UTF-8
    struct.pack_into(">I", r0, 32, 0x12345678)        # unique id
    struct.pack_into(">I", r0, 36, 6)                 # file version
    struct.pack_into(">I", r0, 84, title_off)         # fullNameOffset（record0 相对）
    struct.pack_into(">I", r0, 88, len(title))        # fullNameLength
    struct.pack_into(">I", r0, 92, 0xFFFFFFFF)        # firstImageIndex（本样本显式给 resourceStart）
    struct.pack_into(">I", r0, 108, resource_start)   # resourceStart
    struct.pack_into(">I", r0, 112, 0)                # huffcdic offset
    struct.pack_into(">I", r0, 116, 0)                # huffcdic count
    struct.pack_into(">I", r0, 128, 0x40)             # EXTH flags
    struct.pack_into(">I", r0, 240, 0)                # trailing flags
    r0[248:248 + len(exth)] = exth
    r0[title_off:title_off + len(title)] = title
    return bytes(r0), exth


def build_ncx(text_chunks):
    """按真实 pagebreak 偏移生成 NCX（3 章），使目录映射正确。"""
    text = b"".join(text_chunks)
    marker = b"<mbp:pagebreak/>"
    cuts = []
    pos = 0
    while True:
        i = text.find(marker, pos)
        if i < 0:
            break
        cuts.append(i)
        pos = i + len(marker)
    # 正文以 pagebreak 开头，故章起点 = [0, 第 2 个 cut, 第 3 个 cut]
    anchors = [0] + cuts[1:3]
    titles = ["第一章", "第二章", "第三章"]
    nav = "".join(
        f'<navPoint><navLabel><text>{t}</text></navLabel>'
        f'<content src="{a:010d}"/></navPoint>'
        for t, a in zip(titles, anchors)
    )
    return f"<ncx><navMap>{nav}</navMap></ncx>".encode("utf-8")


def build_pdb(text_chunks, resources, text_length):
    n_text = len(text_chunks)
    records = [b""]  # placeholder record0
    records += text_chunks
    ncx_index = len(records)
    records.append(build_ncx(text_chunks))
    resource_start = len(records)
    records += resources

    r0, _ = build_record0(n_text, ncx_index, resource_start)
    # 回填 textLength
    r0 = bytearray(r0)
    struct.pack_into(">I", r0, 4, text_length)
    records[0] = bytes(r0)

    header = bytearray(78)
    name = b"Q1 Big MOBI"
    header[0:len(name)] = name
    header[60:68] = b"BOOKMOBI"
    struct.pack_into(">H", header, 76, len(records))

    table = bytearray()
    offset = 78 + 8 * len(records)
    offsets = []
    for rec in records:
        offsets.append(offset)
        table += be32(offset) + be32(0)
        offset += len(rec)

    out = bytearray(header) + table
    for rec in records:
        out += rec
    assert len(out) == offsets[-1] + len(records[-1])
    return bytes(out)


def chapter_text(n, filler_bytes=0):
    """3 章 HTML；filler_bytes>0 时在正文中填充可读段落，用于造大正文。"""
    parts = []
    for i in range(1, 4):
        parts.append(f"<mbp:pagebreak/><h1>第{i}章</h1>")
        parts.append(f"<p>这是第{i}章的正文，用来验证 MOBI 章切分与内存占用。</p>")
        if filler_bytes:
            per = filler_bytes // 3
            para = ("<p>" + ("这是一段用于放大正文体积的测试文字。" * 32) + "</p>")
            reps = max(1, per // len(para.encode("utf-8")))
            parts.append(para * reps)
    return "".join(parts).encode("utf-8")


def split_records(data, chunk=60 * 1024):
    return [data[i:i + chunk] for i in range(0, len(data), chunk)]


def main():
    os.makedirs(OUT_DIR, exist_ok=True)

    # 1) 图片占大头：正文 ~5 KB，资源 23 MiB
    text = chapter_text(1)
    img = b"\xff\xd8\xff\xe0" + b"\x00" * (23 * 1024 * 1024)
    data = build_pdb(split_records(text), [img], len(text))
    p = os.path.join(OUT_DIR, "big_image.mobi")
    with open(p, "wb") as f:
        f.write(data)
    print(f"{p}: {len(data)} bytes ({len(data)/1048576:.2f} MiB), text={len(text)}B, resources=1x{len(img)}B")

    # 2) 正文占大头：约 24 MiB HTML
    text = chapter_text(1, filler_bytes=24 * 1024 * 1024)
    data = build_pdb(split_records(text), [], len(text))
    p = os.path.join(OUT_DIR, "big_text.mobi")
    with open(p, "wb") as f:
        f.write(data)
    print(f"{p}: {len(data)} bytes ({len(data)/1048576:.2f} MiB), text={len(text)}B, resources=0")

    # 3) 混合：2 MiB 正文 + 21 MiB 图片（更接近真实 23 MiB 小说/图文书的构成）
    text = chapter_text(1, filler_bytes=2 * 1024 * 1024)
    img = b"\xff\xd8\xff\xe0" + b"\x00" * (21 * 1024 * 1024)
    data = build_pdb(split_records(text), [img], len(text))
    p = os.path.join(OUT_DIR, "big_mixed.mobi")
    with open(p, "wb") as f:
        f.write(data)
    print(f"{p}: {len(data)} bytes ({len(data)/1048576:.2f} MiB), text={len(text)}B, resources=1x{len(img)}B")


if __name__ == "__main__":
    main()
