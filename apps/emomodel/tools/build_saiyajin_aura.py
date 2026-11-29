#!/usr/bin/env python3
"""Bake sixteen frame-major R8 masks for the Saiyajin aura."""

import math
from pathlib import Path


WIDTH, HEIGHT, FRAMES = 128, 192, 16
SW, SH = WIDTH * 2, HEIGHT * 2
CENTER = 0.49
HALF_HEIGHT = 0.468
OUTPUT = Path(__file__).resolve().parents[1] / "assets/saiyajin-aura.r8"


def clamp(value):
    return min(1.0, max(0.0, value))


def smooth(value):
    value = clamp(value)
    return value * value * (3 - 2 * value)


def radius(height, side, phase):
    span = (height - CENTER) / HALF_HEIGHT
    if abs(span) >= 1.0:
        return 0.0
    taper = 0.54 + 0.47 * smooth((span - 0.35) / 0.65)
    oval = (1.0 - span * span) ** taper
    # Each long diagonal climbs toward its point before a shorter diagonal
    # cuts back in. An alternating pair travels up each side during a loop.
    spacing = 0.14 * math.sin(math.tau * (height + 0.17 * side))
    pair = (7.4 * height + spacing + 0.23 * side - 2 * phase) % 2
    tooth = pair % 1
    point = 0.78
    zigzag = (tooth / point) ** 1.25 if tooth < point else (1 - tooth) / (1 - point)
    length = 0.105 if pair < 1 else 0.048
    body = (0.32 + 0.036 * span) * oval
    return body + length * zigzag * oval


def frame_mask(phase):
    rows = [1 - (row + 0.5) / SH for row in range(SH)]
    radii = [[radius(height, side, phase) for height in rows] for side in (-1, 1)]
    mask = bytearray(SW * SH)
    for row, height in enumerate(rows):
        for side, outline in enumerate(radii):
            outer = outline[row]
            if outer == 0.0:
                continue
            # Correct the horizontal distance by the local slope so the
            # same thin contour also follows steep teeth and the oval ends.
            previous = outline[max(0, row - 1)]
            following = outline[min(SH - 1, row + 1)]
            slope = (following - previous) * SW * 0.5
            normal = math.hypot(1, slope)
            vertical = (height - CENTER) / 0.434
            for column in range(min(SW // 2, math.ceil(outer * SW))):
                position = (column + 0.5) / SW
                if position >= outer:
                    continue
                horizontal = position / (0.288 + 0.015 * vertical)
                inset = math.hypot(horizontal, vertical)
                fill = 0.64 * smooth((inset - 0.80) / 0.57)
                distance = (outer - position) * SW / normal
                line = 0.81 * (1 - smooth(distance / 3.0))
                alpha = fill + (1 - fill) * line
                x = SW // 2 + column if side else SW // 2 - 1 - column
                mask[row * SW + x] = round(alpha * 255)
    return mask


def bake():
    frames = bytearray()
    for index in range(FRAMES):
        mask = frame_mask(index / FRAMES)
        for row in range(0, SH, 2):
            for column in range(0, SW, 2):
                sample = row * SW + column
                total = mask[sample] + mask[sample + 1] + mask[sample + SW] + mask[sample + SW + 1]
                frames.append((total + 2) // 4)
    return frames


if __name__ == "__main__":
    OUTPUT.write_bytes(bake())
