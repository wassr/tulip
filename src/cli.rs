// SPDX-License-Identifier: GPL-3.0-or-later

//! Command-line interface definitions powered by `clap`.

use std::path::{Path, PathBuf};

use clap::{Args, Parser, Subcommand, ValueEnum};

use crate::diag::{WarningKind, WarningPolicy};

/// Structured high-level assembler for the Uxn virtual machine.
#[derive(Debug, Parser)]
#[command(
    name = "tulip",
    version,
    about,
    propagate_version = true,
    arg_required_else_help = true
)]
pub struct Cli {
    /// Control ANSI color output in diagnostics.
    #[arg(long, value_enum, default_value_t = ColorMode::Auto, global = true)]
    pub color: ColorMode,

    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Assemble a Tulip source file into a Uxn `.rom` binary.
    #[command(aliases = ["a", "assemble"])]
    Asm(AsmArgs),

    /// Validate syntax, types, and declarations without writing a `.rom`.
    #[command(alias = "c")]
    Check(CheckArgs),

    /// Format Tulip source files.
    #[command(aliases = ["f", "format"])]
    Fmt(FmtArgs),
}

/// Options shared between `asm` and `check`.
#[derive(Debug, Clone, Args)]
pub struct CommonArgs {
    /// Add a module search directory (checked after the importing file's directory, before `TULIP_PATH`).
    #[arg(short = 'i', long = "include", value_name = "DIR")]
    pub include_dirs: Vec<PathBuf>,

    /// Define a compile-time constant for `when` blocks (`NAME` or `NAME=VALUE`).
    #[arg(short = 'd', long = "define", value_name = "NAME[=VALUE]", value_parser = parse_define)]
    pub defines: Vec<DefineArg>,

    /// Configure warnings (comma-separated, e.g. `no-device-overlap,as-error`).
    #[arg(short = 'w', long = "warning", value_name = "RULE", value_delimiter = ',')]
    pub warnings: Vec<String>,

    /// Suppress all output (including warnings); report status via exit code only.
    #[arg(long, conflicts_with = "verbose")]
    pub quiet: bool,

    /// Print verbose progress information for debugging the assembler.
    #[arg(long)]
    pub verbose: bool,
}

impl CommonArgs {
    /// Build a [`WarningPolicy`] from all `-w` / `--warning` flags.
    pub fn warning_policy(&self) -> Result<WarningPolicy, String> {
        let mut policy = WarningPolicy::default();
        for rule in &self.warnings {
            match rule.trim() {
                "as-error" => policy.as_error = true,
                "no-as-error" => policy.as_error = false,
                "device-overlap" => policy.set_enabled(WarningKind::DeviceOverlap, true),
                "no-device-overlap" => policy.set_enabled(WarningKind::DeviceOverlap, false),
                "device-size" => policy.set_enabled(WarningKind::DeviceSize, true),
                "no-device-size" => policy.set_enabled(WarningKind::DeviceSize, false),
                other => {
                    return Err(format!(
                        "unknown warning flag '{other}' (expected device-overlap, no-device-overlap, device-size, no-device-size, as-error, no-as-error)"
                    ));
                }
            }
        }
        Ok(policy)
    }
}

/// Arguments for `tulip asm`.
#[derive(Debug, Clone, Args)]
pub struct AsmArgs {
    /// Root `.tul` source file to assemble.
    #[arg(value_name = "INPUT")]
    pub input: PathBuf,

    /// Output `.rom` file path (defaults to `./<stem>.rom`).
    #[arg(short = 'o', long = "output", value_name = "FILE")]
    pub output: Option<PathBuf>,

    /// Emit a Beetbug/`uxndis`-compatible `<output>.sym` symbol file.
    #[arg(short = 's', long = "sym")]
    pub sym: bool,

    /// Print memory layout and free headroom for `zp`, `rom`, `bss`, and pinned overlays.
    #[arg(long)]
    pub map: bool,

    /// Print the synthesized opcode sequence for every `perm` statement.
    #[arg(long)]
    pub explain_perm: bool,

    /// Print every build-time peephole rewrite applied.
    #[arg(long)]
    pub explain_peephole: bool,

    /// Enable dead-code elimination of unused procedures and `rom` slots.
    #[arg(long)]
    pub dce: bool,

    /// Elide unreachable trailing `JMP2r`/`BRK` after unconditional returns/jumps.
    #[arg(long)]
    pub opt_epilogue: bool,

    #[command(flatten)]
    pub common: CommonArgs,
}

impl AsmArgs {
    /// Returns the explicit `-o` path, or `./<stem>.rom` in the current directory.
    pub fn resolved_output_path(&self) -> PathBuf {
        if let Some(path) = &self.output {
            return path.clone();
        }
        let stem = self
            .input
            .file_stem()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("out");
        PathBuf::from(format!("{stem}.rom"))
    }

    /// Returns the symbol file path corresponding to [`Self::resolved_output_path`].
    pub fn sym_output_path(&self) -> PathBuf {
        sym_path_for(&self.resolved_output_path())
    }
}

/// Arguments for `tulip check`.
#[derive(Debug, Clone, Args)]
pub struct CheckArgs {
    /// `.tul` source file to check (may omit `vector reset`).
    #[arg(value_name = "INPUT")]
    pub input: PathBuf,

    /// Print the synthesized opcode sequence for every `perm` statement.
    #[arg(long)]
    pub explain_perm: bool,

    #[command(flatten)]
    pub common: CommonArgs,
}

/// Arguments for `tulip fmt`.
#[derive(Debug, Clone, Args)]
pub struct FmtArgs {
    /// `.tul` source files to format.
    #[arg(value_name = "INPUT", required = true)]
    pub inputs: Vec<PathBuf>,

    /// Check formatting without modifying files.
    #[arg(long)]
    pub check: bool,

    /// Suppress non-error output.
    #[arg(long)]
    pub quiet: bool,
}

/// ANSI color output mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ColorMode {
    Auto,
    Always,
    Never,
}

/// Parsed `-d NAME[=VALUE]` definition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DefineArg {
    pub name: String,
    pub value: Option<String>,
}

fn parse_define(raw: &str) -> Result<DefineArg, String> {
    let (name, value) = match raw.split_once('=') {
        Some((n, v)) => (n, Some(v.to_string())),
        None => (raw, None),
    };
    if !is_ident(name) {
        return Err(format!("invalid define name '{name}': expected identifier"));
    }
    if let Some(v) = &value
        && v.is_empty()
    {
        return Err(format!("missing value after '=' in define '{raw}'"));
    }
    Ok(DefineArg {
        name: name.to_string(),
        value,
    })
}

fn is_ident(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Appends `.sym` to a `.rom` output path (e.g. `out.rom` -> `out.rom.sym`).
pub fn sym_path_for(rom_path: &Path) -> PathBuf {
    let mut os = rom_path.as_os_str().to_os_string();
    os.push(".sym");
    PathBuf::from(os)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_output_uses_current_dir_stem() {
        let cli = Cli::try_parse_from(["tulip", "asm", "examples/hello.tul"]).unwrap();
        let Command::Asm(args) = cli.command else {
            panic!("expected asm command");
        };
        assert_eq!(args.resolved_output_path(), PathBuf::from("hello.rom"));
        assert_eq!(args.sym_output_path(), PathBuf::from("hello.rom.sym"));
    }

    #[test]
    fn subcommand_aliases_parse() {
        for alias in ["a", "asm", "assemble"] {
            let cli = Cli::try_parse_from(["tulip", alias, "main.tul"]).unwrap();
            assert!(matches!(cli.command, Command::Asm(_)));
        }
        for alias in ["c", "check"] {
            let cli = Cli::try_parse_from(["tulip", alias, "lib.tul"]).unwrap();
            assert!(matches!(cli.command, Command::Check(_)));
        }
        for alias in ["f", "fmt", "format"] {
            let cli = Cli::try_parse_from(["tulip", alias, "main.tul"]).unwrap();
            assert!(matches!(cli.command, Command::Fmt(_)));
        }
    }

    #[test]
    fn warning_flags_parse() {
        let cli = Cli::try_parse_from([
            "tulip",
            "asm",
            "main.tul",
            "-w",
            "no-device-overlap,as-error",
        ])
        .unwrap();
        let Command::Asm(args) = cli.command else {
            panic!("expected asm command");
        };
        let policy = args.common.warning_policy().unwrap();
        assert!(!policy.is_enabled(WarningKind::DeviceOverlap));
        assert!(policy.is_enabled(WarningKind::DeviceSize));
        assert!(policy.as_error);
    }

    #[test]
    fn define_flag_parses_bare_and_valued() {
        let cli = Cli::try_parse_from([
            "tulip",
            "asm",
            "main.tul",
            "-d",
            "DEBUG",
            "-d",
            "LEVEL=2",
        ])
        .unwrap();
        let Command::Asm(args) = cli.command else {
            panic!("expected asm command");
        };
        assert_eq!(
            args.common.defines,
            vec![
                DefineArg {
                    name: "DEBUG".into(),
                    value: None
                },
                DefineArg {
                    name: "LEVEL".into(),
                    value: Some("2".into())
                },
            ]
        );
    }
}
