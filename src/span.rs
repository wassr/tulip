// SPDX-License-Identifier: GPL-3.0-or-later

//! Source locations and spanned AST wrappers.

use std::ops::Range;

/// Opaque identifier for a loaded source file inside a [`crate::source::SourceMap`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FileId(pub u32);

/// Byte-offset span within a single source file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Span {
    pub file: FileId,
    pub start: usize,
    pub end: usize,
}

impl Span {
    /// Create a span covering `start..end` in `file`.
    pub const fn new(file: FileId, start: usize, end: usize) -> Self {
        Self { file, start, end }
    }

    /// Return the byte range suitable for slicing source text.
    pub const fn range(self) -> Range<usize> {
        self.start..self.end
    }

    /// Merge two spans from the same file into their minimal covering span.
    pub fn join(self, other: Self) -> Self {
        debug_assert_eq!(self.file, other.file, "cannot join spans from different files");
        Self {
            file: self.file,
            start: self.start.min(other.start),
            end: self.end.max(other.end),
        }
    }
}

/// Convenience wrapper pairing a value with its source [`Span`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Spanned<T> {
    pub node: T,
    pub span: Span,
}

impl<T> Spanned<T> {
    pub const fn new(node: T, span: Span) -> Self {
        Self { node, span }
    }

    pub fn map<U>(self, f: impl FnOnce(T) -> U) -> Spanned<U> {
        Spanned {
            node: f(self.node),
            span: self.span,
        }
    }
}
