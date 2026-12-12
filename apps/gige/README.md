# Gige — Robotic Acoustic Guitar (DS3218 + ESP32 UDP Sink)

## Layout
- `asset/` — Blender parametric script (`generate_mount.py`), `.blend`, printable `.stl`, and `preview.png`.
- `firmware/micropython/main.py` — Drop-in MicroPython UDP servo sink (`GPIO 4`, `200 Hz`, port `4242`).
- `firmware/arduino/gige_esp32/gige_esp32.ino` — Arduino-ESP32 equivalent (`ESP32-C3` and `ESP32-S3`).
- `client/gige_client.py` — Python 3 UDP client with ACK checking, interactive REPL, demo riff, and `--sim` offline mock.

## Wiring (ESP32-C3 or ESP32-S3)
- **Servo signal (orange/white):** `GPIO 4`
- **Servo power (red/brown):** External `5–6 V` PSU (2–3 A peak for one DS3218)
- **Ground:** Connect external PSU `GND` to ESP32 `GND`

## UDP Protocol (`port 4242`, ASCII `;`-delimited)
| Command | Action | Park State After |
|---|---|---|
| `PING` | Liveness check (`ACK;PONG;...`) | unchanged |
| `0;0` / `1;0` | Dampen String 0 (Left) or 1 (Right) gently, then lift back to center | `C` |
| `0;1[;spd]` / `1;1[;spd]` | Strike/tap from center (`1..100` speed) & snap back — **free `0`/`1` alternation** | `C` |
| `0;2[;spd]` / `1;2[;spd]` | Full cross-pluck (`C ↔ L` or `C ↔ R`; auto-sneaks gently across center if switching sides) | `L` / `R` / `C` |
| `2;2[;spd]` | Double-string strum across both strings (`L ↔ R`) | `R` / `L` |
| `C;0` | Sneak gently back to center park | `C` |
| `A;<deg>` | Move to raw angle `[45..225]` for alignment | `L` / `C` / `R` |
| `CFG;<ctr>;<damp>;<stk>;<plk>` | Live-update `center_deg`, `damp_off`, `strike_off`, `pluck_off` | `C` |

## Quick Test
```bash
# Offline protocol test (no hardware needed)
python3 client/gige_client.py --sim --selftest

# Live against ESP32 (quote semicolons in bash)
python3 client/gige_client.py 192.168.1.42 "0;1"
python3 client/gige_client.py 192.168.1.42
```
