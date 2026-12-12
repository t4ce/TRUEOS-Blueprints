#!/usr/bin/env python3
"""Flash MicroPython main.py to ESP32 over USB serial using pyserial Raw REPL."""

import argparse
import base64
import os
import re
import sys
import time
import serial

DEFAULT_PORT = "/dev/ttyACM0"
DEFAULT_BAUD = 115200
DEFAULT_SRC = os.path.normpath(
    os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "firmware", "micropython", "main.py")
)


def read_until(ser, marker, timeout=5.0):
    deadline = time.monotonic() + timeout
    buf = bytearray()
    while time.monotonic() < deadline:
        waiting = ser.in_waiting
        chunk = ser.read(waiting or 1)
        if chunk:
            buf.extend(chunk)
            if marker in buf:
                return bytes(buf), True
    return bytes(buf), False


def enter_raw_repl(ser):
    ser.reset_input_buffer()
    for _ in range(2):
        ser.write(b"\r\x03\x03")
        time.sleep(0.25)
        ser.read(ser.in_waiting or 0)
        ser.write(b"\x01")
        out, ok = read_until(ser, b"raw REPL; CTRL-B to exit", timeout=2.5)
        if ok:
            read_until(ser, b">", timeout=1.0)
            return
    raise RuntimeError(f"Failed to enter MicroPython Raw REPL. Last bytes: {out!r}")


def raw_exec(ser, code, timeout=5.0):
    ser.reset_input_buffer()
    ser.write(code.encode("utf-8") + b"\x04")
    prefix, ok = read_until(ser, b"OK", timeout=timeout)
    if not ok:
        raise RuntimeError(f"Raw REPL missing OK header: {prefix!r}")

    out_buf, ok1 = read_until(ser, b"\x04", timeout=timeout)
    if not ok1:
        raise RuntimeError(f"Raw REPL stdout timeout: {out_buf!r}")
    err_buf, ok2 = read_until(ser, b"\x04>", timeout=timeout)
    if not ok2:
        raise RuntimeError(f"Raw REPL stderr timeout: {err_buf!r}")

    stdout = out_buf[:-1].decode("utf-8", errors="replace")
    stderr = err_buf[:-2].decode("utf-8", errors="replace")
    if stderr.strip():
        raise RuntimeError(f"Remote MicroPython error:\n{stderr}")
    return stdout


def flash_file(port, baud, src_path, chunk_size=512):
    with open(src_path, "rb") as f:
        payload = f.read()

    ser = serial.Serial(port, baud, timeout=0.2)
    try:
        enter_raw_repl(ser)

        # Backup previous main.py once if present and main.py.orig doesn't exist
        backup_code = (
            "import os\n"
            "files = os.listdir()\n"
            "if 'main.py' in files and 'main.py.orig' not in files:\n"
            "    with open('main.py', 'rb') as src, open('main.py.orig', 'wb') as dst:\n"
            "        while True:\n"
            "            d = src.read(512)\n"
            "            if not d: break\n"
            "            dst.write(d)\n"
            "    print('BACKUP:created')\n"
            "elif 'main.py.orig' in files:\n"
            "    print('BACKUP:exists')\n"
            "else:\n"
            "    print('BACKUP:none')\n"
        )
        b_out = raw_exec(ser, backup_code).strip()
        print(f"[FLASH] {b_out}")

        raw_exec(ser, "_f = open('main.py', 'wb')")
        total = len(payload)
        for off in range(0, total, chunk_size):
            b64 = base64.b64encode(payload[off:off + chunk_size]).decode("ascii")
            raw_exec(ser, f"import binascii\n_f.write(binascii.a2b_base64('{b64}'))")
        raw_exec(ser, "_f.close()\ndel _f")

        remote_size = int(raw_exec(ser, "import os\nprint(os.stat('main.py')[6])").strip())
        if remote_size != total:
            raise RuntimeError(f"Size mismatch: local={total}, remote={remote_size}")
        print(f"[FLASH] Wrote main.py ({remote_size} bytes verified)")

        # Exit raw REPL and soft-reboot so main.py starts immediately
        ser.write(b"\x02")
        time.sleep(0.15)
        ser.read(ser.in_waiting or 0)
        ser.write(b"\x04")

        deadline = time.monotonic() + 15.0
        boot_log = []
        ip_found = None
        buf = ""
        while time.monotonic() < deadline:
            waiting = ser.in_waiting
            data = ser.read(waiting or 1)
            if not data:
                continue
            buf += data.decode("utf-8", errors="replace")
            while "\n" in buf:
                line, buf = buf.split("\n", 1)
                line = line.rstrip("\r")
                boot_log.append(line)
                if "Wi-Fi ready! IP:" in line or "[GIGE] IP=" in line or "listening on" in line:
                    print(f"[BOOT] {line}")
                    m = re.search(r"(\d+\.\d+\.\d+\.\d+)", line)
                    if m:
                        ip_found = m.group(1)
                elif "Traceback" in line or "Error" in line:
                    print(f"[BOOT-ERR] {line}")
            if ip_found and "listening on" in "\n".join(boot_log):
                break

        if not ip_found:
            raise RuntimeError("Timed out waiting for Wi-Fi IP. Boot log:\n" + "\n".join(boot_log))
        return ip_found
    finally:
        ser.close()


def main():
    parser = argparse.ArgumentParser(description="Flash main.py to MicroPython ESP32 via Raw REPL")
    parser.add_argument("--port", default=DEFAULT_PORT)
    parser.add_argument("--baud", type=int, default=DEFAULT_BAUD)
    parser.add_argument("--src", default=DEFAULT_SRC)
    args = parser.parse_args()

    ip = flash_file(args.port, args.baud, args.src)
    print(f"[READY] ESP32 IP={ip}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
