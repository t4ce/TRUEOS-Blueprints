#!/usr/bin/env python3
"""Python 3 UDP client (+ offline simulator) for the ESP32 guitar servo sink.

Usage:
    # One-shot command (quote semicolons in bash):
    python3 gige_client.py 192.168.1.42 "0;1"

    # Interactive REPL:
    python3 gige_client.py 192.168.1.42

    # Offline local simulator (no ESP32 needed):
    python3 gige_client.py --sim
    python3 gige_client.py --sim --selftest
"""

import argparse
import socket
import sys
import threading
import time

DEFAULT_PORT = 4242
DEFAULT_TIMEOUT = 1.5


def clamp(val, lo, hi):
    return lo if val < lo else (hi if val > hi else val)


class SimServoServer:
    """In-process UDP mock matching the ESP32 firmware state machine."""

    def __init__(self, host="127.0.0.1", port=0):
        self.center_deg = 135.0
        self.damp_off = 11.0
        self.strike_off = 16.0
        self.pluck_off = 25.0
        self.cur_deg = self.center_deg
        self.pos_state = "C"

        self.sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        self.sock.bind((host, port))
        self.sock.settimeout(0.2)
        self.addr = self.sock.getsockname()
        self._stop = threading.Event()
        self._thread = threading.Thread(target=self._serve, daemon=True)

    def start(self):
        self._thread.start()
        return self.addr

    def stop(self):
        self._stop.set()
        self._thread.join(timeout=1.0)
        self.sock.close()

    def _safe_clamp(self, deg, raw=False):
        if raw:
            return clamp(deg, 45.0, 225.0)
        return clamp(deg, max(45.0, self.center_deg - 45.0), min(225.0, self.center_deg + 45.0))

    def _handle(self, raw_msg):
        msg = raw_msg.strip()
        if not msg:
            return "ERR;empty"

        parts = [p.strip() for p in msg.split(";")]
        head = parts[0].upper()

        if head == "PING":
            return f"ACK;PONG;pos={self.pos_state};deg={self.cur_deg:.1f}"

        if head == "A":
            if len(parts) < 2 or not parts[1]:
                return "ERR;usage:A;<deg>"
            try:
                deg = float(parts[1])
            except ValueError:
                return "ERR;bad_angle"
            self.cur_deg = self._safe_clamp(deg, raw=True)
            if self.cur_deg < self.center_deg - 0.5 * self.pluck_off:
                self.pos_state = "L"
            elif self.cur_deg > self.center_deg + 0.5 * self.pluck_off:
                self.pos_state = "R"
            else:
                self.pos_state = "C"
            return f"ACK;A;{self.cur_deg:.1f};pos={self.pos_state};deg={self.cur_deg:.1f}"

        if head == "CFG":
            if len(parts) != 5:
                return "ERR;usage:CFG;<ctr>;<damp>;<stk>;<plk>"
            try:
                c, d, s, p = (float(parts[1]), float(parts[2]), float(parts[3]), float(parts[4]))
            except ValueError:
                return "ERR;bad_cfg"
            self.center_deg = clamp(c, 60.0, 210.0)
            self.damp_off = clamp(d, 2.0, 40.0)
            self.strike_off = clamp(s, 2.0, 40.0)
            self.pluck_off = clamp(p, 4.0, 45.0)
            self.cur_deg = self.center_deg
            self.pos_state = "C"
            return f"ACK;CFG;pos={self.pos_state};deg={self.cur_deg:.1f}"

        if head == "C":
            self.cur_deg = self.center_deg
            self.pos_state = "C"
            return f"ACK;C;0;pos={self.pos_state};deg={self.cur_deg:.1f}"

        if head not in ("0", "1", "2") or len(parts) < 2 or not parts[1]:
            return "ERR;unknown_cmd"

        try:
            action = int(parts[1])
            _speed = int(parts[2]) if len(parts) >= 3 and parts[2] else 100
        except ValueError:
            return "ERR;bad_param"

        if head in ("0", "1"):
            want = "L" if head == "0" else "R"
            sign = -1.0 if head == "0" else 1.0
            if action == 0:
                if self.pos_state in ("C", want):
                    return f"ACK;{head};0;pos={self.pos_state};deg={self.cur_deg:.1f}"
                return f"ACK;{head};0;skipped=impossible;pos={self.pos_state};deg={self.cur_deg:.1f}"
            elif action == 1:
                self.cur_deg = self.center_deg
                self.pos_state = "C"
            elif action == 2:
                if self.pos_state == want:
                    self.cur_deg = self.center_deg
                    self.pos_state = "C"
                else:
                    self.cur_deg = self._safe_clamp(self.center_deg + sign * self.pluck_off)
                    self.pos_state = want
            else:
                return "ERR;bad_action"
            return f"ACK;{head};{action};pos={self.pos_state};deg={self.cur_deg:.1f}"

        if head == "2" and action == 2:
            if self.pos_state == "L":
                self.cur_deg = self._safe_clamp(self.center_deg + self.pluck_off)
                self.pos_state = "R"
            elif self.pos_state == "R":
                self.cur_deg = self._safe_clamp(self.center_deg - self.pluck_off)
                self.pos_state = "L"
            else:
                self.cur_deg = self._safe_clamp(self.center_deg + self.pluck_off)
                self.pos_state = "R"
            return f"ACK;2;2;pos={self.pos_state};deg={self.cur_deg:.1f}"

        return "ERR;bad_action"

    def _serve(self):
        while not self._stop.is_set():
            try:
                data, peer = self.sock.recvfrom(256)
            except socket.timeout:
                continue
            except OSError:
                break
            reply = self._handle(data.decode("utf-8", errors="replace")) + "\n"
            self.sock.sendto(reply.encode("utf-8"), peer)


def send_cmd(sock, host, port, cmd):
    t0 = time.perf_counter()
    sock.sendto((cmd.strip() + "\n").encode("utf-8"), (host, port))
    data, _ = sock.recvfrom(512)
    rtt_ms = (time.perf_counter() - t0) * 1000.0
    return data.decode("utf-8", errors="replace").strip(), rtt_ms


def normalize_repl_input(line):
    text = line.strip()
    if not text:
        return ""
    if ";" in text:
        return text
    tokens = text.split()
    if len(tokens) == 1:
        return tokens[0].upper() if tokens[0].lower() in ("ping",) else tokens[0]
    return ";".join(tokens)


def run_demo(sock, host, port):
    pattern = [
        ("0;1;90", 0.22),
        ("1;1;90", 0.22),
        ("0;1;100", 0.18),
        ("1;1;100", 0.18),
        ("0;0", 0.25),
        ("0;2;100", 0.28),
        ("2;2;100", 0.28),
        ("2;2;100", 0.28),
        ("C;0", 0.10),
    ]
    for cmd, pause_s in pattern:
        reply, rtt = send_cmd(sock, host, port, cmd)
        print(f"  {cmd:<10} -> {reply}  ({rtt:.1f} ms)")
        time.sleep(pause_s)


def run_selftest(sock, host, port):
    checks = [
        ("PING", "ACK;PONG;pos=C;deg=135.0"),
        ("0;1", "ACK;0;1;pos=C;deg=135.0"),
        ("1;1", "ACK;1;1;pos=C;deg=135.0"),
        ("0;0", "ACK;0;0;pos=C;deg=135.0"),
        ("1;0", "ACK;1;0;pos=C;deg=135.0"),
        ("0;2", "ACK;0;2;pos=L;deg=110.0"),
        ("0;0", "ACK;0;0;pos=L;deg=110.0"),
        ("1;0", "ACK;1;0;skipped=impossible;pos=L;deg=110.0"),
        ("1;2", "ACK;1;2;pos=R;deg=160.0"),
        ("1;0", "ACK;1;0;pos=R;deg=160.0"),
        ("0;0", "ACK;0;0;skipped=impossible;pos=R;deg=160.0"),
        ("2;2", "ACK;2;2;pos=L;deg=110.0"),
        ("2;2", "ACK;2;2;pos=R;deg=160.0"),
        ("C;0", "ACK;C;0;pos=C;deg=135.0"),
        ("A;140", "ACK;A;140.0;pos=C;deg=140.0"),
        ("CFG;135;11;16;25", "ACK;CFG;pos=C;deg=135.0"),
        ("9;9", "ERR;unknown_cmd"),
    ]
    for cmd, expected in checks:
        reply, rtt = send_cmd(sock, host, port, cmd)
        print(f"[TEST] {cmd:<18} -> {reply:<32} ({rtt:.2f} ms)")
        assert reply == expected, f"Expected {expected!r}, got {reply!r}"
    print(f"[PASS] All {len(checks)} protocol checks passed.")


def run_repl(sock, host, port):
    print(f"Connected to {host}:{port}. Type commands (e.g. 0;1, 1;1, 0;0, 0;2, 2;2, ping, demo, q):")
    while True:
        try:
            line = input("gige> ")
        except (EOFError, KeyboardInterrupt):
            print()
            break
        raw = line.strip()
        if not raw:
            continue
        low = raw.lower()
        if low in ("q", "quit", "exit"):
            break
        if low == "demo":
            run_demo(sock, host, port)
            continue
        cmd = normalize_repl_input(raw)
        try:
            reply, rtt = send_cmd(sock, host, port, cmd)
            print(f"<- {reply}  ({rtt:.1f} ms)")
        except socket.timeout:
            print("<- TIMEOUT (no UDP ACK)")


def main():
    parser = argparse.ArgumentParser(description="UDP client for ESP32 guitar servo sink")
    parser.add_argument("host", nargs="?", help="ESP32 IP address (omit when using --sim)")
    parser.add_argument("cmd", nargs="?", help="Optional one-shot command (e.g. '0;1')")
    parser.add_argument("-p", "--port", type=int, default=DEFAULT_PORT, help="UDP port (default 4242)")
    parser.add_argument("-t", "--timeout", type=float, default=DEFAULT_TIMEOUT, help="ACK timeout seconds")
    parser.add_argument("--sim", action="store_true", help="Run against local UDP simulator")
    parser.add_argument("--selftest", action="store_true", help="Run protocol verification suite")
    args = parser.parse_args()

    sim = None
    if args.sim:
        sim = SimServoServer("127.0.0.1", args.port if args.port != DEFAULT_PORT else 0)
        host, port = sim.start()
        print(f"[SIM] Local mock ESP32 listening on {host}:{port}")
    else:
        if not args.host:
            parser.error("Provide ESP32 host IP or pass --sim")
        host, port = args.host, args.port

    sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    sock.settimeout(args.timeout)

    try:
        if args.selftest:
            run_selftest(sock, host, port)
            return 0
        if args.cmd:
            reply, rtt = send_cmd(sock, host, port, args.cmd)
            print(f"{reply} ({rtt:.1f} ms)")
            return 0 if reply.startswith("ACK;") else 1
        run_repl(sock, host, port)
        return 0
    except socket.timeout:
        print("ERROR: UDP ACK timeout", file=sys.stderr)
        return 2
    finally:
        sock.close()
        if sim:
            sim.stop()


if __name__ == "__main__":
    sys.exit(main())
