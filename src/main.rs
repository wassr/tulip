// SPDX-License-Identifier: GPL-3.0-or-later

use std::io::IsTerminal;
use std::process::ExitCode;

use clap::Parser;

use tulip::cli::{Cli, ColorMode, Command};
use tulip::{driver, fmt};

fn main() -> ExitCode {
    let cli = Cli::parse();
    let use_color = resolve_color(cli.color);

    let ok = match cli.command {
        Command::Asm(args) => driver::run_asm(&args, use_color),
        Command::Check(args) => driver::run_check(&args, use_color),
        Command::Fmt(args) => fmt::run_fmt(&args, use_color),
    };

    if ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn resolve_color(mode: ColorMode) -> bool {
    match mode {
        ColorMode::Always => true,
        ColorMode::Never => false,
        ColorMode::Auto => {
            std::env::var_os("NO_COLOR").is_none() && std::io::stderr().is_terminal()
        }
    }
}
