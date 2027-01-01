# Tulip Language Specification

Version 1.0 (draft)

Tulip (`.tul`) is a structured assembly language for the Uxn virtual machine.
It maps directly to Uxn bytecode with no hidden runtime, register allocator, or
implicit stack shuffling, while adding modules, typed devices, managed memory
sections, structured control flow, hygienic inline procedures, and a
compile-time stack permutation solver.

## 1. Design Principles

1. Predictable lowering. Every instruction, built-in, and control-flow
   construct lowers deterministically to documented Uxn opcodes.
2. Explicit stacks. Code blocks use Uxn's native Reverse Polish Notation (RPN).
   Both the working stack (WST) and return stack (RST) remain explicit.
3. Clear lexical roles. Declarations and control flow use keywords (`if`,
   `until`, `call`, `tail`, `proc`, etc.). Directives and lowering built-ins
   use `@name(...)`. Bare lowercase Uxn mnemonics in code blocks always denote
   Uxn opcodes. Other bare identifiers in code push constants, enum variants,
   or `inline proc` parameters.
4. LL(1)-friendly grammar. Brace-delimited blocks, dot-separated mode flags,
   and parenthesized compile-time expressions allow straightforward recursive-
   descent parsing.
5. No Uxntal compatibility. Tulip does not accept Uxntal syntax.

## 2. Lexical Structure

Source files are UTF-8 encoded.

### 2.1 Comments

```tulip
// Single-line comment
/* Multi-line
   block comment */
```

Block comments do not nest. An unterminated block comment is an error.

### 2.2 Identifiers and Labels

- Identifiers: `[a-zA-Z_][a-zA-Z0-9_]*`
- Qualified identifiers: `module_alias::symbol` or `self::symbol`
- Local labels: defined as `'loop_start:` and referenced as `'loop_start`, for
  example in `jmi 'loop_start` or `@addr('loop_start)`. Local labels are scoped
  to the enclosing `proc` or `vector`. A closing single quote distinguishes a
  character literal such as `'A'` from a local label reference.

### 2.3 Literals and Number Bases

Underscores (`_`) are allowed inside numeric literals as visual separators and
are ignored by the lexer.

| Base | Prefix | Example |
| :--- | :--- | :--- |
| Decimal | none | `42u8`, `1_000u16` |
| Hexadecimal | `0x` | `0x2Au8`, `0x0040u16`, `0xFF_00u16` |
| Binary | `0b` | `0b0100_0001u8` |
| Character | `'...'` | `'A'`, `'\n'`, `'\0'`, `'\x1B'` |
| String | `"..."` | `"Tulip\0"` |

Supported escape sequences in character and string literals: `\n`, `\r`, `\t`,
`\0`, `\\`, `\'`, `\"`, and `\xNN` (two hexadecimal digits).

Character literals must encode a single byte (ASCII or `\xNN`) and always have
type `u8`. String literals emit their raw UTF-8 bytes without an implicit
trailing NUL byte. They are valid only in `rom` initializers, `@embed`,
`@pstr`/`@pstr.2`, `@icn`/`@chr`, `@assert` messages, and `import` paths.

#### Width Rules

- In code blocks, numeric literals must carry an explicit `u8` or `u16` suffix
  (for example `0x01u8`, `256u16`). Character literals are implicitly `u8`.
- In compile-time positions, unsized integer literals are permitted in `const`,
  `enum`, typed `rom` initializers, `@sft`, `@hi`, `@lo`, `@align`, `@assert`,
  `when`, constant array indices (`[3]`), and typed `inline proc` `const`
  arguments. They inherit the target width (or 64-bit signed compile-time
  integer arithmetic) and are range-checked.
- Return-stack literals: append `.r` to a literal, constant, enum variant, or
  parenthesized constant expression to emit `LITr` or `LIT2r` (for example
  `0x04u8.r`, `'A'.r`, `MAX_IT.r`, `State.Idle.r`, `(1u8 + 2u8).r`). On value
  built-ins, place `.r` before the parentheses (`@sizeof.r(Enemy)`,
  `@rel.2r('loop)`).
- In `ConstRef = QualIdent [ "." IDENT ]`, `.IDENT` binds tighter than `.r`.
  When an enum defines a variant named `r`, `State.r` refers to that variant;
  `State.Idle.r` pushes `Idle` onto RST. For constants (including `inline proc`
  `const` parameters), `MAX_IT.r` pushes the constant onto RST.

### 2.4 Reserved Keywords

```
as       break    bss      call     const    continue device
elif     else     enum     if       import   inline   loop
match    perm     proc     pub      return   rom      self
struct   tail     u8       u16      unless   until    vector
when     while    zp
```

Lowercase Uxn mnemonics are reserved as bare identifiers in code blocks, where
they always denote Uxn opcodes. They may be used as procedure names after
`proc`, `inline proc`, `call`, `tail`, `::`, and inside `@addr`, `@rel`, and
`@rel.2` (for example `call add`, `call i32::add`, `tail inc`, `@addr(add)`).
Device fields may use the contextual name `vector`, as in `Screen.vector`.

## 3. Opcodes and Mode Flags

Uxn opcode mnemonics are written in lowercase:

| Category | Mnemonics |
| :--- | :--- |
| Control / Immediate | `brk`, `lit`, `jci`, `jmi`, `jsi`, `jmp`, `jcn`, `jsr` |
| Stack | `inc`, `pop`, `nip`, `swp`, `rot`, `dup`, `ovr`, `sth` |
| Logic / Comparison | `equ`, `neq`, `gth`, `lth` |
| Memory / Device | `ldz`, `stz`, `ldr`, `str`, `lda`, `sta`, `dei`, `deo` |
| Arithmetic / Bitwise | `add`, `sub`, `mul`, `div`, `and`, `ora`, `eor`, `sft` |

### 3.1 Dot-Separated Mode Flags

Mode flags are written after a dot in canonical order `2`, `k`, `r`:

- `.2` -- 16-bit short mode (bit `0x20`)
- `.r` -- return-stack mode (bit `0x40`)
- `.k` -- keep mode (bit `0x80`)

Examples:

```tulip
add.2       // ADD2
equ.2k      // EQU2k
swp.2r      // SWP2r
dei.k       // DEIk
sth.2kr     // STH2kr
```

`brk`, `jci`, `jmi`, and `jsi` do not accept mode flags. Non-canonical flag
orders such as `add.r2` or `add.k2` are errors.

### 3.2 Raw Immediate Operands

`jci`, `jmi`, and `jsi` encode Uxn's 16-bit relative branch instructions
(`0x20`, `0x40`, `0x60`) followed immediately by a big-endian 16-bit
displacement.

- A symbolic destination (a procedure, vector, or local code label) encodes as
  `(target - PC_after_instruction) mod 65536`.
- An immediate operand supplies the encoded 16-bit displacement directly and
  may be a typed `u16` literal, a value built-in (`@rel.2(...)`, etc.), or a
  parenthesized constant expression of width `u16`.
- Standalone `lit` is rejected in code blocks. Use implicit pushes (such as
  `0x1234u16.r`) or `@raw(lit.2r, 0x1234u16)` when emitting raw bytes.

```tulip
'retry:
jmi 'retry             // 40 ff fd
```

## 4. Implicit Push and Raw Data Semantics

1. Code blocks (`proc`, `vector`):
   Typed literals (`0x40u16`, `'A'`), value built-ins (`@addr`, `@rel`,
   `@rel.2`, `@port`, `@sizeof`, `@offsetof`, `@len`, `@sft`, `@hi`, `@lo`,
   `@start`, `@end`, `@size`), `const` references, `Enum.Variant` values,
   `inline proc` `const` parameters, and parenthesized compound constant
   expressions implicitly emit `LIT` (`u8`) or `LIT2` (`u16`). Append `.r` (or
   place `.r` before `(` on value built-ins) to emit `LITr` or `LIT2r`. Use
   `@raw(...)` to emit bytes without `LIT` or `LIT2`.
2. Data blocks (`rom`):
   The same expressions emit raw bytes (big-endian for `u16`), never `LIT` or
   `LIT2`.

## 5. Modules, Imports, and Visibility

Each `.tul` file defines a module with its own namespace. Textual `#include`
is not supported.

```tulip
import "varvara/screen.tul" as scr
import "math.tul"                       // alias defaults to "math"
```

- Visibility: top-level declarations are private by default. Prefix with `pub`
  to export: `pub proc`, `pub inline proc`, `pub vector`, `pub const`,
  `pub struct`, `pub enum`, `pub device`, `pub zp`, `pub rom`, `pub bss`.
  Individual slots inside a non-`pub` top-level `zp`, `bss`, or `rom` section
  may also be marked `pub`. Marking a section `pub` exports all of its slots.
  Procedure-scoped sections (Section 7.2) cannot be `pub`.
- Qualification: imported symbols are referenced as `alias::Symbol` (for
  example `scr::Screen.x`, `math::clamp`, `state::hero.hp`, `i32::add`). The
  current module may be qualified with `self::Symbol`, which can access both
  private and public declarations in the current module. Cross-module access
  requires the target declaration (or enclosing section) to be `pub`.
- Import resolution: paths are searched first relative to the importing file's
  directory, then in order across any include directories passed on the
  command line (`-i`/`--include`). Each file is loaded once (deduplicated by
  canonical path). Circular imports are an error. If `as <alias>` is omitted,
  the alias defaults to the filename stem, which must be a valid identifier;
  otherwise `as <alias>` is required. Duplicate aliases within a module are an
  error.

## 6. Devices and Hardware I/O

Devices map named fields to Uxn's 256-byte I/O port space (`0x00`..`0xFF`).
Host-specific memory expansion (such as Varvara's `System` bank switching) is
modeled through ordinary `device` declarations rather than built-ins.

### 6.1 `device`

```tulip
pub device Screen @ 0x20 {
    vector: u16,     // 0x20
    width:  u16,     // 0x22
    height: u16,     // 0x24
    auto:   u8,      // 0x26
    _pad:   u8,      // 0x27
    x:      u16,     // 0x28
    y:      u16,     // 0x2a
    addr:   u16,     // 0x2c
    pixel:  u8,      // 0x2e
    sprite: u8,      // 0x2f
}
```

- Field types must be scalar (`u8`, `u16`, `enum`) or `[u8; N]` (for padding
  or reserved ranges).
- Multiple fields whose names begin with `_` (such as `_pad`) may appear in the
  same `device` without colliding.
- All ports of a `device` must fit in `0x00`..`0xFF` (`base + size <= 0x100`;
  error otherwise). A device spanning more than 16 bytes or overlapping another
  device produces a warning rather than an error, allowing intentional port
  aliasing.

### 6.2 Device Built-ins

- `@in(Dev.field)` -- `( -- value )`. Emits `LIT <port> DEI` for `u8` or
  `LIT <port> DEI2` for `u16`. Valid modes: `.r`.
- `@out(Dev.field)` -- `( value -- )`. Emits `LIT <port> DEO` for `u8` or
  `LIT <port> DEO2` for `u16`. Valid modes: `.k`, `.r`, `.kr`.
- `@out.k(Dev.field)` -- `( value -- value )`. Emits `LIT <port> DEOk POP` or
  `LIT <port> DEO2k POP`. The trailing `POP` discards the generated 1-byte port
  argument.
- `@port(Dev.field)` -- compile-time `u8` port address (for example `0x28u8`).
  Valid modes in code blocks: `.r` (`@port.r(Dev.field)`).

`@in` and `@out` require a scalar device field (`u8`, `u16`, or `enum`).
Passing an array padding field is an error. With `.r`, the literal, device
instruction, and any cleanup all operate on RST (for example
`@out.kr(Screen.x)` emits `LITr 0x28 DEO2kr POPr`).

## 7. Memory Sections and Data Slots

Tulip manages memory allocation through three sections:

| Section | Address Range | Initialized | `@load` / `@store` Lowering |
| :--- | :--- | :--- | :--- |
| `zp` | `0x00`..`0xFF` | No (error if initialized) | `LDZ`/`STZ` (`.2` for `u16`) |
| `rom` | `0x0100`..`0xFFFF` (in `.rom`) | Yes (required) | `LDA` (`.2` for `u16`) |
| `bss` | After `rom` in RAM | No (error if initialized) | `LDA`/`STA` (`.2` for `u16`) |

Whether `bss` starts zero-filled or `zp` short accesses wrap at `0xFF` depends
on the Uxn host. Programs that require guaranteed zeroing on soft reset should
clear `bss` explicitly using `@start(bss)` and `@end(bss)` (Section 12.1).

The `.rom` image starts at `0x0100` inside Uxn's 64 KiB address space, so
`@end(rom) <= 0x10000` (maximum `.rom` size is `0xFF00` / 65,280 bytes).

### 7.1 Top-Level Declarations and Pinned Overlays

```tulip
zp {
    player_x: u16
    player_y: u16
    frame:    u8
}

bss {
    @align(256)
    screen_buf: [u8; 256]
    enemies:    [Enemy; 16]
}

rom {
    title: [u8; _] = "Tulip Demo\0"
    label: [u8; _] = @pstr("Tulip")
    font:  [u8; _] = @embed("assets/font.chr")

    @align(256)
    sine_lut: [u8; 256] = @embed("assets/sine256.bin")

    handlers: [u16; 3] = [@addr(on_idle), @addr(on_walk), @addr(on_jump)]
    zeros:    [u8; 16] = [0x00; 16]
    hero:     Enemy    = { x: 0x0040, y: 0x0020, hp: 10, state: State.Idle }
}
```

Every `rom` slot requires an explicit type annotation. Array types may use `_`
as the length (`[T; _]`) to infer element count from a string literal,
`@pstr`/`@pstr.2`, `@embed`, `@icn`/`@chr`, array list, or repeat initializer.
When an explicit length is given, the assembler checks that the byte length
matches exactly. For `[T; _]` with `@embed`, the file size must be a multiple
of `@sizeof(T)`. Zero-length arrays (`[T; 0]`, empty strings, and 0-byte
`@embed` files) are errors.

Struct literal fields (`{ x: ..., y: ... }`) may appear in any order.
Duplicate, unknown, or missing non-padding fields are errors. Fields whose
names begin with `_` may be omitted and default to zero bytes.

#### Pinned `zp` and `bss` Overlays (`@ ADDR`)

Top-level `zp` and `bss` blocks may optionally specify a fixed base address:

```tulip
zp @ 0xF0 {
    boot_flags: u8
    boot_arg:   u16
}

bss @ 0xF000 {
    shared_buf: [u8; 256]
}
```

- `@ ADDR` is allowed only on top-level `zp` and `bss` blocks. Pinning `rom`
  slots or procedures is not supported (use `vector reset` for `0x0100` and
  `@align(N)` for alignment).
- Auto-allocated `zp` packs linearly from `0x00`. Auto-allocated `bss` packs
  linearly from `@end(rom)`. Pinned blocks must fit inside their section's
  address range (`0x00`..`0xFF` for `zp`, `0x0100`..`0xFFFF` for `bss`), must
  not overlap each other, and must not overlap auto-allocated `zp`, `rom`, or
  `bss`. Any collision is an error.
- `@start(bss)` and `@end(bss)` report the auto-allocated `bss` region.

### 7.2 Procedure-Scoped Sections and Constants

`zp`, `bss`, `rom`, and `const` declarations may appear inside a `proc` or
`vector`:

- Scope is the enclosing `proc` or `vector`. Duplicate names in the same scope
  are errors. Local sections cannot be marked `pub` or pinned with `@ ADDR`.
- Storage is static (not re-entrant), allocated in the global `zp`, `bss`, or
  `rom` regions and mangled as `module::proc::slot` in `.rom.sym`.
- Procedure-scoped `rom` data is emitted in the ROM data region, never inline
  with executable code.

### 7.3 Memory Built-ins

- `@load(slot)` -- `( -- value )`. Emits `LIT <zp> LDZ[2]` for `zp`, or
  `LIT2 <addr> LDA[2]` for `rom` and `bss`. Valid modes: `.r`.
- `@store(slot)` -- `( value -- )`. Emits `LIT <zp> STZ[2]` for `zp`, or
  `LIT2 <addr> STA[2]` for `bss`. Valid modes: `.k`, `.r`, `.kr`. Use
  `@addr(slot) sta` or `@addr(slot) sta.2` for explicit writes to ROM-backed
  RAM.
- `@store.k(slot)` -- `( value -- value )`. Emits `LIT <zp> STZ[2]k POP` for
  `zp`, or `LIT2 <addr> STA[2]k POP2` for `bss`. Cleanup width matches the
  generated address width.

`[2]` indicates short mode for `u16` and `u16`-backed enums. `u8` and
`u8`-backed enums use byte mode. With `.r`, return-stack mode applies to all
emitted instructions, including the address literal and any cleanup.

### 7.4 Slot Paths, Field Access, and Indexing

`@load`, `@store`, `@addr`, `@sizeof`, and `@len` accept a slot path:

```tulip
zp  { active: u16 }
bss {
    enemies: [Enemy; 16]
    hero:    Enemy
}

@load(hero.hp)         // ( -- value )
@load(enemies[3].hp)   // ( -- value )
```

- Grammar: `slot` with an optional `alias::` prefix, followed by any sequence
  of `.field` and `[ConstExpr]` steps. The effective address is folded at
  assembly time as `slot_addr + sum(index * sizeof(elem)) + sum(field_offset)`.
- Lowering follows Section 7.3. A `zp` path must fold to an address `<= 0xFF`
  (error otherwise) and uses `LDZ`/`STZ`. `rom` and `bss` paths use
  `LDA`/`STA`.
- Runtime indexing with `@elem(elem_path)` -- `( index -- address )`:
  The path must contain exactly one `[_]` placeholder on an array-typed step;
  all other array indices must be constant expressions. Zero or multiple `[_]`
  placeholders, or `[_]` on a non-array step, are errors.
  - The index on the stack is `u16` (widen an 8-bit index explicitly, for
    example `0x00u8 swp`).
  - General lowering: `LIT2 <stride> MUL2 LIT2 <folded_base> ADD2` (8 bytes).
  - Stride-1 elision: when `<stride> == 1`, `LIT2 0x0001 MUL2` is omitted and
    `@elem` lowers to `LIT2 <folded_base> ADD2` (4 bytes; 5 bytes with `.k`).
  - The result is a `u16` absolute address; read or write it with `lda`/`sta`
    (or `.2` for `u16`).
  - `@elem.k(...)` -- `( index -- index address )`: prefixes `DUP2`.
  - `.r` applies return-stack mode to every emitted instruction and composes
    with `.k`.

## 8. Data Types: `struct` and `enum`

### 8.1 `struct`

Structs are strictly packed with no hidden alignment padding. Empty structs are
disallowed. Multiple `_`-prefixed padding fields may appear in the same struct.

```tulip
struct Enemy {
    x:     u16,   // offset 0
    y:     u16,   // offset 2
    hp:    u8,    // offset 4
    state: State, // offset 5
}                 // @sizeof(Enemy) == 6u16
```

### 8.2 `enum`

Typed integer enumerations backed by `u8` or `u16`. Values auto-increment when
omitted. Enum variants may be combined with bitwise operators in compile-time
expressions.

```tulip
enum State : u8 {
    Idle = 0,
    Walk,         // 1
    Jump,         // 2
}

enum SpriteMode : u8 {
    LayerFg = 0b0100_0000,
    FlipX   = 0b0001_0000,
    FlipY   = 0b0010_0000,
    Color1  = 0b0000_0001,
}

(SpriteMode.LayerFg | SpriteMode.FlipX | SpriteMode.Color1) @out(scr::Screen.sprite)
```

## 9. Procedures, Vectors, and `inline proc`

### 9.1 `proc`

```tulip
pub proc add_pair(a: u16, b: u16 -> sum: u16) {
    add.2
}

proc stash_short(a: u16 | -> | a: u16) {
    sth.2
}
```

- Auto-return: `JMP2r` is appended at the closing brace. Optional elision of
  unreachable trailing epilogues is controlled by `--opt-epilogue`.
- Signatures: `(in -> out)` (with optional `|` separating WST and RST) document
  the stack effect. They do not create local variables or insert shuffling.
- `call <proc>` emits `JSI <proc>`.
- `tail <proc>` emits `JMI <proc>`.
- `return` emits `JMP2r` inside a `proc` and `BRK` inside a `vector`.

### 9.2 `vector`

```tulip
vector reset {
    @addr(on_frame) @out(scr::Screen.vector)
}

vector on_frame {
    // ...
} // auto-appends BRK
```

- Entry point: when assembling a ROM image, the root module must define exactly
  one `vector reset`, placed at `0x0100`. Other vectors are placed in ROM.
- Auto-break and early return: `BRK` is appended at the closing brace, and
  `return` inside a `vector` emits `BRK`.

### 9.3 `inline proc`

Hygienic, AST-level expansion with optional typed compile-time parameters in
`[...]`:

```tulip
pub inline proc set_palette[const r: u16, const g: u16, const b: u16]( -> ) {
    r @out(sys::System.r)
    g @out(sys::System.g)
    b @out(sys::System.b)
}

inline proc add_const[const k: u16](x: u16 -> sum: u16) {
    k add.2
}

inline proc double(x: u16 -> res: u16) {
    dup.2 add.2
}

call set_palette[0x0f08u16, 0x0f04u16, 0x0f02u16]
@load(score) call add_const[10u16] call double @store(score)
```

Expansion rules:

- Non-parameter symbols inside the body resolve in the defining module's scope.
- `const` parameters are substituted as typed AST expressions bound in the
  caller's scope, allowing Pass-2 values (such as `@addr(handler)` or
  `@end(bss)`) to be passed into emission positions. Pass-1-only positions
  (such as `@align`, array lengths, and `when`) still require Pass-1-evaluable
  expressions.
- Local labels are alpha-renamed per expansion site.
- Procedure-scoped `zp`, `bss`, and `rom` slots are duplicated per expansion
  site with distinct mangled static names.
- `return`, `break`, and `continue` target the caller's enclosing `proc`,
  `vector`, or loop.
- Direct or mutual recursion of `inline proc` is an error.
- `tail` cannot target an `inline proc`.

## 10. Structured Control Flow and Branching

Conditional branches pop a `u8` condition from WST (`0` = false, non-zero =
true).

### 10.1 `if`, `elif`, and `else`

```tulip
@load(hp) 0x00u8 equ if {
    call on_death
} elif { @load(hp) 0x05u8 lth } {
    call on_low_hp
} else {
    call on_hit
}
```

- Each `if` or `elif` false branch targets the start of the next `elif`
  condition, the `else` block, or the end of the statement. When a following
  `elif` or `else` arm exists, the preceding arm's body ends with `JMI <end>`.
- General lowering: `LIT 0x00 EQU JCI <false_target>` (6 bytes).
- Comparison-inversion peephole: if the item immediately preceding `if` (or the
  final item of an `elif`/`while` condition block) is `equ` or `neq` with only
  the `2` and/or `k` mode flags (never `.r`), and there is no local label
  between the comparison and the branch (including a trailing label at the end
  of a condition block), the assembler swaps `equ` and `neq` and emits a single
  3-byte `JCI <false_target>`. `lth` and `gth` are not inverted; use `unless`
  or `until` for direct `JCI` branches on inequalities.
- Inside a loop, `if { break }` or `if { continue }` with no `elif`/`else` arm
  and no local label inside the block takes precedence and emits a single
  3-byte `JCI <loop_end>` or `JCI <loop_start>`.

### 10.2 `unless`

```tulip
@load(hp) 0x00u8 equ unless {
    call take_damage
} else {
    call on_death
}
```

Emits `JCI <false_target>` directly (skips the primary block when the top byte
is non-zero). If `else` is present, emits `JMI <end>` after the primary block
followed by the `else` block.

### 10.3 `loop`, `while`, and `until`

```tulip
loop {
    equ.2k if { break }
    inc.2
}

while { @load(count) 0x00u8 neq } {
    @load(count) 0x01u8 sub @store(count)
}

until { @load(p) LIMIT gth.2 } {
    @load(p) inc.2 @store(p)
}
```

- `break` emits `JMI <loop_end>`.
- `continue` emits `JMI <loop_start>` (body start for `loop`; condition start
  for `while` and `until`). Both require an enclosing loop.
- `while` evaluates the condition block, emits the false branch from Section
  10.1 to exit (including comparison inversion), executes the body, and jumps
  back to the condition.
- `until` evaluates the condition block, emits `JCI <loop_end>` directly,
  executes the body, and jumps back to the condition.
- `loop` jumps back unconditionally to the start of its body.

### 10.4 `match` and `match.2`

Dispatches on a `u8` (`match`) or `u16` (`match.2`) discriminant on top of WST,
consuming it before entering the matched arm (or on fallthrough when no
wildcard arm is present):

```tulip
@in(varv::Controller.key)
match {
    'w', 'W' => { call move_up }
    's', 'S' => { call move_down }
    'q'      => { call varv::halt }
    _        => { }
}
```

- Patterns are compile-time constant expressions matching the `match` width
  (`u8` or `u16`). Duplicate pattern values are errors.
- An optional wildcard arm `_ => { ... }` may appear last only.
- Lowering:
  - Single-pattern arm `P`:
    `DUP[2] LIT[2] <P> NEQ[2] JCI <next_arm> POP[2] <body_stmts> [JMI <end>]`
  - Multi-pattern arm `P1, P2, ...`:
    for each `Pi`: `DUP[2] LIT[2] <Pi> EQU[2] JCI <arm_body>`; then
    `JMI <next_arm> <arm_body>: POP[2] <body_stmts> [JMI <end>]`
  - Wildcard arm (or fallthrough if omitted): `POP[2]` followed by wildcard
    statements if any.
  - The final arm omits the trailing `JMI <end>` when it is a wildcard arm
    (control falls directly through to `<end>`). When no wildcard arm is
    present, the final pattern arm emits `JMI <end>` to skip the mismatch
    fallthrough `POP[2]`.

## 11. Stack Permutation Solver (`perm`)

`perm` synthesizes a sequence of Uxn stack opcodes to rearrange declared
suffixes of WST and (optionally) RST. Lists are written bottom-to-top.

```tulip
perm [a: u16, b: u16] -> [a, b, a, b]
perm [x: u16, y: u16, w: u16, h: u16] -> [x, y, w, h, x, y]
perm [a: u8, b: u16] -> [b, a]
perm [a: u16, b: u8 | ] -> [a | b]
```

### Normative Contract

The search algorithm is implementation-defined. Every conforming assembler must
guarantee:

1. Semantic equivalence: the emitted sequence transforms the declared WST/RST
   input suffixes into the exact requested output suffixes, preserving byte
   order within every `u16` item.
2. Input and output rules: an optional `|` separates WST (left) and RST
   (right); omitting `|` leaves RST unchanged. Input items must be scalar
   (`u8`, `u16`, or `enum`). Duplicate input names across both stacks and
   output names absent from the input list are errors. Unused inputs may be
   dropped. Empty lists are permitted (for example `perm [a: u16] -> []` lowers
   to `pop.2`, and `perm [] -> []` emits zero bytes).
3. Working-area isolation: pre-existing bytes below either declared suffix must
   not be read or modified, and all temporary bytes must be removed before
   exit.
4. Allowed instructions: only `dup`, `pop`, `nip`, `swp`, `rot`, `ovr`, and
   `sth` (with any `.2`, `.k`, `.r` mode combinations).
5. Determinism: identical inputs and flags must produce identical output.
6. Failure mode: if no valid sequence is found within search bounds, report an
   error advising the programmer to split the permutation.
7. Auditability: `--explain-perm` prints the synthesized opcodes for every
   `perm` statement.

Finding a shortest sequence with ties broken in ascending opcode-byte order is
recommended; identity permutations should emit zero bytes.

## 12. Built-ins and Compile-Time Expressions

### 12.1 Built-in Reference

Mode flags on built-ins are placed before the parentheses (`@addr.r(foo)`,
`@rel.2r('loop)`, `@out.kr(Screen.x)`). Unsupported mode flags are errors.

`.2` is accepted on a built-in only when the operation supports both 8-bit and
16-bit widths and cannot infer width from its operand (`@rel`/`@rel.2`,
`@pstr`/`@pstr.2`).

| Built-in | Context | Valid Modes | Description |
| :--- | :--- | :--- | :--- |
| `@load(slot)` | Code | `.r` | Load scalar slot or slot path (Sections 7.3, 7.4). |
| `@store(slot)` | Code | `.k`, `.r`, `.kr` | Store scalar `zp` or `bss` slot or slot path. |
| `@elem(elem_path)` | Code | `.k`, `.r`, `.kr` | Runtime element address `( index -- addr )` (`u16`). |
| `@in(Dev.f)` | Code | `.r` | Read scalar device field (Section 6.2). |
| `@out(Dev.f)` | Code | `.k`, `.r`, `.kr` | Write scalar device field. |
| `@addr(sym)` | Code / Data | `.r` (Code) | Absolute address of label, proc, vector, or slot path (`u16`). |
| `@rel(sym)` | Direct emission | `.r` (Code) | Signed 8-bit relative offset (`u8`, range `-128..127`). |
| `@rel.2(sym)` | Direct emission | `.r` (Code) | 16-bit relative displacement (`u16`). |
| `@port(Dev.f)` | Code / Data | `.r` (Code) | 8-bit device port address (`u8`). |
| `@sizeof(T \| slot)` | Code / Data | `.r` (Code) | Packed byte size of type or slot path (`u16`). |
| `@len(slot)` | Code / Data | `.r` (Code) | Element count of an array slot or path (`u16`). |
| `@offsetof(S, f)` | Code / Data | `.r` (Code) | Byte offset of field `f` in struct `S` (`u16`). |
| `@start(sec)` | Code / Data | `.r` (Code) | Start address of `zp`, `rom`, or auto-allocated `bss` (`u16`). |
| `@end(sec)` | Code / Data | `.r` (Code) | Exclusive end address of `zp`, `rom`, or auto-allocated `bss` (`u16`). |
| `@size(sec)` | Code / Data | `.r` (Code) | Allocated byte count of `zp`, `rom`, or auto-allocated `bss` (`u16`). |
| `@sft(l, r)` | Code / Data | `.r` (Code) | Packs `(l << 4) \| r` (`u8`) for `sft` (`l`, `r` in `0..15`). |
| `@hi(expr)` | Code / Data | `.r` (Code) | High byte `(expr >> 8) & 0xFF` (`u8`). |
| `@lo(expr)` | Code / Data | `.r` (Code) | Low byte `expr & 0xFF` (`u8`). |
| `@embed("path")` | `rom` | none | Raw bytes read from file relative to source file. |
| `@pstr("...")` | `rom` | `.2` | 1-byte (max 255) or big-endian 2-byte (max 65535) length prefix plus bytes. |
| `@icn(r0, ..., r7)` | `rom` | none | 8x8 1bpp sprite (8 bytes, MSB leftmost) from 8 strings of length 8 using `.`, ` `, `0` and `#`, `1`. |
| `@chr(r0, ..., r7)` | `rom` | none | 8x8 2bpp tile (16 bytes: low plane bytes `0..8`, high plane bytes `8..16`, MSB leftmost) from 8 strings of length 8 using `.`, ` `, `0`, `1`, `2`, `3`, `#`. |
| `@align(N)` | `rom` / `bss` / `zp` | none | Align address to next multiple of `N` (positive power of 2). |
| `@raw(item, ...)` | Code / `rom` | none | Emit raw opcode bytes and values without `LIT`/`LIT2`. |
| `@assert(c, "m")` | Top-level / Code | none | Abort assembly with `"m"` if `c == 0`. Not valid inside `zp`/`bss`/`rom` blocks. |

### 12.2 Compile-Time Expressions

Expressions evaluate using 64-bit signed integer arithmetic. Operator
precedence from highest to lowest:

1. Unary: `-`, `~`, `!`
2. Cast: `as u8`, `as u16` (left-associative, chainable)
3. Multiplicative: `*`, `/`, `%`
4. Additive: `+`, `-`
5. Shift: `<<`, `>>`
6. Relational: `<`, `<=`, `>`, `>=`
7. Equality: `==`, `!=`
8. Bitwise AND: `&`
9. Bitwise XOR: `^`
10. Bitwise OR: `|`
11. Logical AND: `&&`
12. Logical OR: `||`

Width and range rules:

- Unsized values assigned to `u8` or `u16` targets (`const`, `enum`, `rom`) are
  range-checked (`0..255` or `0..65535`).
- Explicit `as u8` and `as u16` casts perform two's complement truncation
  (modulo `2^8` or `2^16`; for example `(-1 as u16)` yields `0xFFFFu16`).
- Comparisons and logical operators yield `u8` (`0` or `1`).
- Mixing explicit `u8` and `u16` operands requires an explicit cast (except as
  shift counts or logical-operator operands).
- Compound constant expressions in code blocks must be wrapped in parentheses
  (with optional trailing `.r`).

Relative offsets (`@rel` and `@rel.2`):

- Because relative offsets depend on their exact emission PC, `@rel` and
  `@rel.2` are valid only in direct emission positions: code push, raw immediate
  branch operand, `rom` initializer element, or `@raw` item. They are not
  valid in `const`, `enum`, `when`, `@assert`, or compound arithmetic.
- `@rel(sym)` (`u8`): `delta = addr(sym) - base`, range-checked to
  `-128..127` and encoded as two's complement `u8`. In code blocks (implicit
  `LIT`), `base = addr_after_LIT + 1` (accounting for the following 1-byte
  opcode such as `ldr`, `str`, `jmp`, `jcn`, or `jsr`). In `rom` and `@raw`,
  `base = addr_after_byte`.
- `@rel.2(sym)` (`u16`): `(addr(sym) - base) mod 65536`. For an implicit push,
  `base = addr_after_LIT2`. For raw immediate branches (`jci`/`jmi`/`jsi`),
  `rom`, or `@raw`, `base = addr_after_operand`.

Section boundaries (`@start`, `@end`, `@size`):

- Evaluated in Pass 2 after layout and optional dead-code elimination. Valid in
  code, `rom`, and `@assert`, but not in Pass-1 `when` conditions. For an empty
  section, `@size(sec) == 0u16` and `@start(sec) == @end(sec)`.

### 12.3 Conditional Compilation (`when` / `else`)

```tulip
when DEBUG {
    0x01u8 @out(sys::System.debug)
} else {
    // release variant
}
```

Evaluated in Pass 1 using command-line defines (`-d`/`--define`) and pure
constant expressions independent of type layouts, addresses, or Pass-2 section
boundaries. Undefined bare identifiers in `when` evaluate to `0`. `when`
blocks cannot be marked `pub`.

## 13. Assembly Model and Tooling

Tulip uses a two-pass assembly model with no arbitrary rescanning or
fixed-point iteration:

1. Pass 1 -- load, prune, resolve, and expand:
   - Parse each imported `.tul` module in topological import order (circular
     imports are an error).
   - Evaluate top-level and statement-level `when` blocks using CLI defines and
     pure constant expressions.
   - Resolve `enum`, `struct`, `device`, `const`, and slot declarations in
     dependency order (with cycle detection) and compute type/device layouts.
   - Expand `inline proc` calls hygienically (alpha-renaming local labels,
     duplicating proc-scoped slots, substituting `const` arguments as typed
     AST expressions).
   - Run the `perm` solver (Section 11) and lower `perm` statements into stack
     opcodes.
2. Pass 2 -- reachability, lowering, layout, and emit:
   - Dead-code elimination of unused procedures and `rom` slots is off by
     default and enabled via `--dce`. When enabled, reachability starts from
     all `vector` declarations (including `vector reset`).
   - Lower code into fixed-size instructions and symbolic operands, applying
     size-changing peepholes (Section 10.1, Section 7.4 stride-1 elision, and
     optional `--opt-epilogue`) before assigning addresses.
   - Assign auto-allocated `zp` (`0x00`..`0xFF`), honoring `@align` and
     checking collisions with pinned `zp @ ADDR` blocks.
   - Assign `rom` starting at `0x0100`, placing `vector reset` first at
     `0x0100`, followed by remaining code and `rom` data, honoring `@align` and
     checking `@end(rom) <= 0x10000`.
   - Assign auto-allocated `bss` immediately after `@end(rom)`, honoring
     `@align` and checking collisions with `rom`, pinned `bss @ ADDR` blocks,
     and the `0xFFFF` address limit.
   - Evaluate Pass-2 `@assert` directives.
   - Backpatch addresses and relative offsets, emit `.rom`, and optionally emit
     `.rom.sym`.

### Symbol File (`.rom.sym`)

When requested, assemblers emit Beetbug/`uxndis`-compatible binary records
(`addr_hi`, `addr_lo`, UTF-8 name, `0x00`) using deterministic naming:

- Exported (`pub`) module symbols: `module::name`
- Private module symbols: `module::__name`
- Proc-scoped slots and local labels: `module::proc::slot`,
  `module::proc::'label`
- Expanded `inline proc` locals and slots: suffixed with a per-call-site index
  (for example `module::caller::__inline_0::slot`)

### Recommended CLI (Non-Normative)

Subcommands:

- `tulip asm main.tul [-o out.rom]` (aliases: `a`, `assemble`) -- assemble into
  a `.rom` image (default output `./<stem>.rom`).
- `tulip check main.tul` (alias: `c`) -- validate syntax, types, and lowering
  without emitting a `.rom` (allows modules without `vector reset`).
- `tulip fmt main.tul` (aliases: `f`, `format`) -- format source files.

Recommended options:

- `-i, --include DIR` -- add module search directory (repeatable).
- `-d, --define NAME[=VALUE]` -- define constant for `when` blocks.
- `-s, --sym` -- emit `<out>.sym` debug symbols.
- `--map` -- print `@start`, `@end`, `@size`, and free headroom for `zp`,
  `rom`, `bss`, and pinned overlays.
- `--explain-perm` -- print synthesized opcodes for every `perm`.
- `--explain-peephole` -- print every peephole rewrite applied.
- `--dce` -- enable dead-code elimination of unused procs and `rom` slots.
- `--opt-epilogue` -- elide unreachable trailing `JMP2r`/`BRK`.
- `-w, --warning RULE` -- configure warning behavior (for example
  `no-device-overlap`, `no-device-size`, `as-error`).
- `--color auto|always|never` -- control ANSI color output.
- `--verbose` -- print progress details for debugging the assembler.
- `--quiet` -- suppress all output (including warnings); report status by exit
  code only.
- `-h, --help` / `-V, --version` -- print help or version and exit.

### Static Stack Checking (Future Extension, Non-Normative)

Uxn's two 256-byte circular stacks wrap silently instead of faulting. Tulip
v1.0 does not require static stack-depth verification. A future opt-in pass may
verify that:

- `if`, `unless`, `while`, and `until` conditions leave one `u8` on WST.
- `proc` bodies match their declared `(in -> out)` signatures.
- `inline proc` bodies without escaping control flow match their signatures at
  definition time, and those with escapes are checked after expansion.
- `vector` bodies warn if either stack is left unbalanced.

## 14. Reference Grammar (EBNF)

```ebnf
Module         = { Import | TopDecl } ;
Import         = "import" STRING [ "as" IDENT ] ;
TopDecl        = TopWhenBlock
               | AssertCall
               | [ "pub" ] ( ConstDecl | StructDecl | EnumDecl
                           | DeviceDecl | TopSectionDecl
                           | ProcDecl | InlineProcDecl | VectorDecl ) ;
TopWhenBlock   = "when" ConstExpr "{" { TopDecl } "}" [ "else" "{" { TopDecl } "}" ] ;

ConstDecl      = "const" IDENT ":" ScalarType "=" ConstExpr ;
ScalarType     = IntType | QualIdent ;
StructDecl     = "struct" IDENT "{" [ StructField { "," StructField } [ "," ] ] "}" ;
StructField    = IDENT ":" Type ;
EnumDecl       = "enum" IDENT ":" IntType "{" [ EnumItem { "," EnumItem } [ "," ] ] "}" ;
EnumItem       = IDENT [ "=" ConstExpr ] ;
DeviceDecl     = "device" IDENT "@" ConstExpr "{" [ DeviceField { "," DeviceField } [ "," ] ] "}" ;
DeviceField    = ( IDENT | "vector" ) ":" Type ;

TopSectionDecl = ( "zp" | "bss" ) [ "@" ConstExpr ] "{" { TopSlotDecl } "}"
               | "rom" "{" { TopRomItem } "}" ;
LocalSection   = ( "zp" | "bss" ) "{" { LocalSlotDecl } "}"
               | "rom" "{" { LocalRomItem } "}" ;
TopSlotDecl    = [ "@align" "(" ConstExpr ")" ] [ "pub" ] IDENT ":" Type ;
LocalSlotDecl  = [ "@align" "(" ConstExpr ")" ] IDENT ":" Type ;
TopRomItem     = [ "@align" "(" ConstExpr ")" ] [ "pub" ] IDENT ":" RomType "=" RomValue ;
LocalRomItem   = [ "@align" "(" ConstExpr ")" ] IDENT ":" RomType "=" RomValue ;
RomType        = Type | "[" Type ";" "_" "]" ;
RomValue       = STRING
               | "@embed" "(" STRING ")"
               | "@pstr" [ ".2" ] "(" STRING ")"
               | "@icn" "(" STRING { "," STRING } [ "," ] ")"
               | "@chr" "(" STRING { "," STRING } [ "," ] ")"
               | RawCall
               | ConstExpr
               | "[" RomValue ";" ConstExpr "]"
               | "[" [ RomValue { "," RomValue } [ "," ] ] "]"
               | "{" [ RomFieldInit { "," RomFieldInit } [ "," ] ] "}" ;
RomFieldInit   = IDENT ":" RomValue ;

ProcName       = IDENT | Mnemonic ;
ProcDecl       = "proc" ProcName StackSig Block ;
InlineProcDecl = "inline" "proc" ProcName [ "[" [ ConstParamList ] "]" ] StackSig Block ;
StackSig       = "(" [ StackSide ] [ "->" [ StackSide ] ] ")" ;
StackSide      = [ SigList ] [ "|" [ SigList ] ] ;
SigList        = SigItem { "," SigItem } [ "," ] ;
SigItem        = IDENT ":" ScalarType ;
ConstParamList = ConstParam { "," ConstParam } [ "," ] ;
ConstParam     = "const" IDENT ":" ScalarType ;
VectorDecl     = "vector" IDENT Block ;

StmtWhenBlock  = "when" ConstExpr Block [ "else" Block ] ;
Block          = "{" { Stmt } "}" ;
Stmt           = LocalSection | ConstDecl | StmtWhenBlock | LocalLabel
               | IfStmt | UnlessStmt | LoopStmt | WhileStmt | UntilStmt | MatchStmt
               | "break" | "continue" | "return"
               | "call" CallTarget [ "[" [ ConstArgList ] "]" ]
               | "tail" CallTarget
               | PermStmt | BuiltinCall | RawOpcode
               | Literal [ ".r" ] | "(" ConstExpr ")" [ ".r" ]
               | ConstRef [ ".r" ] ;

CallTarget     = QualIdent | Mnemonic ;
ConstArgList   = ConstExpr { "," ConstExpr } [ "," ] ;
ConstRef       = QualIdent [ "." IDENT ] ;

IfStmt         = "if" Block { "elif" Block Block } [ "else" Block ] ;
UnlessStmt     = "unless" Block [ "else" Block ] ;
LoopStmt       = "loop" Block ;
WhileStmt      = "while" Block Block ;
UntilStmt      = "until" Block Block ;
MatchStmt      = "match" [ ".2" ] "{" { MatchArm } "}" ;
MatchArm       = ( "_" | ConstExpr { "," ConstExpr } ) "=>" Block [ "," ] ;
PermStmt       = "perm" "[" [ PermInList ] [ "|" [ PermInList ] ] "]"
                 "->" "[" [ PermOutList ] [ "|" [ PermOutList ] ] "]" ;
PermInList     = SigItem { "," SigItem } [ "," ] ;
PermOutList    = IDENT { "," IDENT } [ "," ] ;

BuiltinCall    = RawCall | AssertCall
               | "@" BuiltinName [ "." Mode ] "(" [ ArgList ] ")" ;
RawCall        = "@" "raw" "(" [ RawItem { "," RawItem } [ "," ] ] ")" ;
RawItem        = RawOpcodeByte | ConstExpr ;
RawOpcodeByte  = "brk" | "jci" | "jmi" | "jsi"
               | "lit" [ "." ( "2" | "r" | "2r" ) ]
               | StackOpcode [ "." Mode ] ;
AssertCall     = "@" "assert" "(" ConstExpr "," STRING ")" ;
ArgList        = Arg { "," Arg } [ "," ] ;
Arg            = SectionName | DeviceRef | ElemPath | SlotPath | LocalRef
               | Type | ConstExpr | STRING ;
SectionName    = "zp" | "rom" | "bss" ;
DeviceRef      = QualIdent "." ( IDENT | "vector" ) ;

RawOpcode      = "brk" | StackOpcode [ "." Mode ]
               | ( "jci" | "jmi" | "jsi" ) ( CodeTarget | ImmediateValue ) ;
ImmediateValue = Literal | ValueBuiltin | "(" ConstExpr ")" ;
ValueBuiltin   = "@" ValueBuiltinName [ "." Mode ] "(" [ ArgList ] ")" ;
CodeTarget     = QualIdent | Mnemonic | LocalRef ;
LocalLabel     = LocalRef ":" ;
LocalRef       = "'" IDENT ;
QualIdent      = ( IDENT | "self" ) "::" ( IDENT | Mnemonic ) | IDENT ;
IntType        = "u8" | "u16" ;
Type           = IntType | QualIdent | "[" Type ";" ConstExpr "]" ;

SlotPath       = QualIdent { "[" ConstExpr "]" } { "." IDENT { "[" ConstExpr "]" } } ;
ElemPath       = QualIdent { ElemIndex } { "." IDENT { ElemIndex } } ;
ElemIndex      = "[" ( "_" | ConstExpr ) "]" ;

ConstExpr      = LogOrExpr ;
LogOrExpr      = LogAndExpr { "||" LogAndExpr } ;
LogAndExpr     = BitOrExpr { "&&" BitOrExpr } ;
BitOrExpr      = BitXorExpr { "|" BitXorExpr } ;
BitXorExpr     = BitAndExpr { "^" BitAndExpr } ;
BitAndExpr     = EqExpr { "&" EqExpr } ;
EqExpr         = RelExpr { ( "==" | "!=" ) RelExpr } ;
RelExpr        = ShiftExpr { ( "<" | "<=" | ">" | ">=" ) ShiftExpr } ;
ShiftExpr      = AddExpr { ( "<<" | ">>" ) AddExpr } ;
AddExpr        = MulExpr { ( "+" | "-" ) MulExpr } ;
MulExpr        = CastExpr { ( "*" | "/" | "%" ) CastExpr } ;
CastExpr       = UnaryExpr { "as" IntType } ;
UnaryExpr      = ( "-" | "~" | "!" ) UnaryExpr | PrimaryConst ;
PrimaryConst   = INT_LIT | CHAR_LIT | ValueBuiltin | QualIdent [ "." IDENT ]
               | "(" ConstExpr ")" ;

Literal        = INT_LIT | CHAR_LIT ;
Mode           = "2" | "k" | "r" | "2k" | "2r" | "kr" | "2kr" ;
```

`Mnemonic` covers all 36 lowercase Uxn mnemonics in Section 3. `StackOpcode`
covers the mnemonics in Section 3 other than `brk`, `lit`, `jci`, `jmi`, and
`jsi`. `ValueBuiltinName` covers `addr`, `rel`, `port`, `sizeof`, `len`,
`offsetof`, `start`, `end`, `size`, `sft`, `hi`, and `lo`. `BuiltinName` covers
`load`, `store`, `elem`, `in`, `out`, and `ValueBuiltinName`. Semantic checks
enforce valid modes and argument forms per built-in (Section 12.1), including
that `ElemPath` contains exactly one `[_]` placeholder (Section 7.4), that
`@rel` and `@rel.2` appear only in direct emission positions (Section 12.2),
and that `@addr`, `@rel`, and `@rel.2` accept `CodeTarget`.
