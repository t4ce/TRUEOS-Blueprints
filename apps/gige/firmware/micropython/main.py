"""MicroPython UDP servo sink for DS3218 (270 deg) on ESP32-C3 / ESP32-S3.

Hardware:
    - Servo signal -> GPIO 4 (safe non-strapping PWM pin on both C3 and S3)
    - Servo 5-6V + GND -> dedicated external PSU (share GND with ESP32!)

Protocol (UDP port 4242, ASCII semicolon-delimited):
    PING
    0;0 | 1;0                   -> Dampen string 0 (Left) or 1 (Right), parks at C
    0;1[;spd] | 1;1[;spd]       -> Strike/tap from center, returns to C (free 0/1 alternation)
    0;2[;spd] | 1;2[;spd]       -> Full cross-pluck using L/C/R 3-slot park state
    2;2[;spd]                   -> Double-string strum across both strings (L <-> R)
    C;0                         -> Park gently at center
    A;<deg>                     -> Raw calibration angle [45..225]
    CFG;<ctr>;<damp>;<stk>;<plk>-> Update center & offsets live in RAM
"""

import network
import socket
import time
from machine import PWM, Pin

# ==============================================================================
# Wi-Fi & Hardware Config - edit SSID / PASS before flashing
# ==============================================================================
WIFI_SSID = "easyeasy"
WIFI_PASS = "easyeasy!"
UDP_PORT = 4242

SERVO_PIN = 4
PWM_FREQ_HZ = 200               # DS3218 supports 50-330 Hz; 5 ms per step
MIN_US = 500
MAX_US = 2500
MAX_DEG = 270.0
PERIOD_US = 1_000_000 // PWM_FREQ_HZ

# Live-tunable calibration (degrees)
center_deg = 134.0
damp_off = 9.0
strike_off = 14.0
pluck_off = 20.0

cur_deg = center_deg
pos_state = "C"                 # 'L', 'C', or 'R'

pwm = PWM(Pin(SERVO_PIN), freq=PWM_FREQ_HZ)
_HAS_DUTY_NS = hasattr(pwm, "duty_ns")


def clamp(val, lo, hi):
    return lo if val < lo else (hi if val > hi else val)


def safe_bounds():
    return max(45.0, center_deg - 45.0), min(225.0, center_deg + 45.0)


def write_servo_deg(deg, raw=False):
    global cur_deg
    lo, hi = (45.0, 225.0) if raw else safe_bounds()
    deg = clamp(float(deg), lo, hi)
    us = MIN_US + (deg / MAX_DEG) * (MAX_US - MIN_US)
    if _HAS_DUTY_NS:
        pwm.duty_ns(int(us * 1000))
    else:
        pwm.duty_u16(int(us * 65535 // PERIOD_US))
    cur_deg = deg


def move_to(target_deg, speed=100, raw=False):
    lo, hi = (45.0, 225.0) if raw else safe_bounds()
    target = clamp(float(target_deg), lo, hi)
    speed = int(clamp(speed, 1, 100))
    delta = target - cur_deg

    if abs(delta) < 0.15:
        write_servo_deg(target, raw=raw)
        return

    if speed >= 95:
        write_servo_deg(target, raw=raw)
        time.sleep_ms(max(20, int(abs(delta) * 2.8)))
        return

    step_deg = 0.25 + (speed / 95.0) * 2.5
    steps = max(1, int(abs(delta) / step_deg))
    start = cur_deg
    for i in range(1, steps + 1):
        write_servo_deg(start + delta * (i / steps), raw=raw)
        time.sleep_ms(5)


def side_sign(target_str):
    # String 0 = Left (-offset), String 1 = Right (+offset)
    return -1.0 if target_str == "0" else 1.0


def side_label(target_str):
    return "L" if target_str == "0" else "R"


def ensure_center_sneak():
    global pos_state
    if pos_state != "C":
        move_to(center_deg, speed=20)
        pos_state = "C"
        time.sleep_ms(25)


def cmd_dampen(target_str):
    want_state = side_label(target_str)
    sign = side_sign(target_str)
    eff_damp = min(damp_off, pluck_off * 0.48)

    if pos_state == "C":
        move_to(center_deg + sign * eff_damp, speed=45)
        time.sleep_ms(70)
        move_to(center_deg, speed=70)
        return True

    if pos_state == want_state:
        outer_deg = center_deg + sign * pluck_off
        move_to(outer_deg - sign * eff_damp, speed=45)
        time.sleep_ms(70)
        move_to(outer_deg, speed=70)
        return True

    # Parked on opposite side: impossible to damp without crossing/striking unwanted string
    return False


def cmd_strike(target_str, speed):
    global pos_state
    ensure_center_sneak()
    move_to(center_deg + side_sign(target_str) * strike_off, speed=speed)
    time.sleep_ms(35)
    move_to(center_deg, speed=100)
    pos_state = "C"


def cmd_cross_pluck(target_str, speed):
    global pos_state
    want_state = side_label(target_str)
    outer_deg = center_deg + side_sign(target_str) * pluck_off

    if pos_state == want_state:
        move_to(center_deg, speed=speed)
        pos_state = "C"
    elif pos_state == "C":
        move_to(outer_deg, speed=speed)
        pos_state = want_state
    else:
        # Parked on opposite outer side: sneak gently back to center, then snap across
        ensure_center_sneak()
        move_to(outer_deg, speed=speed)
        pos_state = want_state


def cmd_double_strum(speed):
    global pos_state
    left_deg = center_deg - pluck_off
    right_deg = center_deg + pluck_off
    if pos_state == "L":
        move_to(right_deg, speed=speed)
        pos_state = "R"
    elif pos_state == "R":
        move_to(left_deg, speed=speed)
        pos_state = "L"
    else:
        move_to(left_deg, speed=20)
        pos_state = "L"
        time.sleep_ms(25)
        move_to(right_deg, speed=speed)
        pos_state = "R"


def handle_packet(raw_msg):
    global center_deg, damp_off, strike_off, pluck_off, pos_state

    msg = raw_msg.strip()
    if not msg:
        return "ERR;empty"

    parts = [p.strip() for p in msg.split(";")]
    head = parts[0].upper()

    if head == "PING":
        return "ACK;PONG;pos={};deg={:.1f}".format(pos_state, cur_deg)

    if head == "A":
        if len(parts) < 2:
            return "ERR;usage:A;<deg>"
        try:
            deg = float(parts[1])
        except ValueError:
            return "ERR;bad_angle"
        move_to(deg, speed=75, raw=True)
        if cur_deg < center_deg - 0.5 * pluck_off:
            pos_state = "L"
        elif cur_deg > center_deg + 0.5 * pluck_off:
            pos_state = "R"
        else:
            pos_state = "C"
        return "ACK;A;{:.1f};pos={};deg={:.1f}".format(cur_deg, pos_state, cur_deg)

    if head == "CFG":
        if len(parts) != 5:
            return "ERR;usage:CFG;<ctr>;<damp>;<stk>;<plk>"
        try:
            c, d, s, p = (float(parts[1]), float(parts[2]), float(parts[3]), float(parts[4]))
        except ValueError:
            return "ERR;bad_cfg"
        center_deg = clamp(c, 60.0, 210.0)
        damp_off = clamp(d, 2.0, 40.0)
        strike_off = clamp(s, 2.0, 40.0)
        pluck_off = clamp(p, 4.0, 45.0)
        move_to(center_deg, speed=50)
        pos_state = "C"
        return "ACK;CFG;pos={};deg={:.1f}".format(pos_state, cur_deg)

    if head == "C":
        ensure_center_sneak()
        return "ACK;C;0;pos={};deg={:.1f}".format(pos_state, cur_deg)

    if head not in ("0", "1", "2") or len(parts) < 2:
        return "ERR;unknown_cmd"

    try:
        action = int(parts[1])
        speed = int(parts[2]) if len(parts) >= 3 and parts[2] else 100
    except ValueError:
        return "ERR;bad_param"

    if head in ("0", "1"):
        if action == 0:
            if not cmd_dampen(head):
                return "ACK;{};0;skipped=impossible;pos={};deg={:.1f}".format(
                    head, pos_state, cur_deg
                )
        elif action == 1:
            cmd_strike(head, speed)
        elif action == 2:
            cmd_cross_pluck(head, speed)
        else:
            return "ERR;bad_action"
        return "ACK;{};{};pos={};deg={:.1f}".format(head, action, pos_state, cur_deg)

    if head == "2" and action == 2:
        cmd_double_strum(speed)
        return "ACK;2;2;pos={};deg={:.1f}".format(pos_state, cur_deg)

    return "ERR;bad_action"


def connect_wifi():
    wlan = network.WLAN(network.STA_IF)
    wlan.active(True)
    if not wlan.isconnected():
        print("Connecting to Wi-Fi:", WIFI_SSID)
        wlan.connect(WIFI_SSID, WIFI_PASS)
        while not wlan.isconnected():
            time.sleep_ms(250)
    ip = wlan.ifconfig()[0]
    print("Wi-Fi ready! IP:", ip, "UDP port:", UDP_PORT)
    return ip


def main():
    write_servo_deg(center_deg)
    ip = connect_wifi()

    sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    sock.bind(("0.0.0.0", UDP_PORT))
    sock.settimeout(5.0)
    print("Gige UDP servo sink listening on {}:{}".format(ip, UDP_PORT))

    while True:
        try:
            data, addr = sock.recvfrom(256)
        except OSError:
            print("[GIGE] IP={}:{} pos={} deg={:.1f}".format(ip, UDP_PORT, pos_state, cur_deg))
            continue

        try:
            text = data.decode("utf-8")
        except Exception:
            sock.sendto(b"ERR;utf8\n", addr)
            continue
        reply = handle_packet(text)
        print("[GIGE]", addr[0], "->", text.strip(), "=>", reply)
        sock.sendto((reply + "\n").encode("utf-8"), addr)


if __name__ == "__main__":
    main()
