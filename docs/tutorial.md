# Tulip Tutorial

This tutorial walks through writing, checking, formatting, and assembling Tulip
programs for Uxn. Complete source files for every example live in `examples/`.

## Prerequisites

Build the assembler:

```sh
cargo build --release
```

Add `target/release` to your `PATH` (or invoke `./target/debug/tulip`). To run
compiled ROMs, install `uxn2` on your `PATH`.

## 1. Hello World

See `examples/hello.tul`:

```tulip
import "varvara/sys.tul" as sys
import "varvara/console.tul" as con

rom {
    greeting: [u8; _] = "Hello, world!\n\0"
}

vector reset {
    @addr(greeting) call con::write_zstr
    call sys::halt
}
```

Key points:

- `import "varvara/sys.tul" as sys` and `import "varvara/console.tul" as con`
  bring in the Varvara device definitions and console helpers from
  `stdlib/varvara/`. Pass `-i stdlib` so the assembler finds them.
- Pure Uxn modules (`math`, `memory`, `string`, `numfmt`, `ulz`, `rle`, `arena`,
  `random`, `hash2d`, `int32`, `fix88`, `trig8`) live directly in `stdlib/`.
- String literals are not implicitly NUL-terminated; add `\0` explicitly when
  a routine expects a terminator.
- `[u8; _]` infers the array length from the initializer.
- In code blocks, numeric literals require `u8` or `u16` suffixes (`0x00u8`).
- `vector reset` is placed at `0x0100` and automatically appends `brk`.
- Procedures automatically append `jmp.2r`.
- Writing `0x80` to `System.state` exits cleanly (wrapped in `sys::halt`).

Assemble and run:

```sh
tulip asm examples/hello.tul -i stdlib -o hello.rom
uxn2 hello.rom
```

Expected output:

```text
Hello, world!
```

## 2. Memory Layout, Symbols, and Inspection

Inspect the generated layout, debug symbols, and peephole rewrites:

```sh
tulip asm examples/hello.tul -i stdlib -o hello.rom -s --map --explain-peephole
```

- `-s` writes `hello.rom.sym`, compatible with Beetbug and `uxndis`.
- `--map` prints start, end, size, and free headroom for `zp`, `rom`, and `bss`.
- `--explain-peephole` prints rewrites such as `if { break }` lowered to a
  single 3-byte `jci` or `equ`/`neq` inversion before `if`/`elif`/`while`.
- `tulip check module.tul` validates syntax, types, and lowering without
  requiring `vector reset` (useful when writing library modules).

If you omit `-o`, `tulip asm path/to/foo.tul` writes `./foo.rom` in the current
working directory.

## 3. Control Flow and Loops

See `examples/fizzbuzz.tul` for `if`/`elif`/`else`, `until`, `const`, `zp`,
and procedures with stack-effect signatures:

```tulip
proc divisible(a: u8, b: u8 -> flag: u8) {
    div.k mul sub 0x00u8 equ
}
```

Mode flags are dot-separated in canonical order `2`, `k`, `r` (`div.k`,
`dup.2`, `sth.2kr`). Signatures document stack effects only; Tulip never
inserts implicit shuffling.

For branches that match Uxn's native `jci` polarity (jump when non-zero), use
`unless` and `until` to avoid inverting the condition:

```tulip
1u8 @store(n)
until { @load(n) LIMIT gth } {
    // body
    @load(n) 1u8 add @store(n)
}
```

Assemble and run:

```sh
tulip asm examples/fizzbuzz.tul -i stdlib -o fizzbuzz.rom
uxn2 fizzbuzz.rom
```

## 4. Structs, Enums, Arrays, and `inline proc`

See `examples/entities.tul`. Structs are strictly packed with no hidden
padding. Fields prefixed with `_` are optional in struct literals and default
to zero bytes. Named struct fields may appear in any order:

```tulip
enum State : u8 {
    Idle = 0,
    Active,
    Done,
}

struct Entity {
    _pad: u8,
    hp: u8,
    state: State,
}

bss {
    entities: [Entity; COUNT]
}

@assert(@sizeof(Entity) == 3u16, "Entity must be 3 bytes")
@assert(@offsetof(Entity, hp) == 1u16, "hp must be at offset 1")
```

For constant-indexed access, `@load` and `@store` accept full slot paths such
as `@store(entities[0].state)`. For runtime indexing, `@elem` takes a path
with exactly one `[_]` placeholder and expects a `u16` index on WST:

```tulip
inline proc set_hp[const index: u16](hp: u8 -> ) {
    index @elem(entities[_].hp) sta
}
```

`inline proc` expands hygienically at each call site: local labels are
alpha-renamed, local slots are duplicated, and `const` parameters bind in the
caller's scope.

Dispatch on a `u8` or `u16` value with `match` or `match.2`:

```tulip
proc show_state(s: State -> ch: u8) {
    match {
        State.Idle   => { 'I' }
        State.Active => { 'A' }
        State.Done   => { 'D' }
        _            => { '?' }
    }
}
```

Assemble and run:

```sh
tulip asm examples/entities.tul -i stdlib -o entities.rom
uxn2 entities.rom
```

Expected output:

```text
Entity HP:
0: 3 A
1: 7 D
2: 5 I
```

## 5. Stack Permutations (`perm`)

When manual stack juggling becomes hard to read, declare the transformation
with `perm` (items listed bottom-to-top):

```tulip
perm [a: u8, b: u16] -> [b, a]      // synthesizes: rot
perm [a: u16, b: u8 | ] -> [a | b]  // synthesizes: sth
```

Run with `--explain-perm` to inspect the exact synthesized opcodes.

## 6. Graphics with Varvara Screen

See `examples/screen_sprite.tul`. Tulip provides `@icn` for 8x8 1bpp sprites
(8 bytes) and `@chr` for 8x8 2bpp tiles (16 bytes), and `stdlib/varvara/screen.tul`
provides flag enums and drawing helpers:

```tulip
import "varvara/sys.tul" as sys
import "varvara/screen.tul" as scr

rom {
    smile: [u8; _] = @icn(
        "..####..",
        ".#....#.",
        "#.#..#.#",
        "#......#",
        "#.#..#.#",
        "#..##..#",
        ".#....#.",
        "..####..",
    )
}

vector reset {
    call sys::set_palette[0x0F08u16, 0x0F04u16, 0x0F02u16]
    0x0040u16 0x0040u16 @addr(smile) scr::Sprite.Color1 call scr::draw_sprite
}
```

Assemble and run in a graphical environment:

```sh
tulip asm examples/screen_sprite.tul -i stdlib -o screen_sprite.rom
uxn2 screen_sprite.rom
```

## 7. Formatting and Conditional Compilation

Format source files in place or verify formatting in CI:

```sh
tulip fmt examples/hello.tul
tulip fmt --check examples/hello.tul
```

Gate code on command-line defines with `when`:

```tulip
when DEBUG {
    0x01u8 @out(v::System.debug)
}
```

Pass `-d DEBUG` (or `-d LEVEL=2`) to `tulip asm` or `tulip check`.

For the full language reference, see [docs/spec.md](spec.md).
