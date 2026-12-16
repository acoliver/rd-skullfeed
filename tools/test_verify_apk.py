"""Synthetic tests for APK ABI and 16 KiB ELF validation."""
import struct
import tempfile
import unittest
import zipfile
from pathlib import Path

import verify_apk


def make_elf(*, alignment=0x4000, offset=0, virtual_address=0x4000):
    ident = b"\x7fELF" + bytes((2, 1, 1, 0, 0)) + bytes(7)
    header = ident + struct.pack(
        "<HHIQQQIHHHHHH", 3, 183, 1, 0, 64, 0, 0, 64, 56, 1, 0, 0, 0
    )
    program_header = struct.pack(
        "<IIQQQQQQ", 1, 5, offset, virtual_address, virtual_address, 1, 1, alignment
    )
    return header + program_header


class ApkContentTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)

    def apk(self, native_files):
        path = self.root / "synthetic.apk"
        with zipfile.ZipFile(path, "w") as archive:
            for name, content in native_files.items():
                archive.writestr(name, content)
        return path

    def valid_files(self, abi="arm64-v8a"):
        return {
            f"lib/{abi}/libskullfeed_android.so": make_elf(),
            f"lib/{abi}/libc++_shared.so": make_elf(),
        }

    def verify(self, native_files, abi="arm64-v8a"):
        verify_apk.verify_apk_contents(self.apk(native_files), abi)

    def test_expected_abi_and_required_libraries_with_aligned_elfs_pass(self):
        self.verify(self.valid_files())

    def test_arm64_elf_in_x86_directory_fails(self):
        with self.assertRaisesRegex(verify_apk.VerificationError, "ELF architecture"):
            self.verify(self.valid_files("x86_64"), "x86_64")

    def test_missing_required_library_fails(self):
        files = self.valid_files()
        del files["lib/arm64-v8a/libc++_shared.so"]
        with self.assertRaisesRegex(verify_apk.VerificationError, "missing required"):
            self.verify(files)

    def test_native_library_for_a_different_abi_fails(self):
        files = self.valid_files()
        files["lib/x86_64/libextra.so"] = make_elf()
        with self.assertRaisesRegex(verify_apk.VerificationError, "unexpected ABI"):
            self.verify(files)

    def test_pt_load_alignment_smaller_than_sixteen_kib_fails(self):
        files = self.valid_files()
        files["lib/arm64-v8a/libskullfeed_android.so"] = make_elf(alignment=0x1000)
        with self.assertRaisesRegex(verify_apk.VerificationError, "16 KiB"):
            self.verify(files)

    def test_pt_load_alignment_must_be_power_of_two(self):
        files = self.valid_files()
        files["lib/arm64-v8a/libskullfeed_android.so"] = make_elf(alignment=0x5000)
        with self.assertRaisesRegex(verify_apk.VerificationError, "power of two"):
            self.verify(files)

    def test_pt_load_offset_and_virtual_address_must_be_congruent(self):
        files = self.valid_files()
        files["lib/arm64-v8a/libskullfeed_android.so"] = make_elf(virtual_address=0x4100)
        with self.assertRaisesRegex(verify_apk.VerificationError, "congruent"):
            self.verify(files)

    def test_malformed_elf_fails_closed(self):
        files = self.valid_files()
        files["lib/arm64-v8a/libskullfeed_android.so"] = b"not an ELF"
        with self.assertRaisesRegex(verify_apk.VerificationError, "ELF"):
            self.verify(files)

    def test_unsupported_expected_abi_fails(self):
        with self.assertRaisesRegex(verify_apk.VerificationError, "unsupported ABI"):
            self.verify(self.valid_files(), "armeabi-v7a")

    def test_build_tools_36_checks_run_zipalign_and_apksigner(self):
        tools = self.root / "build-tools" / "36.0.0"
        tools.mkdir(parents=True)
        for name in ("zipalign", "apksigner"):
            tool = tools / name
            tool.touch()
            tool.chmod(0o755)
        commands = []

        def run(command, *, check):
            commands.append(command)
            self.assertTrue(check)

        apk = self.apk(self.valid_files())
        verify_apk.verify_apk(apk, "arm64-v8a", tools, run=run)

        self.assertEqual(commands, [
            [str(tools / "zipalign"), "-c", "-P", "16", "4", str(apk)],
            [str(tools / "apksigner"), "verify", str(apk)],
        ])


if __name__ == "__main__":
    unittest.main()
