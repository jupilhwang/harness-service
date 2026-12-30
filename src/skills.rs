//! Minimal SKILL.md loader and skill directory index.
//!
//! Skills live under `{vfs_root}/skills/<name>/SKILL.md` with YAML
//! frontmatter containing `name` and `description`, plus optional
//! `allowed-tools` and `tags`.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Error, Debug)]
pub enum SkillError {
    #[error("skill not found: {0}")]
    NotFound(String),
    #[error("invalid skill: {0}")]
    Invalid(String),
    #[error("invalid skill name: {0}")]
    InvalidName(String),
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Skill {
    pub name: String,
    pub description: String,
    pub content: String,
    pub allowed_tools: Vec<String>,
    pub tags: Vec<String>,
    pub source_path: String,
}

#[derive(Debug, Clone)]
pub struct SkillStore {
    root: PathBuf,
}

impl SkillStore {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn list(&self) -> Result<Vec<Skill>, SkillError> {
        if !self.root.is_dir() {
            return Ok(Vec::new());
        }
        let mut skills = Vec::new();
        for entry in std::fs::read_dir(&self.root)? {
            let entry = entry?;
            let dir = entry.path();
            if !dir.is_dir() {
                continue;
            }
            let skill_md = dir.join("SKILL.md");
            if !skill_md.is_file() {
                continue;
            }
            let content = match std::fs::read_to_string(&skill_md) {
                Ok(c) => c,
                Err(_) => continue,
            };
            if let Ok(skill) = parse_skill_md(&content, &skill_md.to_string_lossy()) {
                skills.push(skill);
            }
        }
        skills.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(skills)
    }

    fn skill_path(&self, name: &str) -> Result<PathBuf, SkillError> {
        validate_skill_name(name)?;
        Ok(self.root.join(name).join("SKILL.md"))
    }

    pub fn load(&self, name: &str) -> Result<Skill, SkillError> {
        let path = self.skill_path(name)?;
        let content =
            std::fs::read_to_string(&path).map_err(|_| SkillError::NotFound(name.to_string()))?;
        parse_skill_md(&content, &path.to_string_lossy())
    }

    pub fn read(&self, name: &str) -> Result<String, SkillError> {
        let path = self.skill_path(name)?;
        std::fs::read_to_string(&path).map_err(|_| SkillError::NotFound(name.to_string()))
    }

    pub fn search(&self, query: &str, limit: usize) -> Result<Vec<Skill>, SkillError> {
        let needle = query.to_lowercase();
        let mut out: Vec<Skill> = self
            .list()?
            .into_iter()
            .filter(|s| {
                s.name.to_lowercase().contains(&needle)
                    || s.description.to_lowercase().contains(&needle)
                    || s.content.to_lowercase().contains(&needle)
            })
            .collect();
        out.truncate(limit);
        Ok(out)
    }
}

pub fn validate_skill_name(name: &str) -> Result<(), SkillError> {
    let valid = !name.is_empty()
        && name.len() <= 64
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    if valid {
        Ok(())
    } else {
        Err(SkillError::InvalidName(name.to_string()))
    }
}

fn split_frontmatter(content: &str) -> Option<(&str, &str)> {
    let rest = content.strip_prefix("---")?;
    let rest = rest
        .strip_prefix('\n')
        .or_else(|| rest.strip_prefix("\r\n"))?;
    let mut offset = 0;
    for line in rest.split_inclusive('\n') {
        if line.trim() == "---" {
            let frontmatter = &rest[..offset];
            let body = &rest[offset + line.len()..];
            return Some((frontmatter, body));
        }
        offset += line.len();
    }
    None
}

pub fn parse_skill_md(content: &str, source_path: &str) -> Result<Skill, SkillError> {
    let (frontmatter, body) = split_frontmatter(content)
        .ok_or_else(|| SkillError::Invalid("SKILL.md must have YAML frontmatter".into()))?;
    let meta: serde_yml::Value = serde_yml::from_str(frontmatter)
        .map_err(|e| SkillError::Invalid(format!("invalid YAML frontmatter: {e}")))?;
    let map = meta
        .as_mapping()
        .ok_or_else(|| SkillError::Invalid("invalid YAML frontmatter".into()))?;

    let name = map
        .get("name")
        .and_then(|v| v.as_str())
        .ok_or_else(|| SkillError::Invalid("skill must have 'name' field".into()))?
        .trim()
        .to_string();
    validate_skill_name(&name)?;

    let description = map
        .get("description")
        .and_then(|v| v.as_str())
        .ok_or_else(|| SkillError::Invalid("skill must have 'description' field".into()))?
        .trim()
        .to_string();
    if description.is_empty() {
        return Err(SkillError::Invalid(
            "skill must have 'description' field".into(),
        ));
    }

    let allowed_tools = parse_allowed_tools(map.get("allowed-tools"))?;
    let tags = parse_tags(map.get("tags"));

    Ok(Skill {
        name,
        description,
        content: body.trim().to_string(),
        allowed_tools,
        tags,
        source_path: source_path.to_string(),
    })
}

fn parse_allowed_tools(value: Option<&serde_yml::Value>) -> Result<Vec<String>, SkillError> {
    match value {
        None => Ok(Vec::new()),
        Some(v) if v.is_null() => Ok(Vec::new()),
        Some(v) if v.is_string() => Ok(split_allowed_tools(v.as_str().unwrap_or(""))),
        Some(v) if v.is_sequence() => v
            .as_sequence()
            .unwrap()
            .iter()
            .map(|item| {
                item.as_str().map(|s| s.to_string()).ok_or_else(|| {
                    SkillError::Invalid(
                        "'allowed-tools' must be a string or list of strings".into(),
                    )
                })
            })
            .collect(),
        Some(_) => Err(SkillError::Invalid(
            "'allowed-tools' must be a string or list of strings".into(),
        )),
    }
}

fn parse_tags(value: Option<&serde_yml::Value>) -> Vec<String> {
    match value {
        Some(v) if v.is_sequence() => v
            .as_sequence()
            .unwrap()
            .iter()
            .filter_map(|item| item.as_str().map(|s| s.to_string()))
            .collect(),
        Some(v) if v.is_string() => vec![v.as_str().unwrap_or("").to_string()],
        _ => Vec::new(),
    }
}

pub fn split_allowed_tools(value: &str) -> Vec<String> {
    let mut tools = Vec::new();
    let mut current = String::new();
    let mut depth = 0i32;
    for ch in value.trim().chars() {
        match ch {
            '(' => {
                depth += 1;
                current.push(ch);
            }
            ')' => {
                depth -= 1;
                current.push(ch);
            }
            c if c.is_whitespace() && depth == 0 => {
                if !current.is_empty() {
                    tools.push(std::mem::take(&mut current));
                }
            }
            c => current.push(c),
        }
    }
    if !current.is_empty() {
        tools.push(current);
    }
    tools
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    const VALID: &str = "---\nname: demo-skill\ndescription: Does demo things\ntags: [demo, test]\nallowed-tools: Bash(git log --oneline) Read\n---\n\n# Demo\n\nBody text.\n";

    fn store_with_skill() -> (TempDir, SkillStore) {
        let dir = TempDir::new().unwrap();
        let root = dir.path().join("skills");
        fs::create_dir_all(root.join("demo-skill")).unwrap();
        fs::write(root.join("demo-skill/SKILL.md"), VALID).unwrap();
        (dir, SkillStore::new(root))
    }

    #[test]
    fn parse_valid_skill_md() {
        let skill = parse_skill_md(VALID, "x/SKILL.md").unwrap();
        assert_eq!(skill.name, "demo-skill");
        assert_eq!(skill.description, "Does demo things");
        assert_eq!(skill.tags, vec!["demo", "test"]);
        assert_eq!(skill.allowed_tools, vec!["Bash(git log --oneline)", "Read"]);
        assert_eq!(skill.content, "# Demo\n\nBody text.");
        assert_eq!(skill.source_path, "x/SKILL.md");
    }

    #[test]
    fn parse_allowed_tools_array_form() {
        let md = "---\nname: arr\ndescription: d\nallowed-tools:\n  - Read\n  - Write\n---\nbody";
        let skill = parse_skill_md(md, "").unwrap();
        assert_eq!(skill.allowed_tools, vec!["Read", "Write"]);
        assert_eq!(skill.content, "body");
    }

    #[test]
    fn parse_requires_frontmatter_name_and_description() {
        assert!(parse_skill_md("no frontmatter", "").is_err());
        assert!(parse_skill_md("---\ndescription: d\n---\nbody", "").is_err());
        assert!(parse_skill_md("---\nname: x\n---\nbody", "").is_err());
        assert!(parse_skill_md("---\nname: bad name\ndescription: d\n---\nbody", "").is_err());
    }

    #[test]
    fn validate_skill_name_rules() {
        assert!(validate_skill_name("good-name_1").is_ok());
        assert!(validate_skill_name("bad name").is_err());
        assert!(validate_skill_name("").is_err());
        assert!(validate_skill_name(&"a".repeat(65)).is_err());
    }

    #[test]
    fn split_allowed_tools_keeps_parenthesized_args_together() {
        assert_eq!(
            split_allowed_tools("Bash(git log --oneline) Read  Write"),
            vec!["Bash(git log --oneline)", "Read", "Write"]
        );
    }

    #[test]
    fn store_list_load_read_and_search() {
        let (_dir, store) = store_with_skill();
        let listed = store.list().unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].name, "demo-skill");

        assert_eq!(
            store.load("demo-skill").unwrap().content,
            "# Demo\n\nBody text."
        );
        assert_eq!(store.read("demo-skill").unwrap(), VALID);
        assert_eq!(store.search("demo things", 5).unwrap().len(), 1);
        assert!(store.search("no-such-text", 5).unwrap().is_empty());
    }

    #[test]
    fn store_list_missing_root_is_empty() {
        let dir = TempDir::new().unwrap();
        let store = SkillStore::new(dir.path().join("nope"));
        assert!(store.list().unwrap().is_empty());
    }

    #[test]
    fn load_missing_skill_is_not_found() {
        let (_dir, store) = store_with_skill();
        assert!(matches!(
            store.load("missing"),
            Err(SkillError::NotFound(_))
        ));
        assert!(store.load("../escape").is_err());
    }
}
