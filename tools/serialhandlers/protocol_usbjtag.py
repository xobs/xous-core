#! /usr/bin/env python3
# ESP32-S31 USB-Serial-JTAG transport on top of pyusb, exposed as a pyserial
# URL handler:
#
#     usbjtag://<vid>:<pid>          e.g. usbjtag://303a:0020
#     usbjtag://<vid>:<pid>/<index>  disambiguate multiple devices
#
# The ESP32-S31 (and S3/C3-class parts) expose a USB device with three
# interfaces while the ROM sits in Joint Download Boot mode:
#
#     intf 0  CDC control  (class 0x02)  EP 0x8N interrupt IN
#     intf 1  CDC data     (class 0x0a)  bulk OUT + bulk IN   <- download data
#     intf 2  vendor       (class 0xfe)  JTAG interface (OpenOCD)
#
# This exists because the build host has no /dev/ttyACM* node for the
# USB-Serial-JTAG (no udev ACL), and the CP2102N console UART is not wired to
# the module's RX, so esptool cannot reach the ROM over it.

import time
import usb.core
import usb.util

from serial.serialutil import SerialBase, SerialException, PortNotOpenError as portNotOpenError
from serial import (FIVEBITS, SIXBITS, SEVENBITS, EIGHTBITS, PARITY_NONE,
                    PARITY_EVEN, PARITY_ODD, PARITY_MARK, PARITY_SPACE,
                    STOPBITS_ONE, STOPBITS_ONE_POINT_FIVE, STOPBITS_TWO)

_CDC_SET_LINE_CODING = 0x20
_CDC_SET_CONTROL_LINE_STATE = 0x22
_CDC_CLASS_COMM = 0x02
_CDC_CLASS_DATA = 0x0A


def _sysfs_address(vid, pid):
    """(bus, devnum) for the given USB ids, straight from sysfs.

    libusb's device list lags devfs inside some sandboxes; sysfs is current.
    """
    import glob
    for d in glob.glob("/sys/bus/usb/devices/[0-9]*"):
        try:
            if int(open(d + "/idVendor").read(), 16) != vid:
                continue
            if int(open(d + "/idProduct").read(), 16) != pid:
                continue
            return (int(open(d + "/busnum").read()), int(open(d + "/devnum").read()))
        except (OSError, ValueError):
            continue
    return None


class Serial(SerialBase):
    """ESP USB-Serial-JTAG CDC data port backed by pyusb."""

    _dev = None
    _ep_out = None
    _ep_in = None
    _read_buffer = b""
    # esptool checks this to pick its USB-JTAG-specific reset strategy
    is_usb_jtag = True

    def open(self):
        if self.is_open:
            raise SerialException("port is already open")
        vid, pid, index = self._parse_url(self.portstr)

        # The ROM re-enumerates the USB-Serial-JTAG on every reset, and libusb's
        # device list can lag devfs inside this sandbox.  Prefer the device that
        # matches sysfs, but try every candidate: a stale entry simply fails to
        # open, and the next attempt sees the refreshed list.
        last_err = None
        for attempt in range(40):
            want = _sysfs_address(vid, pid)
            candidates = list(usb.core.find(idVendor=vid, idProduct=pid, find_all=True))
            ordered = [c for c in candidates if (c.bus, c.address) == want]
            ordered += [c for c in candidates if (c.bus, c.address) != want]
            for c in ordered:
                try:
                    self._configure(c, vid, pid)
                    self._reconfigure_port()
                    self.is_open = True
                    return
                except Exception as e:  # USBError, or a transient config failure
                    last_err = e
            time.sleep(0.3)
        raise SerialException(
            "usbjtag: cannot open {:04x}:{:04x} (last error: {})".format(vid, pid, last_err))

    def _configure(self, dev, vid, pid):
        try:
            dev.set_configuration()
        except usb.core.USBError:
            pass  # already configured

        cfg = dev.get_active_configuration()
        data_intf = None
        ctrl_if_no = 0
        for intf in cfg:
            if intf.bInterfaceClass == _CDC_CLASS_COMM:
                ctrl_if_no = intf.bInterfaceNumber
            if intf.bInterfaceClass == _CDC_CLASS_DATA:
                data_intf = intf
        if data_intf is None:
            for intf in cfg:
                if intf.bInterfaceClass == _CDC_CLASS_DATA:
                    data_intf = intf
                    break
        if data_intf is None:
            raise SerialException("usbjtag: no CDC data interface on {:04x}:{:04x}".format(vid, pid))

        if_no = data_intf.bInterfaceNumber
        try:
            if dev.is_kernel_driver_active(if_no):
                dev.detach_kernel_driver(if_no)
        except (usb.core.USBError, NotImplementedError):
            pass
        usb.util.claim_interface(dev, if_no)

        ep_out = ep_in = None
        for ep in data_intf:
            if ep.bmAttributes & 0x3 == 2:  # bulk
                if ep.bEndpointAddress & 0x80:
                    ep_in = ep
                else:
                    ep_out = ep
        if ep_out is None or ep_in is None:
            usb.util.release_interface(dev, if_no)
            raise SerialException("usbjtag: bulk endpoints not found")

        self._dev = dev
        self._ep_out = ep_out
        self._ep_in = ep_in
        self._if_no = if_no
        self._ctrl_if_no = ctrl_if_no
        self._read_buffer = b""
        self._dtr_state = False
        self._rts_state = False

    @staticmethod
    def _parse_url(portstr):
        """portstr is 'usbjtag://<vid>:<pid>[/<index>]'."""
        rest = portstr.split("://", 1)[1]
        parts = rest.split("/")
        ids = parts[0].split(":")
        vid = int(ids[0], 16)
        pid = int(ids[1], 16)
        index = int(parts[1]) if len(parts) > 1 and parts[1] else 0
        return vid, pid, index

    def _reconfigure_port(self):
        # CDC SET_LINE_CODING: dwDTERate, bCharFormat, bParityType, bDataBits.
        # The USB-JTAG ignores the encoding (its wire format is fixed), but the
        # ROM expects the host to have configured the CDC interface.
        baud = self._baudrate or 115200
        payload = bytes([
            baud & 0xFF, (baud >> 8) & 0xFF, (baud >> 16) & 0xFF, (baud >> 24) & 0xFF,
            0,   # 1 stop bit
            0,   # no parity
            8,   # 8 data bits
        ])
        try:
            self._dev.ctrl_transfer(0x21, _CDC_SET_LINE_CODING, 0,
                                    getattr(self, "_ctrl_if_no", 0), payload)
        except usb.core.USBError:
            pass

    def close(self):
        if self.is_open:
            try:
                usb.util.release_interface(self._dev, self._if_no)
                usb.util.dispose_resources(self._dev)
            except usb.core.USBError:
                pass
            self._dev = None
            self.is_open = False

    def _set_control_line_state(self, dtr, rts):
        if self._dev is None:
            return
        value = (0x01 if dtr else 0) | (0x02 if rts else 0)
        try:
            self._dev.ctrl_transfer(0x21, _CDC_SET_CONTROL_LINE_STATE, value,
                                    getattr(self, "_ctrl_if_no", 0), None)
        except usb.core.USBError:
            pass

    def _update_dtr_state(self):
        self._set_control_line_state(bool(getattr(self, "_dtr_state", False)),
                                     bool(getattr(self, "_rts_state", False)))

    def _update_rts_state(self):
        self._update_dtr_state()

    def _update_dtr_rts(self, dtr, rts):
        self._dtr_state = bool(dtr)
        self._rts_state = bool(rts)
        self._set_control_line_state(dtr, rts)

    def setDTR(self, value):
        self._dtr_state = bool(value)
        self._update_dtr_rts(self._dtr_state, getattr(self, "_rts_state", False))

    def setRTS(self, value):
        self._rts_state = bool(value)
        self._update_dtr_rts(getattr(self, "_dtr_state", False), self._rts_state)

    # -- pyserial data path -------------------------------------------------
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
            wait = 1000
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
                n = self._ep_out.write(view[written:written + 64], timeout=2000)
            except usb.core.USBError as e:
                raise SerialException("usbjtag: write failed: {}".format(e))
            if n is None or n == 0:
                break
            written += n
        return written


# protocol handler protocol bits pyserial expects
Serial.BASE = 0
Serial.USB = 1


# esptool's reset helper drives DTR/RTS through ioctl(TIOCMSET) on a real fd;
# there is none behind a USB transport, so route it to our implementation.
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
