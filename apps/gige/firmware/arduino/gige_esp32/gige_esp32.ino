/*
 * Arduino-ESP32 UDP servo sink for DS3218 (270 deg) on ESP32-C3 / ESP32-S3.
 *
 * Wiring:
 *   - Servo signal -> GPIO 4 (safe non-strapping PWM pin on both C3 and S3)
 *   - Servo 5-6V + GND -> external PSU (common GND with ESP32)
 *
 * Protocol (UDP port 4242, ASCII semicolon-delimited):
 *   PING
 *   0;0 | 1;0                   -> Dampen string 0 (Left) or 1 (Right), parks at C
 *   0;1[;spd] | 1;1[;spd]       -> Strike/tap from center, returns to C
 *   0;2[;spd] | 1;2[;spd]       -> Full cross-pluck using L/C/R 3-slot park state
 *   2;2[;spd]                   -> Double-string strum across both strings (L <-> R)
 *   C;0                         -> Park gently at center
 *   A;<deg>                     -> Raw calibration angle [45..225]
 *   CFG;<ctr>;<damp>;<stk>;<plk>-> Update center & offsets live in RAM
 */

#include <Arduino.h>
#include <WiFi.h>
#include <WiFiUdp.h>
#include <math.h>

// ============================================================================
// Wi-Fi & Hardware Config
// ============================================================================
static const char* WIFI_SSID = "YOUR_WIFI_SSID";
static const char* WIFI_PASS = "YOUR_WIFI_PASS";
static const uint16_t UDP_PORT = 4242;

static const int SERVO_PIN = 4;
static const int PWM_FREQ_HZ = 200;     // DS3218 accepts 50-330 Hz
static const int PWM_RES_BITS = 14;     // 0..16383 over 5000 us
static const int PWM_CH = 0;            // Used on ESP32 Arduino core v2.x
static const float MIN_US = 500.0f;
static const float MAX_US = 2500.0f;
static const float MAX_DEG = 270.0f;
static const float PERIOD_US = 1000000.0f / PWM_FREQ_HZ;

// Live-tunable calibration (degrees)
static float centerDeg = 134.0f;
static float dampOff   = 9.0f;
static float strikeOff = 14.0f;
static float pluckOff  = 20.0f;

static float curDeg = 134.0f;
static char posState = 'C';             // 'L', 'C', or 'R'

static WiFiUDP udp;

static float clampf(float v, float lo, float hi) {
  return (v < lo) ? lo : ((v > hi) ? hi : v);
}

static void getSafeBounds(bool raw, float& lo, float& hi) {
  if (raw) {
    lo = 45.0f;
    hi = 225.0f;
  } else {
    lo = fmaxf(45.0f, centerDeg - 45.0f);
    hi = fminf(225.0f, centerDeg + 45.0f);
  }
}

static void writeServoDeg(float deg, bool raw = false) {
  float lo, hi;
  getSafeBounds(raw, lo, hi);
  deg = clampf(deg, lo, hi);

  const float us = MIN_US + (deg / MAX_DEG) * (MAX_US - MIN_US);
  const uint32_t maxDuty = (1UL << PWM_RES_BITS) - 1UL;
  const uint32_t duty = (uint32_t)((us / PERIOD_US) * maxDuty);

#if defined(ESP_ARDUINO_VERSION_MAJOR) && ESP_ARDUINO_VERSION_MAJOR >= 3
  ledcWrite(SERVO_PIN, duty);
#else
  ledcWrite(PWM_CH, duty);
#endif
  curDeg = deg;
}

static void moveTo(float targetDeg, int speed = 100, bool raw = false) {
  float lo, hi;
  getSafeBounds(raw, lo, hi);
  const float target = clampf(targetDeg, lo, hi);
  if (speed < 1) speed = 1;
  if (speed > 100) speed = 100;

  const float delta = target - curDeg;
  if (fabsf(delta) < 0.15f) {
    writeServoDeg(target, raw);
    return;
  }

  if (speed >= 95) {
    writeServoDeg(target, raw);
    const int settleMs = (int)fmaxf(20.0f, fabsf(delta) * 2.8f);
    delay(settleMs);
    return;
  }

  const float stepDeg = 0.25f + (speed / 95.0f) * 2.5f;
  int steps = (int)(fabsf(delta) / stepDeg);
  if (steps < 1) steps = 1;

  const float start = curDeg;
  for (int i = 1; i <= steps; ++i) {
    writeServoDeg(start + delta * ((float)i / (float)steps), raw);
    delay(5);
  }
}

static float sideSign(char target) {
  return (target == '0') ? -1.0f : 1.0f;
}

static char sideLabel(char target) {
  return (target == '0') ? 'L' : 'R';
}

static void ensureCenterSneak() {
  if (posState != 'C') {
    moveTo(centerDeg, 20);
    posState = 'C';
    delay(25);
  }
}

static bool cmdDampen(char target) {
  const char wantState = sideLabel(target);
  const float sign = sideSign(target);
  const float effDamp = fminf(dampOff, pluckOff * 0.48f);

  if (posState == 'C') {
    moveTo(centerDeg + sign * effDamp, 45);
    delay(70);
    moveTo(centerDeg, 70);
    return true;
  }

  if (posState == wantState) {
    const float outerDeg = centerDeg + sign * pluckOff;
    moveTo(outerDeg - sign * effDamp, 45);
    delay(70);
    moveTo(outerDeg, 70);
    return true;
  }

  // Parked on opposite side: impossible without crossing unwanted string
  return false;
}

static void cmdStrike(char target, int speed) {
  ensureCenterSneak();
  moveTo(centerDeg + sideSign(target) * strikeOff, speed);
  delay(35);
  moveTo(centerDeg, 100);
  posState = 'C';
}

static void cmdCrossPluck(char target, int speed) {
  const char wantState = sideLabel(target);
  const float outerDeg = centerDeg + sideSign(target) * pluckOff;

  if (posState == wantState) {
    moveTo(centerDeg, speed);
    posState = 'C';
  } else if (posState == 'C') {
    moveTo(outerDeg, speed);
    posState = wantState;
  } else {
    ensureCenterSneak();
    moveTo(outerDeg, speed);
    posState = wantState;
  }
}

static void cmdDoubleStrum(int speed) {
  const float leftDeg = centerDeg - pluckOff;
  const float rightDeg = centerDeg + pluckOff;
  if (posState == 'L') {
    moveTo(rightDeg, speed);
    posState = 'R';
  } else if (posState == 'R') {
    moveTo(leftDeg, speed);
    posState = 'L';
  } else {
    moveTo(leftDeg, 20);
    posState = 'L';
    delay(25);
    moveTo(rightDeg, speed);
    posState = 'R';
  }
}

static int splitTokens(String s, String out[], int maxTokens) {
  s.trim();
  int count = 0;
  int start = 0;
  while (count < maxTokens) {
    int sep = s.indexOf(';', start);
    if (sep < 0) {
      String tok = s.substring(start);
      tok.trim();
      out[count++] = tok;
      break;
    }
    String tok = s.substring(start, sep);
    tok.trim();
    out[count++] = tok;
    start = sep + 1;
  }
  return count;
}

static String formatAck(const String& cmd) {
  char buf[96];
  snprintf(buf, sizeof(buf), "ACK;%s;pos=%c;deg=%.1f", cmd.c_str(), posState, curDeg);
  return String(buf);
}

static String handlePacket(String msg) {
  msg.trim();
  if (msg.length() == 0) return "ERR;empty";

  String parts[6];
  const int n = splitTokens(msg, parts, 6);
  String head = parts[0];
  head.toUpperCase();

  if (head == "PING") {
    return formatAck("PONG");
  }

  if (head == "A") {
    if (n < 2 || parts[1].length() == 0) return "ERR;usage:A;<deg>";
    const float deg = parts[1].toFloat();
    moveTo(deg, 75, true);
    if (curDeg < centerDeg - 0.5f * pluckOff) {
      posState = 'L';
    } else if (curDeg > centerDeg + 0.5f * pluckOff) {
      posState = 'R';
    } else {
      posState = 'C';
    }
    char cmdBuf[24];
    snprintf(cmdBuf, sizeof(cmdBuf), "A;%.1f", curDeg);
    return formatAck(String(cmdBuf));
  }

  if (head == "CFG") {
    if (n != 5) return "ERR;usage:CFG;<ctr>;<damp>;<stk>;<plk>";
    centerDeg = clampf(parts[1].toFloat(), 60.0f, 210.0f);
    dampOff   = clampf(parts[2].toFloat(), 2.0f, 40.0f);
    strikeOff = clampf(parts[3].toFloat(), 2.0f, 40.0f);
    pluckOff  = clampf(parts[4].toFloat(), 4.0f, 45.0f);
    moveTo(centerDeg, 50);
    posState = 'C';
    return formatAck("CFG");
  }

  if (head == "C") {
    ensureCenterSneak();
    return formatAck("C;0");
  }

  if ((head != "0" && head != "1" && head != "2") || n < 2 || parts[1].length() == 0) {
    return "ERR;unknown_cmd";
  }

  const char target = head.charAt(0);
  const int action = parts[1].toInt();
  const int speed = (n >= 3 && parts[2].length() > 0) ? parts[2].toInt() : 100;

  if (target == '0' || target == '1') {
    if (action == 0) {
      if (!cmdDampen(target)) {
        char buf[96];
        snprintf(buf, sizeof(buf), "ACK;%c;0;skipped=impossible;pos=%c;deg=%.1f", target, posState, curDeg);
        return String(buf);
      }
    } else if (action == 1) {
      cmdStrike(target, speed);
    } else if (action == 2) {
      cmdCrossPluck(target, speed);
    } else {
      return "ERR;bad_action";
    }
    return formatAck(String(target) + ";" + String(action));
  }

  if (target == '2' && action == 2) {
    cmdDoubleStrum(speed);
    return formatAck("2;2");
  }

  return "ERR;bad_action";
}

void setup() {
  Serial.begin(115200);
  delay(200);

#if defined(ESP_ARDUINO_VERSION_MAJOR) && ESP_ARDUINO_VERSION_MAJOR >= 3
  ledcAttach(SERVO_PIN, PWM_FREQ_HZ, PWM_RES_BITS);
#else
  ledcSetup(PWM_CH, PWM_FREQ_HZ, PWM_RES_BITS);
  ledcAttachPin(SERVO_PIN, PWM_CH);
#endif
  writeServoDeg(centerDeg);

  WiFi.mode(WIFI_STA);
  WiFi.begin(WIFI_SSID, WIFI_PASS);
  Serial.print("Connecting to Wi-Fi");
  while (WiFi.status() != WL_CONNECTED) {
    delay(250);
    Serial.print(".");
  }
  Serial.println();
  Serial.print("Wi-Fi ready! IP: ");
  Serial.print(WiFi.localIP());
  Serial.print("  UDP port: ");
  Serial.println(UDP_PORT);

  udp.begin(UDP_PORT);
}

void loop() {
  const int pktSize = udp.parsePacket();
  if (pktSize <= 0) return;

  char buf[256];
  const int len = udp.read(buf, sizeof(buf) - 1);
  if (len <= 0) return;
  buf[len] = '\0';

  const String reply = handlePacket(String(buf)) + "\n";
  udp.beginPacket(udp.remoteIP(), udp.remotePort());
  udp.write((const uint8_t*)reply.c_str(), reply.length());
  udp.endPacket();
}
