// SPDX-License-Identifier: GPL-3.0-or-later

//! Deterministic fuzzing and boundary stress tests for `perm`, lexer, parser,
//! formatter, layout limits, relative offsets, and end-to-end `uxn2` execution.

use std::fs;
use std::path::Path;
use std::process::Command;

use tulip::cli::{AsmArgs, CommonArgs};
use tulip::diag::{DiagnosticBag, WarningPolicy};
use tulip::driver;
use tulip::fmt;
use tulip::lexer;
use tulip::parser;
use tulip::perm::{self, PermQuery};
use tulip::span::FileId;

/// Simple deterministic xorshift64 PRNG so fuzz runs are reproducible.
struct Rng(u64);

impl Rng {
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn gen_range(&mut self, upper: usize) -> usize {
        if upper == 0 {
            0
        } else {
            (self.next_u64() as usize) % upper
        }
    }
}

fn default_asm_args(input: std::path::PathBuf) -> AsmArgs {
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

fn run_uxn2_raw(rom_bytes: &[u8], tag: &str) -> Vec<u8> {
    let dir = std::env::temp_dir().join(format!("tulip_fuzz_{}_{}", std::process::id(), tag));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let p = dir.join("prog.rom");
    fs::write(&p, rom_bytes).unwrap();
    let out = Command::new("uxn2").arg(&p).output().unwrap();
    let _ = fs::remove_dir_all(&dir);
    assert_eq!(out.status.code(), Some(0), "uxn2 exited abnormally");
    out.stdout
}

/// Build a Uxn ROM that executes `seq` with sentinel bytes underneath both WST and RST
/// and verifies the exact final WST and RST contents on real `uxn2`.
fn verify_perm_on_uxn2(query: &PermQuery, seq: &[perm::StackInstr], tag: &str) {
    let sentinel_w = 0xEEu8;
    let sentinel_r = 0xEFu8;
    let mut rom: Vec<u8> = Vec::new();
    // Push sentinels + initial values (offset by +0x10 so none collide with sentinels).
    rom.extend_from_slice(&[0x80, sentinel_w]);
    for &b in &query.in_wst {
        rom.extend_from_slice(&[0x80, 0x10 + b]);
    }
    rom.extend_from_slice(&[0xC0, sentinel_r]);
    for &b in &query.in_rst {
        rom.extend_from_slice(&[0xC0, 0x10 + b]);
    }
    for instr in seq {
        rom.push(instr.byte());
    }
    // Drain WST until sentinel 0xEE.
    let lw = rom.len();
    rom.extend_from_slice(&[0x06, 0x80, sentinel_w, 0x08, 0x20, 0x00, 0x06, 0x80, 0x18, 0x17]);
    let back_w = (lw as isize - (rom.len() as isize + 3)) as i16 as u16;
    rom.extend_from_slice(&[0x40, (back_w >> 8) as u8, back_w as u8]);
    // Pop WST sentinel and emit separator 0xDD.
    rom.extend_from_slice(&[0x02, 0x80, 0xDD, 0x80, 0x18, 0x17]);
    // Drain RST until sentinel 0xEF.
    let lr = rom.len();
    rom.extend_from_slice(&[0x4F, 0x06, 0x80, sentinel_r, 0x08, 0x20, 0x00, 0x06, 0x80, 0x18, 0x17]);
    let back_r = (lr as isize - (rom.len() as isize + 3)) as i16 as u16;
    rom.extend_from_slice(&[0x40, (back_r >> 8) as u8, back_r as u8]);
    // Clean halt.
    rom.extend_from_slice(&[0x80, 0x80, 0x80, 0x0F, 0x17, 0x00]);

    let out = run_uxn2_raw(&rom, tag);
    let sep = out.iter().position(|&b| b == 0xDD).expect("missing separator");
    let got_w: Vec<u8> = out[..sep].iter().rev().map(|b| b - 0x10).collect();
    let got_r: Vec<u8> = out[sep + 1..].iter().rev().map(|b| b - 0x10).collect();
    assert_eq!(got_w, query.out_wst, "WST mismatch on uxn2 for {query:?} via {seq:?}");
    assert_eq!(got_r, query.out_rst, "RST mismatch on uxn2 for {query:?} via {seq:?}");
}

#[test]
fn fuzz_perm_solver_byte_and_word_cases() {
    let mut rng = Rng(0x5EED_CAFE_BABE_1234);
    let uxn2_ok = has_uxn2();
    let mut solved = 0usize;
    let mut hw_checked = 0usize;

    // 1. Exhaustive all permutations of 3 u8 items on WST (6) + with drops/dups (27).
    for a in 0..3u8 {
        for b in 0..3u8 {
            for c in 0..3u8 {
                let q = PermQuery {
                    in_wst: vec![0, 1, 2],
                    in_rst: vec![],
                    out_wst: vec![a, b, c],
                    out_rst: vec![],
                };
                let seq = perm::solve(&q).expect("3-byte perm must solve");
                assert!(perm::verify_sequence(&q, &seq));
                assert_eq!(seq, perm::solve(&q).unwrap(), "non-deterministic solve");
                if uxn2_ok && hw_checked < 30 {
                    verify_perm_on_uxn2(&q, &seq, &format!("ex_{hw_checked}"));
                    hw_checked += 1;
                }
                solved += 1;
            }
        }
    }

    // 2. 200 random mixed u8/u16 dual-stack queries with bounded limits.
    for case_idx in 0..200 {
        let mut next_id = 0u8;
        let mut in_wst = Vec::new();
        let mut in_rst = Vec::new();
        let mut items: Vec<Vec<u8>> = Vec::new();

        let n_wst = 1 + rng.gen_range(4);
        for _ in 0..n_wst {
            let width = if rng.gen_range(2) == 0 { 1 } else { 2 };
            let mut bytes = Vec::new();
            for _ in 0..width {
                bytes.push(next_id);
                next_id += 1;
            }
            in_wst.extend_from_slice(&bytes);
            items.push(bytes);
        }
        let n_rst = rng.gen_range(2);
        for _ in 0..n_rst {
            let width = if rng.gen_range(2) == 0 { 1 } else { 2 };
            let mut bytes = Vec::new();
            for _ in 0..width {
                bytes.push(next_id);
                next_id += 1;
            }
            in_rst.extend_from_slice(&bytes);
            items.push(bytes);
        }

        let mut out_wst = Vec::new();
        let mut out_rst = Vec::new();
        let out_count = rng.gen_range(5);
        for _ in 0..out_count {
            let pick = &items[rng.gen_range(items.len())];
            if rng.gen_range(4) == 0 {
                out_rst.extend_from_slice(pick);
            } else {
                out_wst.extend_from_slice(pick);
            }
        }

        let q = PermQuery {
            in_wst,
            in_rst,
            out_wst,
            out_rst,
        };
        if let Ok(seq) = perm::solve_with_limits(&q, 5, 40_000) {
            assert!(perm::verify_sequence(&q, &seq));
            if uxn2_ok && hw_checked < 80 {
                verify_perm_on_uxn2(&q, &seq, &format!("rnd_{case_idx}"));
                hw_checked += 1;
            }
            solved += 1;
        }
    }

    assert!(solved >= 100, "expected >= 100 solved perms, got {solved}");

    // 3. Impossible / out-of-bounds perm must terminate quickly with SearchLimitExceeded.
    let impossible = PermQuery {
        in_wst: vec![0, 1, 2, 3, 4, 5, 6, 7],
        in_rst: vec![],
        out_wst: vec![6, 7, 4, 5, 2, 3, 0, 1, 0, 1, 2, 3],
        out_rst: vec![],
    };
    let res = perm::solve_with_limits(&impossible, 4, 10_000);
    assert!(matches!(res, Err(perm::PermError::SearchLimitExceeded { .. })));
}

#[test]
fn fuzz_lexer_parser_and_fmt_never_panic() {
    let mut rng = Rng(0xDEAD_BEEF_1234_5678);
    let fragments = [
        "vector", "reset", "proc", "inline", "perm", "match", "if", "elif", "else",
        "unless", "while", "until", "loop", "break", "continue", "return", "call",
        "tail", "struct", "enum", "device", "zp", "rom", "bss", "const", "when",
        "pub", "import", "as", "self", "u8", "u16", "add", "add.2kr", "add.r2",
        "lit", "lit.2r", "brk", "jmi", "jci", "jsi", "@load", "@store.k", "@elem",
        "@out.kr", "@rel.2r", "@addr", "@raw", "@assert", "@icn", "@chr", "@align",
        "'lbl:", "'lbl", "'A'", "'\\n'", "'\\x1B'", "'\\xZZ'", "\"str\"", "\"unterm",
        "0xFF_00u16", "0b0101u8", "999999999999999999999u8", "123u32", "0x", "0b",
        "{", "}", "[", "]", "(", ")", ",", ";", ":", "::", ".", "->", "=>", "|",
        "||", "&&", "&", "^", "~", "!", "==", "!=", "<=", ">=", "<<", ">>", "+",
        "-", "*", "/", "%", "// cmt\n", "/* blk */", "/* unterm", "\n", "   ",
        "é", "🦀",
    ];

    for _ in 0..500 {
        let len = 1 + rng.gen_range(40);
        let mut src = String::new();
        for _ in 0..len {
            src.push_str(fragments[rng.gen_range(fragments.len())]);
            if rng.gen_range(3) == 0 {
                src.push(' ');
            }
        }

        let mut bag = DiagnosticBag::new(WarningPolicy::default());
        let toks = lexer::lex(FileId(0), &src, &mut bag);
        let _ = parser::parse_module(&toks, &mut bag);

        let f1 = fmt::format_source(&src);
        let f2 = fmt::format_source(&f1);
        assert_eq!(f1, f2, "fmt not idempotent on fuzz input:\n{src:?}");
    }
}

#[test]
fn stress_memory_and_relative_offset_boundaries() {
    let dir = std::env::temp_dir().join(format!("tulip_bounds_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();

    // 1. Exact zero-page fit (256 bytes) vs overflow (257 bytes).
    let zp_ok = dir.join("zp_ok.tul");
    fs::write(&zp_ok, "zp { buf: [u8; 256] }\nvector reset { brk }\n").unwrap();
    assert!(driver::assemble_file(&default_asm_args(zp_ok)).succeeded());

    let zp_bad = dir.join("zp_bad.tul");
    fs::write(&zp_bad, "zp { a: [u8; 256]\nb: u8 }\nvector reset { brk }\n").unwrap();
    let res = driver::assemble_file(&default_asm_args(zp_bad));
    assert!(!res.succeeded());
    assert!(res.diags.items().iter().any(|d| d.code == Some("E0501")));

    // 2. Exact ROM fit (0xFF00 bytes = 65280) vs 1 byte over.
    // vector reset { brk } is 2 bytes (explicit brk + auto brk), so data = 65278.
    let rom_ok = dir.join("rom_ok.tul");
    fs::write(&rom_ok, "rom { fill: [u8; 65278] = [0; 65278] }\nvector reset { brk }\n").unwrap();
    let ok_res = driver::assemble_file(&default_asm_args(rom_ok));
    assert!(ok_res.succeeded(), "exact ROM fit failed: {:?}", ok_res.diags.items());
    assert_eq!(ok_res.output.unwrap().rom.len(), 0xFF00);

    let rom_bad = dir.join("rom_bad.tul");
    fs::write(&rom_bad, "rom { fill: [u8; 65279] = [0; 65279] }\nvector reset { brk }\n").unwrap();
    let bad_res = driver::assemble_file(&default_asm_args(rom_bad));
    assert!(!bad_res.succeeded());
    assert!(bad_res.diags.items().iter().any(|d| d.code == Some("E0504")));

    // 3. Exact spec §3.2 encoding: `'retry: jmi 'retry` => `40 ff fd`.
    let retry = dir.join("retry.tul");
    fs::write(&retry, "vector reset { 'retry: jmi 'retry }\n").unwrap();
    let r = driver::assemble_file(&default_asm_args(retry));
    assert!(r.succeeded());
    assert_eq!(&r.output.unwrap().rom[..3], &[0x40, 0xFF, 0xFD]);

    // 4. @rel exact +127 (ok) vs +128 (E0604).
    let rel_ok = dir.join("rel_ok.tul");
    // In reset: `@rel(target)` (2B) + `ldr` (1B) + auto `brk` (1B) = 4B; base = 0x0103.
    // Gap of 126 bytes puts `target` at 0x0100 + 4 + 126 = 0x0182 -> delta = 127.
    fs::write(&rel_ok, "rom { pad: [u8; 126] = [0; 126]\ntarget: u8 = 1 }\nvector reset { @rel(target) ldr }\n").unwrap();
    let r_ok = driver::assemble_file(&default_asm_args(rel_ok));
    assert!(r_ok.succeeded(), "rel +127 should pass: {:?}", r_ok.diags.items());

    let rel_bad = dir.join("rel_bad.tul");
    fs::write(&rel_bad, "rom { pad: [u8; 127] = [0; 127]\ntarget: u8 = 1 }\nvector reset { @rel(target) ldr }\n").unwrap();
    let r_bad = driver::assemble_file(&default_asm_args(rel_bad));
    assert!(!r_bad.succeeded());
    assert!(r_bad.diags.items().iter().any(|d| d.code == Some("E0604")));

    // 5. 5-level nested inline proc with const parameter forwarding.
    let nested = dir.join("nested.tul");
    fs::write(
        &nested,
        r#"
inline proc l5[const k: u8]( -> v: u8) { k }
inline proc l4[const k: u8]( -> v: u8) { call l5[k] }
inline proc l3[const k: u8]( -> v: u8) { call l4[k] }
inline proc l2[const k: u8]( -> v: u8) { call l3[k] }
inline proc l1[const k: u8]( -> v: u8) { call l2[k] }
vector reset { call l1['Z'] 0x18u8 deo 0x80u8 0x0fu8 deo }
"#,
    )
    .unwrap();
    let n_res = driver::assemble_file(&default_asm_args(nested));
    assert!(n_res.succeeded(), "nested inline failed: {:?}", n_res.diags.items());
    if has_uxn2() {
        assert_eq!(run_uxn2_raw(&n_res.output.unwrap().rom, "nested"), b"Z");
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn stress_tmp_project_when_present() {
    let main = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join(".tmp")
        .join("stress")
        .join("main.tul");
    if !main.is_file() {
        return;
    }
    let mut args = default_asm_args(main);
    args.common
        .include_dirs
        .push(Path::new(env!("CARGO_MANIFEST_DIR")).join("stdlib"));
    args.dce = true;
    args.opt_epilogue = true;
    args.sym = true;
    args.map = true;
    args.explain_perm = true;
    args.explain_peephole = true;

    let res = driver::assemble_file(&args);
    assert!(res.succeeded(), "stress project failed: {:?}", res.diags.items());
    if has_uxn2() {
        let out = run_uxn2_raw(&res.output.unwrap().rom, "tmp_stress");
        let text = String::from_utf8_lossy(&out);
        assert!(text.contains("STRESS:OK"), "unexpected stress output: {text:?}");
    }
}
