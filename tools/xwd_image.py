#!/usr/bin/env python3
"""Decode XWD window captures and write dependency-free PNG evidence."""
from __future__ import annotations

from dataclasses import dataclass
from pathlib import Path
import struct
import zlib


@dataclass(frozen=True)
class XwdFrame:
    width: int
    height: int
    rgb: bytes


def decode_xwd(path: Path) -> XwdFrame:
    """Decode a ZPixmap XWD truecolor frame without relying on image libraries."""
    data = path.read_bytes()
    if len(data) < 100:
        raise ValueError(f"truncated XWD header: {path}")

    header = struct.unpack_from(">25I", data)
    (header_size, version, image_format, depth, width, height, _, byte_order,
     _, _, _, bits_per_pixel, bytes_per_line, _, red_mask, green_mask,
     blue_mask, _, _, color_count, *_) = header
    if version != 7 or image_format != 2:
        raise ValueError("XWD capture must use version 7 ZPixmap format")
    if header_size < 100 or header_size > len(data):
        raise ValueError("invalid XWD header size")
    if not width or not height or width * height > 100_000_000:
        raise ValueError("invalid XWD frame dimensions")
    if depth < 1 or depth > bits_per_pixel or bits_per_pixel not in (8, 16, 24, 32):
        raise ValueError("unsupported XWD pixel format")
    if byte_order not in (0, 1):
        raise ValueError("unsupported XWD byte order")

    pixel_size = (bits_per_pixel + 7) // 8
    if bytes_per_line < width * pixel_size:
        raise ValueError("invalid XWD scanline size")
    masks = (red_mask, green_mask, blue_mask)
    pixel_mask = (1 << bits_per_pixel) - 1
    if any(mask == 0 or mask & ~pixel_mask for mask in masks):
        raise ValueError("invalid XWD truecolor masks")
    if red_mask & green_mask or red_mask & blue_mask or green_mask & blue_mask:
        raise ValueError("overlapping XWD truecolor masks")

    pixel_offset = header_size + color_count * 12
    required_size = pixel_offset + bytes_per_line * height
    if required_size > len(data):
        raise ValueError(f"truncated XWD pixel data: {path}")

    endian = "little" if byte_order == 0 else "big"
    shifts = tuple((mask & -mask).bit_length() - 1 for mask in masks)
    maxima = tuple(mask >> shift for mask, shift in zip(masks, shifts))
    rgb = bytearray(width * height * 3)
    output = memoryview(rgb)
    byte_aligned = all(shift % 8 == 0 and maximum == 255
                       for shift, maximum in zip(shifts, maxima))
    for row_index in range(height):
        row_start = pixel_offset + row_index * bytes_per_line
        row = memoryview(data)[row_start:row_start + width * pixel_size]
        output_start = row_index * width * 3
        if byte_aligned:
            byte_offsets = tuple(
                shift // 8 if byte_order == 0 else pixel_size - 1 - shift // 8
                for shift in shifts
            )
            for channel, byte_offset in enumerate(byte_offsets):
                output[output_start + channel:output_start + width * 3:3] = \
                    row[byte_offset:width * pixel_size:pixel_size]
            continue

        format_code = {1: "B", 2: "H", 4: "I"}.get(pixel_size)
        if format_code is not None:
            pixels = struct.iter_unpack(endian_prefix(endian) + format_code, row)
            values = (pixel[0] for pixel in pixels)
        else:
            values = (
                int.from_bytes(row[index:index + 3], endian)
                for index in range(0, len(row), 3)
            )
        output_offset = output_start
        for pixel in values:
            for mask, shift, maximum in zip(masks, shifts, maxima):
                component = (pixel & mask) >> shift
                rgb[output_offset] = (component * 255 + maximum // 2) // maximum
                output_offset += 1
    return XwdFrame(width, height, bytes(rgb))


def endian_prefix(endian: str) -> str:
    return "<" if endian == "little" else ">"


def frame_difference(first: XwdFrame, second: XwdFrame, threshold: int = 24) -> float:
    """Return the proportion of pixels whose RGB channels visibly differ."""
    if (first.width, first.height) != (second.width, second.height):
        raise ValueError("cannot compare frames with different dimensions")
    changed = 0
    for offset in range(0, len(first.rgb), 3):
        if any(abs(first.rgb[offset + channel] - second.rgb[offset + channel]) > threshold
               for channel in range(3)):
            changed += 1
    return changed / (first.width * first.height)


def write_png(frame: XwdFrame, path: Path) -> None:
    """Write an RGB PNG using only the Python standard library."""
    scanline_size = frame.width * 3
    scanlines = b"".join(
        b"\0" + frame.rgb[row:row + scanline_size]
        for row in range(0, len(frame.rgb), scanline_size)
    )
    header = struct.pack(">IIBBBBB", frame.width, frame.height, 8, 2, 0, 0, 0)
    path.write_bytes(
        b"\x89PNG\r\n\x1a\n"
        + _png_chunk(b"IHDR", header)
        + _png_chunk(b"IDAT", zlib.compress(scanlines, level=6))
        + _png_chunk(b"IEND", b"")
    )


def _png_chunk(kind: bytes, payload: bytes) -> bytes:
    return (struct.pack(">I", len(payload)) + kind + payload
            + struct.pack(">I", zlib.crc32(kind + payload) & 0xFFFFFFFF))
