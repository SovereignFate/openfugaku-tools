# X-M5 1.30 (xm5-130) X-Processor 5 serial-NAND flash reader

A staged flash-reader artifact for the X-M5 1.30 update image
(`FWUP0034.DAT`, 110,561,488 bytes, SHA-256
`0ee53160737b770ca9927b11885140228df1142d2694ba2e8e32b127f205c03c`), the
first X-Processor 5 (aarch64) body in this repository. It is built with the
public `artifact-build` flow and needs no workflow change. Everything here is
offline: the camera (04cb:ff80, service mode) is never touched and no internal
flash is ever written.

| File                              | Bytes | SHA-256                                                            |
| --------------------------------- | ----- | ------------------------------------------------------------------ |
| `flash-reader.bin`                | 61568 | `1b8001f1022f00ca0b8499bd1dab73dd7dd77f829998e2b785a9900b0a3366a7` |
| `runtime/xm5-130/flash-reader.json` | 3053 | `5b50a281425719ab81c29d1b4ad06ce60ee496c0cc9e3481849b28145dcfafcc` |

The staged pair belongs at `runtime/xm5-130/flash-reader.{json,bin}` in the
served runtime tree, advertised by the `xm5-130` entry of
`runtime/catalog.json` (`"flash_reader": "runtime/xm5-130/flash-reader.json"`).
`flash-reader.bin` is build output: `prepare.py` reproduces it byte-for-byte
and `flash_reader_build` stages it into the runtime tree.

## Facts the payload declares

| Fact                   | Value                                                                                     |
| ---------------------- | ----------------------------------------------------------------------------------------- |
| Executable reservation | `0x200000`, 64 KiB (the live service-mode RAM arena; all-zero before use)                 |
| Entry                  | `0x200000` — 14 instructions, 56 bytes                                                    |
| Request object         | `0x200040`, 24 bytes `{magic, source, size}` (host-written each call)                     |
| Result object          | `0x200058`, 40 bytes `{ok, status, calls, source, size}` (`ok=1`, `calls=0` baked in)     |
| Destination buffer     | `0x200080`, 61440 bytes (15 × 4096, 64-byte aligned, ≥ the 32768-byte control chunk)      |
| Stock reader           | `flash_read` at `0x149426C`, size 48, called as `flash_read(dest, src, size, 1)`          |
| Callback slot          | `0x2253F88` (zero in the decoded camera-app image; its page is declared camera-app BSS)   |
| Command token          | `0x17F2398` = `"CMD\0"`, compared by the dispatcher at `0x1443400`                        |
| Instruction cache sync | `0x9C890` (`ic ialluis; dsb ish; isb; ret`, hash `8d590103…`), function pinned at `0x9C878`+380 |
| Registered scratch     | `0x109A0000`, 65536 bytes (live descriptor at `registered_buffer` 71435752)               |
| Translation path       | root pointer `0xEEE98` → root `0x108000`, table `0x10B003`, block `0x200609` (all executable) |

`flash-reader.json` also carries the six catalog flash code checks (the stock
read path `0x1491FBC`–`0x15DC504`), the three transport code checks
(`0x9C878`+380, `0x30F6648`+768, `0x15DB9D0`+264), the translation and
system-mode words, the control chunk hash (`fbb93cef…`) and the update size.

## The dispatcher and why the helper is safe

The slot is reached by the console dispatcher at `0x144334C` — the catalog's
`console_handler` pin (21246796 + 300), found by scanning the decoded
camera-app for `adrp`+`add`/`ldr` pairs that compute the token and slot
addresses: `0x1443400` forms `"CMD\0"` at `0x17F2398` and `0x1443414` loads
the slot at `0x2253F88`. The dispatcher:

1. saves and restores x19–x22 and x29/x30 around `blr x1` (prologue at
   `0x1443350`, epilogue at `0x144342C`), so the helper may clobber x19–x22;
2. passes its payload pointer in x0 and consumes `w0 & 0xff` of the helper's
   return as the console status — the helper returns 0;
3. gates on the debug configuration byte 247 (`0xF7`), matching the bulk
   state's `debug_offset`; guard offset 163 (`0xA3`) is the service guard.

The helper (14 instructions, 56 bytes, two 32-byte instruction-cache lines —
the X-H1 ceiling; a longer helper wedges the camera at the first `CMD` command
because fetches past the second line read stale zeros):

```
    adr   x19, #0x40             // x19 = 0x200040, the request object
    ldr   x1, [x19, #8]          // source
    ldr   x2, [x19, #16]         // size
    stp   x1, x2, [x19, #0x30]   // result+24/+32: echo source and size
    add   x0, x19, #0x40         // x0 = 0x200080, the destination buffer
    mov   w3, #1                 // stock reader flag
    mov   x20, x30               // keep the dispatcher's link register
    bl    flash_read             // flash_read(buffer, source, size, 1)
    str   x0, [x19, #0x20]       // result+8: stock status
    ldr   x9, [x19, #0x28]       // result+16: call counter
    add   x9, x9, #1
    str   x9, [x19, #0x28]
    mov   w0, #0                 // console status: success
    ret   x20                    // return to the dispatcher
```

Design points:

- **x19 is clobbered without saving.** The dispatcher saves and restores it;
  `flash_read`/`flash_read_request` also preserve x19–x23 (the request saves
  them at `0x1494134`–`0x149413C`), so the request base survives the stock
  call. The emulation harness below asserts x19 still holds `0x200040` after
  every call.
- **x20 carries the link register** across `bl flash_read` (x20 is
  callee-saved and the dispatcher saves it), and the helper ends in
  `ret x20`. This keeps the helper at 14 instructions with the full ABI
  contract.
- **Flag 1 is required.** `flash_read_request` rejects flag > 1 with `-0x1e`
  (`ccmp w22, #1` at `0x1494194`); 1 is the value the X-H1 helper proved.
- The result's `ok` word (`1`) and initial counter (`0`) are baked into the
  image by `prepare.py`, so the _unmodified_ `read_chunk` contract in
  `crates/workflows/src/flash/xp5.rs` holds without host-side seeding:
  `result.ok == 1`, `result.status == 0`, `result.calls == calls + 1`, and
  the echoed source/size match the request.

## Open questions resolved

- **Dispatcher identity.** No literal or `adrp`+`add` reference to the slot
  or token existed in the earlier naive scans (they compared masked words
  against unmasked values). A corrected scan (mask `0xFFFFFC00` plus adrp-page
  verification) found the dispatcher at `0x144334C`, which matches the
  catalog's `console_handler` code check exactly.
- **Registered scratch.** The task hint guessed `registered_buffer` 71435752;
  the live dump's descriptor at that address holds pointer `0x109A0000` and
  capacity `0x6980000` (≥ 65536), so `registered_scratch.address = 0x109A0000`
  and its size equals the catalog bulk capacity 65536, as `validate()`
  requires.
- **Slot BSS.** The callback slot page `[0x2253000, 0x2254000)` is entirely
  zero inside the decoded camera-app image, so declaring it as camera-app
  BSS (X-H1 heuristic) is faithful, and the slot satisfies the build's
  "callback is in resident BSS" check.
- **Bulk input document.** The catalog's `bulk.generated.json` lacks
  `guard_offset`/`debug_offset`/`system_mode`/`capacity` at the top level the
  build reads, so `bulk-state.json` carries those facts (values cross-checked
  against the catalog's `PatternZeroBase` source by the build).

## Verification

All offline, host-side:

- **Build** (stages `runtime/xm5-130/flash-reader.{json,bin}`, updates
  `runtime/catalog.json`):

  ```sh
  cargo run -p fujimod-workflows --features artifact-build \
      --example flash_reader_build -- research/xm5-flash-reader/stage.json
  # xm5-130: staged 61568-byte flash reader
  ```

- **Plan validation** (validates the staged artifact against the bundled
  catalog flash + bulk facts and the image):

  ```sh
  cargo run -p fujimod-workflows --example flash_reader_plan \
      -- research/xm5-flash-reader/runtime/xm5-130/flash-reader.json
  # xm5-130: 61568 payload bytes, 134217728 flash bytes, 61440-byte buffer
  ```

- **Helper ABI emulation** (Unicorn, aarch64): the staged image runs against
  a fake `flash_read` that clobbers x4–x18 and preserves x19–x28 per AAPCS,
  fills the destination, and returns either 0 or `-0x1e`. Three calls
  (4096-byte chunk, full 61440-byte chunk, failing read) each satisfy the
  `read_chunk` contract — `ok=1`, status recorded, counter accumulating
  1→2→3, source/size echoed, destination filled, x19 intact, and the helper
  returns 0 to the dispatcher. **PASS.** (Note: unicorn 2.1.4 keeps a stale
  translation block for a code page after `mem_write`; the harness remaps the
  fake's page between calls. This is a harness artifact — the camera has no
  such cache.)

## Regenerating

```sh
python3 prepare.py --dat FWUP0034.DAT --catalog /path/to/fujimod/catalog \
    --clang /usr/bin/clang
cargo run -p fujimod-workflows --features artifact-build \
    --example flash_reader_build -- research/xm5-flash-reader/stage.json
cargo run -p fujimod-workflows --example flash_reader_plan \
    -- research/xm5-flash-reader/runtime/xm5-130/flash-reader.json
```

`prepare.py` inverts the update image, re-decodes the three resident sections
(loader, camera-app, recording-app) and re-verifies every published identity
(control hash, section hashes, cache-sync primitive, `CMD\0` token, slot page),
compiles `helper.S` with clang for `aarch64-none-elf`, re-derives the ADR and
BL encodings at the arena base, assembles the 61568-byte arena image, and
writes `manifest.json`, `callback.json`, `load-map.json`, `bulk-state.json`,
`runtime/catalog.json` and `stage.json`.

Two environment notes:

- Some `clang` builds on this machine (the emsdk 24.0.0git upstream) reject
  `--target=aarch64-none-elf` in their integrated assembler; pass
  `--clang /usr/bin/clang` (23.1.7, verified working). `prepare.py` probes the
  compiler and fails with a clear message otherwise.
- `--clang`/`--asm`/`--out` are explicit caller inputs; the script reads no
  environment variables (AGENTS.md configuration rule).