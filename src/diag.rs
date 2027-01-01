// SPDX-License-Identifier: GPL-3.0-or-later

//! Structured diagnostics and `ariadne`-based source rendering.

use std::io::{self, Write};

use ariadne::{Color, Config, Label, Report, ReportKind};

use crate::source::SourceMap;
use crate::span::Span;

/// Diagnostic severity level.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    Error,
    Warning(WarningKind),
    Note,
}

/// Configurable compiler warning categories.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WarningKind {
    /// Two `device` declarations overlap in I/O port space (`0x00..=0xFF`).
    DeviceOverlap,
    /// A `device` declaration exceeds the conventional 16-byte port slot.
    DeviceSize,
}

/// Controls which warnings are emitted and whether they fail the build.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WarningPolicy {
    pub device_overlap: bool,
    pub device_size: bool,
    pub as_error: bool,
}

impl Default for WarningPolicy {
    fn default() -> Self {
        Self {
            device_overlap: true,
            device_size: true,
            as_error: false,
        }
    }
}

impl WarningPolicy {
    pub fn is_enabled(&self, kind: WarningKind) -> bool {
        match kind {
            WarningKind::DeviceOverlap => self.device_overlap,
            WarningKind::DeviceSize => self.device_size,
        }
    }

    pub fn set_enabled(&mut self, kind: WarningKind, enabled: bool) {
        match kind {
            WarningKind::DeviceOverlap => self.device_overlap = enabled,
            WarningKind::DeviceSize => self.device_size = enabled,
        }
    }
}

/// A labeled source region attached to a [`Diagnostic`].
#[derive(Debug, Clone)]
pub struct DiagnosticLabel {
    pub span: Span,
    pub message: String,
    pub primary: bool,
}

/// A single error, warning, or note emitted during assembly.
#[derive(Debug, Clone)]
pub struct Diagnostic {
    pub severity: Severity,
    pub code: Option<&'static str>,
    pub message: String,
    pub labels: Vec<DiagnosticLabel>,
    pub notes: Vec<String>,
    pub help: Option<String>,
}

impl Diagnostic {
    pub fn error(message: impl Into<String>) -> Self {
        Self {
            severity: Severity::Error,
            code: None,
            message: message.into(),
            labels: Vec::new(),
            notes: Vec::new(),
            help: None,
        }
    }

    pub fn warning(kind: WarningKind, message: impl Into<String>) -> Self {
        Self {
            severity: Severity::Warning(kind),
            code: None,
            message: message.into(),
            labels: Vec::new(),
            notes: Vec::new(),
            help: None,
        }
    }

    pub fn note(message: impl Into<String>) -> Self {
        Self {
            severity: Severity::Note,
            code: None,
            message: message.into(),
            labels: Vec::new(),
            notes: Vec::new(),
            help: None,
        }
    }

    pub fn with_code(mut self, code: &'static str) -> Self {
        self.code = Some(code);
        self
    }

    pub fn with_label(mut self, span: Span, message: impl Into<String>) -> Self {
        self.labels.push(DiagnosticLabel {
            span,
            message: message.into(),
            primary: true,
        });
        self
    }

    pub fn with_secondary_label(mut self, span: Span, message: impl Into<String>) -> Self {
        self.labels.push(DiagnosticLabel {
            span,
            message: message.into(),
            primary: false,
        });
        self
    }

    pub fn with_note(mut self, note: impl Into<String>) -> Self {
        self.notes.push(note.into());
        self
    }

    pub fn with_help(mut self, help: impl Into<String>) -> Self {
        self.help = Some(help.into());
        self
    }

    /// Render a diagnostic without source spans directly to a string.
    pub fn render_plain(&self, color: bool) -> String {
        let (prefix, code) = match self.severity {
            Severity::Error => (
                if color { "\x1b[1;31merror\x1b[0m" } else { "error" },
                self.code,
            ),
            Severity::Warning(_) => (
                if color { "\x1b[1;33mwarning\x1b[0m" } else { "warning" },
                self.code,
            ),
            Severity::Note => (
                if color { "\x1b[1;36mnote\x1b[0m" } else { "note" },
                self.code,
            ),
        };

        let mut out = String::new();
        match code {
            Some(c) => out.push_str(&format!("{prefix}[{c}]: {}\n", self.message)),
            None => out.push_str(&format!("{prefix}: {}\n", self.message)),
        }
        for note in &self.notes {
            let label = if color { "\x1b[1;36mnote\x1b[0m" } else { "note" };
            out.push_str(&format!("  {label}: {note}\n"));
        }
        if let Some(help) = &self.help {
            let label = if color { "\x1b[1;32mhelp\x1b[0m" } else { "help" };
            out.push_str(&format!("  {label}: {help}\n"));
        }
        out
    }

    /// Render this diagnostic using `ariadne` when it has source labels,
    /// or fall back to [`Self::render_plain`] for global diagnostics.
    pub fn write(
        &self,
        sources: &mut SourceMap,
        policy: WarningPolicy,
        color: bool,
        writer: &mut impl Write,
    ) -> io::Result<()> {
        if self.labels.is_empty() {
            return writer.write_all(self.render_plain(color).as_bytes());
        }

        let (kind, primary_color) = match self.severity {
            Severity::Error => (ReportKind::Error, Color::Red),
            Severity::Warning(_) if policy.as_error => (ReportKind::Error, Color::Red),
            Severity::Warning(_) => (ReportKind::Warning, Color::Yellow),
            Severity::Note => (ReportKind::Advice, Color::Cyan),
        };

        let anchor = self.labels[0].span;
        let config = Config::default().with_color(color);
        let mut builder = Report::build(kind, (anchor.file, anchor.range()))
            .with_config(config)
            .with_message(&self.message);

        if let Some(code) = self.code {
            builder = builder.with_code(code);
        }

        for lbl in &self.labels {
            let label_color = if lbl.primary {
                primary_color
            } else {
                Color::Blue
            };
            builder = builder.with_label(
                Label::new((lbl.span.file, lbl.span.range()))
                    .with_message(&lbl.message)
                    .with_color(label_color),
            );
        }

        for note in &self.notes {
            builder = builder.with_note(note);
        }

        if let Some(help) = &self.help {
            builder = builder.with_help(help);
        }

        builder.finish().write(sources, writer)
    }
}

/// Collects diagnostics while applying a [`WarningPolicy`].
#[derive(Debug, Default)]
pub struct DiagnosticBag {
    items: Vec<Diagnostic>,
    policy: WarningPolicy,
}

impl DiagnosticBag {
    pub fn new(policy: WarningPolicy) -> Self {
        Self {
            items: Vec::new(),
            policy,
        }
    }

    pub fn push(&mut self, diag: Diagnostic) {
        if let Severity::Warning(kind) = diag.severity
            && !self.policy.is_enabled(kind)
        {
            return;
        }
        self.items.push(diag);
    }

    pub fn items(&self) -> &[Diagnostic] {
        &self.items
    }

    pub fn has_errors(&self) -> bool {
        self.items.iter().any(|d| match d.severity {
            Severity::Error => true,
            Severity::Warning(_) => self.policy.as_error,
            Severity::Note => false,
        })
    }

    pub fn write_all(
        &self,
        sources: &mut SourceMap,
        color: bool,
        writer: &mut impl Write,
    ) -> io::Result<()> {
        for diag in &self.items {
            diag.write(sources, self.policy, color, writer)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::span::Span;

    #[test]
    fn ariadne_renders_error_with_span_without_color() {
        let mut sources = SourceMap::new();
        let file = sources.add_virtual("test.tul", "const X: u8 = 999\n");
        let diag = Diagnostic::error("value 999 out of range for u8")
            .with_code("E0001")
            .with_label(Span::new(file, 14, 17), "must be in 0..=255")
            .with_help("use `u16` or an explicit `as u8` cast");

        let mut buf = Vec::new();
        diag.write(&mut sources, WarningPolicy::default(), false, &mut buf)
            .unwrap();
        let rendered = String::from_utf8(buf).unwrap();
        assert!(rendered.contains("E0001"));
        assert!(rendered.contains("value 999 out of range for u8"));
        assert!(rendered.contains("must be in 0..=255"));
        assert!(rendered.contains("test.tul"));
    }

    #[test]
    fn warning_policy_filters_and_promotes() {
        let policy = WarningPolicy {
            device_overlap: false,
            device_size: true,
            as_error: true,
        };
        let mut bag = DiagnosticBag::new(policy);
        bag.push(Diagnostic::warning(WarningKind::DeviceOverlap, "overlap"));
        assert!(!bag.has_errors());
        assert!(bag.items().is_empty());

        bag.push(Diagnostic::warning(WarningKind::DeviceSize, "too large"));
        assert!(bag.has_errors());
        assert_eq!(bag.items().len(), 1);
    }
}
