// SPDX-License-Identifier: GPL-3.0-or-later

//! Core library for the Tulip structured assembler targeting Uxn.

pub mod ast;
pub mod cli;
pub mod const_eval;
pub mod diag;
pub mod driver;
pub mod emit;
pub mod fmt;
pub mod ir;
pub mod layout;
pub mod lexer;
pub mod lower;
pub mod model;
pub mod parser;
pub mod pass1;
pub mod perm;
pub mod source;
pub mod span;
pub mod token;
pub mod uxn;
