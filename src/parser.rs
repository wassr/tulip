// SPDX-License-Identifier: GPL-3.0-or-later

//! Recursive-descent parser for Tulip (LL(1)-friendly grammar from `docs/spec.md`).

use crate::ast::*;
use crate::diag::{Diagnostic, DiagnosticBag};
use crate::span::{Span, Spanned};
use crate::token::{IntWidth, Token, TokenKind};
use crate::uxn::{Mode, Opcode};

/// Parse a token stream produced by [`crate::lexer::lex`] into a [`Module`].
pub fn parse_module(tokens: &[Token], diags: &mut DiagnosticBag) -> Option<Module> {
    let mut parser = Parser {
        tokens,
        pos: 0,
        diags,
    };
    parser.parse_module()
}

struct Parser<'a> {
    tokens: &'a [Token],
    pos: usize,
    diags: &'a mut DiagnosticBag,
}

impl<'a> Parser<'a> {
    fn cur(&self) -> &Token {
        self.tokens
            .get(self.pos)
            .unwrap_or_else(|| self.tokens.last().expect("token stream has EOF"))
    }

    fn peek(&self, offset: usize) -> &Token {
        self.tokens
            .get(self.pos + offset)
            .unwrap_or_else(|| self.tokens.last().expect("token stream has EOF"))
    }

    fn bump(&mut self) -> Token {
        let tok = self.cur().clone();
        if !matches!(tok.kind, TokenKind::Eof) {
            self.pos += 1;
        }
        tok
    }

    fn at(&self, kind: &TokenKind) -> bool {
        &self.cur().kind == kind
    }

    fn eat(&mut self, kind: &TokenKind) -> bool {
        if self.at(kind) {
            self.bump();
            true
        } else {
            false
        }
    }

    fn expect(&mut self, kind: &TokenKind) -> Option<Token> {
        if self.at(kind) {
            Some(self.bump())
        } else {
            self.err(
                self.cur().span,
                format!(
                    "expected {}, found {}",
                    kind.describe(),
                    self.cur().kind.describe()
                ),
            );
            None
        }
    }

    fn expect_ident(&mut self, context: &str) -> Option<Spanned<String>> {
        match &self.cur().kind {
            TokenKind::Ident(name) => {
                let name = name.clone();
                let span = self.bump().span;
                Some(Spanned::new(name, span))
            }
            _ => {
                self.err(
                    self.cur().span,
                    format!("expected {context}, found {}", self.cur().kind.describe()),
                );
                None
            }
        }
    }

    fn expect_field_name(&mut self, allow_vector: bool) -> Option<Spanned<String>> {
        match &self.cur().kind {
            TokenKind::Ident(name) => {
                let name = name.clone();
                let span = self.bump().span;
                Some(Spanned::new(name, span))
            }
            TokenKind::Vector if allow_vector => {
                let span = self.bump().span;
                Some(Spanned::new("vector".to_string(), span))
            }
            _ => {
                self.err(
                    self.cur().span,
                    format!("expected field name, found {}", self.cur().kind.describe()),
                );
                None
            }
        }
    }

    fn expect_string(&mut self, context: &str) -> Option<Spanned<Vec<u8>>> {
        match &self.cur().kind {
            TokenKind::Str(bytes) => {
                let bytes = bytes.clone();
                let span = self.bump().span;
                Some(Spanned::new(bytes, span))
            }
            _ => {
                self.err(
                    self.cur().span,
                    format!("expected {context}, found {}", self.cur().kind.describe()),
                );
                None
            }
        }
    }

    fn expect_utf8_string(&mut self, context: &str) -> Option<Spanned<String>> {
        let s = self.expect_string(context)?;
        match String::from_utf8(s.node) {
            Ok(text) => Some(Spanned::new(text, s.span)),
            Err(_) => {
                self.err(s.span, format!("{context} must be valid UTF-8"));
                None
            }
        }
    }

    fn err(&mut self, span: Span, msg: impl Into<String>) {
        self.diags
            .push(Diagnostic::error(msg).with_code("E0100").with_label(span, "syntax error"));
    }

    fn sync_top(&mut self) {
        while !matches!(
            self.cur().kind,
            TokenKind::Eof
                | TokenKind::Pub
                | TokenKind::Const
                | TokenKind::Struct
                | TokenKind::Enum
                | TokenKind::Device
                | TokenKind::Zp
                | TokenKind::Rom
                | TokenKind::Bss
                | TokenKind::Proc
                | TokenKind::Inline
                | TokenKind::Vector
                | TokenKind::When
                | TokenKind::At
                | TokenKind::Import
        ) {
            self.bump();
        }
    }

    fn parse_module(&mut self) -> Option<Module> {
        let start = self.cur().span;
        let mut imports = Vec::new();
        let mut decls = Vec::new();

        while matches!(self.cur().kind, TokenKind::Import) {
            if let Some(imp) = self.parse_import() {
                imports.push(imp);
            } else {
                self.sync_top();
            }
        }

        while !matches!(self.cur().kind, TokenKind::Eof) {
            if let Some(decl) = self.parse_top_decl() {
                decls.push(decl);
            } else {
                self.sync_top();
            }
        }

        let span = start.join(self.cur().span);
        Some(Module {
            imports,
            decls,
            span,
        })
    }

    fn parse_import(&mut self) -> Option<Import> {
        let start = self.expect(&TokenKind::Import)?.span;
        let path = self.expect_utf8_string("import path string")?;
        let alias = if self.eat(&TokenKind::As) {
            Some(self.expect_ident("import alias")?)
        } else {
            None
        };
        let end = alias.as_ref().map(|a| a.span).unwrap_or(path.span);
        Some(Import {
            path: path.node,
            path_span: path.span,
            alias,
            span: start.join(end),
        })
    }

    fn parse_top_decl(&mut self) -> Option<TopDecl> {
        match self.cur().kind {
            TokenKind::When => return self.parse_top_when().map(TopDecl::When),
            TokenKind::At => return self.parse_assert_call().map(TopDecl::Assert),
            TokenKind::Import => {
                let span = self.cur().span;
                self.err(span, "imports must appear at the top of the module");
                let _ = self.parse_import();
                return None;
            }
            _ => {}
        }

        let pub_tok = if self.at(&TokenKind::Pub) {
            Some(self.bump())
        } else {
            None
        };
        let is_pub = pub_tok.is_some();

        let decl = match self.cur().kind {
            TokenKind::Const => {
                let d = self.parse_const_decl()?;
                let span = pub_tok.map(|t| t.span).unwrap_or(d.span).join(d.span);
                TopDecl::Const {
                    is_pub,
                    decl: d,
                    span,
                }
            }
            TokenKind::Struct => {
                let d = self.parse_struct_decl()?;
                let span = pub_tok.map(|t| t.span).unwrap_or(d.span).join(d.span);
                TopDecl::Struct {
                    is_pub,
                    decl: d,
                    span,
                }
            }
            TokenKind::Enum => {
                let d = self.parse_enum_decl()?;
                let span = pub_tok.map(|t| t.span).unwrap_or(d.span).join(d.span);
                TopDecl::Enum {
                    is_pub,
                    decl: d,
                    span,
                }
            }
            TokenKind::Device => {
                let d = self.parse_device_decl()?;
                let span = pub_tok.map(|t| t.span).unwrap_or(d.span).join(d.span);
                TopDecl::Device {
                    is_pub,
                    decl: d,
                    span,
                }
            }
            TokenKind::Zp | TokenKind::Rom | TokenKind::Bss => {
                let d = self.parse_section_decl(true)?;
                let span = pub_tok.map(|t| t.span).unwrap_or(d.span).join(d.span);
                TopDecl::Section {
                    is_pub,
                    decl: d,
                    span,
                }
            }
            TokenKind::Proc => {
                let d = self.parse_proc_decl()?;
                let span = pub_tok.map(|t| t.span).unwrap_or(d.span).join(d.span);
                TopDecl::Proc {
                    is_pub,
                    decl: d,
                    span,
                }
            }
            TokenKind::Inline => {
                let d = self.parse_inline_proc_decl()?;
                let span = pub_tok.map(|t| t.span).unwrap_or(d.span).join(d.span);
                TopDecl::InlineProc {
                    is_pub,
                    decl: d,
                    span,
                }
            }
            TokenKind::Vector => {
                let d = self.parse_vector_decl()?;
                let span = pub_tok.map(|t| t.span).unwrap_or(d.span).join(d.span);
                TopDecl::Vector {
                    is_pub,
                    decl: d,
                    span,
                }
            }
            _ => {
                let msg = if is_pub {
                    format!(
                        "expected declaration after 'pub', found {}",
                        self.cur().kind.describe()
                    )
                } else {
                    format!(
                        "expected top-level declaration, found {}",
                        self.cur().kind.describe()
                    )
                };
                self.err(self.cur().span, msg);
                return None;
            }
        };

        Some(decl)
    }

    fn parse_top_when(&mut self) -> Option<TopWhenBlock> {
        let start = self.expect(&TokenKind::When)?.span;
        let cond = self.parse_expr()?;
        self.expect(&TokenKind::LBrace)?;
        let mut then_decls = Vec::new();
        while !matches!(self.cur().kind, TokenKind::RBrace | TokenKind::Eof) {
            if let Some(d) = self.parse_top_decl() {
                then_decls.push(d);
            } else {
                self.sync_top();
                if self.at(&TokenKind::RBrace) {
                    break;
                }
            }
        }
        let mut end = self.expect(&TokenKind::RBrace)?.span;
        let mut else_decls = Vec::new();
        if self.eat(&TokenKind::Else) {
            self.expect(&TokenKind::LBrace)?;
            while !matches!(self.cur().kind, TokenKind::RBrace | TokenKind::Eof) {
                if let Some(d) = self.parse_top_decl() {
                    else_decls.push(d);
                } else {
                    self.sync_top();
                    if self.at(&TokenKind::RBrace) {
                        break;
                    }
                }
            }
            end = self.expect(&TokenKind::RBrace)?.span;
        }
        Some(TopWhenBlock {
            cond,
            then_decls,
            else_decls,
            span: start.join(end),
        })
    }

    fn parse_const_decl(&mut self) -> Option<ConstDecl> {
        let start = self.expect(&TokenKind::Const)?.span;
        let name = self.expect_ident("constant name")?;
        self.expect(&TokenKind::Colon)?;
        let ty = self.parse_scalar_type()?;
        self.expect(&TokenKind::Eq)?;
        let value = self.parse_expr()?;
        let span = start.join(value.span());
        Some(ConstDecl {
            name,
            ty,
            value,
            span,
        })
    }

    fn parse_struct_decl(&mut self) -> Option<StructDecl> {
        let start = self.expect(&TokenKind::Struct)?.span;
        let name = self.expect_ident("struct name")?;
        self.expect(&TokenKind::LBrace)?;
        let mut fields = Vec::new();
        while !matches!(self.cur().kind, TokenKind::RBrace | TokenKind::Eof) {
            let fname = self.expect_ident("struct field name")?;
            self.expect(&TokenKind::Colon)?;
            let ty = self.parse_type()?;
            let span = fname.span.join(ty.span());
            fields.push(StructField {
                name: fname,
                ty,
                span,
            });
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        let end = self.expect(&TokenKind::RBrace)?.span;
        Some(StructDecl {
            name,
            fields,
            span: start.join(end),
        })
    }

    fn parse_enum_decl(&mut self) -> Option<EnumDecl> {
        let start = self.expect(&TokenKind::Enum)?.span;
        let name = self.expect_ident("enum name")?;
        self.expect(&TokenKind::Colon)?;
        let (backing, backing_span) = self.parse_int_type()?;
        self.expect(&TokenKind::LBrace)?;
        let mut items = Vec::new();
        while !matches!(self.cur().kind, TokenKind::RBrace | TokenKind::Eof) {
            let iname = self.expect_ident("enum variant name")?;
            let value = if self.eat(&TokenKind::Eq) {
                Some(self.parse_expr()?)
            } else {
                None
            };
            let end = value.as_ref().map(|e| e.span()).unwrap_or(iname.span);
            items.push(EnumItem {
                name: iname,
                value,
                span: iname_span_join(items.last(), end),
            });
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        let end = self.expect(&TokenKind::RBrace)?.span;
        // Fix each item's span to start at its own name.
        for item in &mut items {
            item.span = item
                .name
                .span
                .join(item.value.as_ref().map(|e| e.span()).unwrap_or(item.name.span));
        }
        Some(EnumDecl {
            name,
            backing,
            backing_span,
            items,
            span: start.join(end),
        })
    }

    fn parse_device_decl(&mut self) -> Option<DeviceDecl> {
        let start = self.expect(&TokenKind::Device)?.span;
        let name = self.expect_ident("device name")?;
        self.expect(&TokenKind::At)?;
        let base = self.parse_expr()?;
        self.expect(&TokenKind::LBrace)?;
        let mut fields = Vec::new();
        while !matches!(self.cur().kind, TokenKind::RBrace | TokenKind::Eof) {
            let fname = self.expect_field_name(true)?;
            self.expect(&TokenKind::Colon)?;
            let ty = self.parse_type()?;
            let span = fname.span.join(ty.span());
            fields.push(StructField {
                name: fname,
                ty,
                span,
            });
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        let end = self.expect(&TokenKind::RBrace)?.span;
        Some(DeviceDecl {
            name,
            base,
            fields,
            span: start.join(end),
        })
    }

    fn parse_section_decl(&mut self, top_level: bool) -> Option<SectionDecl> {
        let tok = self.bump();
        let kind = match tok.kind {
            TokenKind::Zp => SectionKind::Zp,
            TokenKind::Rom => SectionKind::Rom,
            TokenKind::Bss => SectionKind::Bss,
            _ => unreachable!("called only on zp/rom/bss"),
        };
        let pinned_base = if self.at(&TokenKind::At) {
            let at_span = self.bump().span;
            let base = self.parse_expr()?;
            if !top_level {
                self.err(
                    at_span,
                    "procedure-scoped sections cannot be pinned with '@ ADDR'",
                );
            } else if kind == SectionKind::Rom {
                self.err(at_span, "'rom' sections cannot be pinned with '@ ADDR'");
            }
            Some(base)
        } else {
            None
        };

        self.expect(&TokenKind::LBrace)?;
        let mut items = Vec::new();
        while !matches!(self.cur().kind, TokenKind::RBrace | TokenKind::Eof) {
            let item_start = self.cur().span;
            let align = if self.at(&TokenKind::At) {
                self.bump();
                let dir = self.expect_ident("section directive")?;
                if dir.node != "align" {
                    self.err(
                        dir.span,
                        format!("unexpected directive '@{}' inside '{}' section", dir.node, kind.name()),
                    );
                    return None;
                }
                self.expect(&TokenKind::LParen)?;
                let expr = self.parse_expr()?;
                self.expect(&TokenKind::RParen)?;
                Some(expr)
            } else {
                None
            };

            let is_pub = if self.at(&TokenKind::Pub) {
                let pspan = self.bump().span;
                if !top_level {
                    self.err(pspan, "procedure-scoped slots cannot be marked 'pub'");
                }
                true
            } else {
                false
            };

            let name = self.expect_ident("slot name")?;
            self.expect(&TokenKind::Colon)?;
            let ty = if kind == SectionKind::Rom {
                self.parse_rom_type()?
            } else {
                let t = self.parse_type()?;
                let span = t.span();
                RomTypeExpr {
                    base: t,
                    inferred_len: false,
                    span,
                }
            };

            let init = if self.eat(&TokenKind::Eq) {
                let val = self.parse_rom_value()?;
                if kind != SectionKind::Rom {
                    self.err(
                        item_start.join(name.span),
                        format!("'{}' slots cannot have initializers", kind.name()),
                    );
                }
                Some(val)
            } else {
                if kind == SectionKind::Rom {
                    self.err(
                        name.span,
                        "'rom' slots require an initializer ('= ...')",
                    );
                }
                None
            };

            let end = self.cur().span;
            items.push(SectionItem {
                align,
                is_pub,
                name,
                ty,
                init,
                span: item_start.join(end),
            });
        }
        let end = self.expect(&TokenKind::RBrace)?.span;
        Some(SectionDecl {
            kind,
            pinned_base,
            items,
            span: tok.span.join(end),
        })
    }

    fn parse_rom_type(&mut self) -> Option<RomTypeExpr> {
        if self.at(&TokenKind::LBracket) {
            let start = self.bump().span;
            let elem = self.parse_type()?;
            self.expect(&TokenKind::Semicolon)?;
            if let TokenKind::Ident(s) = &self.cur().kind
                && s == "_"
            {
                self.bump();
                let end = self.expect(&TokenKind::RBracket)?.span;
                return Some(RomTypeExpr {
                    base: elem,
                    inferred_len: true,
                    span: start.join(end),
                });
            }
            let len = self.parse_expr()?;
            let end = self.expect(&TokenKind::RBracket)?.span;
            let span = start.join(end);
            return Some(RomTypeExpr {
                base: TypeExpr::Array {
                    elem: Box::new(elem),
                    len,
                    span,
                },
                inferred_len: false,
                span,
            });
        }
        let ty = self.parse_type()?;
        let span = ty.span();
        Some(RomTypeExpr {
            base: ty,
            inferred_len: false,
            span,
        })
    }

    fn parse_rom_value(&mut self) -> Option<RomValue> {
        match &self.cur().kind {
            TokenKind::Str(bytes) => {
                let bytes = bytes.clone();
                let span = self.bump().span;
                Some(RomValue::Str(bytes, span))
            }
            TokenKind::At => {
                let at_span = self.peek(0).span;
                if let TokenKind::Ident(name) = &self.peek(1).kind {
                    match name.as_str() {
                        "embed" => {
                            self.bump();
                            self.bump();
                            self.expect(&TokenKind::LParen)?;
                            let path = self.expect_utf8_string("@embed file path")?;
                            let end = self.expect(&TokenKind::RParen)?.span;
                            return Some(RomValue::Embed {
                                path: path.node,
                                path_span: path.span,
                                span: at_span.join(end),
                            });
                        }
                        "pstr" => {
                            self.bump();
                            self.bump();
                            let short = if self.eat(&TokenKind::Dot) {
                                match &self.cur().kind {
                                    TokenKind::Int {
                                        value: 2,
                                        width: None,
                                    } => {
                                        self.bump();
                                        true
                                    }
                                    _ => {
                                        self.err(self.cur().span, "only '.2' mode is valid on @pstr");
                                        return None;
                                    }
                                }
                            } else {
                                false
                            };
                            self.expect(&TokenKind::LParen)?;
                            let s = self.expect_string("@pstr string literal")?;
                            let end = self.expect(&TokenKind::RParen)?.span;
                            return Some(RomValue::Pstr {
                                short,
                                bytes: s.node,
                                span: at_span.join(end),
                            });
                        }
                        "icn" | "chr" => {
                            let is_chr = name == "chr";
                            self.bump();
                            self.bump();
                            self.expect(&TokenKind::LParen)?;
                            let mut rows = Vec::new();
                            while !matches!(self.cur().kind, TokenKind::RParen | TokenKind::Eof) {
                                rows.push(self.expect_string("sprite row string")?);
                                if !self.eat(&TokenKind::Comma) {
                                    break;
                                }
                            }
                            let end = self.expect(&TokenKind::RParen)?.span;
                            let span = at_span.join(end);
                            return Some(if is_chr {
                                RomValue::Chr { rows, span }
                            } else {
                                RomValue::Icn { rows, span }
                            });
                        }
                        "raw" => return self.parse_raw_call().map(RomValue::Raw),
                        _ => {}
                    }
                }
                self.parse_expr().map(RomValue::Expr)
            }
            TokenKind::LBracket => {
                let start = self.bump().span;
                if self.at(&TokenKind::RBracket) {
                    let end = self.bump().span;
                    return Some(RomValue::List {
                        items: Vec::new(),
                        span: start.join(end),
                    });
                }
                let first = self.parse_rom_value()?;
                if self.eat(&TokenKind::Semicolon) {
                    let count = self.parse_expr()?;
                    let end = self.expect(&TokenKind::RBracket)?.span;
                    return Some(RomValue::Repeat {
                        value: Box::new(first),
                        count,
                        span: start.join(end),
                    });
                }
                let mut items = vec![first];
                while self.eat(&TokenKind::Comma) {
                    if self.at(&TokenKind::RBracket) {
                        break;
                    }
                    items.push(self.parse_rom_value()?);
                }
                let end = self.expect(&TokenKind::RBracket)?.span;
                Some(RomValue::List {
                    items,
                    span: start.join(end),
                })
            }
            TokenKind::LBrace => {
                let start = self.bump().span;
                let mut fields = Vec::new();
                while !matches!(self.cur().kind, TokenKind::RBrace | TokenKind::Eof) {
                    let name = self.expect_ident("struct field name")?;
                    self.expect(&TokenKind::Colon)?;
                    let value = self.parse_rom_value()?;
                    let span = name.span.join(rom_value_span(&value));
                    fields.push(RomFieldInit { name, value, span });
                    if !self.eat(&TokenKind::Comma) {
                        break;
                    }
                }
                let end = self.expect(&TokenKind::RBrace)?.span;
                Some(RomValue::Struct {
                    fields,
                    span: start.join(end),
                })
            }
            _ => self.parse_expr().map(RomValue::Expr),
        }
    }

    fn parse_proc_decl(&mut self) -> Option<ProcDecl> {
        let start = self.expect(&TokenKind::Proc)?.span;
        let name = self.expect_ident("procedure name")?;
        let sig = self.parse_stack_sig()?;
        let body = self.parse_block()?;
        let span = start.join(body.span);
        Some(ProcDecl {
            name,
            sig,
            body,
            span,
        })
    }

    fn parse_inline_proc_decl(&mut self) -> Option<InlineProcDecl> {
        let start = self.expect(&TokenKind::Inline)?.span;
        self.expect(&TokenKind::Proc)?;
        let name = self.expect_ident("inline procedure name")?;
        let const_params = if self.eat(&TokenKind::LBracket) {
            let mut params = Vec::new();
            while !matches!(self.cur().kind, TokenKind::RBracket | TokenKind::Eof) {
                let pstart = self.expect(&TokenKind::Const)?.span;
                let pname = self.expect_ident("const parameter name")?;
                self.expect(&TokenKind::Colon)?;
                let ty = self.parse_scalar_type()?;
                let span = pstart.join(ty.span());
                params.push(ConstParam {
                    name: pname,
                    ty,
                    span,
                });
                if !self.eat(&TokenKind::Comma) {
                    break;
                }
            }
            self.expect(&TokenKind::RBracket)?;
            params
        } else {
            Vec::new()
        };
        let sig = self.parse_stack_sig()?;
        let body = self.parse_block()?;
        let span = start.join(body.span);
        Some(InlineProcDecl {
            name,
            const_params,
            sig,
            body,
            span,
        })
    }

    fn parse_stack_sig(&mut self) -> Option<StackSig> {
        let start = self.expect(&TokenKind::LParen)?.span;
        let inputs = if matches!(self.cur().kind, TokenKind::Arrow | TokenKind::RParen) {
            StackSide::default()
        } else {
            self.parse_stack_side()?
        };
        let outputs = if self.eat(&TokenKind::Arrow) {
            if self.at(&TokenKind::RParen) {
                StackSide::default()
            } else {
                self.parse_stack_side()?
            }
        } else {
            StackSide::default()
        };
        let end = self.expect(&TokenKind::RParen)?.span;
        Some(StackSig {
            inputs,
            outputs,
            span: start.join(end),
        })
    }

    fn parse_stack_side(&mut self) -> Option<StackSide> {
        let wst = if matches!(
            self.cur().kind,
            TokenKind::Pipe | TokenKind::Arrow | TokenKind::RParen
        ) {
            Vec::new()
        } else {
            self.parse_sig_list(&[TokenKind::Pipe, TokenKind::Arrow, TokenKind::RParen])?
        };
        let rst = if self.eat(&TokenKind::Pipe) {
            if matches!(self.cur().kind, TokenKind::Arrow | TokenKind::RParen) {
                Vec::new()
            } else {
                self.parse_sig_list(&[TokenKind::Arrow, TokenKind::RParen])?
            }
        } else {
            Vec::new()
        };
        Some(StackSide { wst, rst })
    }

    fn parse_sig_list(&mut self, terminators: &[TokenKind]) -> Option<Vec<SigItem>> {
        let mut items = Vec::new();
        while !terminators.contains(&self.cur().kind) && !self.at(&TokenKind::Eof) {
            let name = self.expect_ident("stack item name")?;
            self.expect(&TokenKind::Colon)?;
            let ty = self.parse_scalar_type()?;
            let span = name.span.join(ty.span());
            items.push(SigItem { name, ty, span });
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        Some(items)
    }

    fn parse_vector_decl(&mut self) -> Option<VectorDecl> {
        let start = self.expect(&TokenKind::Vector)?.span;
        let name = self.expect_ident("vector name")?;
        let body = self.parse_block()?;
        let span = start.join(body.span);
        Some(VectorDecl { name, body, span })
    }

    fn parse_block(&mut self) -> Option<Block> {
        let start = self.expect(&TokenKind::LBrace)?.span;
        let mut stmts = Vec::new();
        while !matches!(self.cur().kind, TokenKind::RBrace | TokenKind::Eof) {
            if let Some(stmt) = self.parse_stmt() {
                stmts.push(stmt);
            } else {
                // Simple recovery inside block.
                while !matches!(self.cur().kind, TokenKind::RBrace | TokenKind::Eof) {
                    self.bump();
                    if matches!(self.cur().kind, TokenKind::RBrace) {
                        break;
                    }
                }
            }
        }
        let end = self.expect(&TokenKind::RBrace)?.span;
        Some(Block {
            stmts,
            span: start.join(end),
        })
    }

    fn parse_stmt(&mut self) -> Option<Stmt> {
        match &self.cur().kind {
            TokenKind::Zp | TokenKind::Rom | TokenKind::Bss => {
                self.parse_section_decl(false).map(Stmt::LocalSection)
            }
            TokenKind::Const => self.parse_const_decl().map(Stmt::Const),
            TokenKind::When => {
                let start = self.bump().span;
                let cond = self.parse_expr()?;
                let then_block = self.parse_block()?;
                let else_block = if self.eat(&TokenKind::Else) {
                    Some(self.parse_block()?)
                } else {
                    None
                };
                let end = else_block
                    .as_ref()
                    .map(|b| b.span)
                    .unwrap_or(then_block.span);
                Some(Stmt::When {
                    cond,
                    then_block,
                    else_block,
                    span: start.join(end),
                })
            }
            TokenKind::LocalRef(name) => {
                let name = name.clone();
                let span = self.bump().span;
                self.expect(&TokenKind::Colon)?;
                Some(Stmt::LocalLabel(Spanned::new(name, span)))
            }
            TokenKind::If => {
                let start = self.bump().span;
                let then_block = self.parse_block()?;
                let mut elifs = Vec::new();
                while self.eat(&TokenKind::Elif) {
                    let cond = self.parse_block()?;
                    let body = self.parse_block()?;
                    elifs.push((cond, body));
                }
                let else_block = if self.eat(&TokenKind::Else) {
                    Some(self.parse_block()?)
                } else {
                    None
                };
                let end = else_block
                    .as_ref()
                    .map(|b| b.span)
                    .or_else(|| elifs.last().map(|(_, b)| b.span))
                    .unwrap_or(then_block.span);
                Some(Stmt::If {
                    then_block,
                    elifs,
                    else_block,
                    span: start.join(end),
                })
            }
            TokenKind::Unless => {
                let start = self.bump().span;
                let then_block = self.parse_block()?;
                let else_block = if self.eat(&TokenKind::Else) {
                    Some(self.parse_block()?)
                } else {
                    None
                };
                let end = else_block
                    .as_ref()
                    .map(|b| b.span)
                    .unwrap_or(then_block.span);
                Some(Stmt::Unless {
                    then_block,
                    else_block,
                    span: start.join(end),
                })
            }
            TokenKind::Loop => {
                let start = self.bump().span;
                let body = self.parse_block()?;
                let span = start.join(body.span);
                Some(Stmt::Loop { body, span })
            }
            TokenKind::While => {
                let start = self.bump().span;
                let cond = self.parse_block()?;
                let body = self.parse_block()?;
                let span = start.join(body.span);
                Some(Stmt::While { cond, body, span })
            }
            TokenKind::Until => {
                let start = self.bump().span;
                let cond = self.parse_block()?;
                let body = self.parse_block()?;
                let span = start.join(body.span);
                Some(Stmt::Until { cond, body, span })
            }
            TokenKind::Match => self.parse_match_stmt(),
            TokenKind::Break => Some(Stmt::Break(self.bump().span)),
            TokenKind::Continue => Some(Stmt::Continue(self.bump().span)),
            TokenKind::Return => Some(Stmt::Return(self.bump().span)),
            TokenKind::Call => {
                let start = self.bump().span;
                let target = self.parse_qual_ident()?;
                let mut end = target.span;
                let const_args = if self.eat(&TokenKind::LBracket) {
                    let mut args = Vec::new();
                    while !matches!(self.cur().kind, TokenKind::RBracket | TokenKind::Eof) {
                        args.push(self.parse_expr()?);
                        if !self.eat(&TokenKind::Comma) {
                            break;
                        }
                    }
                    end = self.expect(&TokenKind::RBracket)?.span;
                    args
                } else {
                    Vec::new()
                };
                Some(Stmt::Call {
                    target,
                    const_args,
                    span: start.join(end),
                })
            }
            TokenKind::Tail => {
                let start = self.bump().span;
                let target = self.parse_qual_ident()?;
                let span = start.join(target.span);
                Some(Stmt::Tail { target, span })
            }
            TokenKind::Perm => self.parse_perm_stmt().map(Stmt::Perm),
            TokenKind::At => {
                if let TokenKind::Ident(name) = &self.peek(1).kind {
                    match name.as_str() {
                        "raw" => return self.parse_raw_call().map(Stmt::Raw),
                        "assert" => return self.parse_assert_call().map(Stmt::Assert),
                        _ => {}
                    }
                }
                self.parse_builtin_call().map(Stmt::Builtin)
            }
            TokenKind::Int { value, width } => {
                let (value, width) = (*value, *width);
                let start = self.bump().span;
                let (ret, end) = self.eat_ret_suffix(start);
                Some(Stmt::PushLit {
                    lit: Literal::Int { value, width },
                    ret,
                    span: start.join(end),
                })
            }
            TokenKind::Char(b) => {
                let b = *b;
                let start = self.bump().span;
                let (ret, end) = self.eat_ret_suffix(start);
                Some(Stmt::PushLit {
                    lit: Literal::Char(b),
                    ret,
                    span: start.join(end),
                })
            }
            TokenKind::LParen => {
                let start = self.bump().span;
                let expr = self.parse_expr()?;
                let rparen = self.expect(&TokenKind::RParen)?.span;
                let (ret, end) = self.eat_ret_suffix(rparen);
                Some(Stmt::PushExpr {
                    expr,
                    ret,
                    span: start.join(end),
                })
            }
            TokenKind::Ident(name) if Opcode::is_any_mnemonic(name) => {
                self.parse_raw_opcode()
            }
            TokenKind::Ident(_) | TokenKind::SelfKw => {
                let path = self.parse_qual_ident()?;
                let mut end = path.span;
                let member = if self.at(&TokenKind::Dot) {
                    if let TokenKind::Ident(_) = &self.peek(1).kind {
                        self.bump();
                        let m = self.expect_ident("enum variant name")?;
                        end = m.span;
                        Some(m)
                    } else {
                        None
                    }
                } else {
                    None
                };
                let (ret, final_end) = self.eat_ret_suffix(end);
                let span = path.span.join(final_end);
                Some(Stmt::PushConstRef {
                    path,
                    member,
                    ret,
                    span,
                })
            }
            _ => {
                self.err(
                    self.cur().span,
                    format!("expected statement, found {}", self.cur().kind.describe()),
                );
                None
            }
        }
    }

    fn eat_ret_suffix(&mut self, fallback: Span) -> (bool, Span) {
        if self.at(&TokenKind::Dot)
            && matches!(&self.peek(1).kind, TokenKind::Ident(s) if s == "r")
        {
            self.bump();
            let span = self.bump().span;
            (true, span)
        } else {
            (false, fallback)
        }
    }

    fn parse_match_stmt(&mut self) -> Option<Stmt> {
        let start = self.expect(&TokenKind::Match)?.span;
        let short = if self.eat(&TokenKind::Dot) {
            match &self.cur().kind {
                TokenKind::Int {
                    value: 2,
                    width: None,
                } => {
                    self.bump();
                    true
                }
                _ => {
                    self.err(self.cur().span, "only '.2' mode is valid on 'match'");
                    return None;
                }
            }
        } else {
            false
        };
        self.expect(&TokenKind::LBrace)?;
        let mut arms = Vec::new();
        while !matches!(self.cur().kind, TokenKind::RBrace | TokenKind::Eof) {
            let arm_start = self.cur().span;
            let patterns = if matches!(&self.cur().kind, TokenKind::Ident(s) if s == "_") {
                self.bump();
                None
            } else {
                let mut pats = vec![self.parse_expr()?];
                while self.eat(&TokenKind::Comma) {
                    pats.push(self.parse_expr()?);
                }
                Some(pats)
            };
            self.expect(&TokenKind::FatArrow)?;
            let body = self.parse_block()?;
            self.eat(&TokenKind::Comma);
            arms.push(MatchArm {
                patterns,
                span: arm_start.join(body.span),
                body,
            });
        }
        let end = self.expect(&TokenKind::RBrace)?.span;
        Some(Stmt::Match {
            short,
            arms,
            span: start.join(end),
        })
    }

    fn parse_perm_stmt(&mut self) -> Option<PermStmt> {
        let start = self.expect(&TokenKind::Perm)?.span;
        self.expect(&TokenKind::LBracket)?;
        let in_side = if self.at(&TokenKind::RBracket) {
            StackSide::default()
        } else {
            let wst = if self.at(&TokenKind::Pipe) {
                Vec::new()
            } else {
                self.parse_sig_list(&[TokenKind::Pipe, TokenKind::RBracket])?
            };
            let rst = if self.eat(&TokenKind::Pipe) {
                if self.at(&TokenKind::RBracket) {
                    Vec::new()
                } else {
                    self.parse_sig_list(&[TokenKind::RBracket])?
                }
            } else {
                Vec::new()
            };
            StackSide { wst, rst }
        };
        self.expect(&TokenKind::RBracket)?;
        self.expect(&TokenKind::Arrow)?;
        self.expect(&TokenKind::LBracket)?;
        let out_wst = self.parse_perm_out_list(&[TokenKind::Pipe, TokenKind::RBracket])?;
        let out_rst = if self.eat(&TokenKind::Pipe) {
            self.parse_perm_out_list(&[TokenKind::RBracket])?
        } else {
            Vec::new()
        };
        let end = self.expect(&TokenKind::RBracket)?.span;
        Some(PermStmt {
            in_wst: in_side.wst,
            in_rst: in_side.rst,
            out_wst,
            out_rst,
            span: start.join(end),
        })
    }

    fn parse_perm_out_list(&mut self, terminators: &[TokenKind]) -> Option<Vec<Spanned<String>>> {
        let mut items = Vec::new();
        while !terminators.contains(&self.cur().kind) && !self.at(&TokenKind::Eof) {
            items.push(self.expect_ident("stack item name")?);
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        Some(items)
    }

    fn parse_raw_opcode(&mut self) -> Option<Stmt> {
        let name_tok = self.expect_ident("opcode")?;
        let name = name_tok.node.as_str();
        match name {
            "brk" => {
                if self.at(&TokenKind::Dot) {
                    self.err(self.cur().span, "'brk' does not accept mode flags");
                    return None;
                }
                Some(Stmt::RawOpcode {
                    op: RawOpcode::Brk,
                    span: name_tok.span,
                })
            }
            "lit" => {
                self.err(
                    name_tok.span,
                    "raw 'lit' is not allowed as a standalone statement; use implicit pushes or @raw(lit, ...)",
                );
                None
            }
            "jci" | "jmi" | "jsi" => {
                if self.at(&TokenKind::Dot) {
                    self.err(
                        self.cur().span,
                        format!("'{name}' does not accept mode flags"),
                    );
                    return None;
                }
                let kind = match name {
                    "jci" => ImmBranchKind::Jci,
                    "jmi" => ImmBranchKind::Jmi,
                    "jsi" => ImmBranchKind::Jsi,
                    _ => unreachable!(),
                };
                let (target, end) = match &self.cur().kind {
                    TokenKind::LocalRef(lbl) => {
                        let lbl = lbl.clone();
                        let s = self.bump().span;
                        (ImmBranchTarget::Label(Spanned::new(lbl, s)), s)
                    }
                    TokenKind::Int { .. } | TokenKind::Char(_) | TokenKind::At | TokenKind::LParen => {
                        let expr = self.parse_primary_expr()?;
                        let s = expr.span();
                        (ImmBranchTarget::Immediate(expr), s)
                    }
                    TokenKind::Ident(_) | TokenKind::SelfKw => {
                        let q = self.parse_qual_ident()?;
                        let s = q.span;
                        (ImmBranchTarget::Symbol(q), s)
                    }
                    _ => {
                        self.err(
                            self.cur().span,
                            format!(
                                "expected branch target or immediate u16 after '{name}', found {}",
                                self.cur().kind.describe()
                            ),
                        );
                        return None;
                    }
                };
                Some(Stmt::RawOpcode {
                    op: RawOpcode::ImmBranch { kind, target },
                    span: name_tok.span.join(end),
                })
            }
            _ => {
                let op = Opcode::from_mnemonic(name)?;
                let (mode, end) = self.parse_optional_mode(name_tok.span)?;
                Some(Stmt::RawOpcode {
                    op: RawOpcode::Stack { op, mode },
                    span: name_tok.span.join(end),
                })
            }
        }
    }

    fn parse_optional_mode(&mut self, fallback: Span) -> Option<(Mode, Span)> {
        if !self.eat(&TokenKind::Dot) {
            return Some((Mode::NONE, fallback));
        }
        let mode_span = self.cur().span;
        let text = match &self.cur().kind {
            TokenKind::Int {
                value: 2,
                width: None,
            } => {
                self.bump();
                "2".to_string()
            }
            TokenKind::Ident(s) => {
                let s = s.clone();
                self.bump();
                s
            }
            _ => {
                self.err(mode_span, "expected mode flag (2, k, r, 2k, 2r, kr, or 2kr)");
                return None;
            }
        };
        // Note: lexer tokenizes `.2k` as Int(2) followed by Ident("k").
        let combined = if text == "2" {
            if let TokenKind::Ident(rest) = &self.cur().kind
                && matches!(rest.as_str(), "k" | "r" | "kr")
            {
                let rest = rest.clone();
                let end = self.bump().span;
                let s = format!("2{rest}");
                return match Mode::parse_canonical(&s) {
                    Some(m) => Some((m, mode_span.join(end))),
                    None => {
                        self.err(mode_span.join(end), format!("invalid mode '.{s}'"));
                        None
                    }
                };
            }
            text
        } else {
            text
        };
        match Mode::parse_canonical(&combined) {
            Some(m) => Some((m, mode_span)),
            None => {
                self.err(
                    mode_span,
                    format!(
                        "invalid mode '.{combined}' (canonical order is 2, k, r)"
                    ),
                );
                None
            }
        }
    }

    fn parse_raw_call(&mut self) -> Option<RawCall> {
        let start = self.expect(&TokenKind::At)?.span;
        let name = self.expect_ident("raw")?;
        debug_assert_eq!(name.node, "raw");
        self.expect(&TokenKind::LParen)?;
        let mut items = Vec::new();
        while !matches!(self.cur().kind, TokenKind::RParen | TokenKind::Eof) {
            if let TokenKind::Ident(s) = &self.cur().kind
                && Opcode::is_any_mnemonic(s)
            {
                let op_name = s.clone();
                let op_span = self.bump().span;
                let (byte, end) = match op_name.as_str() {
                    "brk" => {
                        if self.at(&TokenKind::Dot) {
                            self.err(self.cur().span, "'brk' does not accept mode flags");
                            return None;
                        }
                        (crate::uxn::imm::BRK, op_span)
                    }
                    "jci" => (crate::uxn::imm::JCI, op_span),
                    "jmi" => (crate::uxn::imm::JMI, op_span),
                    "jsi" => (crate::uxn::imm::JSI, op_span),
                    "lit" => {
                        let (mode, end) = self.parse_optional_mode(op_span)?;
                        if mode.keep {
                            self.err(op_span.join(end), "'lit' does not accept '.k' mode");
                            return None;
                        }
                        (Opcode::encode_lit(mode.short, mode.ret), end)
                    }
                    other => {
                        let op = Opcode::from_mnemonic(other)?;
                        let (mode, end) = self.parse_optional_mode(op_span)?;
                        (op.encode(mode)?, end)
                    }
                };
                items.push(RawItem::OpcodeByte(byte, op_span.join(end)));
            } else {
                items.push(RawItem::Expr(self.parse_expr()?));
            }
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        let end = self.expect(&TokenKind::RParen)?.span;
        Some(RawCall {
            items,
            span: start.join(end),
        })
    }

    fn parse_assert_call(&mut self) -> Option<AssertCall> {
        let start = self.expect(&TokenKind::At)?.span;
        let name = self.expect_ident("directive")?;
        if name.node != "assert" {
            self.err(
                name.span,
                format!("unexpected top-level directive '@{}'; expected '@assert'", name.node),
            );
            return None;
        }
        self.expect(&TokenKind::LParen)?;
        let cond = self.parse_expr()?;
        self.expect(&TokenKind::Comma)?;
        let msg = self.expect_utf8_string("assertion message")?;
        let end = self.expect(&TokenKind::RParen)?.span;
        Some(AssertCall {
            cond,
            message: msg.node,
            msg_span: msg.span,
            span: start.join(end),
        })
    }

    fn parse_builtin_call(&mut self) -> Option<BuiltinCall> {
        let start = self.expect(&TokenKind::At)?.span;
        let name_tok = self.expect_ident("built-in name")?;
        let Some(bname) = BuiltinName::from_name(&name_tok.node) else {
            self.err(
                name_tok.span,
                format!("unknown built-in '@{}'", name_tok.node),
            );
            return None;
        };
        let (mode, _) = self.parse_optional_mode(name_tok.span)?;
        self.expect(&TokenKind::LParen)?;
        let args = self.parse_builtin_args(bname)?;
        let end = self.expect(&TokenKind::RParen)?.span;
        Some(BuiltinCall {
            name: Spanned::new(bname, name_tok.span),
            mode,
            args,
            span: start.join(end),
        })
    }

    fn parse_builtin_args(&mut self, bname: BuiltinName) -> Option<Vec<BuiltinArg>> {
        let mut args = Vec::new();
        while !matches!(self.cur().kind, TokenKind::RParen | TokenKind::Eof) {
            let arg = match bname {
                BuiltinName::Start | BuiltinName::End | BuiltinName::Size => {
                    let tok = self.bump();
                    let kind = match tok.kind {
                        TokenKind::Zp => SectionKind::Zp,
                        TokenKind::Rom => SectionKind::Rom,
                        TokenKind::Bss => SectionKind::Bss,
                        _ => {
                            self.err(tok.span, "expected section name ('zp', 'rom', or 'bss')");
                            return None;
                        }
                    };
                    BuiltinArg::Section(kind, tok.span)
                }
                BuiltinName::Load | BuiltinName::Store | BuiltinName::Elem | BuiltinName::Len => {
                    BuiltinArg::SlotPath(self.parse_slot_path(bname == BuiltinName::Elem)?)
                }
                BuiltinName::In | BuiltinName::Out | BuiltinName::Port => {
                    BuiltinArg::SlotPath(self.parse_device_ref()?)
                }
                BuiltinName::Addr | BuiltinName::Rel => match &self.cur().kind {
                    TokenKind::LocalRef(lbl) => {
                        let lbl = lbl.clone();
                        let s = self.bump().span;
                        BuiltinArg::LocalRef(lbl, s)
                    }
                    _ => BuiltinArg::SlotPath(self.parse_slot_path(false)?),
                },
                BuiltinName::Sizeof => match self.cur().kind {
                    TokenKind::U8 | TokenKind::U16 | TokenKind::LBracket => {
                        BuiltinArg::Type(self.parse_type()?)
                    }
                    _ => BuiltinArg::SlotPath(self.parse_slot_path(false)?),
                },
                BuiltinName::Offsetof => {
                    if args.is_empty() {
                        BuiltinArg::Type(self.parse_scalar_type()?)
                    } else {
                        let field = self.expect_field_name(false)?;
                        let span = field.span;
                        BuiltinArg::SlotPath(SlotPath {
                            root: QualIdent::simple(field),
                            steps: Vec::new(),
                            span,
                        })
                    }
                }
                BuiltinName::Sft | BuiltinName::Hi | BuiltinName::Lo => {
                    BuiltinArg::Expr(self.parse_expr()?)
                }
            };
            args.push(arg);
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        Some(args)
    }

    fn parse_device_ref(&mut self) -> Option<SlotPath> {
        let root = self.parse_qual_ident()?;
        self.expect(&TokenKind::Dot)?;
        let field = self.expect_field_name(true)?;
        let span = root.span.join(field.span);
        Some(SlotPath {
            root,
            steps: vec![PathStep::Field(field)],
            span,
        })
    }

    fn parse_slot_path(&mut self, allow_hole: bool) -> Option<SlotPath> {
        let root = self.parse_qual_ident()?;
        let mut end = root.span;
        let mut steps = Vec::new();
        loop {
            if self.eat(&TokenKind::LBracket) {
                if allow_hole && matches!(&self.cur().kind, TokenKind::Ident(s) if s == "_") {
                    let hspan = self.bump().span;
                    end = self.expect(&TokenKind::RBracket)?.span;
                    steps.push(PathStep::Hole(hspan));
                } else {
                    let idx = self.parse_expr()?;
                    end = self.expect(&TokenKind::RBracket)?.span;
                    steps.push(PathStep::Index(idx));
                }
            } else if self.eat(&TokenKind::Dot) {
                let field = self.expect_field_name(true)?;
                end = field.span;
                steps.push(PathStep::Field(field));
            } else {
                break;
            }
        }
        let span = root.span.join(end);
        Some(SlotPath { root, steps, span })
    }

    fn parse_qual_ident(&mut self) -> Option<QualIdent> {
        let first = match &self.cur().kind {
            TokenKind::SelfKw => {
                let span = self.bump().span;
                Spanned::new("self".to_string(), span)
            }
            TokenKind::Ident(s) => {
                let s = s.clone();
                let span = self.bump().span;
                Spanned::new(s, span)
            }
            _ => {
                self.err(
                    self.cur().span,
                    format!("expected identifier, found {}", self.cur().kind.describe()),
                );
                return None;
            }
        };

        if self.eat(&TokenKind::ColonColon) {
            let name = self.expect_ident("qualified symbol name")?;
            let span = first.span.join(name.span);
            Some(QualIdent {
                qualifier: Some(first),
                name,
                span,
            })
        } else {
            if first.node == "self" {
                self.err(first.span, "'self' must be followed by '::symbol'");
                return None;
            }
            Some(QualIdent::simple(first))
        }
    }

    fn parse_int_type(&mut self) -> Option<(IntWidth, Span)> {
        match self.cur().kind {
            TokenKind::U8 => Some((IntWidth::U8, self.bump().span)),
            TokenKind::U16 => Some((IntWidth::U16, self.bump().span)),
            _ => {
                self.err(
                    self.cur().span,
                    format!("expected 'u8' or 'u16', found {}", self.cur().kind.describe()),
                );
                None
            }
        }
    }

    fn parse_scalar_type(&mut self) -> Option<TypeExpr> {
        match self.cur().kind {
            TokenKind::U8 => Some(TypeExpr::Int(IntWidth::U8, self.bump().span)),
            TokenKind::U16 => Some(TypeExpr::Int(IntWidth::U16, self.bump().span)),
            TokenKind::Ident(_) | TokenKind::SelfKw => {
                self.parse_qual_ident().map(TypeExpr::Named)
            }
            _ => {
                self.err(
                    self.cur().span,
                    format!("expected scalar type, found {}", self.cur().kind.describe()),
                );
                None
            }
        }
    }

    fn parse_type(&mut self) -> Option<TypeExpr> {
        if self.at(&TokenKind::LBracket) {
            let start = self.bump().span;
            let elem = self.parse_type()?;
            self.expect(&TokenKind::Semicolon)?;
            let len = self.parse_expr()?;
            let end = self.expect(&TokenKind::RBracket)?.span;
            return Some(TypeExpr::Array {
                elem: Box::new(elem),
                len,
                span: start.join(end),
            });
        }
        self.parse_scalar_type()
    }

    // Precedence climbing expression parser matching spec §12.2.
    fn parse_expr(&mut self) -> Option<Expr> {
        self.parse_log_or()
    }

    fn parse_log_or(&mut self) -> Option<Expr> {
        let mut lhs = self.parse_log_and()?;
        while self.eat(&TokenKind::PipePipe) {
            let rhs = self.parse_log_and()?;
            let span = lhs.span().join(rhs.span());
            lhs = Expr::Binary {
                op: BinaryOp::LogOr,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
                span,
            };
        }
        Some(lhs)
    }

    fn parse_log_and(&mut self) -> Option<Expr> {
        let mut lhs = self.parse_bit_or()?;
        while self.eat(&TokenKind::AmpAmp) {
            let rhs = self.parse_bit_or()?;
            let span = lhs.span().join(rhs.span());
            lhs = Expr::Binary {
                op: BinaryOp::LogAnd,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
                span,
            };
        }
        Some(lhs)
    }

    fn parse_bit_or(&mut self) -> Option<Expr> {
        let mut lhs = self.parse_bit_xor()?;
        while self.eat(&TokenKind::Pipe) {
            let rhs = self.parse_bit_xor()?;
            let span = lhs.span().join(rhs.span());
            lhs = Expr::Binary {
                op: BinaryOp::BitOr,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
                span,
            };
        }
        Some(lhs)
    }

    fn parse_bit_xor(&mut self) -> Option<Expr> {
        let mut lhs = self.parse_bit_and()?;
        while self.eat(&TokenKind::Caret) {
            let rhs = self.parse_bit_and()?;
            let span = lhs.span().join(rhs.span());
            lhs = Expr::Binary {
                op: BinaryOp::BitXor,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
                span,
            };
        }
        Some(lhs)
    }

    fn parse_bit_and(&mut self) -> Option<Expr> {
        let mut lhs = self.parse_eq()?;
        while self.eat(&TokenKind::Amp) {
            let rhs = self.parse_eq()?;
            let span = lhs.span().join(rhs.span());
            lhs = Expr::Binary {
                op: BinaryOp::BitAnd,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
                span,
            };
        }
        Some(lhs)
    }

    fn parse_eq(&mut self) -> Option<Expr> {
        let mut lhs = self.parse_rel()?;
        loop {
            let op = if self.eat(&TokenKind::EqEq) {
                BinaryOp::Eq
            } else if self.eat(&TokenKind::BangEq) {
                BinaryOp::Neq
            } else {
                break;
            };
            let rhs = self.parse_rel()?;
            let span = lhs.span().join(rhs.span());
            lhs = Expr::Binary {
                op,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
                span,
            };
        }
        Some(lhs)
    }

    fn parse_rel(&mut self) -> Option<Expr> {
        let mut lhs = self.parse_shift()?;
        loop {
            let op = if self.eat(&TokenKind::Lt) {
                BinaryOp::Lt
            } else if self.eat(&TokenKind::LtEq) {
                BinaryOp::LtEq
            } else if self.eat(&TokenKind::Gt) {
                BinaryOp::Gt
            } else if self.eat(&TokenKind::GtEq) {
                BinaryOp::GtEq
            } else {
                break;
            };
            let rhs = self.parse_shift()?;
            let span = lhs.span().join(rhs.span());
            lhs = Expr::Binary {
                op,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
                span,
            };
        }
        Some(lhs)
    }

    fn parse_shift(&mut self) -> Option<Expr> {
        let mut lhs = self.parse_add()?;
        loop {
            let op = if self.eat(&TokenKind::Shl) {
                BinaryOp::Shl
            } else if self.eat(&TokenKind::Shr) {
                BinaryOp::Shr
            } else {
                break;
            };
            let rhs = self.parse_add()?;
            let span = lhs.span().join(rhs.span());
            lhs = Expr::Binary {
                op,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
                span,
            };
        }
        Some(lhs)
    }

    fn parse_add(&mut self) -> Option<Expr> {
        let mut lhs = self.parse_mul()?;
        loop {
            let op = if self.eat(&TokenKind::Plus) {
                BinaryOp::Add
            } else if self.eat(&TokenKind::Minus) {
                BinaryOp::Sub
            } else {
                break;
            };
            let rhs = self.parse_mul()?;
            let span = lhs.span().join(rhs.span());
            lhs = Expr::Binary {
                op,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
                span,
            };
        }
        Some(lhs)
    }

    fn parse_mul(&mut self) -> Option<Expr> {
        let mut lhs = self.parse_cast()?;
        loop {
            let op = if self.eat(&TokenKind::Star) {
                BinaryOp::Mul
            } else if self.eat(&TokenKind::Slash) {
                BinaryOp::Div
            } else if self.eat(&TokenKind::Percent) {
                BinaryOp::Mod
            } else {
                break;
            };
            let rhs = self.parse_cast()?;
            let span = lhs.span().join(rhs.span());
            lhs = Expr::Binary {
                op,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
                span,
            };
        }
        Some(lhs)
    }

    fn parse_cast(&mut self) -> Option<Expr> {
        let mut expr = self.parse_unary()?;
        while self.eat(&TokenKind::As) {
            let (target, end) = self.parse_int_type()?;
            let span = expr.span().join(end);
            expr = Expr::Cast {
                expr: Box::new(expr),
                target,
                span,
            };
        }
        Some(expr)
    }

    fn parse_unary(&mut self) -> Option<Expr> {
        let op = match self.cur().kind {
            TokenKind::Minus => Some(UnaryOp::Neg),
            TokenKind::Tilde => Some(UnaryOp::BitNot),
            TokenKind::Bang => Some(UnaryOp::LogNot),
            _ => None,
        };
        if let Some(op) = op {
            let start = self.bump().span;
            let expr = self.parse_unary()?;
            let span = start.join(expr.span());
            return Some(Expr::Unary {
                op,
                expr: Box::new(expr),
                span,
            });
        }
        self.parse_primary_expr()
    }

    fn parse_primary_expr(&mut self) -> Option<Expr> {
        match &self.cur().kind {
            TokenKind::Int { value, width } => {
                let (value, width) = (*value, *width);
                let span = self.bump().span;
                Some(Expr::Lit {
                    lit: Literal::Int { value, width },
                    span,
                })
            }
            TokenKind::Char(b) => {
                let b = *b;
                let span = self.bump().span;
                Some(Expr::Lit {
                    lit: Literal::Char(b),
                    span,
                })
            }
            TokenKind::At => self
                .parse_builtin_call()
                .map(|b| Expr::Builtin(Box::new(b))),
            TokenKind::LParen => {
                self.bump();
                let expr = self.parse_expr()?;
                self.expect(&TokenKind::RParen)?;
                Some(expr)
            }
            TokenKind::Ident(_) | TokenKind::SelfKw => {
                let path = self.parse_qual_ident()?;
                let mut end = path.span;
                let member = if self.eat(&TokenKind::Dot) {
                    let m = self.expect_ident("enum variant name")?;
                    end = m.span;
                    Some(m)
                } else {
                    None
                };
                let span = path.span.join(end);
                Some(Expr::Ref { path, member, span })
            }
            _ => {
                self.err(
                    self.cur().span,
                    format!("expected expression, found {}", self.cur().kind.describe()),
                );
                None
            }
        }
    }
}

fn iname_span_join(prev: Option<&EnumItem>, end: Span) -> Span {
    prev.map(|_| end).unwrap_or(end)
}

fn rom_value_span(v: &RomValue) -> Span {
    match v {
        RomValue::Str(_, s)
        | RomValue::Embed { span: s, .. }
        | RomValue::Pstr { span: s, .. }
        | RomValue::Icn { span: s, .. }
        | RomValue::Chr { span: s, .. }
        | RomValue::Repeat { span: s, .. }
        | RomValue::List { span: s, .. }
        | RomValue::Struct { span: s, .. } => *s,
        RomValue::Raw(r) => r.span,
        RomValue::Expr(e) => e.span(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diag::WarningPolicy;
    use crate::lexer::lex;
    use crate::span::FileId;

    fn parse_ok(src: &str) -> Module {
        let mut bag = DiagnosticBag::new(WarningPolicy::default());
        let toks = lex(FileId(0), src, &mut bag);
        let module = parse_module(&toks, &mut bag).expect("module");
        assert!(!bag.has_errors(), "unexpected errors: {:?}", bag.items());
        module
    }

    #[test]
    fn parses_complete_program() {
        let src = r#"
import "varvara/screen.tul" as scr

pub device System @ 0x00 {
    vector: u16,
    _pad: [u8; 13],
    state: u8,
}

struct Enemy { x: u16, y: u16, hp: u8, state: State }
enum State : u8 { Idle = 0, Walk, Jump }

zp { frame: u8 }
bss @ 0xF000 { shared: [u8; 256] }
rom {
    title: [u8; _] = "Tulip\0"
    hero: Enemy = { hp: 10, x: 1, y: 2, state: State.Idle }
    handlers: [u16; 1] = [@addr(on_frame)]
}

vector reset {
    @addr(on_frame) @out(scr::Screen.vector)
}

vector on_frame {
    @load(frame) 0x00u8 equ if {
        perm [a: u16, b: u8 | ] -> [a | b]
    }
    0x80u8 @out(System.state)
}
"#;
        let m = parse_ok(src);
        assert_eq!(m.imports.len(), 1);
        assert_eq!(m.decls.len(), 8);
    }

    #[test]
    fn parses_raw_jmi_and_mode_flags() {
        let m = parse_ok(
            r#"
proc add_pair(a: u16, b: u16 -> s: u16) {
    'retry:
    add.2
    sth.2kr
    jmi 'retry
}
"#,
        );
        assert_eq!(m.decls.len(), 1);
    }
}
