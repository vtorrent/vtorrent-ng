#!/usr/bin/env python3
"""Verify staged desktop torrent tools match the requested target, modes, and hashes."""
import argparse
import hashlib
import os
from pathlib import Path
import re
import stat
import struct
import subprocess
import sys

BINARIES = (
    "vtorrent-create-torrent",
    "vtorrent-tracker",
    "vtorrent-adopt-torrent",
)


def host_target():
    output = subprocess.check_output(["rustc", "-vV"], text=True)
    match = re.search(r"^host: (.+)$", output, re.M)
    if not match:
        raise SystemExit("error: could not determine host target from rustc -vV")
    return match.group(1).strip()


def sha256(path):
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for block in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(block)
    return digest.hexdigest()


def verify_format(path, data, target):
    arch = target.split("-", 1)[0]
    if "windows" in target:
        if data[:2] != b"MZ" or len(data) < 0x40:
            raise ValueError("not a PE executable")
        pe_offset = struct.unpack_from("<I", data, 0x3C)[0]
        if data[pe_offset : pe_offset + 4] != b"PE\0\0":
            raise ValueError("missing PE signature")
        machine = struct.unpack_from("<H", data, pe_offset + 4)[0]
        expected = {"x86_64": 0x8664, "aarch64": 0xAA64, "i686": 0x014C}.get(arch)
        if expected is None or machine != expected:
            raise ValueError(f"PE machine 0x{machine:04x} does not match {arch}")
        return "pe"
    if "apple-darwin" in target:
        if arch == "i686":
            if data[:4] != b"\xce\xfa\xed\xfe":
                raise ValueError("not a 32-bit little-endian Mach-O executable")
            cpu = struct.unpack_from("<I", data, 4)[0]
            if cpu != 7:
                raise ValueError(f"Mach-O cputype 0x{cpu:08x} does not match i686")
            return "macho"
        if data[:4] != b"\xcf\xfa\xed\xfe":
            raise ValueError("not a 64-bit little-endian Mach-O executable")
        cpu = struct.unpack_from("<I", data, 4)[0]
        expected = {"x86_64": 0x01000007, "aarch64": 0x0100000C}.get(arch)
        if expected is None or cpu != expected:
            raise ValueError(f"Mach-O cputype 0x{cpu:08x} does not match {arch}")
        return "macho"
    if "linux" in target:
        if data[:4] != b"\x7fELF" or len(data) < 20:
            raise ValueError("not an ELF executable")
        if data[5] != 1:
            raise ValueError("expected a little-endian ELF executable")
        expected = {
            "x86_64": (2, 62),
            "aarch64": (2, 183),
            "i686": (1, 3),
            "armv7": (1, 40),
            "arm": (1, 40),
            "riscv64gc": (2, 243),
        }.get(arch)
        if expected is None or (data[4], struct.unpack_from("<H", data, 18)[0]) != expected:
            machine = struct.unpack_from("<H", data, 18)[0]
            raise ValueError(f"ELF class/machine {data[4]}/{machine} does not match {arch}")
        return "elf"
    raise ValueError(f"unsupported target {target}")


def elf_sections(data, names):
    if data[:4] != b"\x7fELF" or len(data) < 0x40:
        raise ValueError("not an ELF executable")
    if data[4] != 2 or data[5] != 1:
        raise ValueError("expected a 64-bit little-endian ELF executable")
    shoff = struct.unpack_from("<Q", data, 0x28)[0]
    shentsize = struct.unpack_from("<H", data, 0x3A)[0]
    shnum = struct.unpack_from("<H", data, 0x3C)[0]
    shstrndx = struct.unpack_from("<H", data, 0x3E)[0]
    if shoff == 0 or shentsize < 64 or shnum == 0 or shstrndx >= shnum:
        raise ValueError("missing ELF section table")
    if shoff + shnum * shentsize > len(data):
        raise ValueError("truncated ELF section table")
    str_header = shoff + shstrndx * shentsize
    str_offset = struct.unpack_from("<Q", data, str_header + 0x18)[0]
    str_size = struct.unpack_from("<Q", data, str_header + 0x20)[0]
    if str_offset + str_size > len(data):
        raise ValueError("truncated ELF section string table")
    strtab = data[str_offset : str_offset + str_size]
    found = {}
    for index in range(shnum):
        offset = shoff + index * shentsize
        name_offset = struct.unpack_from("<I", data, offset)[0]
        section_type = struct.unpack_from("<I", data, offset + 4)[0]
        section_offset = struct.unpack_from("<Q", data, offset + 0x18)[0]
        section_size = struct.unpack_from("<Q", data, offset + 0x20)[0]
        if name_offset >= len(strtab):
            continue
        end = strtab.find(b"\0", name_offset)
        name = strtab[name_offset : end if end >= 0 else len(strtab)].decode(
            "ascii", "replace"
        )
        if name not in names:
            continue
        if section_type == 8:
            raise ValueError(f"ELF section {name} has no file data")
        if section_offset + section_size > len(data):
            raise ValueError(f"truncated ELF section {name}")
        found[name] = data[section_offset : section_offset + section_size]
    missing = [name for name in names if name not in found]
    if missing:
        raise ValueError(f"missing ELF sections: {', '.join(missing)}")
    return found


def match_elf_sections(target, staged, packaged, packaged_path):
    if "linux" not in target:
        raise ValueError("--match-elf only supports Linux ELF targets")
    if packaged_path.is_symlink() or not packaged_path.is_file():
        raise ValueError(f"compare file missing: {packaged_path}")
    packaged_data = packaged_path.read_bytes()
    verify_format(packaged_path, packaged_data, target)
    if (stat.S_IMODE(packaged_path.stat().st_mode) & 0o111) != 0o111:
        raise ValueError(f"packaged tool is not executable: {packaged_path}")
    names = (".text", ".rodata", ".note.gnu.build-id")
    staged_sections = elf_sections(staged, names)
    packaged_sections = elf_sections(packaged_data, names)
    for name in names:
        if staged_sections[name] != packaged_sections[name]:
            raise ValueError(f"ELF section {name} differs from staged binary")
    print(
        f"matched {packaged_path.name} target={target} "
        f"sections=.text,.rodata,.note.gnu.build-id "
        f"staged-sha256={hashlib.sha256(staged).hexdigest()} "
        f"packaged-sha256={hashlib.sha256(packaged_data).hexdigest()}"
    )


def verify_directory(directory, target, compare, match_elf):
    if not target:
        target = host_target()
    windows = "windows" in target
    extension = ".exe" if windows else ""
    errors = []
    for name in BINARIES:
        path = directory / f"{name}{extension}"
        try:
            if path.is_symlink() or not path.is_file():
                raise ValueError("missing regular file or symlink")
            metadata = path.stat()
            mode = stat.S_IMODE(metadata.st_mode)
            if not windows and (mode & 0o111) != 0o111:
                raise ValueError(f"not executable (mode {mode:o})")
            data = path.read_bytes()
            kind = verify_format(path, data, target)
            digest = hashlib.sha256(data).hexdigest()
            if compare is not None:
                other = compare / path.name
                if other.is_symlink() or not other.is_file():
                    raise ValueError(f"compare file missing: {other}")
                if sha256(other) != digest:
                    raise ValueError(f"sha256 differs from {other}")
            if match_elf is not None:
                match_elf_sections(target, data, match_elf / path.name, match_elf / path.name)
            print(
                f"verified {path.name} target={target} format={kind} "
                f"mode={mode:o} sha256={digest} size={metadata.st_size}"
            )
        except Exception as error:
            errors.append(f"{path}: {error}")
    if errors:
        for error in errors:
            print(f"error: {error}", file=sys.stderr)
        return 1
    return 0


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--dir", required=True, type=Path)
    parser.add_argument("--target")
    group = parser.add_mutually_exclusive_group()
    group.add_argument("--match", type=Path)
    group.add_argument(
        "--match-elf",
        type=Path,
        help="compare ELF build-id/.text/.rodata with packaged AppImage tools",
    )
    args = parser.parse_args()
    if not args.dir.is_dir():
        parser.error(f"directory not found: {args.dir}")
    for path in (args.match, args.match_elf):
        if path is not None and not path.is_dir():
            parser.error(f"compare directory not found: {path}")
    return verify_directory(args.dir, args.target, args.match, args.match_elf)


if __name__ == "__main__":
    raise SystemExit(main())
