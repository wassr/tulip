// SPDX-License-Identifier: GPL-3.0-or-later

//! Source file storage, `ariadne::Cache` integration, and import path resolution.

use std::collections::HashMap;
use std::ffi::OsStr;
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

/// Name of the environment variable listing extra module search directories.
pub const INCLUDE_PATH_ENV: &str = "TULIP_PATH";

/// Parse a platform-delimited module search path (`:` on Unix, `;` on Windows),
/// ignoring empty entries.
pub fn parse_include_path(value: &OsStr) -> Vec<PathBuf> {
    std::env::split_paths(value)
        .filter(|p| !p.as_os_str().is_empty())
        .collect()
}

/// Read additional module search directories from `TULIP_PATH`.
pub fn env_include_dirs() -> Vec<PathBuf> {
    std::env::var_os(INCLUDE_PATH_ENV)
        .map(|v| parse_include_path(&v))
        .unwrap_or_default()
}

/// Combine CLI `-i`/`--include` directories with `TULIP_PATH` (CLI takes precedence).
pub fn effective_include_dirs(cli_dirs: &[PathBuf]) -> Vec<PathBuf> {
    let mut dirs = cli_dirs.to_vec();
    dirs.extend(env_include_dirs());
    dirs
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_include_path_splits_and_skips_empty() {
        let sep = if cfg!(windows) { ";" } else { ":" };
        let raw = format!("{sep}alpha{sep}{sep}beta{sep}");
        let parsed = parse_include_path(OsStr::new(&raw));
        assert_eq!(parsed, vec![PathBuf::from("alpha"), PathBuf::from("beta")]);
    }

    #[test]
    fn resolve_import_checks_relative_then_include_order() {
        let base = std::env::temp_dir().join(format!("tulip_src_test_{}", std::process::id()));
        let rel_dir = base.join("rel");
        let inc1 = base.join("inc1");
        let inc2 = base.join("inc2");
        fs::create_dir_all(&rel_dir).unwrap();
        fs::create_dir_all(&inc1).unwrap();
        fs::create_dir_all(&inc2).unwrap();

        let main_file = rel_dir.join("main.tul");
        let local_mod = rel_dir.join("local.tul");
        let first_mod = inc1.join("shared.tul");
        let second_mod = inc2.join("shared.tul");
        let fallback_mod = inc2.join("fallback.tul");
        fs::write(&main_file, "").unwrap();
        fs::write(&local_mod, "").unwrap();
        fs::write(&first_mod, "").unwrap();
        fs::write(&second_mod, "").unwrap();
        fs::write(&fallback_mod, "").unwrap();

        let mut map = SourceMap::new();
        let id = map.add_virtual(main_file.display().to_string(), "");
        let dirs = vec![inc1.clone(), inc2.clone()];

        assert_eq!(
            map.resolve_import(id, "local.tul", &dirs),
            Some(local_mod)
        );
        assert_eq!(
            map.resolve_import(id, "shared.tul", &dirs),
            Some(first_mod)
        );
        assert_eq!(
            map.resolve_import(id, "fallback.tul", &dirs),
            Some(fallback_mod)
        );
        assert_eq!(map.resolve_import(id, "missing.tul", &dirs), None);

        let _ = fs::remove_dir_all(&base);
    }
}
