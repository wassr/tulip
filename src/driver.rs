// SPDX-License-Identifier: GPL-3.0-or-later

//! High-level driver orchestrating the 2-pass Tulip pipeline and CLI reporting.

use std::fs;
use std::io::{self, Write};
use std::path::Path;

use crate::cli::{AsmArgs, CheckArgs};
use crate::diag::{Diagnostic, DiagnosticBag, WarningPolicy};
use crate::emit::{self, EmitOutput};
use crate::layout;
use crate::lower;
use crate::pass1::{self, Pass1Options};
use crate::source::{self, SourceMap};

/// Full assembly result returned by [`assemble_file`] for CLI and tests.
pub struct AssemblyResult {
    pub output: Option<EmitOutput>,
    pub map_text: Option<String>,
    pub perm_report: Vec<String>,
    pub peephole_report: Vec<String>,
    pub sources: SourceMap,
    pub diags: DiagnosticBag,
}

impl AssemblyResult {
    pub fn succeeded(&self) -> bool {
        !self.diags.has_errors()
    }
}

/// Assemble a `.tul` file in memory using the provided [`AsmArgs`].
pub fn assemble_file(args: &AsmArgs) -> AssemblyResult {
    let policy = args.common.warning_policy().unwrap_or_else(|_| WarningPolicy::default());
    let mut sources = SourceMap::new();
    let mut diags = DiagnosticBag::new(policy);

    let include_dirs = source::effective_include_dirs(&args.common.include_dirs);
    let opts = Pass1Options {
        root_path: &args.input,
        include_dirs: &include_dirs,
        defines: &args.common.defines,
        require_reset: true,
        verbose: args.common.verbose && !args.common.quiet,
    };

    let Some(mut program) = pass1::run(&mut sources, &opts, &mut diags) else {
        return AssemblyResult {
            output: None,
            map_text: None,
            perm_report: Vec::new(),
            peephole_report: Vec::new(),
            sources,
            diags,
        };
    };

    if args.common.verbose && !args.common.quiet {
        eprintln!(
            "tulip: pass 1 ok ({} module(s), {} proc(s), {} vector(s), {} slot(s))",
            program.modules.len(),
            program.procs.len(),
            program.vectors.len(),
            program.slots.len()
        );
    }

    let (blocks, peepholes) = lower::lower_program(&mut program, &sources, args.opt_epilogue, &mut diags);

    let perm_report: Vec<String> = program
        .perm_explains
        .iter()
        .map(|p| format!("{}: {} ({} byte(s))", p.description, p.opcodes, p.byte_count))
        .collect();
    let peephole_report: Vec<String> = peepholes
        .iter()
        .map(|p| format!("[{}] {}", p.kind, p.detail))
        .collect();

    if diags.has_errors() {
        return AssemblyResult {
            output: None,
            map_text: None,
            perm_report,
            peephole_report,
            sources,
            diags,
        };
    }

    let Some(layout_res) = layout::assign_layout(&program, &blocks, args.dce, &mut diags) else {
        return AssemblyResult {
            output: None,
            map_text: None,
            perm_report,
            peephole_report,
            sources,
            diags,
        };
    };

    let map_text = if args.map {
        Some(emit::format_map(&layout_res))
    } else {
        None
    };

    let output = emit::emit(&program, &blocks, &layout_res, &mut diags);

    AssemblyResult {
        output,
        map_text,
        perm_report,
        peephole_report,
        sources,
        diags,
    }
}

/// Run `tulip asm`: assemble and write `.rom` (and optional `.rom.sym`, `--map`, `--explain-*`).
pub fn run_asm(args: &AsmArgs, color: bool) -> bool {
    let policy = match args.common.warning_policy() {
        Ok(p) => p,
        Err(msg) => {
            if !args.common.quiet {
                eprint!("{}", Diagnostic::error(msg).render_plain(color));
            }
            return false;
        }
    };
    let mut args = args.clone();
    // Ensure warning policy validated before running.
    let _ = policy;

    let mut result = assemble_file(&args);
    let quiet = args.common.quiet;
    args.common.verbose &= !quiet;

    if !quiet {
        let mut stderr = io::stderr().lock();
        let _ = result.diags.write_all(&mut result.sources, color, &mut stderr);
    }

    if !quiet && args.explain_perm {
        let mut stdout = io::stdout().lock();
        for line in &result.perm_report {
            let _ = writeln!(stdout, "perm: {line}");
        }
    }

    if !quiet && args.explain_peephole {
        let mut stdout = io::stdout().lock();
        for line in &result.peephole_report {
            let _ = writeln!(stdout, "peephole: {line}");
        }
    }

    if !quiet
        && let Some(map) = &result.map_text
    {
        let mut stdout = io::stdout().lock();
        let _ = stdout.write_all(map.as_bytes());
    }

    let Some(output) = result.output else {
        return false;
    };
    if result.diags.has_errors() {
        return false;
    }

    let out_path = args.resolved_output_path();
    if let Err(err) = write_output_file(&out_path, &output.rom) {
        if !quiet {
            eprint!(
                "{}",
                Diagnostic::error(format!("failed to write '{}': {err}", out_path.display()))
                    .render_plain(color)
            );
        }
        return false;
    }

    if args.sym {
        let sym_path = args.sym_output_path();
        if let Err(err) = write_output_file(&sym_path, &output.sym) {
            if !quiet {
                eprint!(
                    "{}",
                    Diagnostic::error(format!("failed to write '{}': {err}", sym_path.display()))
                        .render_plain(color)
                );
            }
            return false;
        }
        if args.common.verbose {
            eprintln!("tulip: wrote {} ({} bytes)", sym_path.display(), output.sym.len());
        }
    }

    if args.common.verbose {
        eprintln!("tulip: wrote {} ({} bytes)", out_path.display(), output.rom.len());
    }

    true
}

/// Run `tulip check`: validate syntax, types, `perm`, and lowering without requiring `vector reset`.
pub fn run_check(args: &CheckArgs, color: bool) -> bool {
    let policy = match args.common.warning_policy() {
        Ok(p) => p,
        Err(msg) => {
            if !args.common.quiet {
                eprint!("{}", Diagnostic::error(msg).render_plain(color));
            }
            return false;
        }
    };

    let mut sources = SourceMap::new();
    let mut diags = DiagnosticBag::new(policy);
    let include_dirs = source::effective_include_dirs(&args.common.include_dirs);
    let opts = Pass1Options {
        root_path: &args.input,
        include_dirs: &include_dirs,
        defines: &args.common.defines,
        require_reset: false,
        verbose: args.common.verbose && !args.common.quiet,
    };

    if let Some(mut program) = pass1::run(&mut sources, &opts, &mut diags) {
        let _ = lower::lower_program(&mut program, &sources, false, &mut diags);
        if !args.common.quiet && args.explain_perm {
            let mut stdout = io::stdout().lock();
            for p in &program.perm_explains {
                let _ = writeln!(stdout, "perm: {}: {} ({} byte(s))", p.description, p.opcodes, p.byte_count);
            }
        }
    }

    if !args.common.quiet {
        let mut stderr = io::stderr().lock();
        let _ = diags.write_all(&mut sources, color, &mut stderr);
    }

    !diags.has_errors()
}

fn write_output_file(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, bytes)
}
