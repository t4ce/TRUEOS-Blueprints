#!/usr/bin/env python3
"""Bake sixteen frame-major R8 masks for the Saiyajin aura."""

import math
from pathlib import Path


WIDTH, HEIGHT, FRAMES = 128, 192, 16
SW, SH = WIDTH * 2, HEIGHT * 2
CENTER = 0.49
HALF_HEIGHT = 0.468
LARGE_TOOTH, SMALL_TOOTH = 0.086, 0.043
TOOTH_LENGTHS = (LARGE_TOOTH, SMALL_TOOTH, 1.5 * LARGE_TOOTH, SMALL_TOOTH)
OUTPUT = Path(__file__).resolve().parents[1] / "assets/saiyajin-aura.r8"


def clamp(value):
    return min(1.0, max(0.0, value))


def smooth(value):
    value = clamp(value)
    return value * value * (3 - 2 * value)


def tooth_position(height, side, phase):
    spacing = 0.14 * math.sin(math.tau * (height + 0.17 * side))
    return 6.2 * height + spacing + 0.23 * side - len(TOOTH_LENGTHS) * phase


def outline_point(height, side, phase, extra_slot):
    span = (height - CENTER) / HALF_HEIGHT
    if abs(span) >= 1.0:
        return height, 0.0
    taper = 0.54 + 0.47 * smooth((span - 0.35) / 0.65)
    oval = (1.0 - span * span) ** taper
    position = tooth_position(height, side, phase)
    slot = math.floor(position)
    tooth = position - slot
    length = TOOTH_LENGTHS[slot % len(TOOTH_LENGTHS)]
    if slot == extra_slot:
        # Fit one tiny tooth into the start of a single right-side small tooth.
        split = 0.24
        if tooth < split:
            length = SMALL_TOOTH * 0.5
            tooth /= split
        else:
            tooth = (tooth - split) / (1 - split)
    point = 0.92
    zigzag = (tooth / point) ** 1.25 if tooth < point else (1 - tooth) / (1 - point)
    body = (0.32 + 0.036 * span) * oval
    tooth_span = length * zigzag * oval
    # Raise the tips above the return edge so the teeth actually point up.
    return height + 0.55 * tooth_span, body + tooth_span


def outline_rows(side, phase):
    crossings = [[] for _ in range(SH)]
    extra_slot = 2 * math.floor(tooth_position(0.56, side, phase) / 2) + 1 if side == 1 else None
    points = [outline_point(1 - row / SH, side, phase, extra_slot) for row in range(SH + 1)]
    for (height, radius), (next_height, next_radius) in zip(points, points[1:]):
        y = (1 - height) * SH
        next_y = (1 - next_height) * SH
        if radius == next_radius == 0.0 or y == next_y:
            continue
        x = radius * SW
        slope = (next_radius * SW - x) / (next_y - y)
        normal = math.hypot(1, slope)
        # Sample the stroke at the center of each supersampled row.
        start = max(0, math.ceil(min(y, next_y) - 0.5))
        stop = min(SH, math.ceil(max(y, next_y) - 0.5))
        for row in range(start, stop):
            crossings[row].append((x + slope * (row + 0.5 - y), normal))
    return crossings


def frame_mask(phase):
    rows = [1 - (row + 0.5) / SH for row in range(SH)]
    outlines = [outline_rows(side, phase) for side in (-1, 1)]
    mask = bytearray(SW * SH)
    for row, height in enumerate(rows):
        foot_fade = smooth((height - 0.075) / 0.065)
        if foot_fade == 0.0:
            continue
        # Extend the clear oval through the open base between the two sides.
        vertical = (height - CENTER) / (0.53 if height < CENTER else 0.434)
        inner_scale = SW * (0.288 + 0.015 * vertical)
        for side, outline in enumerate(outlines):
            edges = sorted(outline[row])
            if not edges:
                continue
            # A row can cross the raised tip before it reaches the main rim.
            if len(edges) % 2:
                edges.insert(0, (0.0, None))
            for (inner, inner_normal), (outer, outer_normal) in zip(edges[::2], edges[1::2]):
                first = max(0, math.ceil(inner - 0.5))
                last = min(SW // 2, math.ceil(outer - 0.5))
                for column in range(first, last):
                    position = column + 0.5
                    horizontal = position / inner_scale
                    inset = math.hypot(horizontal, vertical)
                    fill = 0.64 * smooth((inset - 0.80) / 0.57)
                    distance = (outer - position) / outer_normal
                    if inner_normal is not None:
                        distance = min(distance, (position - inner) / inner_normal)
                    line = 0.81 * (1 - smooth(distance / 3.0))
                    alpha = fill + (1 - fill) * line
                    x = SW // 2 + column if side else SW // 2 - 1 - column
                    mask[row * SW + x] = round(alpha * foot_fade * 255)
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
