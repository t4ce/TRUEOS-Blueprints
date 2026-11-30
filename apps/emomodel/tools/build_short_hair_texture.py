"""Pack the authored curl and short-hair colors from the original body atlas."""

import argparse
from pathlib import Path

from PIL import Image

from bake_csurface import ASSETS, CAP_ORIGIN, UV_OUTPUT, bake_csurface

SOURCE_SIZE = (4096, 4096)
PACKED_SIZE = (1024, 1847)
OUTPUT = ASSETS / "AvatarSample_B-short-hair-texture.png"
CROPS = (
    ((3212, 521, 3972, 1537), (0, 0)),  # Curl1 to Curl8
    ((2220, 706, 2786, 1537), (0, 1016)),  # Upper short-hair islands
    ((3572, 2168, 3771, 3073), (760, 0)),  # Lower shc7 and hc7 islands
)
EDGE_RADIUS = 8
# Source columns and half-open row ranges of dark matte along the hc8 cutout.
HC8_MATTE_RUNS = (
    (2551, 1322, 1328),
    (2559, 1410, 1411),
    (2558, 1430, 1440),
    (2557, 1447, 1457),
    (2556, 1462, 1477),
    (2555, 1479, 1492),
    (2554, 1495, 1496),
    (2530, 1497, 1498),
    (2532, 1515, 1516),
)


def opaque_colors(source, source_origin):
    """Extend opaque colors across the transparent edge of the baked cutouts."""
    width, height = source.size
    left, top = source_origin
    hc8_matte = {
        (x - left, y - top) for x, start, end in HC8_MATTE_RUNS for y in range(start, end)
    }
    authored = source.load()
    colors = source.convert("RGB")
    output = colors.load()
    offsets = sorted(
        (
            (dx, dy)
            for dx in range(-EDGE_RADIUS, EDGE_RADIUS + 1)
            for dy in range(-EDGE_RADIUS, EDGE_RADIUS + 1)
            if dx or dy
        ),
        key=lambda offset: offset[0] ** 2 + offset[1] ** 2,
    )
    for y in range(height):
        for x in range(width):
            r, g, b, alpha = authored[x, y]
            if alpha and ((x, y) not in hc8_matte or alpha > 7 or max(r, g, b) >= 32):
                continue
            for dx, dy in offsets:
                sx, sy = x + dx, y + dy
                if 0 <= sx < width and 0 <= sy < height:
                    r, g, b, alpha = authored[sx, sy]
                    if alpha >= 128:
                        output[x, y] = (r, g, b)
                        break
    return colors


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--source", type=Path, default=ASSETS / "AvatarSample_B-body-base-color-4096.png",
    )
    parser.add_argument("--output", type=Path, default=OUTPUT)
    parser.add_argument("--uv-output", type=Path, help="write the crown's packed UVs")
    parser.add_argument("--donor", type=Path, help="override the pre-remesh GLB from git history")
    args = parser.parse_args()
    packed = Image.new("RGB", PACKED_SIZE)
    with Image.open(args.source) as atlas:
        if atlas.mode != "RGBA" or atlas.size != SOURCE_SIZE:
            raise ValueError("unexpected body atlas format")
        for box, origin in CROPS:
            packed.paste(opaque_colors(atlas.crop(box), box[:2]), origin)
        tile, projected_uvs = bake_csurface(atlas, donor_glb=args.donor)
        packed.paste(tile, CAP_ORIGIN)
    packed.save(args.output, optimize=True)
    uv_output = args.uv_output or (UV_OUTPUT if args.output == OUTPUT else None)
    if uv_output is not None:
        uv_output.write_bytes(projected_uvs)
    print(f"{args.output.name}: {packed.width} × {packed.height}, {args.output.stat().st_size:,} bytes")


if __name__ == "__main__":
    main()
