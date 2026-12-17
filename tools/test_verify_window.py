#!/usr/bin/env python3
"""Unit tests for decoding the native window evidence format."""
import struct
import tempfile
import unittest
import zlib
from pathlib import Path

from verify_window import SKIPPED_CARD_TITLE, assert_text, pointer_button_center
from xwd_image import decode_xwd, frame_difference, write_png


def make_xwd(path, pixels, width=2, height=1):
    title = b"test\0"
    header_size = 100 + len(title)
    header = (
        header_size, 7, 2, 24, width, height, 0, 0, 32, 0, 32, 32,
        width * 4, 4, 0x00FF0000, 0x0000FF00, 0x000000FF, 8, 256, 0,
        width, height, 0, 0, 0,
    )
    path.write_bytes(struct.pack(">25I", *header) + title + pixels)


def png_chunks(data):
    offset = 8
    while offset < len(data):
        length = struct.unpack_from(">I", data, offset)[0]
        kind = data[offset + 4:offset + 8]
        payload = data[offset + 8:offset + 8 + length]
        crc = struct.unpack_from(">I", data, offset + 8 + length)[0]
        yield kind, payload, crc
        offset += 12 + length


class XwdDecodeTests(unittest.TestCase):
    def test_decodes_little_endian_truecolor_pixels(self):
        with tempfile.TemporaryDirectory() as directory:
            source = Path(directory) / "frame.xwd"
            pixels = struct.pack("<II", 0x00FF0000, 0x0000FF00)
            make_xwd(source, pixels)

            frame = decode_xwd(source)

        self.assertEqual((frame.width, frame.height), (2, 1))
        self.assertEqual(frame.rgb, bytes((255, 0, 0, 0, 255, 0)))

    def test_decodes_big_endian_pixels_and_row_padding(self):
        with tempfile.TemporaryDirectory() as directory:
            source = Path(directory) / "frame.xwd"
            title = b"test\0"
            header = (
                100 + len(title), 7, 2, 24, 1, 1, 0, 1, 32, 0, 32, 32,
                8, 4, 0x00FF0000, 0x0000FF00, 0x000000FF, 8, 256, 0,
                1, 1, 0, 0, 0,
            )
            source.write_bytes(struct.pack(">25I", *header) + title
                               + struct.pack(">II", 0x000000FF, 0xFFFFFFFF))

            frame = decode_xwd(source)

        self.assertEqual(frame.rgb, bytes((0, 0, 255)))

    def test_rejects_truncated_capture(self):
        with tempfile.TemporaryDirectory() as directory:
            source = Path(directory) / "frame.xwd"
            source.write_bytes(b"not an XWD capture")

            with self.assertRaisesRegex(ValueError, "truncated XWD header"):
                decode_xwd(source)

    def test_rejects_truncated_pixel_data(self):
        with tempfile.TemporaryDirectory() as directory:
            source = Path(directory) / "frame.xwd"
            pixel = struct.pack("<I", 0x00FFFFFF)
            make_xwd(source, pixel[:2])

            with self.assertRaisesRegex(ValueError, "truncated XWD pixel data"):
                decode_xwd(source)


class FrameEvidenceTests(unittest.TestCase):
    def test_difference_ratio_counts_changed_pixels(self):
        black = decode_xwd_from_pixels(bytes((0, 0, 0, 0, 0, 0)))
        one_white = decode_xwd_from_pixels(bytes((255, 255, 255, 0, 0, 0)))

        self.assertEqual(frame_difference(black, black), 0.0)
        self.assertEqual(frame_difference(black, one_white), 0.5)

    def test_writes_a_valid_rgb_png(self):
        with tempfile.TemporaryDirectory() as directory:
            source = Path(directory) / "frame.xwd"
            output = Path(directory) / "frame.png"
            make_xwd(source, struct.pack("<II", 0x00FF0000, 0x0000FF00))

            write_png(decode_xwd(source), output)
            data = output.read_bytes()

        self.assertEqual(data[:8], b"\x89PNG\r\n\x1a\n")
        chunks = list(png_chunks(data))
        self.assertEqual([kind for kind, _, _ in chunks], [b"IHDR", b"IDAT", b"IEND"])
        header = chunks[0][1]
        self.assertEqual(struct.unpack(">IIBBBBB", header), (2, 1, 8, 2, 0, 0, 0))
        scanline = zlib.decompress(chunks[1][1])
        self.assertEqual(scanline, bytes((0, 255, 0, 0, 0, 255, 0)))
        for kind, payload, crc in chunks:
            self.assertEqual(crc, zlib.crc32(kind + payload) & 0xFFFFFFFF)


class OcrAssertionTests(unittest.TestCase):
    def test_matches_expected_text_independent_of_ocr_spacing_and_punctuation(self):
        assert_text("deck", "CARD 2 OF 6 / 5INDECK", "card 2", "5 in deck")

    def test_matches_card_title_when_ocr_misses_the_author_surname(self):
        text = ("CARD 3 OF 6 / 4INDECK The Man Who Mistook His Wife for a Hat - "
                "Oliver A patient can describe a series of curves and colors")
        assert_text("deck", text, SKIPPED_CARD_TITLE)

    def test_missing_visible_text_fails(self):
        with self.assertRaisesRegex(ValueError, "did not render expected text"):
            assert_text("deck", "a black window", "cadillac desert")


class PointerTargetTests(unittest.TestCase):
    def test_pointer_smoke_targets_match_deck_and_rail_layout_anchors(self):
        self.assertEqual(pointer_button_center(1400, 900, "SKIP"), (875, 711))
        self.assertEqual(pointer_button_center(1400, 900, "UNDO"), (178, 783))
        self.assertEqual(pointer_button_center(1400, 900, "OPEN"), (588, 711))

    def test_rejects_unknown_pointer_smoke_target(self):
        with self.assertRaisesRegex(ValueError, "no pointer smoke target"):
            pointer_button_center(1400, 900, "SAVE")

    def test_rejects_invalid_window_size(self):
        with self.assertRaisesRegex(ValueError, "invalid native window size"):
            pointer_button_center(0, 900, "OPEN")


def decode_xwd_from_pixels(rgb):
    from xwd_image import XwdFrame

    return XwdFrame(width=len(rgb) // 3, height=1, rgb=rgb)


if __name__ == "__main__":
    unittest.main()
