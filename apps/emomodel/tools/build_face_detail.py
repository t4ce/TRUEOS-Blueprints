"""Pack the native eye overlays and UV-aligned face color from their source PNGs."""

from pathlib import Path

from PIL import Image, ImageFilter


ASSETS = Path(__file__).resolve().parents[1] / "assets"
EYE_SIZE = (435, 78)
FACE_SIZE = (128, 144)
SKIN_REFERENCE = (206, 167, 147)


def eye_pixels(source):
    """Area-filter straight alpha and extend RGB for the existing cutout mesh."""
    width, height = EYE_SIZE
    source_width, source_height = source.size
    source = source.load()
    output = Image.new("RGBA", EYE_SIZE)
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

    opaque = Image.new("RGBA", EYE_SIZE, (0, 0, 0, 255))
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


def smooth(t):
    t = min(1, max(0, t))
    return t * t * (3 - 2 * t)


def face_pixels(source):
    """Encode RGB gain with 128 as neutral skin, feathered around the face."""
    face = source.crop((0, 0, 2048, 2048)).resize(FACE_SIZE, Image.Resampling.LANCZOS)
    width, height = face.size
    for y in range(height):
        v = (y + 0.5) / height
        for x in range(width):
            u = (x + 0.5) / width
            r, g, b, a = face.getpixel((x, y))
            # Fade out at the hairline, ear islands, and neck seams.
            horizontal = smooth((0.39 - abs(u - 0.5)) / 0.21)
            vertical = smooth((v - 0.23) / 0.15) * smooth((0.94 - v) / 0.19)
            skin = smooth((r - b - 7) / 26) * smooth((r - 85) / 48)
            strength = 0.72 * horizontal * vertical * skin * (a / 255)
            # The reference RGB is already a lit skin tone. Give the source's
            # brightest central skin some headroom above neutral gain.
            luminance = 0.2126 * r + 0.7152 * g + 0.0722 * b
            center = smooth((0.35 - abs(u - 0.5)) / 0.24)
            highlight = 0.10 * center * smooth((luminance - 146) / 26)
            gains = (
                round(128 * (1 + strength * (min(1.14, max(0.64, channel / ref)) - 1 + highlight)))
                for channel, ref in zip((r, g, b), SKIN_REFERENCE, strict=True)
            )
            face.putpixel((x, y), (*gains, 255))
    return face.filter(ImageFilter.GaussianBlur(0.65))


def main():
    with Image.open(ASSETS / "AvatarSample_B-eyebrows-and-lashes.png") as source:
        if source.mode != "RGBA" or source.size != (1738, 309):
            raise ValueError("unexpected eyebrow and lash source")
        eye = eye_pixels(source)
    with Image.open(ASSETS / "AvatarSample_B-face-base-color-4096.png") as source:
        if source.mode != "RGBA" or source.size != (4096, 4096):
            raise ValueError("unexpected face color source")
        face = face_pixels(source)

    width, eye_height = EYE_SIZE
    packed = Image.new("RGB", (width, eye_height + FACE_SIZE[1]))
    packed.paste(eye.convert("RGB"), (0, 0))
    packed.paste(face.convert("RGB"), (0, eye_height))
    path = ASSETS / "AvatarSample_B-face-detail.png"
    packed.save(path, optimize=True)
    print(f"{path.name}: {packed.width} × {packed.height}, {path.stat().st_size:,} bytes")


if __name__ == "__main__":
    main()
