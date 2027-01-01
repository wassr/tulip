// SPDX-License-Identifier: GPL-3.0-or-later

//! Deep component stress tests targeting subtle edge cases across Pass 1,
//! `perm`, lowering, peepholes, `--dce`, layout, `.rom.sym`, `fmt`, and CLI.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use tulip::cli::{AsmArgs, CommonArgs, DefineArg};
use tulip::driver;
use tulip::fmt;

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

fn tmp_dir(label: &str) -> PathBuf {
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let d = std::env::temp_dir().join(format!("tulip_deep_{}_{}_{}", std::process::id(), label, id));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    d
}

fn args_for(input: PathBuf) -> AsmArgs {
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

fn has_uxn2() -> bool {
    Command::new("which")
        .arg("uxn2")
        .output()
        .is_ok_and(|o| o.status.success())
}

fn run_uxn2(rom: &[u8], tag: &str) -> Vec<u8> {
    let d = tmp_dir(tag);
    let p = d.join("p.rom");
    fs::write(&p, rom).unwrap();
    let out = Command::new("uxn2").arg(&p).output().unwrap();
    let _ = fs::remove_dir_all(&d);
    assert_eq!(out.status.code(), Some(0), "uxn2 exited {:?}", out.status.code());
    out.stdout
}

fn parse_sym(bytes: &[u8]) -> Vec<(u16, String)> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        assert!(i + 3 <= bytes.len(), "truncated sym record at {i}");
        let addr = u16::from_be_bytes([bytes[i], bytes[i + 1]]);
        i += 2;
        let nul = bytes[i..].iter().position(|&b| b == 0).expect("missing NUL in sym");
        let name = String::from_utf8(bytes[i..i + nul].to_vec()).expect("invalid UTF-8 in sym");
        out.push((addr, name));
        i += nul + 1;
    }
    out
}

#[test]
fn peephole_guards_and_opt_epilogue_semantics() {
    let d = tmp_dir("peephole");
    let main = d.join("main.tul");
    fs::write(
        &main,
        r#"
device System @ 0x00 { vector: u16, _pad: [u8; 13], state: u8 }
device Console @ 0x10 { vector: u16, _pad: [u8; 6], write: u8 }

// 1. equ.r MUST NOT trigger comparison-inversion peephole (result is on RST, not WST).
proc test_equ_r( -> ch: u8) {
    0x01u8.r 0x01u8.r equ.r
    0x01u8 if {
        pop.r 'A'
    } else {
        pop.r 'X'
    }
}

// 2. Intervening local label MUST inhibit comparison-inversion peephole.
proc test_intervening_label( -> ch: u8) {
    0x05u8 0x05u8 equ
    'mid:
    if { 'B' } else { 'X' }
}

// 3. Label inside `if { 'l: break }` MUST inhibit `if-break` peephole.
proc test_labeled_break( -> ch: u8) {
    loop {
        0x01u8 if {
            'brk:
            break
        }
    }
    'C'
}

// 4. `if { break } else { ... }` MUST NOT trigger `if-break` peephole.
proc test_break_with_else( -> ch: u8) {
    loop {
        0x01u8 if { break } else { 'Z' pop }
    }
    'D'
}

// 5. Trailing label after `return` MUST prevent --opt-epilogue from dropping trailing jmp.2r.
proc test_trailing_label_epilogue(flag: u8 -> ch: u8) {
    0x01u8 equ if {
        jmi 'late
    }
    'E'
    return
    'late:
    'F'
}

// 6. Unreachable trailing return after unconditional `return` IS elided by --opt-epilogue.
proc test_elidable_epilogue( -> ch: u8) {
    'G'
    return
}

vector reset {
    call test_equ_r @out(Console.write)
    call test_intervening_label @out(Console.write)
    call test_labeled_break @out(Console.write)
    call test_break_with_else @out(Console.write)
    0x00u8 call test_trailing_label_epilogue @out(Console.write)
    0x01u8 call test_trailing_label_epilogue @out(Console.write)
    call test_elidable_epilogue @out(Console.write)
    0x80u8 @out(System.state)
}
"#,
    )
    .unwrap();

    let mut args = args_for(main);
    args.opt_epilogue = true;
    args.explain_peephole = true;
    let res = driver::assemble_file(&args);
    assert!(res.succeeded(), "errors: {:?}", res.diags.items());

    // Confirm test_equ_r and test_intervening_label did NOT invert.
    assert!(
        !res.peephole_report.iter().any(|l| l.contains("equ.r")),
        "equ.r must never be inverted: {:?}",
        res.peephole_report
    );
    assert!(
        !res.peephole_report.iter().any(|l| l.contains("test_trailing_label_epilogue")),
        "trailing label must inhibit opt-epilogue: {:?}",
        res.peephole_report
    );
    assert!(
        res.peephole_report.iter().any(|l| l.contains("test_elidable_epilogue")),
        "expected opt-epilogue on test_elidable_epilogue: {:?}",
        res.peephole_report
    );

    if has_uxn2() {
        let out = run_uxn2(&res.output.unwrap().rom, "peephole_run");
        assert_eq!(out, b"ABCDEFG");
    }
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn all_return_stack_and_keep_builtins_on_uxn2() {
    let d = tmp_dir("r_builtins");
    let main = d.join("main.tul");
    fs::write(
        &main,
        r#"
device System @ 0x00 { vector: u16, _pad: [u8; 13], state: u8 }
device Console @ 0x10 { vector: u16, _pad: [u8; 6], write: u8 }

struct S { _p: u8, b: u8, w: u16 }

zp {
    zb: u8
    zw: u16
    zarr: [u8; 3]
}

bss {
    bb: u8
    bw: u16
    sarr: [S; 2]
}

rom {
    rdata: [u8; 3] = ['A', 'B', 'C']
}

inline proc emit_r( | c: u8 -> ) {
    sth.r @out(Console.write)
}

vector reset {
    // 1. @store.k on zp u8, zp u16, bss u8, bss u16 (value stays on WST cleanly)
    '1' @store.k(zb) @out(Console.write)
    0x3233u16 @store.k(zw) @out(Console.write) @out(Console.write)
    '4' @store.k(bb) @out(Console.write)
    0x3536u16 @store.k(bw) @out(Console.write) @out(Console.write)

    // 2. @store.r / @load.r / @store.kr on zp and bss
    '7'.r @store.kr(zb) sth.r @out(Console.write)
    @load.r(zb) sth.r @out(Console.write)
    '8'.r @store.r(bb) @load.r(bb) sth.r @out(Console.write)

    // 3. @in.r / @out.r / @port.r
    @port.r(Console.write) sth.r 0x18u8 equ if { '9' } else { '!' } @out(Console.write)

    // 4. @elem.k (stride 1 and stride > 1) and @elem.kr
    0x0001u16 @elem.k(rdata[_]) lda @out(Console.write)
    nip '0' add @out(Console.write) // index 1 preserved!

    0x0001u16 @elem.k(sarr[_].w) 0x4142u16 swp.2 sta.2
    nip '0' add @out(Console.write)
    @load(sarr[1].w) @out(Console.write) @out(Console.write)

    // 5. @elem on zp array (must use lda/sta)
    'Z' 0x0002u16 @elem(zarr[_]) sta
    @load(zarr[2]) @out(Console.write)

    // 6. @sizeof.r, @offsetof.r, @len.r, @sft.r, @hi.r, @lo.r
    @sizeof.r(S) pop.r pop.r
    @offsetof.r(S, b) pop.r pop.r
    @len.r(zarr) pop.r pop.r
    @sft.r(1, 2) sth.r 0x12u8 equ if { 'P' } else { '!' } @out(Console.write)
    @hi.r(0x4B4Cu16) sth.r @out(Console.write)
    @lo.r(0x4B4Cu16) sth.r @out(Console.write)

    0x80u8 @out(System.state)
}
"#,
    )
    .unwrap();

    let res = driver::assemble_file(&args_for(main));
    assert!(res.succeeded(), "errors: {:?}", res.diags.items());
    if has_uxn2() {
        let out = run_uxn2(&res.output.unwrap().rom, "r_builtins");
        // Note u16 big-endian popped top-first: 0x3233 -> 0x33 ('3') then 0x32 ('2').
        assert_eq!(String::from_utf8_lossy(&out), "1324657789B11BAZPKL");
    }
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn mnemonic_proc_names_self_alias_and_canonical_dedup() {
    let d = tmp_dir("names");
    fs::create_dir_all(d.join("sub")).unwrap();
    fs::write(
        d.join("common.tul"),
        r#"
pub const BASE: u8 = 10
pub proc add(a: u8, b: u8 -> s: u8) { add }
"#,
    )
    .unwrap();
    let main = d.join("main.tul");
    fs::write(
        &main,
        r#"
import "common.tul" as c1
import "sub/../common.tul" as c2

device System @ 0x00 { vector: u16, _pad: [u8; 13], state: u8 }
device Console @ 0x10 { vector: u16, _pad: [u8; 6], write: u8 }

const PRIV: u8 = 'P'

proc add(a: u8, b: u8 -> s: u8) { add }

vector reset {
    self::PRIV @out(Console.write)
    '0' 5u8 call self::add @out(Console.write)
    '0' 7u8 call c1::add @out(Console.write)
    '0' 2u8 call c2::add @out(Console.write)
    0x80u8 @out(System.state)
}
"#,
    )
    .unwrap();

    let mut args = args_for(main);
    args.sym = true;
    let res = driver::assemble_file(&args);
    assert!(res.succeeded(), "errors: {:?}", res.diags.items());

    let syms = parse_sym(&res.output.as_ref().unwrap().sym);
    let names: Vec<&str> = syms.iter().map(|(_, n)| n.as_str()).collect();
    assert!(names.contains(&"main::__add"), "missing main::__add in {names:?}");
    assert!(names.contains(&"common::add"), "missing common::add in {names:?}");
    assert!(names.contains(&"main::reset"), "missing main::reset in {names:?}");

    if has_uxn2() {
        let out = run_uxn2(&res.output.unwrap().rom, "names");
        assert_eq!(out, b"P572");
    }
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn const_precedence_negative_rel_and_raw_semantics() {
    let d = tmp_dir("const_rel");
    let main = d.join("main.tul");
    fs::write(
        &main,
        r#"
device System @ 0x00 { vector: u16, _pad: [u8; 13], state: u8 }
device Console @ 0x10 { vector: u16, _pad: [u8; 6], write: u8 }

enum Flags : u8 { A = 0b0001, B = 0b0100 }
const COMBINED: u8 = Flags.A | Flags.B

@assert(COMBINED == 5u8, "enum bitflags")
@assert((1 + 2 * 3) == 7, "mul over add")
@assert((-1 as u16) == 0xFFFFu16, "twos complement u16")
@assert((-1 as u16 as u8) == 0xFFu8, "chained cast")
@assert((-256 as u16) == 0xFF00u16, "negative u16")
@assert(((0x1234u16 >> 8) as u8) == 0x12u8, "shift + cast")
@assert(((1 == 1) && !(2 != 2)) == 1u8, "logical ops")
@assert((~0u8) == 0xFFu8, "bitnot u8")
@assert((0xF0u8 ^ 0xFFu8) == 0x0Fu8, "xor")
@assert((10 % 3) == 1, "mod")

// Exact negative @rel boundary (-128):
proc back_128( -> ch: u8) {
    jmi 'code
    'target:
    @raw('K')
    // 124 pad bytes so @rel('target) base sits exactly 128 bytes ahead of 'target.
    @raw(
        0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,
        0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,
        0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,
        0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,
        0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,
        0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,
        0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,
        0,0,0,0,0,0,0,0,0,0,0,0,
    )
    'code:
    @rel('target) ldr
}

vector reset {
    call back_128 @out(Console.write)
    // Test raw lit.2r emission directly
    @raw(lit.2r, 0x4F4Bu16) sth.2r @out(Console.write) @out(Console.write)
    // Test jmi @rel.2('lbl) matches jmi 'lbl
    jmi @rel.2('after)
    'X' @out(Console.write)
    'after:
    '!' @out(Console.write)
    0x80u8 @out(System.state)
}
"#,
    )
    .unwrap();

    let res = driver::assemble_file(&args_for(main));
    assert!(res.succeeded(), "errors: {:?}", res.diags.items());
    if has_uxn2() {
        let out = run_uxn2(&res.output.unwrap().rom, "const_rel");
        assert_eq!(out, b"KKO!");
    }
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn dce_indirect_rom_table_and_empty_sections() {
    let d = tmp_dir("dce");
    let main = d.join("main.tul");
    fs::write(
        &main,
        r#"
device System @ 0x00 { vector: u16, _pad: [u8; 13], state: u8 }
device Console @ 0x10 { vector: u16, _pad: [u8; 6], write: u8 }

@assert(@size(zp) == 0u16, "empty zp size must be 0")
@assert(@start(zp) == @end(zp), "empty zp start == end")
@assert(@size(bss) == 0u16, "empty bss size must be 0")
@assert(@start(bss) == @end(bss), "empty bss start == end")

proc unused_proc( -> ) { 'U' @out(Console.write) }
proc indirect_target( -> ) { 'I' @out(Console.write) }

rom {
    unused_data: [u8; 32] = [0xEE; 32]
    handlers: [u16; 1] = [@addr(indirect_target)]
}

vector reset {
    @load(handlers[0]) jsr.2
    0x80u8 @out(System.state)
}
"#,
    )
    .unwrap();

    let mut args = args_for(main);
    args.dce = true;
    args.sym = true;
    let res = driver::assemble_file(&args);
    assert!(res.succeeded(), "DCE with indirect rom table failed: {:?}", res.diags.items());
    let out = res.output.unwrap();
    let names: Vec<String> = parse_sym(&out.sym).into_iter().map(|(_, n)| n).collect();
    assert!(!names.iter().any(|n| n.contains("unused_proc")));
    assert!(!names.iter().any(|n| n.contains("unused_data")));
    if has_uxn2() {
        assert_eq!(run_uxn2(&out.rom, "dce_indirect"), b"I");
    }
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn when_prunes_dead_branches_and_handles_defines() {
    let d = tmp_dir("when");
    let main = d.join("main.tul");
    fs::write(
        &main,
        r#"
device System @ 0x00 { vector: u16, _pad: [u8; 13], state: u8 }
device Console @ 0x10 { vector: u16, _pad: [u8; 6], write: u8 }

when NEVER {
    @assert(0 == 1, "must not fire")
    const BAD: u8 = 999
}

vector reset {
    when DEBUG && LEVEL >= 2 {
        when !QUIET {
            'Y' @out(Console.write)
        }
    } else {
        @assert(0 == 1, "inactive branch assert")
        perm [a: u8] -> [missing_name]
    }
    0x80u8 @out(System.state)
}
"#,
    )
    .unwrap();

    let mut args = args_for(main);
    args.common.defines = vec![
        DefineArg { name: "DEBUG".into(), value: None },
        DefineArg { name: "LEVEL".into(), value: Some("0x02".into()) },
    ];
    let res = driver::assemble_file(&args);
    assert!(res.succeeded(), "errors: {:?}", res.diags.items());
    if has_uxn2() {
        assert_eq!(run_uxn2(&res.output.unwrap().rom, "when_ok"), b"Y");
    }
    let _ = fs::remove_dir_all(&d);
}

#[test]
fn negative_edge_cases_across_subsystems() {
    let d = tmp_dir("neg_deep");
    let cases: &[(&str, &str, &str)] = &[
        ("dup_enum_var", "enum E : u8 { A, A }\nvector reset {}\n", "E0311"),
        ("enum_auto_ovf", "enum E : u8 { A = 255, B }\nvector reset {}\n", "E0312"),
        ("enum_no_var", "enum E : u8 { A }\nconst X: u8 = E\nvector reset {}\n", "E0205"),
        ("mod_zero", "const X: u8 = 5 % 0\nvector reset {}\n", "E0242"),
        ("shift_64", "const X: u8 = 1 << 64\nvector reset {}\n", "E0242"),
        ("neg_unsized_const", "const X: u16 = -1\nvector reset {}\n", "E0244"),
        ("pin_zp_ovf", "zp @ 0xFF { a: u16 }\nvector reset {}\n", "E0502"),
        ("pin_bss_ovf", "bss @ 0xFFFF { a: u16 }\nvector reset {}\n", "E0506"),
        ("pin_bss_overlap", "bss @ 0xE000 { a: [u8; 32] }\nbss @ 0xE010 { b: [u8; 32] }\nvector reset {}\n", "E0508"),
        ("when_section_end", "when @end(rom) > 0 { }\nvector reset {}\n", "E0201"),
        ("tail_inline", "inline proc f( -> ) {}\nvector reset { tail f }\n", "E0442"),
        ("inline_arity", "inline proc f[const a: u8]( -> ) {}\nvector reset { call f }\n", "E0444"),
        ("match_wrong_enum", "enum E : u8 { A }\nvector reset { 0x0000u16 match.2 { E.A => {} } }\n", "E0243"),
        ("dup_label", "vector reset { 'a: 'a: brk }\n", "E0401"),
        ("pstr_too_long", &format!("rom {{ s: [u8; _] = @pstr(\"{}\") }}\nvector reset {{}}\n", "x".repeat(256)), "E0351"),
        ("chr_bad_char", "rom { c: [u8; _] = @chr(\"4.......\",\"........\",\"........\",\"........\",\"........\",\"........\",\"........\",\"........\") }\nvector reset {}\n", "E0352"),
        ("struct_dup_field", "struct S { a: u8, b: u8 }\nrom { s: S = { a: 1, a: 2, b: 3 } }\nvector reset {}\n", "E0346"),
        ("struct_unk_field", "struct S { a: u8 }\nrom { s: S = { a: 1, z: 2 } }\nvector reset {}\n", "E0345"),
        ("rom_len_mismatch", "rom { s: [u8; 4] = \"hi\" }\nvector reset {}\n", "E0342"),
        ("zp_path_ovf", "bss { b: u8 }\nzp @ 0xFE { a: [u8; 4] }\nvector reset { @load(a[3]) }\n", "E0502"),
        ("brk_mode", "vector reset { brk.2 }\n", "E0100"),
        ("jmi_mode", "vector reset { jmi.r 0x0000u16 }\n", "E0100"),
        ("local_pub", "vector reset { zp { pub x: u8 } }\n", "E0100"),
        ("local_pin", "vector reset { zp @ 0x10 { x: u8 } }\n", "E0100"),
    ];

    for (name, src, code) in cases {
        let p = d.join(format!("{name}.tul"));
        fs::write(&p, src).unwrap();
        let res = driver::assemble_file(&args_for(p));
        assert!(!res.succeeded(), "case '{name}' unexpectedly succeeded");
        let codes: Vec<&str> = res.diags.items().iter().filter_map(|d| d.code).collect();
        assert!(
            codes.contains(code),
            "case '{name}': expected {code}, got {codes:?} ({:?})",
            res.diags.items()
        );
    }

    let _ = fs::remove_dir_all(&d);
}

#[test]
fn fmt_handles_empty_comments_crlf_and_large_file() {
    assert_eq!(fmt::format_source(""), "");
    assert_eq!(fmt::format_source("   \n\n\t\n"), "");
    assert_eq!(fmt::format_source("// only comment\r\n"), "// only comment\n");
    assert_eq!(
        fmt::format_source("/* block\nwith { braces }\n*/\nvector  reset{\nbrk\n}\n"),
        "/* block\nwith { braces }\n*/\nvector reset {\n    brk\n}\n"
    );
    let mut big = String::new();
    for i in 0..200 {
        big.push_str(&format!("proc p{i}(a:u8->b:u8){{\n    0x01u8   add\n}}\n\n"));
    }
    big.push_str("vector reset{brk}\n");
    let f1 = fmt::format_source(&big);
    let f2 = fmt::format_source(&f1);
    assert_eq!(f1, f2);
}

#[test]
fn perm_large_16_byte_output() {
    // Previously could fail when MAX_TEMP_BYTES was fixed at 12.
    let q = tulip::perm::PermQuery {
        in_wst: vec![0, 1, 2, 3, 4, 5, 6, 7],
        in_rst: vec![],
        out_wst: vec![0, 1, 2, 3, 4, 5, 6, 7, 6, 7, 4, 5, 2, 3, 0, 1],
        out_rst: vec![],
    };
    let seq = tulip::perm::solve_with_limits(&q, 10, 50_000);
    // Either solves cleanly and verifies, or fails cleanly within bounds without panicking.
    if let Ok(s) = seq {
        assert!(tulip::perm::verify_sequence(&q, &s));
    }
}
