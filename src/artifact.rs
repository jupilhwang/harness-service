use std::fs;
use std::path::Path;

use crate::normalize::{hash16, one_line};

pub const RULES_START: &str = "<!-- openkb:auto-rules:start -->";
pub const RULES_END: &str = "<!-- openkb:auto-rules:end -->";

fn escape_marker_text(section: &str) -> String {
    section.replace("<!--", "&lt;!--").replace("-->", "--&gt;")
}

/// Replace the managed section in place or append it, preserving all content
/// outside the markers byte-for-byte.
pub fn upsert_rules_section(existing: &str, section: &str) -> String {
    let section = escape_marker_text(section);
    let managed = format!("{RULES_START}\n{}\n{RULES_END}", section.trim_end());
    if let (Some(start), Some(end)) = (existing.find(RULES_START), existing.find(RULES_END)) {
        if start < end {
            let tail_start = end + RULES_END.len();
            let mut out = String::new();
            out.push_str(&existing[..start]);
            out.push_str(&managed);
            out.push_str(&existing[tail_start..]);
            return out;
        }
    }
    let mut out = existing.trim_end().to_string();
    if !out.is_empty() {
        out.push_str("\n\n");
    }
    out.push_str(&managed);
    out.push('\n');
    out
}

/// Returns true when the file changed. Missing files are created.
pub fn write_rules_section(path: &Path, section: &str) -> std::io::Result<bool> {
    static RULES_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = RULES_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let existing = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(err) => return Err(err),
    };
    let updated = upsert_rules_section(&existing, section);
    if updated == existing {
        return Ok(false);
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension(format!(
        "tmp-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    fs::write(&tmp, updated)?;
    fs::rename(&tmp, path)?;
    Ok(true)
}

/// Slug compatible with openkb's `auto-<words>` convention.
pub fn skill_slug(signature: &str) -> String {
    let mut slug = String::from("auto");
    let mut truncated = false;
    for word in signature.split_whitespace() {
        let cleaned: String = word
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .map(|c| c.to_ascii_lowercase())
            .collect();
        if cleaned.is_empty() {
            continue;
        }
        if slug.len() + 1 + cleaned.len() > 64 {
            truncated = true;
            break;
        }
        slug.push('-');
        slug.push_str(&cleaned);
    }
    if slug == "auto" {
        format!(
            "auto-task-{}",
            hash16(signature).chars().take(8).collect::<String>()
        )
    } else if truncated {
        let suffix = format!("-{}", hash16(signature).chars().take(8).collect::<String>());
        let keep = 64usize.saturating_sub(suffix.len());
        if slug.len() > keep {
            slug.truncate(keep);
            while !slug.is_char_boundary(slug.len()) {
                slug.pop();
            }
        }
        slug.push_str(&suffix);
        slug
    } else {
        slug
    }
}

pub fn render_skill_md(
    slug: &str,
    description: &str,
    task_signature: &str,
    strategies: &[String],
    tools: &[String],
    successes: usize,
    failures: usize,
) -> String {
    let description =
        serde_json::to_string(description).unwrap_or_else(|_| "\"Auto-learned skill\"".to_string());
    let mut body = String::new();
    body.push_str("---\n");
    body.push_str(&format!("name: {slug}\n"));
    body.push_str(&format!("description: {description}\n"));
    body.push_str("tags: [auto-generated, harness-service, learned]\n");
    body.push_str("---\n\n");
    body.push_str("<!-- Auto-drafted by harness-service. Review, then edit or delete it. -->\n\n");
    body.push_str(&format!("# {slug}\n\n"));
    body.push_str("## When to use\n\n");
    body.push_str(&format!(
        "When a task matches: {}\n\n",
        one_line(task_signature, 160)
    ));
    body.push_str("## Preconditions\n\n");
    body.push_str("- The task matches the signature above and the workspace is writable.\n");
    if tools.is_empty() {
        body.push_str("- No specific tools are required.\n");
    } else {
        body.push_str(&format!(
            "- Required tools are available: {}.\n",
            tools.join(", ")
        ));
    }
    body.push('\n');
    body.push_str("## Steps\n\n");
    if strategies.is_empty() {
        body.push_str("- Follow the recorded successful workflow.\n");
    } else {
        for (idx, strategy) in strategies.iter().enumerate() {
            body.push_str(&format!("{}. {}\n", idx + 1, strategy));
        }
    }
    if tools.is_empty() {
        body.push_str("\n## Tools\n\n- (none recorded)\n");
    } else {
        body.push_str("\n## Tools\n\n");
        for tool in tools {
            body.push_str(&format!("- {tool}\n"));
        }
    }
    body.push_str("## Fallback / Escalation\n\n");
    body.push_str("- If a required tool is missing or a step fails repeatedly, stop and capture the failure evidence.\n");
    body.push_str("- Escalate to a human reviewer rather than forcing the workflow.\n");
    body.push_str(&format!(
        "\n## Evidence\n\n- {successes} successful trace(s), {failures} failed trace(s)\n"
    ));
    body
}

/// Never overwrite an existing SKILL.md. Returns Ok(true) only when created.
pub fn write_skill_if_absent(
    skills_dir: &Path,
    slug: &str,
    content: &str,
) -> std::io::Result<bool> {
    let dir = skills_dir.join(slug);
    let path = dir.join("SKILL.md");
    if path.exists() {
        return Ok(false);
    }
    fs::create_dir_all(&dir)?;
    use std::io::Write;
    match fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&path)
    {
        Ok(mut file) => {
            file.write_all(content.as_bytes())?;
            Ok(true)
        }
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
        Err(err) => Err(err),
    }
}

/// Remove an auto-generated skill directory. Only valid skill slugs under the
/// skills root are touched.
pub fn remove_skill_dir(skills_dir: &Path, slug: &str) -> std::io::Result<bool> {
    if let Err(err) = crate::skills::validate_skill_name(slug) {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, err));
    }
    let dir = skills_dir.join(slug);
    if !dir.exists() {
        return Ok(false);
    }
    fs::remove_dir_all(dir)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn upsert_replaces_only_managed_section() {
        let existing = "# Rules\n\nkeep me\n\n<!-- openkb:auto-rules:start -->\nold\n<!-- openkb:auto-rules:end -->\n\nfooter stay\n";
        let out = upsert_rules_section(existing, "## Auto-learned\n\n- new rule");
        assert!(out.starts_with("# Rules\n\nkeep me\n\n"));
        assert!(out.ends_with("\n\nfooter stay\n"));
        assert!(out.contains("- new rule"));
        assert!(!out.contains("old"));
    }

    #[test]
    fn upsert_appends_when_markers_missing_and_preserves_existing() {
        let existing = "# Rules\n\nhand-written rule\n";
        let out = upsert_rules_section(existing, "## Auto-learned\n\n- learned");
        assert!(out.starts_with("# Rules\n\nhand-written rule\n\n"));
        assert!(out.contains(RULES_START));
        assert!(out.contains("- learned"));
        // idempotent
        assert_eq!(
            upsert_rules_section(&out, "## Auto-learned\n\n- learned"),
            out
        );
    }

    #[test]
    fn rules_section_escapes_embedded_markers() {
        let out = upsert_rules_section(
            "# hand rules\n",
            "- bad <!-- openkb:auto-rules:end --> injection",
        );
        assert_eq!(out.matches(RULES_START).count(), 1);
        assert_eq!(out.matches(RULES_END).count(), 1);
        assert!(!out.contains("<!-- openkb:auto-rules:end --> injection"));
        assert!(out.contains("&lt;!-- openkb:auto-rules:end --&gt; injection"));
    }

    #[test]
    fn existing_skill_is_not_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let skills = dir.path().join("skills");
        fs::create_dir_all(skills.join("auto-issue-resolver")).unwrap();
        fs::write(skills.join("auto-issue-resolver/SKILL.md"), "manual").unwrap();
        let created = write_skill_if_absent(&skills, "auto-issue-resolver", "draft").unwrap();
        assert!(!created);
        assert_eq!(
            fs::read_to_string(skills.join("auto-issue-resolver/SKILL.md")).unwrap(),
            "manual"
        );
    }

    #[test]
    fn slug_is_ascii_and_auto_prefixed() {
        assert_eq!(skill_slug("Fix the bug"), "auto-fix-the-bug");
        assert!(skill_slug("오류 고치기").starts_with("auto-task-"));
    }

    #[test]
    fn rendered_skill_has_preconditions_and_fallback_sections() {
        let md = render_skill_md(
            "auto-fix-bug",
            "Fix the bug",
            "Fix the bug",
            &["Use the test-first workflow".into()],
            &["bash".into()],
            3,
            1,
        );
        assert!(md.contains("## Preconditions"));
        assert!(md.contains("Required tools are available: bash."));
        assert!(md.contains("## Fallback / Escalation"));
        assert!(md.contains("## Evidence"));
    }
}
