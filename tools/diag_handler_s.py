#!/usr/bin/env python3
"""Assemble the ESP32-S31 S-mode trap handler (llvm-mc) and patch it into
loader/src/main.rs, replacing the silent sepc+=4/sret redirect array.

Behavior on each S trap: print 't' + scause + sepc + stval (hex) over
UART0, save/restore the registers it touches, sepc += 4, sret.  After 24
dumps it parks (wfi) so a runaway fault loop cannot flood the console.
S-dedicated counter at 0x2f01d7fc, save area 0x2f01d740 (the M-diag keeps
0x2f01d7f8 / 0x2f01d700).  Handler stays at 0x2f01c800, 64-byte aligned
(CLIC zeroes stvec.BASE[5:0]).
"""
import subprocess, sys, re, pathlib

ASM = r"""
    .text
    .globl handler
handler:
    lui   t0, 0x2f01d            // scratch base
    lw    t1, 0x7fc(t0)          // S dump count
    li    t2, 24
    bge   t1, t2, park
    addi  t1, t1, 1
    sw    t1, 0x7fc(t0)
    sw    ra, 0x740(t0)
    sw    a0, 0x744(t0)
    sw    a1, 0x748(t0)
    sw    a2, 0x74c(t0)
    sw    a3, 0x750(t0)
    sw    t3, 0x754(t0)
    sw    t4, 0x758(t0)
    li    a0, 0x2038a000         // UART0 TX FIFO
    li    a1, 0x74               // 't'
    sw    a1, 0(a0)
    csrr  a2, scause
    jal   ra, dump
    csrr  a2, sepc
    jal   ra, dump
    csrr  a2, stval
    jal   ra, dump
    li    a1, 0x0a
    sw    a1, 0(a0)
    lw    ra, 0x740(t0)
    lw    a0, 0x744(t0)
    lw    a1, 0x748(t0)
    lw    a2, 0x74c(t0)
    lw    a3, 0x750(t0)
    lw    t3, 0x754(t0)
    lw    t4, 0x758(t0)
    csrr  t3, sepc
    addi  t3, t3, 4
    csrw  sepc, t3
    sret
park:
    wfi
    j     park
dump:                            // a2 = value, a0 = uart
    li    a3, 8
dloop:
    srli  a4, a2, 28
    andi  a4, a4, 15
    li    t4, 10
    bltu  a4, t4, ddec
    addi  a4, a4, 87
    j     dout
ddec:
    addi  a4, a4, 48
dout:
    sw    a4, 0(a0)
    slli  a2, a2, 4
    addi  a3, a3, -1
    bnez  a3, dloop
    ret
"""

def assemble():
    import tempfile, os
    with tempfile.TemporaryDirectory() as td:
        obj = os.path.join(td, "h.o")
        r = subprocess.run(["llvm-mc", "-triple=riscv32", "-mattr=+zicsr",
                            "-filetype=obj", "-o", obj],
                           input=ASM.encode(), capture_output=True)
        if r.returncode:
            print(r.stderr.decode()); sys.exit(1)
        raw = os.path.join(td, "h.bin")
        r = subprocess.run(["llvm-objcopy", "-O", "binary",
                            "--only-section=.text", obj, raw],
                           capture_output=True)
        if r.returncode:
            print(r.stderr.decode()); sys.exit(1)
        data = open(raw, "rb").read()
    assert len(data) % 4 == 0
    return [int.from_bytes(data[i:i+4], "little")
            for i in range(0, len(data), 4)]

def main():
    words = assemble()
    rust = ",\n                ".join(f"0x{w:08X}" for w in words) + ","
    p = pathlib.Path("loader/src/main.rs")
    s = p.read_text()
    marker = "S-mode handler at 0x2f01c800"
    assert marker in s, "S-handler block missing in main.rs"
    s, n = re.subn(r"let h: \[u32; \d+\] = \[.*?\];",
                  f"let h: [u32; {len(words)}] = [\n                {rust}\n                ];",
                  s, count=1, flags=re.S)
    assert n == 1, "S-handler array not found"
    p.write_text(s)
    print(f"patched main.rs with {len(words)}-word S handler")

if __name__ == "__main__":
    main()
