#!/usr/bin/env python3
"""Flash the ESP32-S31 (Korvo-1) over its USB debug port, without buttons.

Two board quirks are handled here:

1.  **Download mode is entered in software.**  The Korvo-1 auto-program circuit
    (U16, a BC847 dual NPN) drives EN and the GPIO61 boot strap from the
    CP2102N's DTR/RTS lines:

        DTR RTS -> EN BOOT
         1   0     0   1     EN low  (chip held in reset)
         0   1     1   0     BOOT low (GPIO61 pulled to GND)

    so (dtr=0,rts=1) then (dtr=1,rts=0) releases reset with the strap low and
    the ROM reports `boot:0x.. (DOWNLOAD(USB/UART0/SPI))`.

2.  **The image set is not the plain one.**  `boot0.bin` goes to 0x2000 and the
    signed kernel image `xous.img` to 0x200000 (its XArg tags sit at +0x1000,
    which the loader skips via SIGBLOCK_SIZE).  The *loader*, however, must be
    the **unsigned** `loader_presign.bin`: the xtask's `loader.bin` has a 4 KiB
    bao1x-style signature block prepended that this ROM does not strip, so
    boot0's jump would land on the signature block.

The serial link is the kernel-bound USB-Serial-JTAG CDC device (the chip's
"USB debug port"), which appears under /dev/serial/.  pyserial/esptool only
scan /dev/tty*, so the node is symlinked there, which also lets esptool resolve
VID/PID and use its USB-OTG handling (correct RAM block size, watchdog reset).

Usage:
    tools/esp32s31_flash.py [--monitor] [--enter-only] [--check]
"""
import argparse
import glob
import os
import subprocess
import sys
import time
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(REPO / "tools"))

import serial
from serial import serial_for_url

serial.protocol_handler_packages.insert(0, "serialhandlers")

CONSOLE_BAUD = 115200

# DTR/RTS states (see the table above)
RESET_ASSERTED = (False, True)      # EN=0
RELEASED_BOOT_LOW = (True, False)   # EN=1, BOOT=0 -> joint download boot
RELEASED_BOOT_HIGH = (True, True)   # EN=1, BOOT=1 -> normal SPI boot


def artifacts():
    """(offset, path) pairs to flash, in order."""
    xous = REPO / "target/riscv32imac-unknown-xous-elf/release"
    files = [
        ("0x2000", xous / "boot0.bin"),
        # unsigned loader: loader.bin carries a bao1x-style 4 KiB sig block
        ("0x20000", xous / "loader_presign.bin"),
        ("0x200000", xous / "xous.img"),  # signed; loader skips SIGBLOCK_SIZE
    ]
    missing = [str(p) for _, p in files if not p.exists()]
    if missing:
        raise SystemExit("missing images (run `cargo xtask esp32s31-image` first):\n  "
                         + "\n  ".join(missing))
    return files


def espressif_tty(timeout=10.0):
    """Resolve the chip's USB-Serial-JTAG CDC node from /dev/serial/by-id."""
    deadline = time.time() + timeout
    while time.time() < deadline:
        for entry in glob.glob("/dev/serial/by-id/*Espressif*"):
            real = os.path.realpath(entry)
            if os.path.exists(real):
                return entry, real
        time.sleep(0.5)
    return None, None


def expose_tty():
    """Symlink the Espressif node to /dev/ttyACM<n> so esptool sees VID/PID."""
    entry, real = espressif_tty()
    if entry is None:
        return None
    # keep the kernel's own ttyACM number: /dev/serial/ttyACM2 -> ttyACM2
    name = os.path.basename(real)
    link = f"/dev/{name}"
    try:
        if os.path.islink(link) or not os.path.exists(link):
            os.symlink(entry, link) if not os.path.islink(link) else None
            if os.path.islink(link):
                os.unlink(link)
                os.symlink(entry, link)
    except OSError as e:
        print(f"note: could not create {link} ({e}); flashing via {entry}")
        return entry
    return link


def hold_download_state(timeout=5.0):
    """Pulse EN with the boot strap low; keep the handle open (strap latched)."""
    tty = cp210x_tty()
    if tty is None:
        raise SystemExit("CP2102 kernel port not found under /dev/serial")
    p = serial_for_url(tty, CONSOLE_BAUD, timeout=0.2)
    # Leave the modem lines alone on last close. The kernel cp210x driver would
    # otherwise drop DTR when the last handle goes away, EN falls, and the chip
    # sits in reset after flashing - the pyusb transport had the same problem
    # and worked around it with CP210X_KEEP_STATE.
    import termios
    fd = p.fileno()
    attrs = termios.tcgetattr(fd)
    attrs[2] &= ~termios.HUPCL
    termios.tcsetattr(fd, termios.TCSANOW, attrs)
    try:
        time.sleep(0.3)
        p.dtr, p.rts = RESET_ASSERTED
        time.sleep(0.35)
        while p.read(4096):
            pass
        p.dtr, p.rts = RELEASED_BOOT_LOW
        buf = b""
        deadline = time.time() + timeout
        while time.time() < deadline:
            d = p.read(512)
            if d:
                buf += d
                if b"DOWNLOAD" in buf:
                    return p
        print("ROM banner:\n  " + buf.decode("utf-8", "replace").strip().replace("\r\n", "\n  "))
        raise SystemExit("failed to enter download mode")
    except Exception:
        p.close()
        raise


def boot_flashed_image(port):
    """Release reset with the strap high so the new image runs."""
    port.dtr, port.rts = RESET_ASSERTED
    time.sleep(0.3)
    port.dtr, port.rts = RELEASED_BOOT_HIGH


def flash(port, files):
    cmd = [os.environ.get("ESP32S31_ESPTOOL", "esptool"), "--chip", "esp32s31", "-p", port, "--before", "no-reset",
           "--no-stub", "write-flash", "--flash-size", "16MB"]
    for offset, path in files:
        cmd += [offset, str(path)]
    print("$ " + " ".join(cmd))
    return subprocess.call(cmd)


def monitor(seconds=None):
    p = serial_for_url(cp210x_tty(), CONSOLE_BAUD, timeout=0.2)
    try:
        deadline = None if seconds is None else time.time() + seconds
        while deadline is None or time.time() < deadline:
            d = p.read(512)
            if d:
                sys.stdout.write(d.decode("utf-8", "replace"))
                sys.stdout.flush()
    finally:
        p.close()


def preflight():
    ok = True
    print("images:")
    for offset, path in artifacts():
        print(f"  {offset:>8}  {path.name:<20} ok ({path.stat().st_size} bytes)")
    print("console (cp210x):", end=" ")
    try:
        p = serial_for_url(cp210x_tty(), CONSOLE_BAUD, timeout=0.1)
        p.close()
        print("ok")
    except Exception as e:
        ok = False
        print(f"FAILED: {e}")
    print("espressif tty:", end=" ")
    entry, real = espressif_tty(timeout=1.0)
    if entry is None:
        print("not present (chip not in download mode)")
    else:
        print(f"{entry} -> {real}")
    return 0 if ok else 1



def cp210x_tty(timeout=1.0):
    """A kernel-driver tty for the CP2102 (esptool's classic reset works
    over it; the pyusb cp210x:// handler detaches that driver, so prefer
    this node and never mix the two transports in one run)."""
    for pat in ("/dev/serial/ttyUSB*", "/dev/serial/by-id/*[Cc][Pp]210*"):
        for d in sorted(Path("/dev").glob(pat.lstrip("/dev/"))):
            if d.is_char_device() or d.is_file():
                return str(d)
    return None


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--monitor", action="store_true", help="dump console after flashing")
    ap.add_argument("--monitor-only", action="store_true", help="read console continuously without resetting or flashing")
    ap.add_argument("--enter-only", action="store_true", help="enter download mode and stop")
    ap.add_argument("--check", action="store_true", help="report readiness and exit")
    ap.add_argument("--uart", action="store_true",
                    help="flash over the CP2102 UART (ROM UART loader) instead of the USB port")
    args = ap.parse_args()

    if args.monitor_only:
        return monitor(None)
    if args.check:
        return preflight()

    files = artifacts()
    if args.uart:
        # esptool's own classic reset enters download mode reliably over
        # the kernel cp210x tty; no strap dance needed (and the pyusb
        # cp210x:// transport must stay out of the way or it detaches
        # the kernel driver this path depends on).
        tty = cp210x_tty()
        if tty is None:
            raise SystemExit("CP2102 tty not found under /dev/serial")
        print(f"flashing over UART {tty}")
        cmd = [os.environ.get("ESP32S31_ESPTOOL", "esptool"), "--chip", "esp32s31", "-p", tty,
               "--baud", "921600", "--after", "hard-reset", "--no-stub",
               "write-flash", "--flash-size", "16MB"]
        for offset, path in files:
            cmd += [offset, str(path)]
        print("$ " + " ".join(cmd))
        rc = subprocess.call(cmd)
        if rc != 0:
            raise SystemExit(f"esptool exited with {rc}")
        return 0

    print("entering download mode (EN pulse, BOOT strap low)...")
    strap = hold_download_state()
    print("  ROM is in download mode")

    if args.enter_only:
        strap.close()
        return 0

    tty = expose_tty()
    if tty is None:
        strap.close()
        raise SystemExit("USB debug port did not enumerate after entering download mode")
    print(f"flashing over {tty}")

    rc = flash(tty, files)
    if rc != 0:
        strap.close()
        raise SystemExit(f"esptool exited with {rc}")

    print("resetting into the new image...")
    boot_flashed_image(strap)
    strap.close()

    if args.monitor:
        monitor(20)
    return 0


if __name__ == "__main__":
    sys.exit(main())
