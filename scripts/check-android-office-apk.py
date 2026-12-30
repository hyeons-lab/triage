#!/usr/bin/env python3
"""Fail unless an Android APK contains a loadable 3D office library.

The release client loads libtriage_office_wgpu.so from jniLibs. A build that
forgets scripts/build-office-wgpu.sh --android still succeeds and the office
falls back to 2D. This check reads the APK that would be installed and
requires, for every shipped ABI:

- the shared library is present
- every PT_LOAD segment is aligned to at least 16 KB (Play's page-size rule)
- every Office3DNative external method has a defined JNI export

Usage:
  scripts/check-android-office-apk.py path/to/app-release.apk
  scripts/check-android-office-apk.py --self-test
"""

from __future__ import annotations

import io
import struct
import sys
import zipfile
from pathlib import Path

ABIS = ("arm64-v8a", "armeabi-v7a", "x86_64")
MIN_LOAD_ALIGN = 16 * 1024
JNI_PREFIX = "Java_com_hyeonslab_triage_1client_Office3DNative_"
KOTLIN_RELATIVE = Path(
    "flutter/triage_client/android/app/src/main/kotlin/com/hyeonslab/triage_client/Office3DTexturePlugin.kt"
)

ELF_MAGIC = b"\x7fELF"
PT_LOAD = 1
SHT_SYMTAB = 2
SHT_DYNSYM = 11
SHT_STRTAB = 3
SHN_UNDEF = 0


def repo_root() -> Path:
    return Path(__file__).resolve().parents[1]


def jni_symbols(kotlin_text: str) -> list[str]:
    names: list[str] = []
    for line in kotlin_text.splitlines():
        stripped = line.strip()
        if not stripped.startswith("external fun native"):
            continue
        name = stripped.removeprefix("external fun ").split("(", 1)[0].strip()
        if not name.startswith("native"):
            continue
        names.append(f"{JNI_PREFIX}{name}")
    if not names:
        raise ValueError("Office3DTexturePlugin.kt declares no external native methods")
    return names


def _u16(blob: bytes, offset: int) -> int:
    return struct.unpack_from("<H", blob, offset)[0]


def _u32(blob: bytes, offset: int) -> int:
    return struct.unpack_from("<I", blob, offset)[0]


def _u64(blob: bytes, offset: int) -> int:
    return struct.unpack_from("<Q", blob, offset)[0]


def _need(blob: bytes, offset: int, size: int, what: str) -> None:
    if offset < 0 or size < 0 or offset + size > len(blob):
        raise ValueError(f"{what} extends past the end of the ELF file")


def defined_symbols(blob: bytes) -> set[str]:
    if len(blob) < 64 or blob[:4] != ELF_MAGIC:
        raise ValueError("not an ELF shared library")
    elf_class = blob[4]
    if blob[5] != 1:
        raise ValueError("ELF is not little-endian")
    if elf_class == 2:
        header = 64
        _need(blob, 0, header, "ELF64 header")
        phoff = _u64(blob, 32)
        shoff = _u64(blob, 40)
        phentsize = _u16(blob, 54)
        phnum = _u16(blob, 56)
        shentsize = _u16(blob, 58)
        shnum = _u16(blob, 60)
        phdr_align_off = 48
        sym_size = 24
        sym_name_off = 0
        sym_shndx_off = 6
    elif elf_class == 1:
        header = 52
        _need(blob, 0, header, "ELF32 header")
        phoff = _u32(blob, 28)
        shoff = _u32(blob, 32)
        phentsize = _u16(blob, 42)
        phnum = _u16(blob, 44)
        shentsize = _u16(blob, 46)
        shnum = _u16(blob, 48)
        phdr_align_off = 28
        sym_size = 16
        sym_name_off = 0
        sym_shndx_off = 14
    else:
        raise ValueError(f"unknown ELF class {elf_class}")

    if phnum == 0:
        raise ValueError("ELF has no program headers")
    load_aligns: list[int] = []
    for index in range(phnum):
        off = phoff + index * phentsize
        _need(blob, off, phentsize, "program header")
        if _u32(blob, off) != PT_LOAD:
            continue
        if elf_class == 2:
            align = _u64(blob, off + phdr_align_off)
        else:
            align = _u32(blob, off + phdr_align_off)
        load_aligns.append(align)
    if not load_aligns:
        raise ValueError("ELF has no PT_LOAD segment")
    if any(align < MIN_LOAD_ALIGN for align in load_aligns):
        raise ValueError(
            f"PT_LOAD alignment {min(load_aligns)} is below {MIN_LOAD_ALIGN}"
        )

    if shnum == 0:
        raise ValueError("ELF has no section headers")
    sections: list[tuple[int, int, int, int, int]] = []
    for index in range(shnum):
        off = shoff + index * shentsize
        _need(blob, off, shentsize, "section header")
        sh_type = _u32(blob, off + 4)
        if elf_class == 2:
            sh_offset = _u64(blob, off + 24)
            sh_size = _u64(blob, off + 32)
            sh_link = _u32(blob, off + 40)
            sh_entsize = _u64(blob, off + 56)
        else:
            sh_offset = _u32(blob, off + 16)
            sh_size = _u32(blob, off + 20)
            sh_link = _u32(blob, off + 24)
            sh_entsize = _u32(blob, off + 36)
        sections.append((sh_type, sh_offset, sh_size, sh_link, sh_entsize))

    names: set[str] = set()
    for sh_type, sh_offset, sh_size, sh_link, sh_entsize in sections:
        if sh_type not in (SHT_DYNSYM, SHT_SYMTAB):
            continue
        if sh_link >= len(sections) or sections[sh_link][0] != SHT_STRTAB:
            raise ValueError("symbol table is missing its string table")
        _, str_off, str_size, _, _ = sections[sh_link]
        _need(blob, str_off, str_size, "string table")
        step = sh_entsize or sym_size
        if step < sym_size:
            raise ValueError("symbol entry is smaller than the ELF symbol record")
        count = sh_size // step
        for index in range(count):
            sym_off = sh_offset + index * step
            _need(blob, sym_off, sym_size, "symbol")
            if elf_class == 2:
                st_name = _u32(blob, sym_off + sym_name_off)
                st_shndx = _u16(blob, sym_off + sym_shndx_off)
            else:
                st_name = _u32(blob, sym_off + sym_name_off)
                st_shndx = _u16(blob, sym_off + sym_shndx_off)
            if st_shndx == SHN_UNDEF or st_name == 0:
                continue
            end = blob.find(b"\x00", str_off + st_name, str_off + str_size)
            if end < 0:
                raise ValueError("symbol name is not NUL-terminated")
            names.add(blob[str_off + st_name : end].decode("utf-8", "replace"))
    return names


def library_errors(blob: bytes, label: str, required: list[str]) -> list[str]:
    try:
        present = defined_symbols(blob)
    except ValueError as error:
        return [f"{label}: {error}"]
    missing = [name for name in required if name not in present]
    if not missing:
        return []
    short = ", ".join(name.removeprefix(JNI_PREFIX) for name in missing)
    return [f"{label}: missing JNI exports: {short}"]


def apk_errors(apk_bytes: bytes, required: list[str]) -> list[str]:
    try:
        archive = zipfile.ZipFile(io.BytesIO(apk_bytes))
    except zipfile.BadZipFile:
        return ["APK is not a zip archive"]
    errors: list[str] = []
    with archive:
        names = set(archive.namelist())
        for abi in ABIS:
            entry = f"lib/{abi}/libtriage_office_wgpu.so"
            if entry not in names:
                errors.append(f"missing {entry}")
                continue
            errors.extend(library_errors(archive.read(entry), entry, required))
    return errors


def check_apk(path: Path, kotlin_text: str) -> list[str]:
    return apk_errors(path.read_bytes(), jni_symbols(kotlin_text))


def _elf(class_64: bool, names: list[str], align: int) -> bytes:
    if class_64:
        ehdr_size, phdr_size, shdr_size, sym_size = 64, 56, 64, 24
    else:
        ehdr_size, phdr_size, shdr_size, sym_size = 52, 32, 40, 16
    dynstr = bytearray(b"\x00")
    offsets = []
    for name in names:
        offsets.append(len(dynstr))
        dynstr.extend(name.encode("utf-8") + b"\x00")
    shstr = b"\x00.dynsym\x00.dynstr\x00.shstrtab\x00"
    sym = bytearray(sym_size)  # first entry is the null symbol
    for name_off in offsets:
        if class_64:
            record = struct.pack("<IBBHQQ", name_off, 0x12, 0, 1, 0, 0)
        else:
            record = struct.pack("<IIIBBH",  name_off, 0, 0, 0x12, 0, 1)
        sym.extend(record)

    phoff = ehdr_size
    sym_off = phoff + phdr_size
    str_off = sym_off + len(sym)
    shstr_off = str_off + len(dynstr)
    shoff = shstr_off + len(shstr)
    total = shoff + 4 * shdr_size
    blob = bytearray(total)

    def put(offset: int, data: bytes) -> None:
        blob[offset : offset + len(data)] = data

    if class_64:
        put(
            0,
            struct.pack(
                "<16sHHIQQQIHHHHHH",
                ELF_MAGIC + bytes([2, 1, 1]) + bytes(9),
                3,
                183,
                1,
                0,
                phoff,
                shoff,
                0,
                ehdr_size,
                phdr_size,
                1,
                shdr_size,
                4,
                3,
            ),
        )
        put(
            phoff,
            struct.pack("<IIQQQQQQ", PT_LOAD, 5, 0, 0, 0, total, total, align),
        )
        put(sym_off, bytes(sym))
        put(str_off, bytes(dynstr))
        put(shstr_off, shstr)
        sections = [
            (0, 0, 0, 0, 0, 0, 0, 0, 0, 0),
            (1, 11, 2, 0, sym_off, len(sym), 2, 1, 8, sym_size),
            (9, SHT_STRTAB, 0, 0, str_off, len(dynstr), 0, 0, 1, 0),
            (17, SHT_STRTAB, 0, 0, shstr_off, len(shstr), 0, 0, 1, 0),
        ]
        for index, section in enumerate(sections):
            put(
                shoff + index * shdr_size,
                struct.pack("<IIQQQQIIQQ", *section),
            )
    else:
        put(
            0,
            struct.pack(
                "<16sHHIIIIIHHHHHH",
                ELF_MAGIC + bytes([1, 1, 1]) + bytes(9),
                3,
                40,
                1,
                0,
                phoff,
                shoff,
                0,
                ehdr_size,
                phdr_size,
                1,
                shdr_size,
                4,
                3,
            ),
        )
        put(
            phoff,
            struct.pack("<IIIIIIII", PT_LOAD, 0, 0, 0, total, total, 5, align),
        )
        put(sym_off, bytes(sym))
        put(str_off, bytes(dynstr))
        put(shstr_off, shstr)
        sections32 = [
            (0, 0, 0, 0, 0, 0, 0, 0, 0, 0),
            (1, 11, 2, 0, sym_off, len(sym), 2, 1, 4, sym_size),
            (9, SHT_STRTAB, 0, 0, str_off, len(dynstr), 0, 0, 1, 0),
            (17, SHT_STRTAB, 0, 0, shstr_off, len(shstr), 0, 0, 1, 0),
        ]
        for index, section in enumerate(sections32):
            put(
                shoff + index * shdr_size,
                struct.pack("<IIIIIIIIII", *section),
            )
    return bytes(blob)


def _zip_apk(parts: dict[str, bytes]) -> bytes:
    buffer = io.BytesIO()
    with zipfile.ZipFile(buffer, "w") as archive:
        for name, payload in parts.items():
            archive.writestr(name, payload)
    return buffer.getvalue()


def self_test() -> None:
    kotlin = (repo_root() / KOTLIN_RELATIVE).read_text(encoding="utf-8")
    required = jni_symbols(kotlin)
    good = {
        f"lib/{abi}/libtriage_office_wgpu.so": _elf(abi != "armeabi-v7a", required, MIN_LOAD_ALIGN)
        for abi in ABIS
    }
    if apk_errors(_zip_apk(good), required):
        raise SystemExit("self-test: a complete 16 KB library was rejected")

    missing_abi = dict(good)
    del missing_abi["lib/armeabi-v7a/libtriage_office_wgpu.so"]
    if not any("armeabi-v7a" in error for error in apk_errors(_zip_apk(missing_abi), required)):
        raise SystemExit("self-test: a missing ABI was accepted")

    small = dict(good)
    small["lib/arm64-v8a/libtriage_office_wgpu.so"] = _elf(True, required, 4096)
    if not any("alignment" in error for error in apk_errors(_zip_apk(small), required)):
        raise SystemExit("self-test: a 4 KB-aligned library was accepted")

    dropped = required[:-1]
    incomplete = {
        f"lib/{abi}/libtriage_office_wgpu.so": _elf(abi != "armeabi-v7a", dropped, MIN_LOAD_ALIGN)
        for abi in ABIS
    }
    if not any("missing JNI" in error for error in apk_errors(_zip_apk(incomplete), required)):
        raise SystemExit("self-test: a library missing a JNI export was accepted")
    print(f"self-test ok ({len(required)} JNI exports, {len(ABIS)} ABIs)")


def main(argv: list[str]) -> int:
    if argv == ["--self-test"]:
        self_test()
        return 0
    if len(argv) != 1 or argv[0] in ("-h", "--help"):
        print("usage: check-android-office-apk.py <app-release.apk> | --self-test", file=sys.stderr)
        return 2
    apk = Path(argv[0])
    if not apk.is_file():
        print(f"error: APK not found: {apk}", file=sys.stderr)
        return 1
    kotlin = (repo_root() / KOTLIN_RELATIVE).read_text(encoding="utf-8")
    errors = check_apk(apk, kotlin)
    if errors:
        print(f"error: {apk} does not contain a working Android 3D office library:", file=sys.stderr)
        for error in errors:
            print(f"  {error}", file=sys.stderr)
        return 1
    print(f"{apk}: libtriage_office_wgpu.so ok for {', '.join(ABIS)}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
