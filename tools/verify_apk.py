#!/usr/bin/env python3
"""Fail-closed checks for a single-ABI Skullfeed Android APK."""
import argparse
import os
from pathlib import Path
import struct
import subprocess
import sys
import zipfile


SUPPORTED_ABIS = {"arm64-v8a", "x86_64"}
REQUIRED_LIBRARIES = {"libc++_shared.so", "libskullfeed_android.so"}
PAGE_SIZE = 16 * 1024
BUILD_TOOLS_VERSION = "36.0.0"


class VerificationError(Exception):
    """The APK is malformed or does not satisfy the native packaging checks."""


def _unpack_elf_header(contents, name):
    if len(contents) < 16 or contents[:4] != b"\x7fELF":
        raise VerificationError(f"{name}: not a valid ELF file")

    elf_class = contents[4]
    data_encoding = contents[5]
    if elf_class not in (1, 2) or data_encoding not in (1, 2) or contents[6] != 1:
        raise VerificationError(f"{name}: unsupported or malformed ELF identification")

    endian = "<" if data_encoding == 1 else ">"
    if elf_class == 2:
        header_format = endian + "HHIQQQIHHHHHH"
        program_format = endian + "IIQQQQQQ"
        expected_header_size = 64
    else:
        header_format = endian + "HHIIIIIHHHHHH"
        program_format = endian + "IIIIIIII"
        expected_header_size = 52

    header_size = struct.calcsize(header_format)
    if len(contents) < 16 + header_size:
        raise VerificationError(f"{name}: truncated ELF header")
    fields = struct.unpack_from(header_format, contents, 16)
    program_offset = fields[4]
    elf_header_size = fields[7]
    program_entry_size = fields[8]
    program_count = fields[9]
    expected_program_size = struct.calcsize(program_format)
    if (elf_header_size < expected_header_size or program_count == 0 or
            program_entry_size < expected_program_size):
        raise VerificationError(f"{name}: malformed ELF program-header table")
    program_end = program_offset + program_entry_size * program_count
    if program_offset < elf_header_size or program_end > len(contents):
        raise VerificationError(f"{name}: truncated ELF program-header table")

    return program_offset, program_entry_size, program_count, program_format


def validate_elf_load_segments(contents, name):
    """Require every ELF PT_LOAD segment to be valid for 16 KiB pages."""
    program_offset, entry_size, count, program_format = _unpack_elf_header(contents, name)
    elf_class = contents[4]
    load_segments = 0

    for index in range(count):
        offset = program_offset + index * entry_size
        fields = struct.unpack_from(program_format, contents, offset)
        if elf_class == 2:
            segment_type, _, file_offset, virtual_address = fields[:4]
            alignment = fields[7]
        else:
            segment_type, file_offset, virtual_address = fields[:3]
            alignment = fields[7]
        if segment_type != 1:
            continue

        load_segments += 1
        if alignment < PAGE_SIZE:
            raise VerificationError(
                f"{name}: PT_LOAD #{index} alignment {alignment:#x} is smaller than 16 KiB"
            )
        if alignment & (alignment - 1):
            raise VerificationError(
                f"{name}: PT_LOAD #{index} alignment {alignment:#x} is not a power of two"
            )
        if file_offset % alignment != virtual_address % alignment:
            raise VerificationError(
                f"{name}: PT_LOAD #{index} file offset and virtual address are not congruent"
            )

    if load_segments == 0:
        raise VerificationError(f"{name}: ELF has no PT_LOAD segments")


def verify_apk_contents(apk_path, expected_abi):
    """Check the APK's native ABI, required libraries, and ELF load segments."""
    apk_path = Path(apk_path)
    if expected_abi not in SUPPORTED_ABIS:
        raise VerificationError(f"unsupported ABI: {expected_abi}")
    if not apk_path.is_file():
        raise VerificationError(f"APK does not exist: {apk_path}")

    try:
        with zipfile.ZipFile(apk_path) as archive:
            native_entries = {}
            for info in archive.infolist():
                name = info.filename
                if not name.startswith("lib/") or not name.endswith(".so"):
                    continue
                parts = name.split("/")
                if len(parts) != 3 or not parts[1] or not parts[2]:
                    raise VerificationError(f"malformed native library path: {name}")
                if name in native_entries:
                    raise VerificationError(f"duplicate native library entry: {name}")
                native_entries[name] = (parts[1], parts[2], info)

            if not native_entries:
                raise VerificationError("APK contains no native libraries")
            unexpected_abis = sorted({abi for abi, _, _ in native_entries.values()
                                      if abi != expected_abi})
            if unexpected_abis:
                raise VerificationError(
                    f"APK contains unexpected ABI(s): {', '.join(unexpected_abis)}"
                )

            found_libraries = {library for _, library, _ in native_entries.values()}
            missing_libraries = sorted(REQUIRED_LIBRARIES - found_libraries)
            if missing_libraries:
                raise VerificationError(
                    f"APK is missing required {expected_abi} library/libraries: "
                    f"{', '.join(missing_libraries)}"
                )

            for name, (_, _, info) in native_entries.items():
                try:
                    contents = archive.read(info)
                except (RuntimeError, zipfile.BadZipFile) as error:
                    raise VerificationError(f"cannot read native library {name}: {error}") from error
                validate_elf_load_segments(contents, name)
                machine = {"arm64-v8a": 183, "x86_64": 62}[expected_abi]
                if (contents[4:6] != b"\x02\x01" or
                        struct.unpack_from("<HH", contents, 16) != (3, machine)):
                    raise VerificationError(f"{name}: ELF architecture does not match {expected_abi}")
    except zipfile.BadZipFile as error:
        raise VerificationError(f"invalid APK ZIP archive: {error}") from error
    except OSError as error:
        raise VerificationError(f"cannot read APK {apk_path}: {error}") from error


def verify_apk(apk_path, expected_abi, build_tools_dir, *, run=subprocess.run):
    """Run APK-content, Build Tools 36 zip alignment, and signature checks."""
    verify_apk_contents(apk_path, expected_abi)
    build_tools_dir = Path(build_tools_dir)
    if build_tools_dir.name != BUILD_TOOLS_VERSION or not build_tools_dir.is_dir():
        raise VerificationError(
            f"Android Build Tools {BUILD_TOOLS_VERSION} not found: {build_tools_dir}"
        )

    zipalign = build_tools_dir / "zipalign"
    apksigner = build_tools_dir / "apksigner"
    for tool in (zipalign, apksigner):
        if not tool.is_file() or not os.access(tool, os.X_OK):
            raise VerificationError(f"Android Build Tools executable not found: {tool}")

    commands = [
        [str(zipalign), "-c", "-P", "16", "4", str(apk_path)],
        [str(apksigner), "verify", str(apk_path)],
    ]
    for command in commands:
        try:
            run(command, check=True)
        except (OSError, subprocess.CalledProcessError) as error:
            raise VerificationError(
                f"Android Build Tools check failed ({command[0]}): {error}"
            ) from error


def build_tools_from_environment():
    android_home = os.environ.get("ANDROID_HOME") or os.environ.get("ANDROID_SDK_ROOT")
    if not android_home:
        raise VerificationError("ANDROID_HOME or ANDROID_SDK_ROOT must identify the Android SDK")
    return Path(android_home) / "build-tools" / BUILD_TOOLS_VERSION


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--apk", type=Path, required=True)
    parser.add_argument("--abi", required=True, choices=sorted(SUPPORTED_ABIS))
    args = parser.parse_args(argv)

    try:
        verify_apk(args.apk, args.abi, build_tools_from_environment())
    except VerificationError as error:
        print(f"APK verification failed: {error}", file=sys.stderr)
        return 1

    print(f"Verified {args.apk} for {args.abi}: required libraries, 16 KiB PT_LOAD, zipalign, apksigner")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
