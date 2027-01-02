//! Declarative rule packs, layered precedence, digest trust, and evaluation.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::db::Db;

pub const SCHEMA_VERSION: &str = "harness-rule-pack/v1";

const SUPPORTED_EVENTS: &[&str] = &["start", "tool_call", "tool_result", "finish"];
const SUPPORTED_ROLES: &[&str] = &["chat", "build", "review"];
const SUPPORTED_LAYERS: &[&str] = &["global", "stack", "project"];
const SUPPORTED_DETECTORS: &[&str] = &[
    "always",
    "edit_did_not_match",
    "long_shell_output",
    "files_edited",
    "tests_green",
    "diff_unclean",
    "command_passed_for_head",
    "path_not_found",
    "output_over",
    "blocking_findings_over",
];

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct RulePack {
    #[serde(default = "default_schema")]
    pub schema_version: String,
    pub pack_id: String,
    pub layer: String,
    pub version: String,
    pub owner: String,
    #[serde(default)]
    pub digest: Option<String>,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub disabled_rules: Vec<String>,
    #[serde(default)]
    pub rules: Vec<Rule>,
}

fn default_schema() -> String {
    SCHEMA_VERSION.to_string()
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    pub id: String,
    #[serde(default)]
    pub description: String,
    pub when: RuleWhen,
    #[serde(rename = "do")]
    pub action: RuleAction,
    #[serde(default)]
    pub tags: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Default)]
#[serde(deny_unknown_fields)]
pub struct RuleWhen {
    pub event: String,
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub detector: Option<String>,
    #[serde(default)]
    pub tool: Option<String>,
    #[serde(default)]
    pub action: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Default)]
#[serde(deny_unknown_fields)]
pub struct RuleAction {
    #[serde(default)]
    pub tell: Option<String>,
    #[serde(default)]
    pub change: Option<String>,
    #[serde(default)]
    pub refuse: Option<String>,
    #[serde(default)]
    pub review: Option<String>,
}

impl RuleAction {
    pub fn kind(&self) -> Option<&'static str> {
        if self.refuse.is_some() {
            Some("refuse")
        } else if self.review.is_some() {
            Some("review")
        } else if self.change.is_some() {
            Some("change")
        } else if self.tell.is_some() {
            Some("tell")
        } else {
            None
        }
    }

    pub fn template(&self) -> Option<&str> {
        self.tell
            .as_deref()
            .or(self.change.as_deref())
            .or(self.refuse.as_deref())
            .or(self.review.as_deref())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StoredPack {
    pub trusted: bool,
    pub pack: RulePack,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RuleMatch {
    pub pack_id: String,
    pub layer: String,
    pub rule_id: String,
    pub description: String,
    pub action: String,
    pub template: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RuleEvaluation {
    pub decision: String,
    pub matches: Vec<RuleMatch>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct RuleInput {
    pub event: String,
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub tool: Option<String>,
    #[serde(default)]
    pub action: Option<String>,
    #[serde(default)]
    pub facts: BTreeMap<String, bool>,
}

fn valid_identifier(raw: &str) -> bool {
    (2..=64).contains(&raw.len())
        && raw
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-'))
        && raw
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric())
}

fn layer_rank(layer: &str) -> u8 {
    match layer {
        "global" => 0,
        "stack" => 1,
        "project" => 2,
        _ => 0,
    }
}

pub fn validate_pack(pack: &RulePack) -> Vec<String> {
    let mut errors = Vec::new();
    if pack.schema_version != SCHEMA_VERSION {
        errors.push(format!(
            "unsupported schema_version '{}', expected '{SCHEMA_VERSION}'",
            pack.schema_version
        ));
    }
    if !valid_identifier(&pack.pack_id) {
        errors.push(format!(
            "invalid pack_id '{}' (2-64 lowercase alphanumeric/._-)",
            pack.pack_id
        ));
    }
    if !SUPPORTED_LAYERS.contains(&pack.layer.as_str()) {
        errors.push(format!(
            "invalid layer '{}': expected global, stack, or project",
            pack.layer
        ));
    }
    if pack.version.trim().is_empty() {
        errors.push("version must not be empty".to_string());
    }
    if pack.owner.trim().is_empty() {
        errors.push("owner must not be empty".to_string());
    }
    if pack.rules.len() > 200 {
        errors.push("rule pack may contain at most 200 rules".to_string());
    }
    let mut ids = BTreeSet::new();
    for rule in &pack.rules {
        if !valid_identifier(&rule.id) {
            errors.push(format!("invalid rule id '{}'", rule.id));
        }
        if !ids.insert(rule.id.as_str()) {
            errors.push(format!("duplicate rule id '{}'", rule.id));
        }
        if !SUPPORTED_EVENTS.contains(&rule.when.event.as_str()) {
            errors.push(format!(
                "rule '{}': unsupported event '{}'",
                rule.id, rule.when.event
            ));
        }
        if let Some(role) = rule.when.role.as_deref() {
            if !SUPPORTED_ROLES.contains(&role) {
                errors.push(format!("rule '{}': unsupported role '{role}'", rule.id));
            }
        }
        let detector = rule.when.detector.as_deref().unwrap_or("always");
        if !SUPPORTED_DETECTORS.contains(&detector) {
            errors.push(format!(
                "rule '{}': unsupported detector '{detector}'",
                rule.id
            ));
        }
        let actions = [
            rule.action.tell.as_ref(),
            rule.action.change.as_ref(),
            rule.action.refuse.as_ref(),
            rule.action.review.as_ref(),
        ];
        let count = actions.iter().filter(|a| a.is_some()).count();
        if count != 1 {
            errors.push(format!(
                "rule '{}': exactly one of tell/change/refuse/review is required",
                rule.id
            ));
        }
        match (rule.when.event.as_str(), rule.action.kind()) {
            ("start", Some("tell")) | ("tool_result", Some("tell") | Some("change")) => {}
            ("tool_call", Some("tell") | Some("change") | Some("refuse")) => {}
            ("finish", Some("refuse") | Some("review")) => {}
            (event, kind) => errors.push(format!(
                "rule '{}': action {:?} is not allowed for event '{event}'",
                rule.id, kind
            )),
        }
    }
    errors
}

pub fn canonical_digest(pack: &RulePack) -> String {
    let mut normalized = pack.clone();
    normalized.digest = None;
    let bytes = serde_json::to_vec(&normalized).unwrap_or_default();
    let digest = Sha256::digest(&bytes);
    format!("sha256:{digest:x}")
}

pub fn trust_pack(db: &Db, pack: &RulePack) -> Result<RulePack, Vec<String>> {
    let mut errors = validate_pack(pack);
    if !errors.is_empty() {
        return Err(errors);
    }
    let computed = canonical_digest(pack);
    let mut stored = pack.clone();
    if let Some(declared) = pack.digest.as_deref() {
        if declared != computed {
            errors.push(format!(
                "digest mismatch: declared {declared}, computed {computed}"
            ));
            return Err(errors);
        }
    }
    stored.digest = Some(computed);
    let key = format!("rulepack:{}:{}", stored.layer, stored.pack_id);
    let value = serde_json::to_string(&StoredPack {
        trusted: true,
        pack: stored.clone(),
    })
    .map_err(|e| vec![e.to_string()])?;
    db.kv_set(&key, &value)
        .map_err(|e| vec![format!("failed to store pack: {e}")])?;
    Ok(stored)
}

pub fn list_store(db: &Db) -> Result<Vec<StoredPack>, String> {
    let rows = db
        .kv_list_prefix("rulepack:")
        .map_err(|e| format!("failed to list rule packs: {e}"))?;
    Ok(rows
        .into_iter()
        .filter_map(|(_, value)| serde_json::from_str::<StoredPack>(&value).ok())
        .collect())
}

pub fn trusted_packs(db: &Db) -> Vec<RulePack> {
    let mut packs: Vec<RulePack> = list_store(db)
        .unwrap_or_default()
        .into_iter()
        .filter(|stored| {
            if !stored.trusted {
                return false;
            }
            let computed = canonical_digest(&stored.pack);
            let digest_ok = stored.pack.digest.as_deref() == Some(computed.as_str());
            if !digest_ok {
                tracing::warn!(
                    "[rules] ignoring tampered rule pack {} (digest mismatch)",
                    stored.pack.pack_id
                );
                return false;
            }
            let errors = validate_pack(&stored.pack);
            if !errors.is_empty() {
                tracing::warn!(
                    "[rules] ignoring invalid stored rule pack {}: {}",
                    stored.pack.pack_id,
                    errors.join("; ")
                );
                return false;
            }
            true
        })
        .map(|stored| stored.pack)
        .collect();
    packs.sort_by(|a, b| {
        layer_rank(&a.layer)
            .cmp(&layer_rank(&b.layer))
            .then_with(|| a.pack_id.cmp(&b.pack_id))
    });
    packs
}

/// Flatten packs in precedence order; higher layers replace same-id rules and
/// `disabled_rules` remove a rule id from the effective set.
pub fn effective_rules(packs: &[RulePack]) -> BTreeMap<String, (String, String, Rule)> {
    let mut ordered = packs.to_vec();
    ordered.sort_by(|a, b| {
        layer_rank(&a.layer)
            .cmp(&layer_rank(&b.layer))
            .then_with(|| a.pack_id.cmp(&b.pack_id))
    });
    let mut effective: BTreeMap<String, (String, String, Rule)> = BTreeMap::new();
    for pack in ordered {
        for disabled in &pack.disabled_rules {
            effective.remove(disabled);
        }
        for rule in pack.rules {
            effective.insert(
                rule.id.clone(),
                (pack.pack_id.clone(), pack.layer.clone(), rule),
            );
        }
    }
    effective
}

fn matches_rule(rule: &Rule, input: &RuleInput) -> bool {
    if rule.when.event != input.event {
        return false;
    }
    if let Some(role) = rule.when.role.as_deref() {
        if input.role.as_deref().unwrap_or("chat") != role {
            return false;
        }
    }
    if let Some(tool) = rule.when.tool.as_deref() {
        if input.tool.as_deref() != Some(tool) {
            return false;
        }
    }
    if let Some(action) = rule.when.action.as_deref() {
        if input.action.as_deref() != Some(action) {
            return false;
        }
    }
    let detector = rule.when.detector.as_deref().unwrap_or("always");
    detector == "always" || input.facts.get(detector).copied().unwrap_or(false)
}

pub fn evaluate(packs: &[RulePack], input: &RuleInput) -> RuleEvaluation {
    let mut matches = Vec::new();
    for (pack_id, layer, rule) in effective_rules(packs).into_values() {
        if !matches_rule(&rule, input) {
            continue;
        }
        let Some(kind) = rule.action.kind() else {
            continue;
        };
        let template = rule.action.template().unwrap_or_default().to_string();
        matches.push(RuleMatch {
            pack_id,
            layer,
            rule_id: rule.id,
            description: rule.description,
            action: kind.to_string(),
            template,
        });
    }
    let rank = |action: &str| match action {
        "refuse" => 4,
        "review" => 3,
        "change" => 2,
        "tell" => 1,
        _ => 0,
    };
    let decision = matches
        .iter()
        .max_by_key(|m| rank(&m.action))
        .map(|m| m.action.clone())
        .unwrap_or_else(|| "allow".to_string());
    matches.sort_by(|a, b| {
        rank(&b.action)
            .cmp(&rank(&a.action))
            .then_with(|| a.rule_id.cmp(&b.rule_id))
    });
    RuleEvaluation { decision, matches }
}

/// Capability required by a rule/action pairing on a host adapter.
pub fn required_capability(event: &str, action_kind: &str) -> &'static str {
    match (event, action_kind) {
        ("tool_call", "tell") => "tell",
        ("tool_result", "tell") => "tell",
        (_, "change") if event == "tool_call" => "change_input",
        (_, "change") => "change_output",
        (_, "refuse") if event == "tool_call" => "refuse_call",
        (_, "refuse") => "refuse_finish",
        (_, "review") => "isolated_review",
        _ => "tell",
    }
}

pub fn render_templates(matches: &[RuleMatch], facts: &BTreeMap<String, bool>) -> Vec<String> {
    matches
        .iter()
        .map(|m| {
            let mut out = m.template.clone();
            for (k, v) in facts {
                out = out.replace(&format!("{{{k}}}"), if *v { "true" } else { "false" });
            }
            out = out.replace("{rule_id}", &m.rule_id);
            out = out.replace("{pack_id}", &m.pack_id);
            out
        })
        .collect()
}

pub fn input_from_value(value: &Value) -> Result<RuleInput, String> {
    serde_json::from_value(value.clone()).map_err(|e| format!("invalid rule input: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn pack(layer: &str, id: &str, rules: Value) -> RulePack {
        serde_json::from_value(json!({
            "pack_id": id,
            "layer": layer,
            "version": "1.0.0",
            "owner": "test",
            "rules": rules,
        }))
        .unwrap()
    }

    #[test]
    fn validation_is_fail_closed_and_digest_checked() {
        let bad: RulePack = serde_json::from_value(json!({
            "pack_id": "bad",
            "layer": "project",
            "version": "1.0.0",
            "owner": "t",
            "rules": [{"id": "r1", "when": {"event": "start"}, "do": {"review": "x"}}]
        }))
        .unwrap();
        assert!(!validate_pack(&bad).is_empty());
        let unknown = serde_json::from_value::<RulePack>(json!({
            "pack_id": "bad",
            "layer": "project",
            "version": "1.0.0",
            "owner": "t",
            "bogus": true,
            "rules": []
        }));
        assert!(unknown.is_err());
    }

    #[test]
    fn layer_precedence_and_disabled_rules_apply() {
        let low = pack(
            "global",
            "global-pack",
            json!([
                {"id": "same-rule", "when": {"event": "start"}, "do": {"tell": "low"}},
                {"id": "disable-me", "when": {"event": "start"}, "do": {"tell": "x"}}
            ]),
        );
        let high = pack(
            "project",
            "project-pack",
            json!([
                {"id": "same-rule", "when": {"event": "start"}, "do": {"tell": "high"}},
                {"id": "only-high", "when": {"event": "finish"}, "do": {"refuse": "stop"}}
            ]),
        );
        let mut disabled = high.clone();
        disabled.disabled_rules = vec!["disable-me".into()];
        let eval = evaluate(
            &[low, disabled],
            &RuleInput {
                event: "start".into(),
                role: Some("chat".into()),
                tool: None,
                action: None,
                facts: BTreeMap::new(),
            },
        );
        assert_eq!(eval.matches.len(), 1);
        assert_eq!(eval.matches[0].template, "high");
        assert_eq!(eval.matches[0].layer, "project");
    }

    #[test]
    fn trusted_packs_rejects_tampered_stored_digest() {
        let db = Db::open_in_memory().unwrap();
        let pack = pack(
            "project",
            "tamper",
            json!([{"id": "r1", "when": {"event": "start"}, "do": {"tell": "x"}}]),
        );
        trust_pack(&db, &pack).unwrap();
        assert_eq!(trusted_packs(&db).len(), 1);
        let key = "rulepack:project:tamper";
        let mut stored: StoredPack =
            serde_json::from_str(&db.kv_get(key).unwrap().unwrap()).unwrap();
        stored.pack.owner = "tampered".to_string();
        db.kv_set(key, &serde_json::to_string(&stored).unwrap())
            .unwrap();
        assert!(trusted_packs(&db).is_empty());
    }
}
