#!/usr/bin/env python3
"""Convert esp32s31 lcd_cam_reg.h into a CMSIS-SVD <peripheral> block for soc.svd.

Fields in esp-idf *_reg.h files are flat and ordered after their register's
doc block, so we track the most recently seen register."""
import re, sys

SRC = "/home/seancross/work/esp-idf/components/soc/esp32s31/register/soc/lcd_cam_reg.h"
BASE = "0x20396000"

lines = open(SRC).read().splitlines()

regs = []          # (name, offset) in file order
reg_fields = {}    # reg name -> [(field, hi, lo, access)]
cur = None
for i, line in enumerate(lines):
    m = re.match(r"/\*\* (LCDCAM_(?:LCD|LC_DMA)_[A-Z0-9_]+_REG) register", line)
    if m:
        cur = m.group(1)
        continue
    m = re.match(r"#define (LCDCAM_(?:LCD|LC_DMA)_[A-Z0-9_]+_REG) \(DR_REG_LCDCAM_BASE \+ (0x[0-9a-f]+)\)", line)
    if m and cur == m.group(1):
        regs.append((m.group(1), m.group(2)))
        continue
    m = re.match(r"/\*\* (LCDCAM_(?:LCD|LC_DMA)_[A-Z0-9_]+) : ([A-Z/]+); bitpos: \[(\d+)(?::(\d+))?\];", line)
    if m and cur:
        full, access, hi, lo = m.group(1), m.group(2), int(m.group(3)), m.group(4)
        lo = int(lo) if lo else hi
        reg_fields.setdefault(cur, []).append((full, hi, lo, access))

out = []
out.append("        <peripheral>")
out.append("            <name>LCD_CAM</name>")
out.append(f"            <baseAddress>{BASE}</baseAddress>")
out.append("            <groupName>LCD_CAM</groupName>")
out.append("            <description><![CDATA[LCD and camera controller (DR_REG_LCDCAM_BASE). RGB dot-clock and i8080 modes; M2 display driver.]]></description>")
out.append("            <registers>")
nfields = 0
for name, off in regs:
    stem = re.sub(r"^LCDCAM_(?:LCD|LC_DMA)_", "", name)[:-len("_REG")]
    out.append("                <register>")
    out.append(f"                    <name>{stem}</name>")
    out.append(f"                    <addressOffset>{off}</addressOffset>")
    out.append("                    <resetValue>0x00000000</resetValue>")
    out.append("                    <size>32</size>")
    out.append(f"                    <description><![CDATA[{name}.]]></description>")
    flist = reg_fields.get(name, [])
    if flist:
        out.append("                    <fields>")
        seen = set()
        for full, hi, lo, access in flist:
            fname = re.sub(r"^LCDCAM_(?:LCD|LC_DMA)_", "", full)
            if fname in seen:
                continue
            seen.add(fname)
            nfields += 1
            acc = "read-only" if access.startswith("RO") else ("write-only" if access in ("WT", "WO") else "read-write")
            out.append("                        <field>")
            out.append(f"                            <name>{fname}</name>")
            out.append(f"                            <msb>{hi}</msb>")
            out.append(f"                            <bitRange>[{hi}:{lo}]</bitRange>")
            out.append(f"                            <lsb>{lo}</lsb>")
            out.append(f"                            <access>{acc}</access>")
            out.append(f"                            <description><![CDATA[{full}.]]></description>")
            out.append("                        </field>")
        out.append("                    </fields>")
    out.append("                </register>")
out.append("            </registers>")
out.append("        </peripheral>")

print(f"<!-- {len(regs)} registers, {nfields} fields -->")
print("\n".join(out))
