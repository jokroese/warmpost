"""Render once; the browser previews the very same monochrome pixels we print."""

import base64
import binascii
import io
import os
import warnings
from pathlib import Path

from PIL import Image, ImageDraw, ImageFont, ImageOps, UnidentifiedImageError

WIDTH = 384
MAX_ROWS = 1600
MAX_IMAGE_BYTES = 5 * 1024 * 1024
Image.MAX_IMAGE_PIXELS = 8_000_000


def font(size: int):
    candidates = [
        os.getenv("WARMPOST_FONT", ""),
        "/System/Library/Fonts/Supplemental/Arial.ttf",
        "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
    ]
    for candidate in candidates:
        if candidate and Path(candidate).is_file():
            return ImageFont.truetype(candidate, size)
    return ImageFont.load_default(size=size)


def render(text: str, name: str, image_data: str | None) -> bytes:
    text, name = text.strip(), " ".join(name.split())
    if not text and not image_data:
        raise ValueError("Write a note or add a photo first.")
    face = font(22)
    measure = ImageDraw.Draw(Image.new("L", (WIDTH, 1)))
    lines: list[str] = []
    # Wrap by measured pixels, including long words; never silently clip a line.
    for paragraph in text.split("\n") if text else []:
        line = ""
        for char in paragraph:
            if measure.textlength(line + char, font=face) > 344:
                split = line.rfind(" ")
                if split > 0:
                    lines.append(line[:split])
                    line = line[split + 1 :] + char
                else:
                    lines.append(line)
                    line = char
            else:
                line += char
        lines.append(line)
    photo = None
    if image_data:
        try:
            raw = base64.b64decode(image_data.split(",", 1)[-1], validate=True)
            if len(raw) > MAX_IMAGE_BYTES:
                raise ValueError("Choose a photo smaller than 5 MB.")
            with warnings.catch_warnings():
                warnings.simplefilter("error", Image.DecompressionBombWarning)
                with Image.open(io.BytesIO(raw)) as source:
                    if source.format not in {"JPEG", "PNG", "WEBP"}:
                        raise ValueError("Choose a JPEG, PNG or WebP photo.")
                    if source.width * source.height > 8_000_000:
                        raise ValueError("Choose a photo with at most 8 million pixels.")
                    oriented = ImageOps.exif_transpose(source).convert("RGBA")
                    background = Image.new("RGBA", oriented.size, "white")
                    background.alpha_composite(oriented)
                    photo = background.convert("L")
                    photo.thumbnail((344, 800), Image.Resampling.LANCZOS)
        except (
            binascii.Error,
            UnidentifiedImageError,
            OSError,
            Image.DecompressionBombWarning,
            Image.DecompressionBombError,
        ) as exc:
            raise ValueError("That photo could not be opened. Try a smaller JPEG or PNG.") from exc
    height = 48 + len(lines) * 29 + (photo.height + 24 if photo else 0)
    if name:
        height += 40
    if height > MAX_ROWS:
        raise ValueError("This post is too long for one strip. Please shorten your note.")
    canvas = Image.new("L", (WIDTH, height), "white")
    draw = ImageDraw.Draw(canvas)
    y = 24
    for line in lines:
        draw.text((20, y), line, font=face, fill=0)
        y += 29
    if photo:
        y += 12
        canvas.paste(photo, ((WIDTH - photo.width) // 2, y))
        y += photo.height + 12
    if name:
        # Name length is bounded by the API; reduce the size to fit if necessary.
        signature = f"— {name}"
        size = 18
        while size > 9 and draw.textlength(signature, font=font(size)) > 344:
            size -= 1
        draw.text((20, y + 10), signature, font=font(size), fill=0)
    output = io.BytesIO()
    canvas.convert("1", dither=Image.Dither.FLOYDSTEINBERG).save(output, format="PNG")
    return output.getvalue()
