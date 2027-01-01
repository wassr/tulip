# Tulip Standard Library

Pure Uxn modules live in `stdlib/`. Varvara-specific device definitions and
usability wrappers live in `stdlib/varvara/`.

Add `-i stdlib` to your `tulip` command line or set `TULIP_PATH` to include
the `stdlib/` directory when importing from outside this folder.

## Pure Uxn Modules (`stdlib/`)

| Module | Dependencies | Description | Self-test Define |
| :--- | :--- | :--- | :--- |
| `arena.tul` | none | Bump allocator (`Arena`: `init`, `alloc`, `alloc_aligned`, `mark`, `rewind`, `clear`, `remaining`) | `TEST_STDLIB_ARENA` |
| `fix88.tul` | `math`, `int32` | Signed Q8.8 fixed-point arithmetic, rounding, saturation, `sqrt`, `lerp` | `TEST_STDLIB_FIX88` |
| `hash2d.tul` | none | Fast 2D coordinate byte hash (`word`) | `TEST_STDLIB_HASH2D` |
| `int32.tul` | none | 32-bit integer arithmetic, comparisons, shifts, bitwise ops, load/store | `TEST_STDLIB_INT32` |
| `math.tul` | none | 8- and 16-bit signed/unsigned div/mod, comparisons, min/max/clamp, shifts, `isqrt`, `pow`, wide mul, saturating add/sub | `TEST_STDLIB_MATH` |
| `memory.tul` | none | `mov`, `copy`, `eq`, `neq`, `search`, `search2`, `searchv`, `set`, `set2` | `TEST_STDLIB_MEMORY` |
| `numfmt.tul` | none | Unsigned decimal/hex/binary formatting and decimal/hex parsing | `TEST_STDLIB_NUMFMT` |
| `random.tul` | none | JSF16 and LFSR16 pseudo-random number generators | `TEST_STDLIB_RANDOM` |
| `rle.tul` | none | PackBits-style byte run-length encoder and decoder | `TEST_STDLIB_RLE` |
| `string.tul` | `memory` | NUL-terminated (`z*`) and length-prefixed (`p*`, `p2*`) string routines | `TEST_STDLIB_STRING` |
| `trig8.tul` | none | 256-step Q8.8 `sin` and `cos` lookup tables | `TEST_STDLIB_TRIG8` |
| `ulz.tul` | none | Uxn/Varvara ULZ compression codec (`encode`, `decode`) | `TEST_STDLIB_ULZ` |

## Varvara Modules (`stdlib/varvara/`)

| Module | Dependencies | Description | Self-test Define |
| :--- | :--- | :--- | :--- |
| `sys.tul` | none | Standard Varvara device definitions (`System`, `Console`, `Screen`, `Audio0`..`Audio3`, `Controller`, `Mouse`, `File0`, `File1`, `Datetime`) and `halt`, `exit`, `set_palette`, `debug_dump` | none |
| `audio.tul` | `sys` | Channel-indexed `Audio0`..`Audio3` helpers, `pack_volume`, `pack_adsr`, `PITCH_NO_LOOP` | `TEST_STDLIB_VARVARA_AUDIO` |
| `console.tul` | `sys`, `../numfmt` | `InputType` enum, byte/string/number stdout and stderr writers | `TEST_STDLIB_VARVARA_CONSOLE` |
| `controller.tul` | `sys` | `Button` mask enum, `buttons`, `key`, `pressed`, `set_vector` | none |
| `datetime.tul` | `sys` | `DateTime` struct, individual field readers, and bulk `read` | `TEST_STDLIB_VARVARA_DATETIME` |
| `file.tul` | `sys` | `File0` wrappers: `read`, `write`, `append`, `stat`, `delete` | `TEST_STDLIB_VARVARA_FILE` |
| `mouse.tul` | `sys` | `Button` mask enum, `x`, `y`, `pos`, `state`, `scroll_x`, `scroll_y`, `pressed`, `set_vector` | none |
| `screen.tul` | `sys` | `Auto`, `Pixel`, `Sprite` enums, `set_size`, `set_pos`, `set_auto`, `draw_pixel`, `draw_sprite`, `clear` | none |

## Running Self-Tests

Modules with embedded runtime self-tests guard their `vector reset` behind
`when TEST_STDLIB_<NAME>`:

```sh
tulip asm stdlib/math.tul -i stdlib -d TEST_STDLIB_MATH --dce --opt-epilogue -o /tmp/math.rom
uxn2 /tmp/math.rom
```

`./tests/run_tests.sh` runs `tulip check` on all modules and executes all
self-tests when `uxn2` is on `PATH`.
