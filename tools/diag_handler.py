#!/usr/bin/env python3
"""Assemble the ESP32-S31 diagnostic M-trap handler (llvm-mc) and patch it
into loader/src/main.rs replacing the silent mepc+=4 redirect handler.

Behavior on each trap: print 'T' + mcause + mepc + mtval (hex) over UART0,
save/restore every register it touches, mepc += 4, mret.  After 24 dumps it
parks (wfi) so a runaway fault loop cannot flood the console.
Counter slot at 0x2f01d7f8, save area at 0x2f01d700, handler at 0x2f01d100.
"""
import subprocess, sys, re, pathlib

ASM = r"""
    .text
    .globl handler
handler:
    csrw  mscratch, t0          // stash t0 (syscall context must survive)
    lui   t0, 0x2f01d
    sw    t1, 0x728(t0)         // stash t1 too
    csrr  t1, mcause
    blt   t1, x0, not_ecall     // bit31 = interrupt -> diag path
    andi  t1, t1, 15            // S31 sets a custom origin bit (bit28) on
                                // S-origin causes: mcause reads 0x10000009
    li    t0, 9
    bne   t1, t0, not_ecall     // not ecall-from-S -> diag path
    // medeleg WARL on the S31 does NOT delegate ecall-from-S (bit9 is
    // dropped; live readback 0xb100), so every kernel syscall arrives
    // here.  Forward it into the kernel's own S-mode trap vector as if
    // the exception had been delegated: set sepc/scause/stval and mret
    // to stvec (MPP is already S).  The kernel's _start_trap then
    // dispatches CallFromSMode and sret's back past the ecall.
    csrr  t0, mepc
    csrw  sepc, t0
    li    t0, 9
    csrw  scause, t0
    csrw  stval, x0
    csrr  t0, stvec
    andi  t0, t0, -4            // strip stvec mode bits -> _start_trap
    csrw  mepc, t0
    lui   t0, 0x2f01d
    lw    t1, 0x728(t0)
    csrr  t0, mscratch
    mret                        // S-mode, at the kernel trap handler
not_ecall:
    lui   t0, 0x2f01d            // scratch base (t0 is caller-saved; the
                                 // diag path never preserved it either)
    lw    t1, 0x7f8(t0)          // dump count
    li    t2, 24
    blt   t1, t2, 1f
    li    t1, 0            // ESP32-S31 bring-up: never park - a corrupted
                           // counter (observed 0x3c454475 >= 24) used to
                           // wfi-loop silently and swallow every later
                           // dump.  Self-heal by restarting the count.
1:
    addi  t1, t1, 1
    sw    t1, 0x7f8(t0)
    sw    ra, 0x700(t0)
    sw    a0, 0x704(t0)
    sw    a1, 0x708(t0)
    sw    a2, 0x70c(t0)
    sw    a3, 0x710(t0)
    sw    a4, 0x714(t0)
    sw    a5, 0x718(t0)
    sw    t3, 0x71c(t0)
    sw    t4, 0x720(t0)
    li    a0, 0x2038a000         // UART0 TX FIFO
    li    a1, 0x54               // 'T'
    sw    a1, 0(a0)
    csrr  a2, mcause
    jal   ra, dump
    csrr  a2, mepc
    jal   ra, dump
    csrr  a2, mtval
    jal   ra, dump
    li    a1, 0x0a
    sw    a1, 0(a0)
    lw    ra, 0x700(t0)
    lw    a0, 0x704(t0)
    lw    a1, 0x708(t0)
    lw    a2, 0x70c(t0)
    lw    a3, 0x710(t0)
    lw    a4, 0x714(t0)
    lw    a5, 0x718(t0)
    lw    t3, 0x71c(t0)
    lw    t4, 0x720(t0)
    csrr  t3, mepc
    addi  t3, t3, 4
    csrw  mepc, t3
    mret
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

BASE = 0x2F01D100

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
    assert len(words) < 0x6F0 // 4, f"handler too big: {len(words)} words"
    rust = ",\n                ".join(f"0x{w:08X}" for w in words) + ","
    p = pathlib.Path("loader/src/main.rs")
    s = p.read_text()
    assert "// DIAG handler @0x2f01d100" in s, "DIAG block missing in main.rs"
    s, n = re.subn(r"let handler: \[u32; \d+\] = \[.*?\];",
                  f"let handler: [u32; {len(words)}] = [\n                {rust}\n                ];",
                  s, count=1, flags=re.S)
    assert n == 1
    p.write_text(s)
    print(f"patched main.rs with {len(words)}-word handler")

if __name__ == "__main__":
    main()
