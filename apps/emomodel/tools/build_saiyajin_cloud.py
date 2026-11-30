#!/usr/bin/env python3
"""Bake the cloud and its fluttering wisps as frame-major premultiplied RGBA."""

import math
from pathlib import Path


WIDTH, HEIGHT, FRAMES = 128, 64, 12
SUPERSAMPLE = 3
OUTPUT = Path(__file__).resolve().parents[1] / "assets/saiyajin-cloud.rgba"
PUFFS = (
    (0.707, 0.545, 0.232, 0.232),
    (0.492, 0.565, 0.083, 0.123),
    (0.566, 0.461, 0.103, 0.131),
    (0.636, 0.354, 0.095, 0.166),
    (0.743, 0.322, 0.108, 0.176),
    (0.826, 0.400, 0.111, 0.162),
    (0.890, 0.511, 0.078, 0.140),
    (0.824, 0.628, 0.112, 0.118),
)
WISPS = (
    (0.043, 0.650, 0.567, -0.100, 0.064, 0.47),
    (0.102, 0.564, 0.647, -0.066, 0.039, 0.35),
    (0.208, 0.636, 0.641, 0.031, 0.051, 0.33),
)
SHADOW = (207, 150, 67)
GOLD = (245, 207, 107)
LIGHT = (255, 248, 201)
TRAIL = (255, 231, 153)


def smooth(x):
    x = max(0.0, min(1.0, x))
    return x * x * (3.0 - 2.0 * x)


def puff_outline(x, y):
    field = 1.0
    for px, py, rx, ry in PUFFS:
        distance = (math.hypot((x - px) / rx, (y - py) / ry) - 1.0) * min(rx, ry)
        # Round the contour where separate puffs meet.
        merge = max(0.0, 0.024 - abs(field - distance)) / 0.024
        field = min(field, distance) - merge * merge * 0.006
    return field


def cloud_color(x, y):
    top_light = 1.0 - smooth((y - 0.21) / 0.56)
    glow = 0.18 * math.exp(-(((x - 0.701) / 0.136) ** 2 + ((y - 0.42) / 0.21) ** 2))
    # Shallow curls inside the cloud emphasize its puffs without ink outlines.
    curl_x = (x - 0.816) / 0.108
    curl_y = (y - 0.427) / 0.163
    angle = math.atan2(curl_y, curl_x)
    curl = math.hypot(curl_x, curl_y) - (0.72 + 0.09 * angle)
    curl_shadow = 0.14 * math.exp(-55.0 * curl * curl) * smooth((angle + 0.6) / 0.8)
    curl_shadow *= 1.0 - smooth((angle - 1.55) / 0.95)
    base_light = smooth((0.766 - y) / 0.40)
    color = [a + (b - a) * base_light for a, b in zip(SHADOW, GOLD)]
    gloss = max(0.0, min(1.0, top_light + glow - curl_shadow))
    return [a + (b - a) * gloss for a, b in zip(color, LIGHT)]


def wisp_alpha(x, y, phase):
    opacity = 0.0
    for index, (start, stop, height, sweep, breadth, strength) in enumerate(WISPS):
        t = (x - start) / (stop - start)
        if not 0.0 < t < 1.0:
            continue
        wave = math.sin(math.tau * t - phase + 1.9 * index)
        center = height + (sweep + 0.027 * (1.0 - t) * wave) * math.sin(math.pi * t) - 0.024 * t
        radius = breadth * (0.30 + 0.70 * math.sin(math.pi * t))
        shape = 1.0 - smooth(abs(y - center) / radius)
        envelope = smooth(t / 0.24) * smooth((1.0 - t) / 0.24)
        alpha = shape * envelope * strength * (0.88 + 0.12 * wave)
        opacity += alpha * (1.0 - opacity)
    return opacity


def sample(x, y, phase):
    cloud = 1.0 - smooth((puff_outline(x, y) + 0.011) / 0.027)
    wisp = wisp_alpha(x, y, phase) * (1.0 - cloud)
    color = cloud_color(x, y) if cloud else LIGHT
    return [c * cloud + t * wisp for c, t in zip(color, TRAIL)] + [255.0 * (cloud + wisp)]


def bake_frame(phase):
    pixels = bytearray()
    for row in range(HEIGHT):
        for column in range(WIDTH):
            if min(row, HEIGHT - 1 - row, column, WIDTH - 1 - column) == 0:
                pixels.extend((0, 0, 0, 0))
                continue
            totals = [0.0] * 4
            for sy in range(SUPERSAMPLE):
                y = (row + (sy + 0.5) / SUPERSAMPLE) / HEIGHT
                for sx in range(SUPERSAMPLE):
                    x = (column + (sx + 0.5) / SUPERSAMPLE) / WIDTH
                    for i, value in enumerate(sample(x, y, phase)):
                        totals[i] += value
            pixels.extend(round(value / SUPERSAMPLE**2) for value in totals)
    return pixels


if __name__ == "__main__":
    OUTPUT.write_bytes(b"".join(bake_frame(math.tau * frame / FRAMES) for frame in range(FRAMES)))
