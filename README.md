# Tulip

Tulip (`.tul`) is an assembler and assembly language for the Uxn virtual
machine. It preserves Uxn's explicit working and return stacks while providing
modules, typed device declarations, managed memory sections (`zp`, `rom`, `bss`),
structured control flow, hygienic inline procedures, and a compile-time stack
permutation solver (`perm`).

The language specification lives in [docs/spec.md](docs/spec.md). For a guided
introduction, see [docs/tutorial.md](docs/tutorial.md).

## Requirements

- Rust toolchain (edition 2024)
- Optional: `uxn2` on `PATH` for running end-to-end tests

## Building

```sh
cargo build --release
```

## Usage

```sh
tulip asm main.tul                    # writes ./main.rom
tulip asm main.tul -o out.rom -s      # writes out.rom and out.rom.sym
tulip asm main.tul --map              # prints zp, rom, bss, and pinned layout
tulip asm main.tul --explain-perm     # prints synthesized opcodes for perm
tulip asm main.tul --explain-peephole # prints applied peephole rewrites
tulip check module.tul                # validates without requiring vector reset
tulip fmt main.tul                    # formats source files in place
tulip fmt --check stdlib/*.tul        # exits non-zero if reformatting is needed
```

Subcommand aliases:

- `asm` (`a`, `assemble`)
- `check` (`c`)
- `fmt` (`f`, `format`)

Common flags for `asm` and `check`:

- `-i, --include DIR` -- add a module search directory (repeatable; checked
  after the importing file's directory and before `TULIP_PATH`)
- `-d, --define NAME[=VALUE]` -- define a constant for `when` blocks
- `-w, --warning RULE` -- comma-separated warning controls
  (`device-overlap`, `no-device-overlap`, `device-size`, `no-device-size`,
  `as-error`, `no-as-error`)
- `--color auto|always|never` -- control ANSI color in diagnostics
- `--quiet` -- suppress all output; report status by exit code only
- `--verbose` -- print progress details to stderr

Additional flags for `asm`:

- `-o, --output FILE` -- output `.rom` path (defaults to `./<stem>.rom`)
- `-s, --sym` -- emit Beetbug/`uxndis`-compatible `<output>.sym` symbols
- `--map` -- print memory layout and free headroom
- `--dce` -- eliminate unreachable procedures and `rom` slots (off by default)
- `--opt-epilogue` -- elide unreachable trailing `jmp.2r`/`brk` (off by default)
- `--explain-perm` -- print synthesized opcodes for every `perm`
- `--explain-peephole` -- print every peephole rewrite applied

Additional flags for `fmt`:

- `--check` -- check formatting without modifying files
- `--quiet` -- suppress non-error output

## Standard Library

Pure Uxn modules live in `stdlib/`:

- `arena.tul`, `fix88.tul`, `hash2d.tul`, `int32.tul`, `math.tul`,
  `memory.tul`, `numfmt.tul`, `random.tul`, `rle.tul`, `string.tul`,
  `trig8.tul`, `ulz.tul`

Varvara device definitions and wrappers live in `stdlib/varvara/`:

- `audio.tul`, `console.tul`, `controller.tul`, `datetime.tul`, `file.tul`,
  `mouse.tul`, `screen.tul`, `sys.tul`

Pass `-i stdlib` (or add `stdlib` to `TULIP_PATH`) when importing standard
library modules from outside `stdlib/`. See [stdlib/README.md](stdlib/README.md)
for the module reference. Modules with embedded runtime self-tests guard their
`vector reset` behind `when TEST_STDLIB_<MODULE>` (for example,
`TEST_STDLIB_MATH` or `TEST_STDLIB_VARVARA_CONSOLE`):

```sh
tulip asm stdlib/math.tul -d TEST_STDLIB_MATH -o /tmp/math_test.rom
uxn2 /tmp/math_test.rom
```

## Testing

```sh
cargo test
./tests/run_tests.sh
```

`tests/run_tests.sh` runs the compiled `tulip` binary against the positive and
negative fixtures under `tests/fixtures/`, executing positive ROMs with `uxn2`
when available.

## Layout

- `src/` -- assembler implementation (lexer, parser, resolver, perm solver, emitter, formatter)
- `docs/` -- language specification (`spec.md`) and tutorial (`tutorial.md`)
- `examples/` -- example programs (`hello.tul`, `fizzbuzz.tul`, `entities.tul`, `screen_sprite.tul`)
- `stdlib/` -- pure Uxn standard library modules and `stdlib/varvara/` wrappers
- `tests/` -- unit tests, integration tests, fixtures, and shell runner

## License

GPL-3.0-or-later. See [LICENSE](LICENSE).
