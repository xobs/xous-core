#!/usr/bin/env python3
"""Align all sections in an ELF32 image to page boundaries.

The Xous image packer requires every copied section to begin on a page boundary.
Move each section to the next free page while preserving section order and data.
"""
import struct
import sys

src, dst = sys.argv[1], sys.argv[2]
b = bytearray(open(src, "rb").read())
shoff = struct.unpack_from("<I", b, 32)[0]
shentsize = struct.unpack_from("<H", b, 46)[0]
shnum = struct.unpack_from("<H", b, 48)[0]
phoff = struct.unpack_from("<I", b, 28)[0]
phentsize = struct.unpack_from("<H", b, 42)[0]
phnum = struct.unpack_from("<H", b, 44)[0]
sections = [list(struct.unpack_from("<IIIIIIIIII", b, shoff + i * shentsize)) for i in range(shnum)]
cur = next(sh[3] for sh in sections if sh[5] != 0)
layout = []
for sh in sections:
    addr = (cur + 4095) & ~4095
    off = (cur + 4095) & ~4095
    layout.append((sh, addr, off))
    sh[5] = (sh[5] + 4095) & ~4095
    cur = addr + sh[5]

out = bytearray(b)
for sh, addr, off in layout:
    data = b[sh[4]:sh[4] + sh[5]]
    if len(out) < off + len(data):
        out.extend(b"\0" * (off + len(data) - len(out)))
    out[off:off + len(data)] = data
    sh[3] = addr
    sh[4] = off
for i, (sh, addr, off) in enumerate(layout):
    struct.pack_into("<IIIIIIIIII", out, shoff + i * shentsize, *sh)

open(dst, "wb").write(out)
