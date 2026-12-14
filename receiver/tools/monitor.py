#!/usr/bin/env python3
"""Read receiver logs without bootloader commands or asserted reset lines."""

import argparse
from datetime import datetime, timezone
from pathlib import Path
import sys

import serial


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("port")
    parser.add_argument("--log", type=Path, required=True)
    args = parser.parse_args()
    args.log.parent.mkdir(parents=True, exist_ok=True)
    with args.log.open("a", encoding="utf-8") as log:
        def record(text: str) -> None:
            line = f"{datetime.now(timezone.utc).isoformat()} {text}"
            print(line, flush=True)
            log.write(line + "\n")
            log.flush()

        # Configure before opening: Serial(port) otherwise asserts DTR/RTS.
        # Some OS drivers still change lines during open. Attach before the
        # experiment and never automatically reopen during recovery.
        port = serial.Serial(port=None, baudrate=115200, timeout=1)
        port.dtr = False
        port.rts = False
        port.port = args.port
        try:
            port.open()
            record("MONITOR: attached; DTR/RTS deasserted; no serial writes")
            while True:
                data = port.readline()
                if data:
                    record(data.decode("utf-8", errors="replace").rstrip("\r\n"))
        except (serial.SerialException, OSError) as error:
            record(f"MONITOR: disconnected ({error}); not reopening")
            raise SystemExit(1) from error
        finally:
            port.close()


if __name__ == "__main__":
    try:
        main()
    except KeyboardInterrupt:
        sys.exit(0)
