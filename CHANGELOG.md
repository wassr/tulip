# Changelog

All notable changes to Tulip are documented in this file.

## 1.0.0

Initial stable release of the Tulip assembler, formatter, documentation, and
standard library.

### Added

- Assembler (`tulip asm`) and checker (`tulip check`) for Tulip v1.0 targeting
  the Uxn virtual machine, with `ariadne` source diagnostics and `clap` CLI.
- Modules, typed devices, managed `zp`/`rom`/`bss` sections, structured control
  flow, hygienic `inline proc`, and a compile-time `perm` stack permutation
  solver.
- Symbol emission (`-s`/`--sym`), memory layout reporting (`--map`), opt-in
  dead-code elimination (`--dce`), epilogue optimization (`--opt-epilogue`),
  and `--explain-perm` / `--explain-peephole` output.
- Source formatter (`tulip fmt`) with `--check` and `--quiet` flags.
- Pure Uxn standard library in `stdlib/`: `arena`, `fix88`, `hash2d`, `int32`,
  `math`, `memory`, `numfmt`, `random`, `rle`, `string`, `trig8`, and `ulz`.
- Varvara device definitions and usability wrappers in `stdlib/varvara/`:
  `sys`, `console`, `file`, and `screen`.
- Language specification ([docs/spec.md](docs/spec.md)), tutorial
  ([docs/tutorial.md](docs/tutorial.md)), and runnable examples in `examples/`.
- Unit, integration, compile-fail, stress/fuzz, and `uxn2` end-to-end test
  suites, plus `./tests/run_tests.sh`.
