//! Virtual filesystem backed by a root directory on disk.
//!
//! URIs are accepted either as `viking://...` or as root-relative paths.
//! All paths are confined under the configured root (path traversal and
//! symlink escapes are rejected).

use std::path::{Path, PathBuf};

use regex::Regex;
use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Error, Debug)]
pub enum VfsError {
    #[error("invalid URI: {0}")]
    InvalidUri(String),
    #[error("path traversal blocked: {0}")]
    PathTraversal(String),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("not a directory: {0}")]
    NotADirectory(String),
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
    #[error("regex error: {0}")]
    Regex(#[from] regex::Error),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VfsEntry {
    pub path: String,
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GrepMatch {
    pub path: String,
    pub line: usize,
    pub text: String,
}

#[derive(Debug, Clone)]
pub struct VirtualFs {
    root: PathBuf,
}

impl VirtualFs {
    pub fn new(root: PathBuf) -> Self {
        let _ = std::fs::create_dir_all(&root);
        Self { root }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn normalize_uri(uri: &str) -> Result<String, VfsError> {
        let stripped = uri.strip_prefix("viking://").unwrap_or(uri);
        let trimmed = stripped.trim_matches('/');
        if trimmed.is_empty() {
            return Ok(String::new());
        }
        let mut segments = Vec::new();
        for seg in trimmed.split('/') {
            if seg.is_empty() || seg == "." {
                continue;
            }
            if seg == ".." {
                return Err(VfsError::PathTraversal(uri.to_string()));
            }
            if seg.contains('\\') || seg.contains('\0') {
                return Err(VfsError::InvalidUri(uri.to_string()));
            }
            segments.push(seg);
        }
        Ok(segments.join("/"))
    }

    pub fn resolve(&self, uri: &str) -> Result<PathBuf, VfsError> {
        let rel = Self::normalize_uri(uri)?;
        let candidate = if rel.is_empty() {
            self.root.clone()
        } else {
            self.root.join(&rel)
        };
        self.ensure_within_root(&candidate)?;
        Ok(candidate)
    }

    fn ensure_within_root(&self, candidate: &Path) -> Result<(), VfsError> {
        let root_canon = self
            .root
            .canonicalize()
            .unwrap_or_else(|_| self.root.clone());
        let mut probe = candidate.to_path_buf();
        while probe != self.root {
            if probe.exists() {
                let canon = probe.canonicalize().unwrap_or_else(|_| probe.clone());
                if !canon.starts_with(&root_canon) {
                    return Err(VfsError::PathTraversal(candidate.display().to_string()));
                }
                return Ok(());
            }
            match probe.parent() {
                Some(parent) if parent.starts_with(&self.root) => probe = parent.to_path_buf(),
                _ => return Ok(()),
            }
        }
        Ok(())
    }

    pub fn list(&self, uri: &str) -> Result<Vec<VfsEntry>, VfsError> {
        let rel = Self::normalize_uri(uri)?;
        let dir = self.resolve(uri)?;
        if !dir.exists() {
            return Err(VfsError::NotFound(rel));
        }
        if !dir.is_dir() {
            return Err(VfsError::NotADirectory(rel));
        }
        let mut entries = Vec::new();
        for entry in std::fs::read_dir(&dir)? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            let child_rel = if rel.is_empty() {
                name.clone()
            } else {
                format!("{rel}/{name}")
            };
            let meta = std::fs::symlink_metadata(entry.path())?;
            let is_dir = meta.is_dir();
            entries.push(VfsEntry {
                path: child_rel,
                name,
                is_dir,
                size: if is_dir { 0 } else { meta.len() },
            });
        }
        entries.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(entries)
    }

    pub fn tree(&self, uri: &str, max_depth: usize) -> Result<Vec<VfsEntry>, VfsError> {
        let rel = Self::normalize_uri(uri)?;
        let base = self.resolve(uri)?;
        if !base.exists() {
            return Err(VfsError::NotFound(rel));
        }
        let mut out = Vec::new();
        if base.is_dir() {
            self.collect_tree(&base, &rel, 1, max_depth, &mut out)?;
        }
        out.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(out)
    }

    fn collect_tree(
        &self,
        dir: &Path,
        rel: &str,
        level: usize,
        max_depth: usize,
        out: &mut Vec<VfsEntry>,
    ) -> Result<(), VfsError> {
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            let child_rel = if rel.is_empty() {
                name.clone()
            } else {
                format!("{rel}/{name}")
            };
            let meta = std::fs::symlink_metadata(&path)?;
            let is_dir = meta.is_dir();
            out.push(VfsEntry {
                path: child_rel.clone(),
                name,
                is_dir,
                size: if is_dir { 0 } else { meta.len() },
            });
            if is_dir && (max_depth == 0 || level < max_depth) {
                self.collect_tree(&path, &child_rel, level + 1, max_depth, out)?;
            }
        }
        Ok(())
    }

    pub fn read(&self, uri: &str) -> Result<String, VfsError> {
        let rel = Self::normalize_uri(uri)?;
        let path = self.resolve(uri)?;
        if !path.exists() {
            return Err(VfsError::NotFound(rel));
        }
        if path.is_dir() {
            return Err(VfsError::NotADirectory(rel));
        }
        Ok(std::fs::read_to_string(path)?)
    }

    pub fn write(&self, uri: &str, content: &str) -> Result<(), VfsError> {
        self.write_bytes(uri, content.as_bytes())
    }

    pub fn write_bytes(&self, uri: &str, bytes: &[u8]) -> Result<(), VfsError> {
        let path = self.resolve(uri)?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(path, bytes)?;
        Ok(())
    }

    pub fn remove(&self, uri: &str) -> Result<bool, VfsError> {
        let path = self.resolve(uri)?;
        if !path.exists() {
            return Ok(false);
        }
        if path.is_dir() {
            std::fs::remove_dir_all(&path)?;
        } else {
            std::fs::remove_file(&path)?;
        }
        Ok(true)
    }

    pub fn glob(&self, pattern: &str) -> Result<Vec<String>, VfsError> {
        let normalized = Self::normalize_uri(pattern)?;
        let re = glob_to_regex(&normalized)?;
        let mut files = Vec::new();
        self.walk_files(&self.root, &mut files);
        let mut out: Vec<String> = files
            .iter()
            .filter_map(|p| p.strip_prefix(&self.root).ok())
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .filter(|rel| re.is_match(rel))
            .collect();
        out.sort();
        Ok(out)
    }

    pub fn grep(&self, pattern: &str, uri: &str) -> Result<Vec<GrepMatch>, VfsError> {
        let re = Regex::new(pattern)?;
        let base = self.resolve(uri)?;
        if !base.exists() {
            return Err(VfsError::NotFound(Self::normalize_uri(uri)?));
        }
        let mut files = Vec::new();
        if base.is_file() {
            files.push(base);
        } else {
            self.walk_files(&base, &mut files);
        }
        files.sort();
        let mut matches = Vec::new();
        for file in files {
            let content = match std::fs::read_to_string(&file) {
                Ok(c) => c,
                Err(_) => continue,
            };
            let rel = self.rel_path(&file);
            for (idx, line) in content.lines().enumerate() {
                if re.is_match(line) {
                    matches.push(GrepMatch {
                        path: rel.clone(),
                        line: idx + 1,
                        text: line.to_string(),
                    });
                }
            }
        }
        Ok(matches)
    }

    pub fn find(&self, query: &str, uri: &str) -> Result<Vec<String>, VfsError> {
        let needle = query.to_lowercase();
        let base = self.resolve(uri)?;
        if !base.exists() {
            return Err(VfsError::NotFound(Self::normalize_uri(uri)?));
        }
        let mut files = Vec::new();
        if base.is_file() {
            files.push(base);
        } else {
            self.walk_files(&base, &mut files);
        }
        let mut out = Vec::new();
        for file in files {
            let rel = self.rel_path(&file);
            let name_hit = rel.to_lowercase().contains(&needle);
            let content_hit = std::fs::read_to_string(&file)
                .map(|c| c.to_lowercase().contains(&needle))
                .unwrap_or(false);
            if name_hit || content_hit {
                out.push(rel);
            }
        }
        out.sort();
        Ok(out)
    }

    fn walk_files(&self, dir: &Path, out: &mut Vec<PathBuf>) {
        let entries = match std::fs::read_dir(dir) {
            Ok(e) => e,
            Err(_) => return,
        };
        for entry in entries.flatten() {
            let file_type = match entry.file_type() {
                Ok(t) => t,
                Err(_) => continue,
            };
            if file_type.is_symlink() {
                continue;
            }
            let path = entry.path();
            if file_type.is_dir() {
                self.walk_files(&path, out);
            } else if file_type.is_file() {
                out.push(path);
            }
        }
    }

    fn rel_path(&self, path: &Path) -> String {
        path.strip_prefix(&self.root)
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .unwrap_or_else(|_| path.to_string_lossy().replace('\\', "/"))
    }
}

/// Convert a glob pattern (`*`, `**`, `?`, `[...]`) into an anchored regex.
pub fn glob_to_regex(pattern: &str) -> Result<Regex, VfsError> {
    let chars: Vec<char> = pattern.chars().collect();
    let mut regex = String::from("^");
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '*' => {
                if i + 1 < chars.len() && chars[i + 1] == '*' {
                    i += 1;
                    if i + 1 < chars.len() && chars[i + 1] == '/' {
                        regex.push_str("(?:.*/)?");
                        i += 1;
                    } else {
                        regex.push_str(".*");
                    }
                } else {
                    regex.push_str("[^/]*");
                }
            }
            '?' => regex.push_str("[^/]"),
            '[' => {
                let mut j = i + 1;
                while j < chars.len() && chars[j] != ']' {
                    j += 1;
                }
                if j < chars.len() {
                    let class: String = chars[i + 1..j].iter().collect();
                    regex.push('[');
                    match class.strip_prefix('!') {
                        Some(rest) => {
                            regex.push('^');
                            regex.push_str(rest);
                        }
                        None => regex.push_str(&class),
                    }
                    regex.push(']');
                    i = j;
                } else {
                    regex.push_str("\\[");
                }
            }
            c => regex.push_str(&regex::escape(&c.to_string())),
        }
        i += 1;
    }
    regex.push('$');
    Ok(Regex::new(&regex)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    fn vfs() -> (TempDir, VirtualFs) {
        let dir = TempDir::new().unwrap();
        let vfs = VirtualFs::new(dir.path().join("vfs"));
        (dir, vfs)
    }

    #[test]
    fn normalize_strips_viking_scheme_and_slashes() {
        assert_eq!(
            VirtualFs::normalize_uri("viking://resources/docs/a.md").unwrap(),
            "resources/docs/a.md"
        );
        assert_eq!(
            VirtualFs::normalize_uri("/resources/a.md").unwrap(),
            "resources/a.md"
        );
        assert_eq!(VirtualFs::normalize_uri("viking://").unwrap(), "");
        assert_eq!(VirtualFs::normalize_uri("a//b").unwrap(), "a/b");
    }

    #[test]
    fn normalize_rejects_path_traversal() {
        assert!(VirtualFs::normalize_uri("resources/../secret").is_err());
        assert!(VirtualFs::normalize_uri("../etc/passwd").is_err());
        assert!(VirtualFs::normalize_uri("viking://resources/../../etc").is_err());
        assert!(VirtualFs::normalize_uri("a\\b").is_err());
    }

    #[test]
    fn write_and_read_roundtrip() {
        let (_dir, vfs) = vfs();
        vfs.write("viking://resources/notes/hello.md", "hello world")
            .unwrap();
        assert_eq!(vfs.read("resources/notes/hello.md").unwrap(), "hello world");
    }

    #[test]
    fn read_missing_returns_not_found() {
        let (_dir, vfs) = vfs();
        let err = vfs.read("resources/nope.md").unwrap_err();
        assert!(matches!(err, VfsError::NotFound(_)));
    }

    #[test]
    fn resolve_blocks_symlink_escape() {
        let (dir, vfs) = vfs();
        let outside = dir.path().join("outside");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("secret.txt"), "top secret").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, vfs.root().join("link")).unwrap();
        let err = vfs.read("link/secret.txt").unwrap_err();
        assert!(matches!(err, VfsError::PathTraversal(_)), "got {err:?}");
    }

    #[test]
    fn list_shows_direct_children_sorted() {
        let (_dir, vfs) = vfs();
        vfs.write("resources/b.md", "b").unwrap();
        vfs.write("resources/a.md", "a").unwrap();
        vfs.write("resources/sub/c.md", "c").unwrap();
        let entries = vfs.list("viking://resources").unwrap();
        let paths: Vec<&str> = entries.iter().map(|e| e.path.as_str()).collect();
        assert_eq!(
            paths,
            vec!["resources/a.md", "resources/b.md", "resources/sub"]
        );
        assert!(entries[2].is_dir);
        assert_eq!(entries[0].size, 1);
    }

    #[test]
    fn list_missing_returns_not_found() {
        let (_dir, vfs) = vfs();
        assert!(matches!(
            vfs.list("resources/none"),
            Err(VfsError::NotFound(_))
        ));
    }

    #[test]
    fn tree_respects_depth() {
        let (_dir, vfs) = vfs();
        vfs.write("resources/a.md", "a").unwrap();
        vfs.write("resources/sub/deep/b.md", "b").unwrap();
        let depth1 = vfs.tree("resources", 1).unwrap();
        let p1: Vec<&str> = depth1.iter().map(|e| e.path.as_str()).collect();
        assert!(p1.contains(&"resources/a.md"));
        assert!(p1.contains(&"resources/sub"));
        assert!(!p1.contains(&"resources/sub/deep/b.md"));
        let full = vfs.tree("resources", 0).unwrap();
        assert!(full.iter().any(|e| e.path == "resources/sub/deep/b.md"));
    }

    #[test]
    fn glob_matches_recursive_patterns() {
        let (_dir, vfs) = vfs();
        vfs.write("resources/a.md", "a").unwrap();
        vfs.write("resources/sub/b.md", "b").unwrap();
        vfs.write("resources/sub/c.txt", "c").unwrap();
        let mut md = vfs.glob("resources/**/*.md").unwrap();
        md.sort();
        assert_eq!(md, vec!["resources/a.md", "resources/sub/b.md"]);
        let mut all = vfs.glob("resources/**").unwrap();
        all.sort();
        assert_eq!(
            all,
            vec![
                "resources/a.md",
                "resources/sub/b.md",
                "resources/sub/c.txt"
            ]
        );
    }

    #[test]
    fn grep_finds_matching_lines_with_numbers() {
        let (_dir, vfs) = vfs();
        vfs.write("resources/a.md", "first line\nneedle here\nlast")
            .unwrap();
        vfs.write("resources/b.md", "nothing").unwrap();
        let matches = vfs.grep("needle", "resources").unwrap();
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].path, "resources/a.md");
        assert_eq!(matches[0].line, 2);
        assert!(matches[0].text.contains("needle here"));
    }

    #[test]
    fn grep_invalid_regex_errors() {
        let (_dir, vfs) = vfs();
        assert!(vfs.grep("[unclosed", "resources").is_err());
    }

    #[test]
    fn find_matches_path_and_content_case_insensitively() {
        let (_dir, vfs) = vfs();
        vfs.write("resources/Readme.md", "Hello Needle World")
            .unwrap();
        vfs.write("resources/other.md", "unrelated").unwrap();
        assert_eq!(
            vfs.find("needle", "resources").unwrap(),
            vec!["resources/Readme.md"]
        );
        assert_eq!(
            vfs.find("readme", "resources").unwrap(),
            vec!["resources/Readme.md"]
        );
    }

    #[test]
    fn glob_to_regex_translates_wildcards() {
        let re = glob_to_regex("**/*.md").unwrap();
        assert!(re.is_match("a.md"));
        assert!(re.is_match("sub/dir/a.md"));
        assert!(!re.is_match("sub/a.txt"));
    }
}
