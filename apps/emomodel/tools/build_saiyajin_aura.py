#!/usr/bin/env python3
"""Bake 80 frame-major R8 masks for the Saiyajin aura."""

import math
import random
from pathlib import Path


WIDTH, HEIGHT, FRAMES = 128, 192, 80
SW, SH = WIDTH * 2, HEIGHT * 2
CENTER = 0.49
HALF_HEIGHT = 0.468
LARGE_TOOTH, SMALL_TOOTH = 0.086, 0.043
TOOTH_LENGTHS = (LARGE_TOOTH, SMALL_TOOTH, 1.5 * LARGE_TOOTH, SMALL_TOOTH)
DRY_BRISTLES = (
    # Cross offset, half-width, start, dry gap, end, and ink density.
    (-0.81, 0.10, 0.17, (0.46, 0.57), 0.74, 0.59),
    (-0.52, 0.15, 0.00, (0.56, 0.65), 0.92, 0.83),
    (-0.13, 0.18, 0.00, (0.41, 0.49), 1.00, 1.00),
    (0.28, 0.12, 0.08, (0.70, 0.79), 0.94, 0.78),
    (0.68, 0.13, 0.04, (0.34, 0.44), 0.68, 0.65),
)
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


def outline_points(side, phase):
    extra_slot = 2 * math.floor(tooth_position(0.56, side, phase) / 2) + 1 if side == 1 else None
    return [outline_point(1 - row / SH, side, phase, extra_slot) for row in range(SH + 1)]


def outline_rows(points):
    crossings = [[] for _ in range(SH)]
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


def dry_ink(along, across, width):
    ink = 0.0
    for offset, half_width, start, (gap_start, gap_end), end, density in DRY_BRISTLES:
        if not start <= along < end or gap_start <= along < gap_end:
            continue
        taper = 0.25 + 0.75 * smooth((end - along) / 0.18)
        distance = abs(across - offset * width)
        coverage = clamp(half_width * width * taper + 0.5 - distance)
        ink = max(ink, density * coverage)
    return ink


def stamp_dry_brush(mask, x, y, direction, length, width, opacity, *, inset):
    dx, dy = direction
    backstep = 0.94 * length if inset else 2.4
    start_x, start_y = x - dx * backstep, y - dy * backstep
    end_x, end_y = start_x + dx * length, start_y + dy * length
    pad = width + 0.5
    for row in range(max(0, math.floor(end_y - pad)), min(SH, math.ceil(start_y + pad))):
        yy = row + 0.5 - start_y
        for column in range(
            max(0, math.floor(min(start_x, end_x) - pad)),
            min(SW, math.ceil(max(start_x, end_x) + pad)),
        ):
            xx = column + 0.5 - start_x
            along = (xx * dx + yy * dy) / length
            if not 0 <= along < 1:
                continue
            across = xx * dy - yy * dx
            alpha = opacity * dry_ink(along, across, width) * smooth(along / 0.20)
            pixel = row * SW + column
            base = mask[pixel]
            if inset:
                # Lighten fibers in the existing gradient and let them fade
                # with it at the edge of the transparent oval.
                mask[pixel] = round(base + (255 - base) * alpha * smooth(base / 65))
            else:
                mask[pixel] = max(base, round(255 * alpha))


def stamp_outline(mask, points, side, *, inset):
    # Walk the real silhouette so the bristles stay evenly distributed even
    # along the long teeth and their short, re-entrant edges.
    points = [(SW * (0.5 + side * radius), SH * (1 - height)) for height, radius in points]
    rng = random.Random(412 + side)
    spacing = 12.0
    until_next = spacing * (0.33 if side > 0 else 0.70)
    for (x, y), (next_x, next_y) in zip(points, points[1:]):
        length = math.hypot(next_x - x, next_y - y)
        while until_next <= length:
            progress = until_next / length
            root_x = x + (next_x - x) * progress
            root_y = y + (next_y - y) * progress
            tip_length = rng.uniform(7.0, 17.0)
            width = rng.uniform(3.0, 5.0)
            height = 1 - root_y / SH
            radius = abs(root_x / SW - 0.5)
            if radius > 0.018 and 0.075 < height < 0.954:
                # The same upward brush is mirrored on the two sides, with
                # slightly more outward tilt around the widest part.
                tilt = side * (0.24 + 0.20 * smooth(radius / 0.39))
                opacity = 0.92 * smooth((height - 0.075) / 0.065)
                if inset:
                    # Start the longer strokes inboard and sweep them up to
                    # the contour, in the same direction as the outer tips.
                    tilt *= 1.85
                    tip_length = tip_length * 1.5 + 10.0
                    width *= 1.25
                    opacity *= 0.82
                unit = math.hypot(tilt, 1.0)
                direction = (tilt / unit, -1.0 / unit)
                stamp_dry_brush(mask, root_x, root_y, direction, tip_length, width, opacity, inset=inset)
            until_next += spacing
        until_next -= length


def frame_mask(phase):
    rows = [1 - (row + 0.5) / SH for row in range(SH)]
    points = [outline_points(side, phase) for side in (-1, 1)]
    outlines = [outline_rows(path) for path in points]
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
    for inset in (True, False):
        for path, side in zip(points, (-1, 1)):
            stamp_outline(mask, path, side, inset=inset)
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
