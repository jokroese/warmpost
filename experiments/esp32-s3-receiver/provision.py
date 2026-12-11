#!/usr/bin/env python3
"""Use the receiver's USB setup mode without echoing Wi-Fi or relay credentials."""

import argparse
import json
import os
import select
import termios
import time
import tty
from pathlib import Path


def write_all(port: int, data: bytes) -> None:
    while data:
        data = data[os.write(port, data):]


def setup(port: int, config: bytes | None) -> None:
    print("Press RESET now if the board has already booted.", flush=True)
    command = b"scan\n" if config is None else b"provision\n"
    deadline = time.monotonic() + 70
    pending = bytearray()
    while time.monotonic() < deadline:
        ready, _, _ = select.select([port], [], [], max(0, deadline - time.monotonic()))
        if not ready:
            break
        data = os.read(port, 4096)
        if not data:
            raise SystemExit("USB serial port closed")
        pending.extend(data)
        while b"\n" in pending:
            line, _, trailing = pending.partition(b"\n")
            pending[:] = trailing
            message = line.rstrip(b"\r")
            print(message.decode(errors="replace"), flush=True)
            if message.startswith((b"BOOT:", b"SETUP:")):
                write_all(port, command)
            elif message.startswith(b"PROVISION: send ") and config is not None:
                write_all(port, config + b"\n")
            elif message == b"PROVISION: saved" or message.startswith(b"SCAN: complete"):
                return
            elif message.startswith(b"PROVISION: invalid"):
                raise SystemExit("Check the provisioning values and the device flash")
    raise SystemExit("No setup completion. Check the USB port and reset the board.")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("port", type=Path, help="ESP32-S3 USB serial device")
    action = parser.add_mutually_exclusive_group(required=True)
    action.add_argument("--scan", action="store_true", help="inspect printer advertisements for 12 s")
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
    port = os.open(args.port, os.O_RDWR | os.O_NOCTTY)
    original = termios.tcgetattr(port)
    try:
        tty.setraw(port)
        setup(port, config)
    finally:
        termios.tcsetattr(port, termios.TCSANOW, original)
        os.close(port)


if __name__ == "__main__":
    main()
