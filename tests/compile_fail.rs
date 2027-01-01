// SPDX-License-Identifier: GPL-3.0-or-later

//! Automated fixture-driven positive, negative, and CLI integration tests.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use tulip::cli::{AsmArgs, CommonArgs};
use tulip::driver;

fn fixtures_dir(sub: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join(sub)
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

fn read_header(path: &Path, prefix: &str) -> Option<String> {
    let text = fs::read_to_string(path).ok()?;
    let first = text.lines().next()?;
    first.strip_prefix(prefix).map(|s| s.trim().to_string())
}

fn run_uxn2(rom_bytes: &[u8], tag: &str) -> Option<(i32, String)> {
    if Command::new("which").arg("uxn2").output().ok()?.status.code() != Some(0) {
        return None;
    }
    let dir = std::env::temp_dir().join(format!("tulip_fixture_{}_{}", std::process::id(), tag));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let rom_path = dir.join("prog.rom");
    fs::write(&rom_path, rom_bytes).unwrap();
    let out = Command::new("uxn2").arg(&rom_path).output().ok()?;
    let _ = fs::remove_dir_all(&dir);
    Some((
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
    ))
}

#[test]
fn all_negative_fixtures_fail_with_expected_code() {
    let neg_dir = fixtures_dir("neg");
    let mut tested = 0usize;

    for entry in fs::read_dir(&neg_dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().and_then(|s| s.to_str()) != Some("tul") {
            continue;
        }
        let Some(expected_code) = read_header(&path, "// expect-error:") else {
            continue;
        };

        let res = driver::assemble_file(&default_asm_args(path.clone()));
        assert!(
            !res.succeeded(),
            "negative fixture '{}' unexpectedly succeeded",
            path.display()
        );
        let codes: Vec<&str> = res.diags.items().iter().filter_map(|d| d.code).collect();
        assert!(
            codes.contains(&expected_code.as_str()),
            "fixture '{}' expected error {expected_code}, got codes {codes:?} (diags: {:?})",
            path.display(),
            res.diags.items()
        );
        tested += 1;
    }

    assert!(tested >= 30, "expected at least 30 negative fixtures, ran {tested}");
}

#[test]
fn all_positive_fixtures_assemble_and_run_on_uxn2() {
    let pos_dir = fixtures_dir("pos");
    let mut tested = 0usize;

    for entry in fs::read_dir(&pos_dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().and_then(|s| s.to_str()) != Some("tul") {
            continue;
        }
        let Some(expect) = read_header(&path, "// expect: stdout=") else {
            continue;
        };

        let mut args = default_asm_args(path.clone());
        args.sym = true;
        let res = driver::assemble_file(&args);
        assert!(
            res.succeeded(),
            "positive fixture '{}' failed: {:?}",
            path.display(),
            res.diags.items()
        );

        let out = res.output.unwrap();
        let name = path.file_stem().unwrap().to_string_lossy();
        if let Some((code, stdout)) = run_uxn2(&out.rom, &name) {
            assert_eq!(code, 0, "fixture '{name}' exited with {code}");
            assert_eq!(stdout, expect, "fixture '{name}' stdout mismatch");
        }
        tested += 1;
    }

    assert!(tested >= 4, "expected at least 4 positive runnable fixtures, ran {tested}");
}

#[test]
fn warning_policy_and_check_subcommand_cli() {
    let bin = env!("CARGO_BIN_EXE_tulip");
    let warnings_file = fixtures_dir("pos").join("warnings_device.tul");
    let lib_file = fixtures_dir("pos").join("lib_only.tul");

    let tmp = std::env::temp_dir().join(format!("tulip_cli_test_{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp).unwrap();

    // 1. Default output path `./<stem>.rom` and `-s` `.rom.sym`.
    let default_ok = Command::new(bin)
        .current_dir(&tmp)
        .args(["asm", warnings_file.to_str().unwrap(), "-s"])
        .output()
        .unwrap();
    assert!(default_ok.status.success());
    assert!(tmp.join("warnings_device.rom").is_file());
    assert!(tmp.join("warnings_device.rom.sym").is_file());
    let stderr = String::from_utf8_lossy(&default_ok.stderr);
    assert!(stderr.contains("W0001") && stderr.contains("W0002"));

    // 2. `-w as-error` promotes warnings to failure.
    let as_err = Command::new(bin)
        .current_dir(&tmp)
        .args([
            "a",
            warnings_file.to_str().unwrap(),
            "-w",
            "as-error",
            "-o",
            "fail.rom",
        ])
        .output()
        .unwrap();
    assert!(!as_err.status.success());

    // 3. `-w no-device-overlap,no-device-size,as-error` silences both and succeeds.
    let suppressed = Command::new(bin)
        .current_dir(&tmp)
        .args([
            "assemble",
            warnings_file.to_str().unwrap(),
            "-w",
            "no-device-overlap,no-device-size,as-error",
            "-o",
            "ok.rom",
        ])
        .output()
        .unwrap();
    assert!(suppressed.status.success());
    assert!(suppressed.stderr.is_empty());

    // 4. `--quiet` suppresses all output even on error.
    let quiet_err = Command::new(bin)
        .current_dir(&tmp)
        .args([
            "asm",
            warnings_file.to_str().unwrap(),
            "-w",
            "as-error",
            "--quiet",
        ])
        .output()
        .unwrap();
    assert!(!quiet_err.status.success());
    assert!(quiet_err.stdout.is_empty());
    assert!(quiet_err.stderr.is_empty());

    // 5. `tulip check` accepts library module without `vector reset`; `tulip asm` rejects it.
    let check_ok = Command::new(bin)
        .args(["c", lib_file.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(check_ok.status.success());

    let asm_fail = Command::new(bin)
        .current_dir(&tmp)
        .args(["asm", lib_file.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(!asm_fail.status.success());
    assert!(String::from_utf8_lossy(&asm_fail.stderr).contains("E0306"));

    // 6. `tulip fmt` formats cleanly, is idempotent, and refuses invalid files.
    let messy = tmp.join("messy.tul");
    fs::write(&messy, "vector  reset{\n0x01u8  pop\n}\n").unwrap();
    let check_dirty = Command::new(bin)
        .args(["fmt", "--check", messy.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(!check_dirty.status.success());

    let fmt_ok = Command::new(bin)
        .args(["f", messy.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(fmt_ok.status.success());
    let formatted = fs::read_to_string(&messy).unwrap();
    assert_eq!(formatted, "vector reset {\n    0x01u8 pop\n}\n");

    let check_clean = Command::new(bin)
        .args(["fmt", "--check", messy.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(check_clean.status.success());

    let bad = tmp.join("bad.tul");
    let bad_src = "vector reset { 10 }\n";
    fs::write(&bad, bad_src).unwrap();
    let fmt_bad = Command::new(bin)
        .args(["fmt", bad.to_str().unwrap()])
        .output()
        .unwrap();
    // Valid syntax (unsized lit is caught in lowering, not parser) -> check actual syntax error:
    assert!(fmt_bad.status.success());
    let syntax_bad = tmp.join("syntax_bad.tul");
    let syntax_src = "vector reset { add.r2\n";
    fs::write(&syntax_bad, syntax_src).unwrap();
    let fmt_syntax_bad = Command::new(bin)
        .args(["fmt", syntax_bad.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(!fmt_syntax_bad.status.success());
    assert_eq!(fs::read_to_string(&syntax_bad).unwrap(), syntax_src);

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn fmt_is_idempotent_on_all_positive_fixtures_and_preserves_assembly() {
    let pos_dir = fixtures_dir("pos");
    for entry in fs::read_dir(&pos_dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().and_then(|s| s.to_str()) != Some("tul") {
            continue;
        }
        let original = fs::read_to_string(&path).unwrap();
        let once = tulip::fmt::format_source(&original);
        let twice = tulip::fmt::format_source(&once);
        assert_eq!(
            once, twice,
            "formatter is not idempotent on '{}'",
            path.display()
        );

        let tmp = std::env::temp_dir().join(format!(
            "tulip_fmt_fixture_{}_{}",
            std::process::id(),
            path.file_name().unwrap().to_string_lossy()
        ));
        fs::write(&tmp, &once).unwrap();
        let check_ok = Command::new(env!("CARGO_BIN_EXE_tulip"))
            .args(["check", tmp.to_str().unwrap(), "-i", pos_dir.to_str().unwrap()])
            .output()
            .unwrap();
        let _ = fs::remove_file(&tmp);
        assert!(
            check_ok.status.success(),
            "formatted fixture '{}' failed `tulip check`: {}",
            path.display(),
            String::from_utf8_lossy(&check_ok.stderr)
        );
    }
}
