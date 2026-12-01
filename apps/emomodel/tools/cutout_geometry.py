"""Geometry helpers for clipping textured cutouts to an alpha mask."""

import math


ALPHA_CUTOFF = 128
QUANTIZATION = 1 << 22


def cross(a, b, c):
    return (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])


def area_squared(a, b, c):
    u = [b[i] - a[i] for i in range(3)]
    v = [c[i] - a[i] for i in range(3)]
    return sum((u[i] * v[j] - u[j] * v[i]) ** 2 for i, j in ((0, 1), (0, 2), (1, 2)))


def clip(polygon, axis, plane, side):
    output = []
    for a, b in zip(polygon, polygon[1:] + polygon[:1]):
        x, y = (a[axis] - plane) * side, (b[axis] - plane) * side
        if x >= 0:
            output.append(a)
        if (x >= 0) != (y >= 0):
            t = x / (x - y)
            output.append((a[0] + t * (b[0] - a[0]), a[1] + t * (b[1] - a[1])))
    return output


def clip_rectangle(triangle, rect):
    left, top, right, bottom = rect
    result = list(triangle)
    for axis, plane, side in ((0, left, 1), (0, right, -1), (1, top, 1), (1, bottom, -1)):
        result = clip(result, axis, plane, side)
    return result


def inside(point, triangle):
    a, b, c = triangle
    sign = math.copysign(1, cross(a, b, c))
    return min(sign * cross(a, b, point), sign * cross(b, c, point), sign * cross(c, a, point)) >= -1e-8
