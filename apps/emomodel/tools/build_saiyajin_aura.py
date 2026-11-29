#!/usr/bin/env python3
"""Bake 80 frame-major R8 masks for the Saiyajin aura."""

import math
import random
from pathlib import Path


WIDTH, HEIGHT, FRAMES = 180, 272, 80
SW, SH = WIDTH * 2, HEIGHT * 2
BRUSH_SCALE = HEIGHT / 192
CENTER = 0.49
HALF_HEIGHT = 0.468
LARGE_TOOTH, SMALL_TOOTH = 0.086, 0.043
TOOTH_LENGTHS = (LARGE_TOOTH, SMALL_TOOTH, 1.5 * LARGE_TOOTH, SMALL_TOOTH)
STAMP_SPACING = 8.25 * BRUSH_SCALE
BRUSH_BODY_RADIUS = 1.1 * STAMP_SPACING
STAMP_SIZES = ((0.75, 1.05), (1.0, 1.35), (1.65, 2.0))
DRY_BRISTLES = (
    # Cross offset, half-width, start, dry gap, end, and ink density.
    (-0.81, 0.10, 0.17, (0.46, 0.57), 0.74, 0.59),
    (-0.52, 0.19, 0.00, (0.56, 0.65), 0.92, 0.83),
    (-0.13, 0.28, 0.00, (0.41, 0.49), 1.00, 1.00),
    (0.28, 0.18, 0.08, (0.70, 0.79), 0.94, 0.78),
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
    # The soft brush body reaches the next stamp even where its bristles
    # are narrow. Fade the body first so the individual tips stay visible.
    body = smooth(along / 0.28) * smooth((0.96 - along) / 0.31)
    ink = 0.35 * body * smooth(1 - abs(across) / BRUSH_BODY_RADIUS)
    if abs(across) >= width + BRUSH_SCALE:
        return ink
    for offset, half_width, start, (gap_start, gap_end), end, density in DRY_BRISTLES:
        if not start <= along < end:
            continue
        taper = 0.25 + 0.75 * smooth((end - along) / 0.18)
        distance = abs(across - offset * width)
        coverage = smooth((half_width * width * taper - distance) / BRUSH_SCALE + 0.5)
        gap = smooth((along - gap_start) / 0.04) * smooth((gap_end - along) / 0.04)
        feather = smooth((along - start) / 0.24) * smooth((end - along) / 0.16)
        ink = max(ink, density * coverage * feather * (1 - 0.64 * gap))
    return ink


def stamp_dry_brush(mask, x, y, direction, length, width, rim_at, row_opacity):
    dx, dy = direction
    start_x, start_y = x - dx * length * rim_at, y - dy * length * rim_at
    end_x, end_y = start_x + dx * length, start_y + dy * length
    pad = max(width + BRUSH_SCALE, BRUSH_BODY_RADIUS)
    # Keep a transparent texel around the frame for the shared texture sampler.
    first = max(2, math.floor(min(start_x, end_x) - pad))
    last = min(SW - 2, math.ceil(max(start_x, end_x) + pad))
    for row in range(max(2, math.floor(end_y - pad)), min(SH - 2, math.ceil(start_y + pad))):
        opacity = row_opacity[row]
        if opacity == 0:
            continue
        yy = row + 0.5 - start_y
        for column in range(first, last):
            xx = column + 0.5 - start_x
            along = (xx * dx + yy * dy) / length
            if not 0 <= along < 1:
                continue
            across = xx * dy - yy * dx
            if abs(across) >= pad:
                continue
            alpha = opacity * dry_ink(along, across, width)
            pixel = row * SW + column
            base = mask[pixel]
            mask[pixel] = round(base + (255 - base) * alpha)


def stamp_outline(mask, points, side, row_opacity):
    # Walk the real silhouette so the bristles stay evenly distributed even
    # along the long teeth and their short, re-entrant edges.
    points = [(SW * (0.5 + side * radius), SH * (1 - height)) for height, radius in points]
    rng = random.Random(412 + side)
    size_rng = random.Random(859 + side)
    size_from = size_rng.uniform(0.67, 1.33)
    size_to = size_rng.uniform(0.67, 1.33)
    size_step = 0
    steps_per_size = 4
    until_next = STAMP_SPACING * (0.33 if side > 0 else 0.70)
    for (x, y), (next_x, next_y) in zip(points, points[1:]):
        length = math.hypot(next_x - x, next_y - y)
        while until_next <= length:
            progress = until_next / length
            root_x = x + (next_x - x) * progress
            root_y = y + (next_y - y) * progress
            # Ease the whole brush group between sizes along the contour.
            blend = smooth(size_step / steps_per_size)
            scale = (size_from + (size_to - size_from) * blend) * BRUSH_SCALE
            base_length = 21.5 * scale
            base_width = 4.25 * scale
            height = 1 - root_y / SH
            radius = abs(root_x / SW - 0.5)
            visible = radius > 0.018 and 0.075 < height < 0.954
            tilt = side * (0.23 + 0.28 * smooth(radius / 0.39))
            unit = math.hypot(tilt, 1.0)
            direction = (tilt / unit, -1.0 / unit)
            # Roll each anchor even if it is hidden so its neighbors keep
            # the same brush pattern as the outline moves.
            for low, high in STAMP_SIZES:
                size = rng.uniform(low, high)
                shift_x = rng.uniform(-1.5, 1.5) * BRUSH_SCALE
                shift_y = rng.uniform(-2.5, 2.5) * BRUSH_SCALE
                width = base_width * math.sqrt(size) * rng.uniform(0.85, 1.15)
                rim_at = rng.uniform(0.59, 0.71)
                if visible:
                    stamp_dry_brush(
                        mask,
                        root_x + shift_x,
                        root_y + shift_y,
                        direction,
                        base_length * size,
                        width,
                        rim_at,
                        row_opacity,
                    )
            size_step += 1
            if size_step == steps_per_size:
                size_from, size_to = size_to, size_rng.uniform(0.67, 1.33)
                size_step = 0
            until_next += STAMP_SPACING
        until_next -= length


def frame_mask(phase):
    rows = [1 - (row + 0.5) / SH for row in range(SH)]
    foot_fades = [smooth((height - 0.075) / 0.065) for height in rows]
    points = [outline_points(side, phase) for side in (-1, 1)]
    outlines = [outline_rows(path) for path in points]
    mask = bytearray(SW * SH)
    for row, (height, foot_fade) in enumerate(zip(rows, foot_fades)):
        if foot_fade == 0.0:
            continue
        # Extend the clear oval through the open base between the two sides.
        vertical = (height - CENTER) / (0.53 if height < CENTER else 0.434)
        inner_scale = SW * (0.288 + 0.015 * vertical)
        # Stretch the fade inward from the nominal rim, tapering the stretch
        # near the crown and feet to keep the opening clear.
        widen = 0.5 * smooth((0.78 - abs(vertical)) / 0.33)
        rim = math.sqrt(max(0.0, 1.12**2 - vertical**2))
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
                    horizontal += widen * max(0.0, rim - horizontal)
                    inset = math.hypot(horizontal, vertical)
                    fill = 0.64 * smooth((inset - 0.80) / 0.57)
                    distance = (outer - position) / outer_normal
                    if inner_normal is not None:
                        distance = min(distance, (position - inner) / inner_normal)
                    line = 0.67 * (1 - smooth(distance / (4.5 * BRUSH_SCALE)))
                    edge = smooth(distance / (1.3 * BRUSH_SCALE))
                    alpha = (fill + (1 - fill) * line) * edge
                    x = SW // 2 + column if side else SW // 2 - 1 - column
                    mask[row * SW + x] = round(alpha * foot_fade * 255)
    row_opacity = [
        fade * smooth((row - 1.5) / (7 * BRUSH_SCALE)) / 3
        for row, fade in enumerate(foot_fades)
    ]
    for path, side in zip(points, (-1, 1)):
        stamp_outline(mask, path, side, row_opacity)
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
