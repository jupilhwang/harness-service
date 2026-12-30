//! Failure mining into redacted, generalized rule drafts for human review.

use std::sync::OnceLock;

use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::db::{now_rfc3339, Counter, Db};
use crate::state::AppState;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MinedCluster {
    pub fingerprint: String,
    pub rule_id: String,
    pub tool: String,
    pub target: String,
    pub error: String,
    pub failures: usize,
    pub title: String,
    pub content: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MiningReport {
    pub clusters: Vec<MinedCluster>,
    pub drafts: Vec<i64>,
    pub skipped: usize,
}

fn secret_patterns() -> &'static Vec<Regex> {
    static RE: OnceLock<Vec<Regex>> = OnceLock::new();
    RE.get_or_init(|| {
        vec![
            Regex::new(r"(?i)bearer\s+[A-Za-z0-9._~+/=-]{8,}").unwrap(),
            Regex::new(r"\b(?:sk|ghp|gho|github_pat|xox[baprs])[-_][A-Za-z0-9_-]{8,}\b").unwrap(),
            Regex::new(r"(?:https?|postgres(?:ql)?|mysql|redis)://[^\s/@:]+:[^\s/@]+@").unwrap(),
            Regex::new(
                r#"(?:/Users|/home|/private|/var/folders|/tmp|/opt|/workspace)/[^\s"'`\)\]]+"#,
            )
            .unwrap(),
            Regex::new(r#"[A-Za-z]:\\[^\s"'`\)\]]+"#).unwrap(),
            Regex::new(r"\b[0-9a-fA-F]{32,}\b").unwrap(),
        ]
    })
}

pub fn redact(input: &str) -> String {
    let mut out = input.to_string();
    for re in secret_patterns() {
        out = re.replace_all(&out, "<redacted>").to_string();
    }
    out
}

/// Remove volatile numbers and path fragments so one failure class maps to one
/// general rule rather than a repository-specific incident.
pub fn generalize_error(error: &str) -> String {
    static NUM: OnceLock<Regex> = OnceLock::new();
    static LINE: OnceLock<Regex> = OnceLock::new();
    let redacted = redact(error).to_lowercase();
    let line_re = LINE.get_or_init(|| Regex::new(r"(?:line|ln|:)\s*\d+(?::\d+)?").unwrap());
    let num_re = NUM.get_or_init(|| Regex::new(r"\b\d{2,}\b").unwrap());
    let collapsed = line_re.replace_all(&redacted, ":<n>");
    let collapsed = num_re.replace_all(&collapsed, "<n>");
    collapsed
        .split_whitespace()
        .take(24)
        .collect::<Vec<_>>()
        .join(" ")
}

fn slug(raw: &str) -> String {
    let mut out: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    while out.contains("--") {
        out = out.replace("--", "-");
    }
    let out = out.trim_matches('-').chars().take(40).collect::<String>();
    if out.is_empty() {
        "rule-draft".to_string()
    } else {
        out
    }
}

pub fn build_clusters(
    counters: &[Counter],
    min_occurrences: usize,
    limit: usize,
) -> Vec<MinedCluster> {
    let min = min_occurrences.max(1);
    let mut items: Vec<&Counter> = counters.iter().filter(|c| c.failures >= min).collect();
    items.sort_by(|a, b| b.failures.cmp(&a.failures).then_with(|| a.key.cmp(&b.key)));
    items.truncate(limit.clamp(1, 100));
    items
        .into_iter()
        .map(|c| {
            let tool = if c.tool.trim().is_empty() {
                "tool".to_string()
            } else {
                c.tool.trim().to_string()
            };
            let target = redact(if c.target.trim().is_empty() { "unknown" } else { c.target.as_str() });
            let error = generalize_error(&c.error);
            let rule_id = format!("rule-{}-{}", slug(&tool), slug(&c.key).chars().take(12).collect::<String>());
            let title = format!("Rule draft: {} on {}", tool, target);
            let content = format!(
                "---\nrule_id: {rule_id}\nlayer: project\nstatus: candidate\ntrigger_tool: {tool}\ntrigger_target: {target}\ntrigger_error: {error}\nverify_by: {}\n---\n\n\
                 # {title}\n\n\
                 - **Trigger**: `{tool}` fails on `{target}` with `{error}`.\n\
                 - **Suggested rule**: Before repeating `{tool}` on `{target}`, verify the input/path and use a bounded retry; stop and inspect the error if it recurs.\n\
                 - **Evidence**: {} recorded failure(s), fingerprint `{}`.\n\
                 - **Lifecycle**: candidate (silent trial). Approve only after checking false positives and measured outcomes.\n",
                crate::db::date_plus_days(14),
                c.failures,
                c.key
            );
            MinedCluster {
                fingerprint: c.key.clone(),
                rule_id,
                tool,
                target,
                error,
                failures: c.failures,
                title,
                content,
            }
        })
        .collect()
}

pub fn scan(db: &Db, min_occurrences: usize, limit: usize) -> Result<Vec<MinedCluster>, String> {
    let mut counters = db
        .counters("error_fingerprint")
        .map_err(|e| format!("failed to load error counters: {e}"))?;
    // Some older counters store error text only in the key; keep it searchable.
    for c in &mut counters {
        if c.error.trim().is_empty() {
            c.error = c.key.clone();
        }
    }
    Ok(build_clusters(&counters, min_occurrences, limit))
}

pub fn run(
    state: &AppState,
    apply: bool,
    min_occurrences: usize,
    limit: usize,
) -> Result<MiningReport, String> {
    let clusters = scan(&state.db, min_occurrences, limit)?;
    if !apply {
        return Ok(MiningReport {
            clusters,
            drafts: Vec::new(),
            skipped: 0,
        });
    }
    let mut drafts = Vec::new();
    let mut skipped = 0usize;
    for cluster in &clusters {
        let seen_key = format!("mining:seen:{}", cluster.fingerprint);
        if state
            .db
            .kv_get(&seen_key)
            .ok()
            .flatten()
            .is_some_and(|v| !v.trim().is_empty())
        {
            skipped += 1;
            continue;
        }
        let draft = crate::vault::create_note_draft(
            state,
            &cluster.title,
            &cluster.content,
            &["auto-captured".to_string(), "error-pattern".to_string()],
            std::slice::from_ref(&cluster.fingerprint),
        )?;
        state
            .db
            .kv_set(&seen_key, &now_rfc3339())
            .map_err(|e| e.to_string())?;
        drafts.push(draft.id);
    }
    Ok(MiningReport {
        clusters,
        drafts,
        skipped,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn counter() -> Counter {
        Counter {
            kind: "error_fingerprint".into(),
            key: "fp123456789".into(),
            tool: "bash".into(),
            target: "/Users/alice/secret/project/src/main.rs".into(),
            error: "token sk-abcdefghijkl failed at line 42 bearer abcdefghijkl".into(),
            successes: 0,
            failures: 3,
            updated_at: String::new(),
        }
    }

    #[test]
    fn redacts_secrets_paths_and_volatile_numbers() {
        let clusters = build_clusters(&[counter()], 2, 10);
        assert_eq!(clusters.len(), 1);
        let cluster = &clusters[0];
        assert!(!cluster.target.contains("/Users/alice"));
        assert!(!cluster.error.contains("sk-abcdefghijkl"));
        assert!(!cluster.error.contains("42"));
        assert!(cluster.content.contains("candidate"));
        assert_eq!(cluster.failures, 3);
    }

    #[test]
    fn min_occurrences_filters_rare_failures() {
        let mut rare = counter();
        rare.failures = 1;
        assert!(build_clusters(&[counter(), rare], 2, 10).len() == 1);
    }
}
