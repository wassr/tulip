// SPDX-License-Identifier: GPL-3.0-or-later

//! Source file storage, `ariadne::Cache` integration, and import path resolution.

use std::collections::HashMap;
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use ariadne::{Cache, Source};

use crate::span::FileId;

/// Loaded source file stored in [`SourceMap`].
#[derive(Debug)]
pub struct SourceFile {
    pub id: FileId,
    /// Canonical filesystem path when available, otherwise the provided path.
    pub path: PathBuf,
    /// Display name shown in diagnostics.
    pub display_name: String,
    pub text: String,
    source: Source<String>,
}

impl SourceFile {
    /// Directory containing this source file, if known.
    pub fn dir(&self) -> Option<&Path> {
        self.path.parent()
    }
}

/// Owns all loaded `.tul` files and exposes them to `ariadne` for rendering diagnostics.
#[derive(Debug, Default)]
pub struct SourceMap {
    files: Vec<SourceFile>,
    by_path: HashMap<PathBuf, FileId>,
}

impl SourceMap {
    pub fn new() -> Self {
        Self::default()
    }

    /// Add an in-memory source file (useful for unit tests and embedded sources).
    pub fn add_virtual(&mut self, name: impl Into<String>, text: impl Into<String>) -> FileId {
        let name = name.into();
        let text = text.into();
        let id = FileId(self.files.len() as u32);
        let source = Source::from(text.clone());
        self.files.push(SourceFile {
            id,
            path: PathBuf::from(&name),
            display_name: name,
            text,
            source,
        });
        id
    }

    /// Load a file from disk, deduplicating by canonical path.
    pub fn load_file(&mut self, path: &Path) -> io::Result<FileId> {
        let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        if let Some(&id) = self.by_path.get(&canonical) {
            return Ok(id);
        }

        let text = fs::read_to_string(&canonical)?;
        let display_name = compact_display_name(path, &canonical);
        let id = FileId(self.files.len() as u32);
        let source = Source::from(text.clone());
        self.files.push(SourceFile {
            id,
            path: canonical.clone(),
            display_name,
            text,
            source,
        });
        self.by_path.insert(canonical, id);
        Ok(id)
    }

    /// Look up a previously loaded file by [`FileId`].
    pub fn get(&self, id: FileId) -> &SourceFile {
        &self.files[id.0 as usize]
    }

    /// Resolve an `import` path relative to the importing file's directory,
    /// then each CLI include directory in order.
    pub fn resolve_import(
        &self,
        importing_file: FileId,
        import_path: &str,
        include_dirs: &[PathBuf],
    ) -> Option<PathBuf> {
        let rel = Path::new(import_path);
        if rel.is_absolute() {
            return rel.is_file().then(|| rel.to_path_buf());
        }

        if let Some(dir) = self.get(importing_file).dir() {
            let candidate = dir.join(rel);
            if candidate.is_file() {
                return Some(candidate);
            }
        }

        for dir in include_dirs {
            let candidate = dir.join(rel);
            if candidate.is_file() {
                return Some(candidate);
            }
        }

        None
    }
}

fn compact_display_name(requested: &Path, canonical: &Path) -> String {
    if let Ok(cwd) = std::env::current_dir()
        && let Ok(rel) = canonical.strip_prefix(&cwd)
    {
        return rel.display().to_string();
    }
    requested.display().to_string()
}

impl Cache<FileId> for SourceMap {
    type Storage = String;

    fn fetch(&mut self, id: &FileId) -> Result<&Source<Self::Storage>, impl fmt::Debug> {
        self.files
            .get(id.0 as usize)
            .map(|f| &f.source)
            .ok_or_else(|| format!("unknown file id {}", id.0))
    }

    fn display<'a>(&self, id: &'a FileId) -> Option<impl fmt::Display + 'a> {
        self.files
            .get(id.0 as usize)
            .map(|f| f.display_name.clone())
    }
}
