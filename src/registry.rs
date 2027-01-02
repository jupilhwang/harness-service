use std::collections::BTreeSet;
use std::path::Path;

use crate::config::Config;
use crate::db::Db;
use crate::skills::{parse_skill_md, validate_skill_name, SkillStore};

const REVOKED_KEY: &str = "skill_registry:revoked";

#[derive(Clone, Debug, serde::Serialize)]
pub struct SkillIssue {
    pub skill: String,
    pub reason: String,
}

pub fn list_skills(db: &Db, config: &Config) -> Result<Vec<crate::skills::Skill>, String> {
    let revoked = revoked_skills(db, config);
    let issues = validate_skills(db, config);
    let invalid: BTreeSet<String> = issues.into_iter().map(|issue| issue.skill).collect();
    let skills = SkillStore::new(config.skills_dir())
        .list()
        .map_err(|err| err.to_string())?;
    Ok(skills
        .into_iter()
        .filter(|skill| {
            !invalid.contains(&skill.name)
                && !revoked
                    .iter()
                    .any(|name| name.eq_ignore_ascii_case(&skill.name))
        })
        .collect())
}

pub fn revoked_skills(db: &Db, config: &Config) -> Vec<String> {
    let mut revoked: BTreeSet<String> = config
        .features
        .revoked_skills
        .iter()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    if let Ok(Some(raw)) = db.kv_get(REVOKED_KEY) {
        if let Ok(stored) = serde_json::from_str::<Vec<String>>(&raw) {
            revoked.extend(
                stored
                    .into_iter()
                    .map(|s| s.trim().to_ascii_lowercase())
                    .filter(|s| !s.is_empty()),
            );
        }
    }
    revoked.into_iter().collect()
}

pub fn revoke_skill(db: &Db, config: &Config, name: &str) -> Result<Vec<String>, String> {
    validate_skill_name(name).map_err(|err| err.to_string())?;
    let mut revoked = revoked_skills(db, config);
    if !revoked.iter().any(|s| s.eq_ignore_ascii_case(name)) {
        revoked.push(name.to_ascii_lowercase());
    }
    let json = serde_json::to_string(&revoked).map_err(|err| err.to_string())?;
    db.kv_set(REVOKED_KEY, &json)
        .map_err(|err| err.to_string())?;
    Ok(revoked)
}

pub fn validate_skills(db: &Db, config: &Config) -> Vec<SkillIssue> {
    let dir = config.skills_dir();
    let revoked = revoked_skills(db, config);
    let mut issues = Vec::new();
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return issues;
    };
    for entry in entries.filter_map(|e| e.ok()) {
        if !entry.path().is_dir() {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if name.starts_with('.') {
            continue;
        }
        let skill_path = entry.path().join("SKILL.md");
        if !skill_path.exists() {
            continue;
        }
        if let Err(err) = validate_skill_name(&name) {
            issues.push(SkillIssue {
                skill: name,
                reason: format!("invalid directory name: {err}"),
            });
            continue;
        }
        if revoked.iter().any(|s| s.eq_ignore_ascii_case(&name)) {
            issues.push(SkillIssue {
                skill: name,
                reason: "revoked".to_string(),
            });
            continue;
        }
        let text = match std::fs::read_to_string(&skill_path) {
            Ok(text) => text,
            Err(err) => {
                issues.push(SkillIssue {
                    skill: name,
                    reason: format!("unreadable SKILL.md: {err}"),
                });
                continue;
            }
        };
        match parse_skill_md(&text, &skill_path.to_string_lossy()) {
            Ok(skill) => {
                if skill.name != name {
                    issues.push(SkillIssue {
                        skill: name,
                        reason: format!(
                            "frontmatter name '{}' does not match directory",
                            skill.name
                        ),
                    });
                } else if skill.description.trim().is_empty() {
                    issues.push(SkillIssue {
                        skill: name,
                        reason: "description must not be empty".to_string(),
                    });
                } else if skill.tags.iter().any(|tag| tag == "auto-generated") {
                    let missing: Vec<&str> = ["## Preconditions", "## Fallback / Escalation"]
                        .into_iter()
                        .filter(|heading| !skill.content.contains(heading))
                        .collect();
                    if !missing.is_empty() {
                        issues.push(SkillIssue {
                            skill: name,
                            reason: format!("generated skill is missing {}", missing.join(", ")),
                        });
                    }
                }
            }
            Err(err) => issues.push(SkillIssue {
                skill: name,
                reason: err.to_string(),
            }),
        }
    }
    issues
}

pub fn quarantine_invalid(db: &Db, config: &Config) -> Result<Vec<String>, String> {
    let issues = validate_skills(db, config);
    if issues.is_empty() {
        return Ok(Vec::new());
    }
    let root = config.skills_dir();
    let quarantine = root.join(".quarantine");
    std::fs::create_dir_all(&quarantine).map_err(|err| err.to_string())?;
    let mut moved = Vec::new();
    let stamp = chrono::Utc::now().timestamp();
    for issue in issues {
        let source = root.join(&issue.skill);
        if !source.is_dir() {
            continue;
        }
        let target = quarantine.join(format!("{}-{stamp}", issue.skill));
        if std::fs::rename(&source, &target).is_ok() {
            moved.push(issue.skill);
        }
    }
    Ok(moved)
}

pub fn quarantine_dir(skills_dir: &Path) -> std::path::PathBuf {
    skills_dir.join(".quarantine")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Config, FeatureConfig};
    use std::fs;

    fn test_config(dir: &std::path::Path) -> Config {
        let mut c = Config::from_env();
        c.agents_dir = dir.join("agents");
        c.features = FeatureConfig::for_dir(dir);
        c.features.revoked_skills.clear();
        c
    }

    #[test]
    fn validates_revokes_and_quarantines_skill() {
        let dir = tempfile::TempDir::new().unwrap();
        let cfg = test_config(dir.path());
        let skill_dir = cfg.skills_dir().join("valid-skill");
        fs::create_dir_all(&skill_dir).unwrap();
        fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: valid-skill\ndescription: valid skill\n---\nbody\n",
        )
        .unwrap();
        let db = Db::open_in_memory().unwrap();
        assert!(validate_skills(&db, &cfg).is_empty());
        revoke_skill(&db, &cfg, "valid-skill").unwrap();
        let issues = validate_skills(&db, &cfg);
        assert_eq!(issues.len(), 1);
        assert!(issues[0].reason.contains("revoked"));
        let moved = quarantine_invalid(&db, &cfg).unwrap();
        assert_eq!(moved, vec!["valid-skill".to_string()]);
        assert!(!skill_dir.exists());
        assert!(cfg.skills_dir().join(".quarantine").exists());
    }

    #[test]
    fn list_skills_filters_revoked_and_generated_without_required_sections() {
        let dir = tempfile::TempDir::new().unwrap();
        let cfg = test_config(dir.path());
        for (name, tags) in [("good-skill", ""), ("auto-bad", "tags: [auto-generated]\n")] {
            let skill_dir = cfg.skills_dir().join(name);
            fs::create_dir_all(&skill_dir).unwrap();
            fs::write(
                skill_dir.join("SKILL.md"),
                format!("---\nname: {name}\ndescription: test\n{tags}---\nbody\n"),
            )
            .unwrap();
        }
        let db = Db::open_in_memory().unwrap();
        assert_eq!(list_skills(&db, &cfg).unwrap().len(), 1);
        revoke_skill(&db, &cfg, "good-skill").unwrap();
        assert!(list_skills(&db, &cfg).unwrap().is_empty());
    }
}
