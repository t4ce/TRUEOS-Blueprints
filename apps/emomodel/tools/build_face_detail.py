"""Pack the retained lash texture for the native eye cutouts."""

from pathlib import Path

from PIL import Image

from build_eye_cutout import FACE_DETAIL_CROP, MASK_SIZE


ASSETS = Path(__file__).resolve().parents[1] / "assets"


def eye_pixels(source):
    """Area-filter straight alpha and extend RGB for the existing cutout mesh."""
    width, height = MASK_SIZE
    source_width, source_height = source.size
    source = source.load()
    output = Image.new("RGBA", MASK_SIZE)
    area = source_width * source_height
    for y in range(height):
        top, bottom = y * source_height, (y + 1) * source_height
        for x in range(width):
            left, right = x * source_width, (x + 1) * source_width
            alpha = 0
            rgb = [0, 0, 0]
            for sy in range(top // height, (bottom + height - 1) // height):
                dy = min(bottom, (sy + 1) * height) - max(top, sy * height)
                for sx in range(left // width, (right + width - 1) // width):
                    dx = min(right, (sx + 1) * width) - max(left, sx * width)
                    r, g, b, a = source[sx, sy]
                    weight = dx * dy * a
                    alpha += weight
                    for channel, color in enumerate((r, g, b)):
                        rgb[channel] += color * weight
            if a := (alpha + area // 2) // area:
                output.putpixel((x, y), (*((v + alpha // 2) // alpha for v in rgb), a))

    opaque = Image.new("RGBA", MASK_SIZE, (0, 0, 0, 255))
    for y in range(height):
        for x in range(width):
            pixel = output.getpixel((x, y))
            if not pixel[3]:
                neighbors = (
                    output.getpixel((sx, sy))
                    for sy in range(max(0, y - 1), min(height, y + 2))
                    for sx in range(max(0, x - 1), min(width, x + 2))
                )
                pixel = max(reversed(list(neighbors)), key=lambda rgba: rgba[3])
            opaque.putpixel((x, y), (*pixel[:3], 255))
    return opaque


def main():
    with Image.open(ASSETS / "AvatarSample_B-eyebrows-and-lashes.png") as source:
        if source.mode != "RGBA" or source.size != (1738, 309):
            raise ValueError("unexpected eyebrow and lash source")
        packed = eye_pixels(source).crop(FACE_DETAIL_CROP).convert("RGB")
    path = ASSETS / "AvatarSample_B-face-detail.png"
    packed.save(path, optimize=True)
    print(f"{path.name}: {packed.width} × {packed.height}, {path.stat().st_size:,} bytes")


if __name__ == "__main__":
    main()
