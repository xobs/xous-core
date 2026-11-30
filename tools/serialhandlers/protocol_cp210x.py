#! /usr/bin/env python3
# Minimal CP210x (Silicon Labs CP2102/CP2104/CP2105/CP2108/CP2102N) serial
# transport on top of pyusb, exposed as a pyserial URL handler:
#
#     cp210x://<vid>:<pid>          e.g. cp210x://10c4:ea60
#     cp210x://<vid>:<pid>/<index>  disambiguate multiple devices
#
# Vendor requests (per Silicon Labs AN571 and the Linux cp210x driver):
#   0x00 SET_BAUDRATE   data = u32 LE baud
#   0x03 SET_LINE_CTL   data = u16 LE: [3:0] data bits - 5, [7:5] stop bits
#                       (0=1, 1=1.5, 2=2), [11:8] parity (0=N,1=O,2=E,...)
#   0x07 SET_MHS        wValue = ((dtr | rts<<1) & 0xFF) << 8 | 0x03
#   0x08 GET_MDMSTS     data = u8: CTS 0x10, DSR 0x20, RI 0x40, CD 0x80
#   0x13 SET_FLOW       data = u16 LE (0 = none)
#
# This exists because the build host exposes the raw USB device but no
# /dev/serial/ttyUSB* node, so the kernel cp210x driver cannot be used.

import struct
import time
import urllib.parse

import usb.core
import usb.util

from serial.serialutil import SerialBase, SerialException, PortNotOpenError as portNotOpenError
from serial import (FIVEBITS, SIXBITS, SEVENBITS, EIGHTBITS, PARITY_NONE,
                    PARITY_EVEN, PARITY_ODD, PARITY_MARK, PARITY_SPACE,
                    STOPBITS_ONE, STOPBITS_ONE_POINT_FIVE, STOPBITS_TWO)

# vendor-specific requests
_CP210X_SET_BAUDRATE = 0x00
_CP210X_SET_LINE_CTL = 0x03
_CP210X_SET_MHS = 0x07
_CP210X_GET_MDMSTS = 0x08
_CP210X_SET_FLOW = 0x13

# SET_MHS bits (wValue: state byte in the high byte, mask 0x03 = DTR|RTS)
_MHS_DTR = 0x01
_MHS_RTS = 0x02

# GET_MDMSTS bits
_MDMSTS_CTS = 0x10
_MDMSTS_DSR = 0x20
_MDMSTS_RI = 0x40
_MDMSTS_CD = 0x80

_PARITY_MAP = {
    PARITY_NONE: 0,
    PARITY_ODD: 1,
    PARITY_EVEN: 2,
    PARITY_MARK: 3,
    PARITY_SPACE: 4,
}


class Serial(SerialBase):
    """CP210x serial port backed by pyusb."""

    # pyusb device + endpoints, filled in by open()
    _dev = None
    _ep_out = None
    _ep_in = None
    _read_buffer = b""

    def open(self):
        raise SerialException("cp210x:// raw USB access is disabled; use /dev/serial/ttyUSB*")
        if self.is_open:
            raise SerialException("port is already open")
        vid, pid, index = self._parse_url(self.portstr)

        dev = None
        candidates = list(usb.core.find(idVendor=vid, idProduct=pid, find_all=True))
        if not candidates:
            raise SerialException(
                "cp210x: no USB device {:04x}:{:04x}".format(vid, pid))
        if index >= len(candidates):
            raise SerialException(
                "cp210x: index {} out of range ({} device(s))".format(
                    index, len(candidates)))
        dev = candidates[index]

        # detach kernel driver if one grabbed the interface
        try:
            if dev.is_kernel_driver_active(0):
                dev.detach_kernel_driver(0)
        except (usb.core.USBError, NotImplementedError):
            pass
        try:
            dev.set_configuration()
        except usb.core.USBError:
            pass  # already configured
        usb.util.claim_interface(dev, 0)

        cfg = dev.get_active_configuration()
        intf = cfg[(0, 0)]
        ep_out = ep_in = None
        for ep in intf:
            if ep.bmAttributes & 0x3 == 2:  # bulk
                if ep.bEndpointAddress & 0x80:
                    ep_in = ep
                else:
                    ep_out = ep
        if ep_out is None or ep_in is None:
            usb.util.release_interface(dev, 0)
            raise SerialException("cp210x: bulk endpoints not found")

        self._dev = dev
        self._ep_out = ep_out
        self._ep_in = ep_in
        self._read_buffer = b""

        # defaults matching SerialBase expectations
        self._reconfigure_port()
        # start with DTR/RTS de-asserted; esptool drives the reset dance.
        # CP210X_KEEP_STATE=1 leaves the pins untouched instead, which is
        # needed when the chip is already parked in download mode (otherwise
        # opening the port re-asserts the strap and resets it out of it).
        import os as _os
        if _os.environ.get("CP210X_KEEP_STATE") != "1":
            self._update_dtr_rts(False, False)
        self.is_open = True

    @staticmethod
    def _parse_url(portstr):
        # portstr looks like "cp210x://10c4:ea60" or "cp210x://10c4:ea60/1"
        rest = portstr.split("://", 1)[1]
        parts = rest.split("/")
        ids = parts[0].split(":")
        vid = int(ids[0], 16)
        pid = int(ids[1], 16) if len(ids) > 1 else 0xEA60
        index = int(parts[1]) if len(parts) > 1 and parts[1] else 0
        return vid, pid, index

    def _reconfigure_port(self):
        # AN571: SET_BAUDRATE carries the 32-bit rate in wValue/wIndex -
        # a data-less control transfer. The line format needs no setup:
        # the part powers up 8N1 (GET_LINE_CTL reads back 0x0008) and
        # SET_LINE_CTL is not implemented on this firmware (it STALLs).
        try:
            self._dev.ctrl_transfer(0x41, _CP210X_SET_BAUDRATE,
                                    self._baudrate & 0xFFFF,
                                    (self._baudrate >> 16) & 0xFFFF, None)
        except usb.core.USBError as e:
            raise SerialException("cp210x: set baud failed: {}".format(e))
        # Disable hardware/auto flow control. The Korvo-1 leaves the CP2102N's
        # CTS unconnected; if the part powers up with auto-flow enabled, its
        # transmitter is gated forever and nothing we send reaches the module.
        try:
            self._dev.ctrl_transfer(0x41, _CP210X_SET_FLOW, 0, 0, struct.pack("<H", 0))
        except usb.core.USBError:
            pass

    def close(self):
        if self.is_open:
            try:
                import os as _os
                if _os.environ.get("CP210X_KEEP_STATE") != "1":
                    self._update_dtr_rts(False, False)
                usb.util.release_interface(self._dev, 0)
                usb.util.dispose_resources(self._dev)
            except usb.core.USBError:
                pass
            self._dev = None
            self.is_open = False

    # -- unused SerialBase hooks ------------------------------------------
    @property
    def in_waiting(self):
        self._poll_read(0)
        return len(self._read_buffer)

    def reset_input_buffer(self):
        self._read_buffer = b""
        try:
            while True:
                self._ep_in.read(64, timeout=10)
        except usb.core.USBError:
            pass

    def reset_output_buffer(self):
        pass

    def flush(self):
        pass

    def _poll_read(self, timeout_ms):
        if not self.is_open:
            raise portNotOpenError()
        try:
            data = self._ep_in.read(64, timeout=timeout_ms)
            if data:
                self._read_buffer += bytes(data)
        except usb.core.USBError:
            pass  # timeout / stall: nothing (more) to read

    def read(self, size=1):
        if not self.is_open:
            raise portNotOpenError()
        if size == 0:
            return b""
        deadline = None
        if self._timeout is None:
            wait = 1000  # 1s slices, loop forever
        elif self._timeout == 0:
            wait = 0
        else:
            wait = max(1, int(self._timeout * 1000))
            deadline = time.monotonic() + self._timeout

        out = bytearray()
        while len(out) < size:
            if self._read_buffer:
                take = min(size - len(out), len(self._read_buffer))
                out += self._read_buffer[:take]
                self._read_buffer = self._read_buffer[take:]
                continue
            self._poll_read(wait)
            if not self._read_buffer:
                if deadline is not None and time.monotonic() >= deadline:
                    break
                if self._timeout == 0:
                    break
        return bytes(out)

    def write(self, data):
        if not self.is_open:
            raise portNotOpenError()
        view = memoryview(bytes(data))
        written = 0
        while written < len(view):
            try:
                n = self._ep_out.write(view[written:written + 64])
            except usb.core.USBError as e:
                raise SerialException("cp210x: write failed: {}".format(e))
            if n is None or n == 0:
                break
            written += n
        return written

    def setDTR(self, value):
        self._dtr_state = bool(value)
        self._update_dtr_rts(self._dtr_state, getattr(self, "_rts_state", False))

    def setRTS(self, value):
        self._rts_state = bool(value)
        self._update_dtr_rts(getattr(self, "_dtr_state", False), self._rts_state)

    def _update_dtr_state(self):
        # pyserial >= 3.5 routes the `dtr` property here (the older API used
        # setDTR/setRTS). Without this, esptool's reset sequence raises
        # AttributeError and the EN pulse never reaches the chip.
        self._update_dtr_rts(
            bool(getattr(self, "_dtr_state", False)), bool(getattr(self, "_rts_state", False))
        )

    def _update_rts_state(self):
        self._update_dtr_rts(
            bool(getattr(self, "_dtr_state", False)), bool(getattr(self, "_rts_state", False))
        )

    def _update_dtr_rts(self, dtr, rts):
        if self._dev is None:
            return
        state = 0
        if dtr:
            state |= _MHS_DTR
        if rts:
            state |= _MHS_RTS
        # pin state in bits [1:0], change-enable mask in bits [9:8]
        # (observed on the Korvo-1 CP2102N: enable mask belongs in the high
        # byte, not the low byte as older documentation suggests)
        self._dev.ctrl_transfer(0x41, _CP210X_SET_MHS, state | 0x0300, 0, None)

    def getCTS(self):
        return bool(self._get_mdmsts() & _MDMSTS_CTS)

    def getDSR(self):
        return bool(self._get_mdmsts() & _MDMSTS_DSR)

    def getRI(self):
        return bool(self._get_mdmsts() & _MDMSTS_RI)

    def getCD(self):
        return bool(self._get_mdmsts() & _MDMSTS_CD)

    def _get_mdmsts(self):
        if self._dev is None:
            return 0
        try:
            data = self._dev.ctrl_transfer(0xC1, _CP210X_GET_MDMSTS, 0, 0, 1)
            return data[0] if data else 0
        except usb.core.USBError:
            return 0


# protocol handler protocol bits pyserial expects
Serial.BASE = 0
Serial.USB = 1


# esp_pylib (esptool's reset helper) drives DTR/RTS atomically through
# ioctl(TIOCMSET) on a real fd. There is no fd behind a USB transport, so
# route the atomic set_dtr_rts through our control-transaction implementation
# when the port is one of ours. Other port types keep the ioctl fast path.
try:
    import esp_pylib.serial_reset as _esp_serial_reset

    _ioctl_set_dtr_rts = _esp_serial_reset.set_dtr_rts

    def _set_dtr_rts_no_ioctl(port, dtr=False, rts=False):
        if isinstance(port, Serial):
            port._update_dtr_rts(dtr, rts)
        else:
            _ioctl_set_dtr_rts(port, dtr, rts)

    _esp_serial_reset.set_dtr_rts = _set_dtr_rts_no_ioctl
except ImportError:
    pass


class SerialException(SerialException):
    pass
