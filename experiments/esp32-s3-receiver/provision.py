#!/usr/bin/env python3
"""Use the receiver's USB setup mode without echoing Wi-Fi or relay credentials."""

import argparse
import errno
import json
import os
import select
import termios
import time
import tty
from pathlib import Path


def write_all(port: int, data: bytes) -> None:
    while data:
        data = data[os.write(port, data) :]


def write_config(port: int, data: bytes) -> None:
    # Native USB Serial/JTAG has a small receive buffer; pace the JSON line.
    for offset in range(0, len(data), 16):
        write_all(port, data[offset : offset + 16])
        time.sleep(0.02)


def open_port(path: Path) -> tuple[int, list]:
    port = os.open(path, os.O_RDWR | os.O_NOCTTY | os.O_NONBLOCK)
    try:
        original = termios.tcgetattr(port)
        tty.setraw(port)
    except OSError:
        os.close(port)
        raise
    return port, original


def close_port(port: int, original: list) -> None:
    try:
        termios.tcsetattr(port, termios.TCSANOW, original)
    except (OSError, termios.error):
        pass  # A hardware reset disconnects native USB before we can restore it.
    os.close(port)


def setup(path: Path, config: bytes | None) -> None:
    print("Listening for the receiver. Tap RST if it has already booted.", flush=True)
    command = b"scan\n" if config is None else b"provision\n"
    deadline = time.monotonic() + 90
    pending = bytearray()
    port: int | None = None
    original: list = []
    opened_at = 0.0
    command_sent = False
    try:
        while time.monotonic() < deadline:
            if port is None:
                try:
                    port, original = open_port(path)
                except OSError as error:
                    if error.errno not in (errno.ENOENT, errno.ENXIO, errno.EBUSY):
                        raise
                    time.sleep(0.2)
                    continue
                print("USB serial connected", flush=True)
                pending.clear()
                opened_at = time.monotonic()
                command_sent = False
            try:
                ready, _, _ = select.select([port], [], [], 0.3)
                if not ready:
                    if not command_sent and time.monotonic() - opened_at > 1:
                        write_all(port, command)
                        command_sent = True
                    continue
                data = os.read(port, 4096)
                if not data:
                    raise OSError(errno.ENXIO, "USB serial port closed")
                pending.extend(data)
                while b"\n" in pending:
                    line, _, trailing = pending.partition(b"\n")
                    pending[:] = trailing
                    message = line.rstrip(b"\r")
                    print(message.decode(errors="replace"), flush=True)
                    if message.startswith((b"BOOT:", b"SETUP:")) and not command_sent:
                        write_all(port, command)
                        command_sent = True
                    elif message.startswith(b"PROVISION: send ") and config is not None:
                        write_config(port, config + b"\n")
                    elif message == b"PROVISION: saved" or message.startswith(b"SCAN: complete"):
                        return
                    elif message.startswith(b"PROVISION: invalid"):
                        raise SystemExit("Check the provisioning values and the device flash")
            except OSError as error:
                if error.errno not in (errno.ENXIO, errno.EIO, errno.ENODEV):
                    raise
                close_port(port, original)
                port = None
                print("USB reset; waiting for serial to return", flush=True)
        raise SystemExit("No setup completion. Check the USB port and tap RST.")
    finally:
        if port is not None:
            close_port(port, original)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("port", type=Path, help="ESP32-S3 USB serial device")
    action = parser.add_mutually_exclusive_group(required=True)
    action.add_argument(
        "--scan", action="store_true", help="inspect printer advertisements for 12 s"
    )
    action.add_argument("--config", type=Path, help="private provisioning JSON file")
    args = parser.parse_args()
    config = None
    if args.config is not None:
        with args.config.open(encoding="utf-8") as file:
            values = json.load(file)
        values.setdefault("earliest_unix_time", int(time.time()) - 60)
        config = json.dumps(values, separators=(",", ":"), ensure_ascii=False).encode()
        if len(config) > 2048:
            raise SystemExit("Provisioning data exceeds the device's setup limit")
    setup(args.port, config)


if __name__ == "__main__":
    main()
