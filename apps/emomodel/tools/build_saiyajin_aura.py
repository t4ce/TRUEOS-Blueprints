#!/usr/bin/env python3
"""Bake sixteen frame-major R8 masks for the Saiyajin aura sprite."""

import math
from pathlib import Path
import random


WIDTH, HEIGHT, FRAMES = 128, 192, 16
SUPERSAMPLE = 2
SW, SH = WIDTH * SUPERSAMPLE, HEIGHT * SUPERSAMPLE
OUTPUT = Path(__file__).resolve().parents[1] / "assets/saiyajin-aura.r8"

# Half-widths in sprite space, from the feet to the points at the crown.
PROFILE = (
    (0.02, 0.14),
    (0.10, 0.20),
    (0.29, 0.28),
    (0.51, 0.35),
    (0.70, 0.38),
    (0.82, 0.35),
    (0.91, 0.29),
    (0.98, 0.16),
)


def clamp(value):
    return min(1.0, max(0.0, value))


def smooth(value):
    value = clamp(value)
    return value * value * (3 - 2 * value)


def half_width(height):
    for (from_y, from_x), (to_y, to_x) in zip(PROFILE, PROFILE[1:]):
        if height <= to_y:
            return from_x + (to_x - from_x) * clamp((height - from_y) / (to_y - from_y))
    return PROFILE[-1][1]


def envelope(height):
    return smooth((height - 0.025) / 0.09) * smooth((0.982 - height) / 0.085)


def draw_shell(mask, teeth, phase):
    for row in range(SH):
        height = 1.0 - (row + 0.5) / SH
        opacity = envelope(height)
        if opacity == 0.0:
            continue
        width = half_width(height)
        for side, amplitudes in enumerate(teeth):
            # Teeth travel toward the top. A long rising slope and abrupt
            # return give the outside edge its upward-pointing sawtooth shape.
            spacing = (
                0.32 * math.sin(math.tau * (1.4 * height + 0.31 * side))
                + 0.10 * math.sin(math.tau * (3.3 * height + 0.21 * side))
            )
            tooth = (7.1 * height + spacing - phase * 2 + 0.43 * side) % 1.0
            spike = (tooth / 0.84) ** 1.65 if tooth < 0.84 else ((1 - tooth) / 0.16) ** 4
            station = height * (len(amplitudes) - 1)
            index = int(station)
            amplitude = amplitudes[index] + (
                amplitudes[index + 1] - amplitudes[index]
            ) * smooth(station - index)
            flutter = 0.015 * math.sin(math.tau * (2.1 * height + phase + side * 0.42))
            body = width + flutter
            outer = body + min(0.487 - body, amplitude) * spike
            inner = body - (0.095 + 0.040 * math.sin(math.pi * height))
            for column in range(SW // 2):
                radius = (column + 0.5) / SW
                distance = radius - inner
                if distance <= 0.0 or radius >= outer:
                    continue
                ramp = smooth(distance / 0.15)
                # Narrow bright tips sit on top of the softer yellow ramp.
                tip = smooth((spike - 0.45) / 0.55) * smooth((radius - body) / 0.055)
                value = int(255 * opacity * (0.72 * ramp + 0.25 * tip) + 0.5)
                x = SW // 2 + column if side else SW // 2 - 1 - column
                mask[row * SW + x] = value


def make_streaks(rng):
    return [(
        side,
        rng.random(),
        rng.choice((1, 2, 2, 3)),
        rng.uniform(-0.14, 0.034),
        rng.uniform(0.004, 0.010),
        rng.uniform(0.067, 0.17),
        rng.uniform(0.28, 0.78),
    ) for side in (-1, 1) for _ in range(48)]


def draw_streaks(mask, streaks, phase):
    for side, offset, speed, radial, width, length, opacity in streaks:
        tip = (offset + phase * speed) % 1.0
        root = tip - length
        opacity *= smooth((tip - 0.033) / 0.08) * smooth((0.998 - tip) / 0.12)
        # Most streaks ride just inside the rim. A slight diagonal at the feet
        # follows the shell as it flares out beside the avatar.
        radius = half_width(tip) + radial
        first_row = max(0, int((1 - tip) * SH))
        last_row = min(SH, int((1 - root) * SH) + 1)
        for row in range(first_row, last_row):
            height = 1.0 - (row + 0.5) / SH
            along = (height - root) / length
            if not 0.0 <= along <= 1.0:
                continue
            taper = math.sin(math.pi * along) ** 0.75
            feathered = opacity * envelope(height) * taper
            center = 0.5 + side * (radius - 0.24 * (tip - height))
            half_width_px = width * (0.28 + 0.72 * taper) * SW / 2
            x = center * SW
            first_column = max(0, int(x - half_width_px))
            last_column = min(SW, int(x + half_width_px) + 1)
            for column in range(first_column, last_column):
                coverage = clamp(half_width_px + 0.5 - abs(column + 0.5 - x))
                index = row * SW + column
                value = 1.0 - (1.0 - mask[index] / 255.0) * (1.0 - coverage * feathered)
                mask[index] = int(255 * value + 0.5)


def bake():
    rng = random.Random(845)
    teeth = [[rng.uniform(0.036, 0.128) for _ in range(9)] for _ in range(2)]
    streaks = make_streaks(rng)
    frames = bytearray()
    for frame in range(FRAMES):
        phase = frame / FRAMES
        mask = bytearray(SW * SH)
        draw_shell(mask, teeth, phase)
        draw_streaks(mask, streaks, phase)
        for row in range(0, SH, SUPERSAMPLE):
            for column in range(0, SW, SUPERSAMPLE):
                index = row * SW + column
                top = mask[index] + mask[index + 1]
                bottom = mask[index + SW] + mask[index + SW + 1]
                frames.append((top + bottom + 2) // 4)
    return frames


if __name__ == "__main__":
    OUTPUT.write_bytes(bake())
