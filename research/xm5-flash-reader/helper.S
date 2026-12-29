# Fujifilm X-M5 (X-Processor 5, aarch64) serial-NAND flash reader helper.
#
# The camera reaches this helper through the stock CMD callback slot at
# 0x2253F88. The console dispatcher at 0x144334C (catalog pin
# "console_handler", 21246796 + 300) saves and restores x19-x22 and x29/x30
# around `blr x1`, and consumes `w0 & 0xff` as the console status. The helper
# therefore:
#
#   - keeps the request base in x19 and deliberately does NOT save it (the
#     dispatcher saves it); x20 holds the dispatcher's link register across
#     the stock call because x20 is callee-saved and the dispatcher saves it
#     too, so it survives `bl flash_read` and the helper's clobber is
#     invisible;
#   - calls the catalog stock reader flash_read(dest, src, size, flag) at
#     0x149426C with flag 1: flash_read_request rejects flag > 1 with -0x1e
#     (ccmp w22, #1 at 0x1494194) and 1 is the value the X-H1 helper proved;
#   - writes the stock return value to result+8 and increments the call
#     counter at result+16, so the unmodified read_chunk contract in
#     crates/workflows/src/flash/xp5.rs holds: result.ok == 1 (baked into the
#     image by prepare.py), result.status == 0, result.calls == calls + 1,
#     and result echoes the request's source and size.
#
# 14 instructions = 56 bytes: two 32-byte instruction-cache lines, the hard
# ceiling the X-H1 helper established (a longer helper wedges the camera at
# the first CMD command because fetches past the second line read stale
# zeros).
#
# Image layout produced by prepare.py (arena base 0x200000):
#
#   0x200000  flash_reader            56 bytes of code (this file)
#   0x200040  flash_reader_request    24 bytes {magic, source, size}
#   0x200058  flash_reader_result     40 bytes {ok, status, calls, source, size}
#   0x200080  flash_reader_buffer     61440 bytes, filled by flash_read

    .equ ARENA_BASE, 0x200000
    # clang encodes `bl <symbol>` as target = pc + symbol, so the operand of
    # the branch below (the 8th instruction, at 0x20001C at runtime) is the
    # offset from it to the stock reader. prepare.py re-derives and checks
    # this encoding against the assembled object.
    .equ FLASH_READ, 0x149426C - (ARENA_BASE + 0x1C)

    .text
flash_reader:
    adr   x19, #0x40             // x19 = 0x200040, the request object
    ldr   x1, [x19, #8]          // x1 = source
    ldr   x2, [x19, #16]         // x2 = size
    stp   x1, x2, [x19, #0x30]   // result+24/+32: echo source and size
    add   x0, x19, #0x40         // x0 = 0x200080, the destination buffer
    mov   w3, #1                 // stock reader flag
    mov   x20, x30               // keep the dispatcher's link register
    bl    FLASH_READ             // flash_read(buffer, source, size, 1)
    str   x0, [x19, #0x20]       // result+8: stock status
    ldr   x9, [x19, #0x28]       // result+16: call counter
    add   x9, x9, #1
    str   x9, [x19, #0x28]
    mov   w0, #0                 // console status: success
    ret   x20                    // return to the dispatcher