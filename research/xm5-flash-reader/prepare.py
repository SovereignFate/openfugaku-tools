#!/usr/bin/env python3
"""Regenerate the X-M5 1.30 (xm5-130) X-Processor 5 flash-reader build inputs.

Usage:
    python3 prepare.py --dat FWUP0034.DAT --catalog /path/to/fujimod/catalog

The script derives everything it can from the stock 1.30 update image: it
inverts it (the image is stored bytewise-inverted), decodes the three resident
sections the flash transport's code checks live in (loader, camera-app,
recording-app), verifies every published identity, compiles the A64 helper in
helper.S for aarch64, assembles the 0x200000 arena image (code, request,
result, buffer) and writes the documents that
`crates/workflows/src/flash/build.rs` consumes: manifest.json, callback.json,
load-map.json, bulk-state.json, runtime/catalog.json and stage.json. It then
prints the command that stages runtime/xm5-130/flash-reader.{json,bin} with
`flash_reader_build`.

Facts that live in camera RAM rather than the update image (the callback slot
page, the translation path, the registered scratch descriptor, the system-mode
word) were read from a live 2 GiB service-mode dump of the X-M5 and are
pinned as constants below with their evidence.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import struct
import subprocess
import tempfile
from pathlib import Path
from typing import Any

HERE = Path(__file__).resolve().parent

FIRMWARE = "xm5-130"
UPDATE_SHA256 = "0ee53160737b770ca9927b11885140228df1142d2694ba2e8e32b127f205c03c"
UPDATE_SIZE = 110561488
CONTROL_SHA256 = "fbb93cef1860b2b744f118381b4330c89d940f2d1e6bc789f47ff010f8c551d9"

# catalog/firmware/xm5/1.30/xp5-boot/streams.toml, re-verified below against
# the decoded sections.
SECTIONS = {
    "loader": {
        "dat_offset": 787132,
        "encoding": "raw",
        "address": 528384,  # 0x81000
        "declared_size": 123584,
        "sha256": "a93509990cd55fcd05e946d89016da638d133e48ae72bf35abea8d7deb134b31",
    },
    "camera-app": {
        "dat_offset": 10224316,
        "encoding": "method4",
        "address": 18616320,  # 0x11C1000
        "declared_size": 29247904,
        "sha256": "6580323aa7138668ddb3281e1ebf0fa87a927fe414e320184630e1089d07f6a2",
    },
    "recording-app": {
        "dat_offset": 18481852,
        "encoding": "method4",
        "address": 47820800,  # 0x2D9B000
        "declared_size": 23113728,
        "sha256": "8bd88929e684021633b7eedef4669794fc15077c5b59318f5a136322551d621f",
    },
}

# Live-dump facts (2 GiB service-mode dump of the X-M5, 1.30):
CALLBACK_SLOT = 0x2253F88  # 35995528; zero in the decoded camera-app image
ICS_FUNCTION = 0x9C878  # 641144, 380 bytes; catalog restart pin
ICS_PRIMITIVE = 0x9C890  # 641168; `ic ialluis; dsb ish; isb; ret`
ICS_PRIMITIVE_SHA256 = (
    "8d590103f11bcc2dc4b4f4fca056353bca5a3574e411f37d21fa00fe074c1cef"
)
COMMAND_TOKEN = 0x17F2398  # "CMD\0", read by the dispatcher at 0x1443400
CONSOLE_CALLBACK = 0x30F6648  # 51340872, 768 bytes; recording-app stock pin
DATA_CACHE_CLEAN = 0x15DB9D0  # 22919632, 264 bytes; camera-app stock pin
STOCK_READER = 0x149426C  # 21578348, flash_read(dest, src, size, flag), 48 bytes

# Translation path and scratch descriptor from the live dump:
# descriptor at registered_buffer 71435752 holds pointer 0x109A0000 and
# capacity 0x6980000; root pointer 0xEEE98 -> root 0x108000, L1[0] 0x10B003,
# L2[1] 0x200609 (catalog restart.generated.json translation words).
ROOT_POINTER = 0xEEE98
ROOT = 0x108000
PATH_TABLE = {"kind": "table", "address": 0x108000, "value": 0x10B003}
PATH_BLOCK = {"kind": "block", "address": 0x10B008, "value": 0x200609}
REGISTERED_SCRATCH = 0x109A0000  # 278528000; catalog bulk capacity 65536
SYSTEM_MODE_ADDRESS = 45197424
REGISTERED_BUFFER = 71435752
SOURCE_STATE = 77236016
CONFIGURATION_POINTER = 36406504
CONFIGURATION_BYTES = 9830400
CAPACITY = 65536

ARENA_BASE = 0x200000
ARENA_CAPACITY = 0x10000
REQUEST = ARENA_BASE + 0x40  # 0x200040, 24 bytes {magic, source, size}
RESULT = ARENA_BASE + 0x58  # 0x200058, 40 bytes {ok, status, calls, src, size}
BUFFER = ARENA_BASE + 0x80  # 0x200080, 61440 bytes
BUFFER_CAPACITY = 61440  # 15 x 4096, 64-byte aligned, >= control size 32768


def sha256(data: bytes | bytearray) -> str:
    return hashlib.sha256(data).hexdigest()


def decode_method4(packed: bytes) -> tuple[int, bytes]:
    """Decode a method4 stream; return (packed_size, decoded bytes)."""
    unpacked, packed_size, pages, page_size, method = struct.unpack_from("<5I", packed, 0)
    if (page_size, method) != (0x4000, 4):
        raise ValueError(f"unexpected section header {page_size:#x} {method}")
    body = packed[20:packed_size]
    out = bytearray()
    pos = 0
    while pos < len(body):
        first = body[pos]
        pos += 1
        if first & 0x80 == 0:
            out += body[pos : pos + first]
            pos += first
        else:
            second = body[pos]
            pos += 1
            length = second & 0x0F
            distance = ((first & 0x7F) << 4 | (second >> 4)) & 2047
            base = len(out) - distance
            if length == 0 or distance == 0 or distance > len(out):
                raise ValueError("bad method4 back reference")
            for _ in range(length):
                out.append(out[base])
                base += 1
    if len(out) != unpacked:
        raise ValueError(f"method4 decoded {len(out)}, header says {unpacked}")
    return packed_size, bytes(out)


def elf_text_sections(obj: bytes) -> bytes:
    """Extract the .text section of an ELF64 little-endian object."""
    if obj[:4] != b"\x7fELF" or obj[4] != 2:
        raise SystemExit("helper object is not ELF64")
    (shoff,) = struct.unpack_from("<Q", obj, 0x28)
    (shentsize, shnum, shstrndx) = struct.unpack_from("<HHH", obj, 0x3A)
    if shentsize != 64:
        raise SystemExit("unexpected ELF64 section header size")

    def section(index: int) -> tuple[Any, ...]:
        return struct.unpack_from("<IIQQQQIIQQ", obj, shoff + index * shentsize)

    names = section(shstrndx)
    name_table = obj[names[4] : names[4] + names[5]]
    for i in range(shnum):
        header = section(i)
        name = name_table[header[0] :].split(b"\0")[0]
        if name == b".text":
            return obj[header[4] : header[4] + header[5]]
    raise SystemExit("helper object has no .text section")


def write(path: Path, document: dict[str, object]) -> None:
    path.write_text(json.dumps(document, indent=2) + "\n")


def clang_assembles_aarch64(clang: str) -> bool:
    """Probe: can this clang build a bare-metal aarch64 object?"""
    with tempfile.TemporaryDirectory() as directory:
        source = Path(directory) / "probe.S"
        source.write_text("    .text\n    nop\n")
        probe = subprocess.run(
            [clang, "--target=aarch64-none-elf", "-c", str(source),
             "-o", str(Path(directory) / "probe.o")],
            capture_output=True,
        )
        return probe.returncode == 0


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--dat", required=True, help="FWUP0034.DAT for X-M5 1.30")
    parser.add_argument(
        "--catalog", required=True, help="a fujimod checkout's catalog/ directory"
    )
    parser.add_argument("--out", default=str(HERE), help="output directory")
    parser.add_argument(
        "--asm", default=str(HERE / "helper.S"), help="A64 helper source"
    )
    parser.add_argument(
        "--clang", default="clang", help="clang for the aarch64 target"
    )
    args = parser.parse_args()

    dat = Path(args.dat).read_bytes()
    update_sha256 = sha256(dat)
    if update_sha256 != UPDATE_SHA256 or len(dat) != UPDATE_SIZE:
        raise SystemExit(
            f"update image is {len(dat)} bytes hashing {update_sha256}, "
            f"expected {UPDATE_SIZE} bytes hashing {UPDATE_SHA256}"
        )
    inverted = bytes(byte ^ 0xFF for byte in dat)

    control = inverted[700 + 524288 : 700 + 524288 + 32768]
    if sha256(control) != CONTROL_SHA256:
        raise SystemExit("update control chunk differs from the published flash contract")

    decoded: dict[str, tuple[int, bytes]] = {}
    for name, spec in SECTIONS.items():
        extent = inverted[spec["dat_offset"] :]
        if spec["encoding"] == "raw":
            packed_size, data = spec["declared_size"], extent[: spec["declared_size"]]
        else:
            packed_size, data = decode_method4(extent)
        if len(data) != spec["declared_size"] or sha256(data) != spec["sha256"]:
            raise SystemExit(f"section {name} differs from the published streams.toml")
        decoded[name] = (packed_size, data)

    def at(name: str, address: int, size: int) -> bytes:
        _packed, data = decoded[name]
        offset = address - SECTIONS[name]["address"]
        chunk = data[offset : offset + size]
        if len(chunk) != size:
            raise SystemExit(f"{address:#x}+{size} is outside {name}")
        return chunk

    if sha256(at("loader", ICS_PRIMITIVE, 16)) != ICS_PRIMITIVE_SHA256:
        raise SystemExit("instruction cache sync primitive differs")
    if at("camera-app", COMMAND_TOKEN, 4) != b"CMD\0":
        raise SystemExit("command token differs")
    slot_page = at("camera-app", CALLBACK_SLOT & ~0xFFF, 0x1000)
    if any(slot_page):
        raise SystemExit("callback slot page is not zero in the decoded image")
    for name, address, size in [
        ("loader", ICS_FUNCTION, 380),
        ("recording-app", CONSOLE_CALLBACK, 768),
        ("camera-app", DATA_CACHE_CLEAN, 264),
        ("camera-app", STOCK_READER, 48),
    ]:
        at(name, address, size)  # presence only; the build hashes them

    out = Path(args.out)
    out.mkdir(parents=True, exist_ok=True)
    runtime = out / "runtime"
    runtime.mkdir(exist_ok=True)

    helper_source = Path(args.asm).read_text()
    (out / "helper.S").write_text(helper_source)
    if not clang_assembles_aarch64(args.clang):
        raise SystemExit(
            f"{args.clang} cannot assemble --target=aarch64-none-elf; "
            "pass --clang with a clang that carries the aarch64 bare-metal "
            "target (e.g. /usr/bin/clang)"
        )
    subprocess.run(
        [
            args.clang,
            "--target=aarch64-none-elf",
            "-c",
            str(out / "helper.S"),
            "-o",
            str(out / "helper.o"),
        ],
        check=True,
    )
    code = elf_text_sections((out / "helper.o").read_bytes())
    if len(code) % 4 or not 0 < len(code) <= 64:
        raise SystemExit(
            f"helper is {len(code)} bytes; the ABI needs 4..64 (two icache lines)"
        )
    # Re-derive the two position-critical encodings at the arena base.
    adr = struct.unpack_from("<I", code, 0)[0]
    if adr >> 31 or (adr >> 24) & 0x1F != 0x10:
        raise SystemExit("helper does not start with an ADR")
    adr_imm = (((adr >> 5) & 0x7FFFF) << 2) | ((adr >> 29) & 0x3)
    if adr_imm >= 1 << 21:
        adr_imm -= 1 << 21
    if adr_imm != 0x40:
        raise SystemExit(f"ADR computes {adr_imm:#x}, expected the request at +0x40")
    bl = struct.unpack_from("<I", code, 0x1C)[0]
    if bl >> 26 != 0x25:
        raise SystemExit("helper instruction 8 is not a BL")
    bl_imm = bl & 0x3FFFFFF
    if bl_imm & (1 << 25):
        bl_imm -= 1 << 26
    if ARENA_BASE + 0x1C + bl_imm * 4 != STOCK_READER:
        raise SystemExit(
            f"BL targets {ARENA_BASE + 0x1C + bl_imm * 4:#x}, expected flash_read"
        )

    image = code
    image += bytes(0x40 - len(code))  # pad to the request object
    image += struct.pack("<QQQ", 1, 0, 0)  # request {magic, source, size}
    image += struct.pack("<QQQQQ", 1, 0, 0, 0, 0)  # result {ok, status, calls, src, size}
    image += bytes(BUFFER_CAPACITY)
    if len(image) != 0xF080 or len(image) > ARENA_CAPACITY:
        raise SystemExit(f"arena image is {len(image)} bytes")
    (out / "flash-reader.bin").write_bytes(image)

    write(
        out / "manifest.json",
        {
            "target": FIRMWARE,
            "firmware_sha256": update_sha256,
            "arch": "aarch64",
            "abi": "aapcs64-lp64-le",
            "mode": "emulator",
            "live_safe": False,
            "region": {"address": ARENA_BASE, "size": ARENA_CAPACITY},
            "regions": [
                {
                    "file": "flash-reader.bin",
                    "address": ARENA_BASE,
                    "size": len(image),
                    "sha256": sha256(image),
                }
            ],
            "symbols": [
                {
                    "name": "flash_reader",
                    "address": ARENA_BASE,
                    "size": len(code),
                    "type": "STT_FUNC",
                },
                {
                    "name": "flash_reader_request",
                    "address": REQUEST,
                    "size": 24,
                    "type": "STT_OBJECT",
                },
                {
                    "name": "flash_reader_result",
                    "address": RESULT,
                    "size": 40,
                    "type": "STT_OBJECT",
                },
                {
                    "name": "flash_reader_buffer",
                    "address": BUFFER,
                    "size": BUFFER_CAPACITY,
                    "type": "STT_OBJECT",
                },
            ],
            "entrypoints": [{"name": "flash_reader", "address": ARENA_BASE}],
            "stock_symbols": [
                {"name": "flash_read", "address": STOCK_READER, "size": 48}
            ],
            "inits": [],
            "words": [],
        },
    )
    write(
        out / "callback.json",
        {
            "schema": "xp5-cmd-callback-experiment-v2",
            "firmware_id": FIRMWARE,
            "firmware_sha256": update_sha256,
            "arena": {"address": ARENA_BASE, "size": ARENA_CAPACITY},
            "callback": CALLBACK_SLOT,
            "instruction_cache_sync": ICS_PRIMITIVE,
            "command_token": COMMAND_TOKEN,
            "registered_scratch": {"address": REGISTERED_SCRATCH, "size": CAPACITY},
            "translation": {
                "root_pointer": ROOT_POINTER,
                "root": ROOT,
                "path": [PATH_TABLE, PATH_BLOCK],
            },
            "code_ranges": [
                {"address": ICS_FUNCTION, "size": 380},
                {"address": CONSOLE_CALLBACK, "size": 768},
                {"address": DATA_CACHE_CLEAN, "size": 264},
            ],
        },
    )
    units = []
    for name in ("loader", "camera-app", "recording-app"):
        spec = SECTIONS[name]
        packed_size, data = decoded[name]
        unit: dict[str, object] = {
            "role": "resident",
            "address": spec["address"],
            "declared_size": spec["declared_size"],
            "bss": 0,
            "bss_size": 0,
            "source": {
                "dat_offset": spec["dat_offset"],
                "size": packed_size,
                "compression": spec["encoding"],
                "decoded_size": spec["declared_size"],
                "sha256": spec["sha256"],
            },
        }
        if name == "camera-app":
            # The callback slot lives in the zero tail of the decoded image;
            # declare its page as the unit's BSS (X-H1 heuristic).
            unit["bss"] = CALLBACK_SLOT & ~0xFFF
            unit["bss_size"] = 0x1000
        units.append(unit)
    write(
        out / "load-map.json",
        {
            "format_version": 2,
            "firmware_id": FIRMWARE,
            "firmware_sha256": update_sha256,
            "facts": {"load_map": {"value": {"units": units}}},
        },
    )
    write(
        out / "bulk-state.json",
        {
            "firmware_id": FIRMWARE,
            "firmware_sha256": update_sha256,
            "guard_offset": 163,
            "debug_offset": 247,
            "system_mode": {"required": 7, "address": SYSTEM_MODE_ADDRESS},
            "registered_buffer": REGISTERED_BUFFER,
            "source_state": SOURCE_STATE,
            "configuration_pointer": CONFIGURATION_POINTER,
            "configuration_bytes": CONFIGURATION_BYTES,
            "capacity": CAPACITY,
        },
    )
    write(
        runtime / "catalog.json",
        {
            "schema": 1,
            "firmwares": [
                {
                    "id": FIRMWARE,
                    "body": "xm5",
                    "model": "X-M5",
                    "version": "1.30",
                    "sha256": update_sha256,
                    "bytes": len(dat),
                }
            ],
        },
    )
    write(
        out / "stage.json",
        {
            "catalog": str(Path(args.catalog).resolve()),
            "runtime": str(runtime.resolve()),
            "selections": [
                {
                    "firmware_id": FIRMWARE,
                    "update": str(Path(args.dat).resolve()),
                    "load_map": str((out / "load-map.json").resolve()),
                    "callback": str((out / "callback.json").resolve()),
                    "bulk": str((out / "bulk-state.json").resolve()),
                    "manifest": str((out / "manifest.json").resolve()),
                    "command": ["true"],
                    "display": {"id": FIRMWARE, "sha256": update_sha256},
                }
            ],
        },
    )

    print(f"helper: {len(code)} code bytes; arena image {len(image)} bytes at {ARENA_BASE:#x}")
    print(f"image sha256: {sha256(image)}")
    print("staging inputs written to", out)
    print("stage the runtime artifact with:")
    print("  cargo run -p fujimod-workflows --features artifact-build \\")
    print(f"      --example flash_reader_build -- {out.resolve() / 'stage.json'}")


if __name__ == "__main__":
    main()