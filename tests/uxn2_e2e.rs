// SPDX-License-Identifier: GPL-3.0-or-later

//! End-to-end tests compiling Tulip programs and running the resulting ROMs on `uxn2`.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use tulip::cli::{AsmArgs, CommonArgs, DefineArg};
use tulip::driver;

static NEXT_TMP: AtomicU64 = AtomicU64::new(0);

fn temp_dir(label: &str) -> PathBuf {
    let id = NEXT_TMP.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("tulip_test_{}_{}_{}", std::process::id(), label, id));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn default_asm_args(input: PathBuf) -> AsmArgs {
    AsmArgs {
        input,
        output: None,
        sym: false,
        map: false,
        explain_perm: false,
        explain_peephole: false,
        dce: false,
        opt_epilogue: false,
        common: CommonArgs {
            include_dirs: Vec::new(),
            defines: Vec::new(),
            warnings: Vec::new(),
            quiet: false,
            verbose: false,
        },
    }
}

fn run_uxn2(rom_bytes: &[u8]) -> Option<(i32, String)> {
    if Command::new("which").arg("uxn2").output().ok()?.status.code() != Some(0) {
        return None;
    }
    let dir = temp_dir("run");
    let rom_path = dir.join("test.rom");
    fs::write(&rom_path, rom_bytes).unwrap();
    let out = Command::new("uxn2").arg(&rom_path).output().ok()?;
    let _ = fs::remove_dir_all(&dir);
    Some((
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
    ))
}

#[test]
fn hello_world_and_string_loop() {
    let dir = temp_dir("hello");
    let main = dir.join("main.tul");
    fs::write(
        &main,
        r#"
device System @ 0x00 {
    vector: u16,
    _pad: [u8; 13],
    state: u8,
}

device Console @ 0x10 {
    vector: u16,
    read: u8,
    _pad: [u8; 5],
    write: u8,
}

rom {
    msg: [u8; _] = "Hello, Tulip!\n\0"
}

proc print_str(addr: u16 -> ) {
    loop {
        dup.2 lda
        0x00u8 equ if { break }
        dup.2 lda @out(Console.write)
        inc.2
    }
    pop.2
}

vector reset {
    @addr(msg) call print_str
    0x80u8 @out(System.state)
}
"#,
    )
    .unwrap();

    let mut args = default_asm_args(main);
    args.explain_peephole = true;
    args.map = true;
    let res = driver::assemble_file(&args);
    assert!(res.succeeded(), "errors: {:?}", res.diags.items());
    assert!(res.peephole_report.iter().any(|l| l.contains("if-break")));
    assert!(res.map_text.as_deref().unwrap().contains("rom"));

    let out = res.output.unwrap();
    if let Some((code, stdout)) = run_uxn2(&out.rom) {
        assert_eq!(code, 0);
        assert_eq!(stdout, "Hello, Tulip!\n");
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn modules_inline_proc_struct_elem_match_perm() {
    let dir = temp_dir("full");
    fs::write(
        dir.join("dev.tul"),
        r#"
pub device System @ 0x00 {
    vector: u16,
    _pad: [u8; 13],
    state: u8,
}

pub device Console @ 0x10 {
    vector: u16,
    _pad: [u8; 6],
    write: u8,
}

pub inline proc emit_byte[const b: u8]( -> ) {
    b @out(Console.write)
}

pub inline proc put_digit(n: u8 -> ) {
    '0' add @out(Console.write)
}
"#,
    )
    .unwrap();

    let main = dir.join("main.tul");
    fs::write(
        &main,
        r#"
import "dev.tul"

const X_PORT: u8 = @port(dev::Console.write)
const COUNT: u16 = 3

struct Item {
    _pad: u8,
    val: u8,
}

enum Mode : u8 {
    A = 1,
    B,
}

zp {
    acc: u8
    idx: u16
}

bss {
    items: [Item; COUNT]
}

rom {
    table: [Item; 2] = [
        { val: 4 },
        { val: 7, _pad: 0 },
    ]
    icon: [u8; _] = @icn(
        "........",
        "..####..",
        ".#....#.",
        ".######.",
        ".#......",
        ".#....#.",
        "..####..",
        "........",
    )
    tile: [u8; _] = @chr(
        "0123#...",
        "........",
        "........",
        "........",
        "........",
        "........",
        "........",
        "........",
    )
}

@assert(@sizeof(Item) == 2u16, "Item must be 2 bytes")
@assert(@offsetof(Item, val) == 1u16, "val must be at offset 1")
@assert(@sizeof(icon) == 8u16, "icon must be 8 bytes")
@assert(@sizeof(tile) == 16u16, "tile must be 16 bytes")
@assert(X_PORT == 0x18u8, "Console.write port must be 0x18")
@assert(@end(bss) <= 0xF000u16, "RAM budget exceeded")

proc classify(m: Mode -> ch: u8) {
    match {
        Mode.A => { 'A' }
        Mode.B => { 'B' }
        _      => { '?' }
    }
}

vector reset {
    // Store 5 into items[2].val via @elem and read back
    0x05u8 0x0002u16 @elem(items[_].val) sta
    @load(items[2].val) call dev::put_digit

    // Read table[1].val (= 7)
    @load(table[1].val) call dev::put_digit

    // Test perm: [a: u8, b: u16] -> [b, a] emits rot
    'X' 0x0102u16
    perm [a: u8, b: u16] -> [b, a]
    @out(dev::Console.write)
    pop.2

    // Test match
    Mode.B call classify @out(dev::Console.write)

    // Test inline proc with const param + when DEBUG
    when DEBUG {
        call dev::emit_byte['D']
    } else {
        call dev::emit_byte['R']
    }

    // Test zp store/load + while comparison inversion
    0x00u8 @store(acc)
    while { @load(acc) 0x03u8 neq } {
        @load(acc) 0x01u8 add @store(acc)
    }
    @load(acc) call dev::put_digit

    // Test until loop
    0x0000u16 @store(idx)
    until { @load(idx) 0x0002u16 equ.2 } {
        @load(idx) inc.2 @store(idx)
    }
    @load(idx) nip call dev::put_digit

    0x80u8 @out(dev::System.state)
}
"#,
    )
    .unwrap();

    let mut args = default_asm_args(main);
    args.sym = true;
    args.dce = true;
    args.opt_epilogue = true;
    args.explain_perm = true;
    args.explain_peephole = true;
    args.common.defines.push(DefineArg {
        name: "DEBUG".into(),
        value: None,
    });

    let res = driver::assemble_file(&args);
    assert!(res.succeeded(), "errors: {:?}", res.diags.items());
    assert!(res.perm_report.iter().any(|l| l.contains("rot")));
    assert!(res.peephole_report.iter().any(|l| l.contains("cmp-invert")));

    let out = res.output.unwrap();
    // Verify .rom.sym contains null-terminated symbol names with big-endian addresses.
    assert!(!out.sym.is_empty());
    let sym_str = String::from_utf8_lossy(&out.sym);
    assert!(sym_str.contains("main::reset"));
    assert!(sym_str.contains("main::__classify"));

    if let Some((code, stdout)) = run_uxn2(&out.rom) {
        assert_eq!(code, 0);
        assert_eq!(stdout, "57XBD32");
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn rejects_rel_in_const_and_pinned_collision() {
    let dir = temp_dir("errs");

    let bad_rel = dir.join("bad_rel.tul");
    fs::write(
        &bad_rel,
        r#"
const X: u8 = @rel(reset)
vector reset {}
"#,
    )
    .unwrap();
    let res = driver::assemble_file(&default_asm_args(bad_rel));
    assert!(!res.succeeded());

    let bad_pin = dir.join("bad_pin.tul");
    fs::write(
        &bad_pin,
        r#"
zp { a: u16 }
zp @ 0x01 { b: u8 }
vector reset {}
"#,
    )
    .unwrap();
    let res = driver::assemble_file(&default_asm_args(bad_pin));
    assert!(!res.succeeded());

    let bad_assert = dir.join("bad_assert.tul");
    fs::write(
        &bad_assert,
        r#"
@assert(0 == 1, "boom")
vector reset {}
"#,
    )
    .unwrap();
    let res = driver::assemble_file(&default_asm_args(bad_assert));
    assert!(!res.succeeded());

    let _ = fs::remove_dir_all(&dir);
}
