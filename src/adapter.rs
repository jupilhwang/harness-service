//! Adapter capability manifests and fail-closed rule activation.

use serde::{Deserialize, Serialize};

use crate::db::Db;
use crate::rulepack::{self, RulePack};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Default)]
#[serde(default, deny_unknown_fields)]
pub struct AdapterCapabilities {
    pub tell: bool,
    pub change_input: bool,
    pub change_output: bool,
    pub refuse_call: bool,
    pub refuse_finish: bool,
    pub isolated_review: bool,
    pub cancel_observation: bool,
}

impl AdapterCapabilities {
    pub fn supports(&self, capability: &str) -> bool {
        match capability {
            "tell" => self.tell,
            "change_input" => self.change_input,
            "change_output" => self.change_output,
            "refuse_call" => self.refuse_call,
            "refuse_finish" => self.refuse_finish,
            "isolated_review" => self.isolated_review,
            "cancel_observation" => self.cancel_observation,
            _ => false,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct AdapterManifest {
    #[serde(default = "default_schema")]
    pub schema_version: String,
    pub adapter_id: String,
    pub adapter_version: String,
    #[serde(default)]
    pub capabilities: AdapterCapabilities,
}

fn default_schema() -> String {
    "harness-adapter-capabilities/v1".to_string()
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RequiredCapability {
    pub pack_id: String,
    pub rule_id: String,
    pub event: String,
    pub action: String,
    pub capability: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ActivationCheck {
    pub ok: bool,
    pub adapter_id: String,
    pub required: Vec<RequiredCapability>,
    pub errors: Vec<String>,
}

fn key(id: &str) -> String {
    format!("adapter:{id}")
}

pub fn validate_manifest(manifest: &AdapterManifest) -> Vec<String> {
    let mut errors = Vec::new();
    if manifest.schema_version != "harness-adapter-capabilities/v1" {
        errors.push(format!(
            "unsupported schema_version '{}'",
            manifest.schema_version
        ));
    }
    if manifest.adapter_id.trim().is_empty()
        || !manifest
            .adapter_id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '_'))
    {
        errors.push("adapter_id must be lowercase alphanumeric/-/_".to_string());
    }
    if manifest.adapter_version.trim().is_empty() {
        errors.push("adapter_version must not be empty".to_string());
    }
    errors
}

pub fn register(db: &Db, manifest: &AdapterManifest) -> Result<(), Vec<String>> {
    let errors = validate_manifest(manifest);
    if !errors.is_empty() {
        return Err(errors);
    }
    let raw = serde_json::to_string(manifest).map_err(|e| vec![e.to_string()])?;
    db.kv_set(&key(&manifest.adapter_id), &raw)
        .map_err(|e| vec![format!("failed to store adapter manifest: {e}")])
}

pub fn list(db: &Db) -> Vec<AdapterManifest> {
    db.kv_list_prefix("adapter:")
        .unwrap_or_default()
        .into_iter()
        .filter_map(|(_, raw)| serde_json::from_str::<AdapterManifest>(&raw).ok())
        .collect()
}

pub fn get(db: &Db, adapter_id: &str) -> Option<AdapterManifest> {
    db.kv_get(&key(adapter_id))
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str(&raw).ok())
}

pub fn requirements(packs: &[RulePack]) -> Vec<RequiredCapability> {
    let mut out = Vec::new();
    for (pack_id, _layer, rule) in rulepack::effective_rules(packs).into_values() {
        let Some(kind) = rule.action.kind() else {
            continue;
        };
        out.push(RequiredCapability {
            pack_id: pack_id.clone(),
            rule_id: rule.id.clone(),
            event: rule.when.event.clone(),
            action: kind.to_string(),
            capability: rulepack::required_capability(&rule.when.event, kind).to_string(),
        });
    }
    out.sort_by(|a, b| {
        a.pack_id
            .cmp(&b.pack_id)
            .then_with(|| a.rule_id.cmp(&b.rule_id))
    });
    out
}

pub fn validate_activation(manifest: &AdapterManifest, packs: &[RulePack]) -> ActivationCheck {
    let required = requirements(packs);
    let mut errors = Vec::new();
    for req in &required {
        if !manifest.capabilities.supports(&req.capability) {
            errors.push(format!(
                "{}@{} requires capability '{}' for rule {}/{} (event {})",
                req.pack_id, req.rule_id, req.capability, req.pack_id, req.rule_id, req.event
            ));
        }
    }
    if !validate_manifest(manifest).is_empty() {
        errors.extend(validate_manifest(manifest));
    }
    ActivationCheck {
        ok: errors.is_empty(),
        adapter_id: manifest.adapter_id.clone(),
        required,
        errors,
    }
}

pub fn capability_for_match(event: &str, action: &str) -> &'static str {
    rulepack::required_capability(event, action)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn activation_fails_closed_when_capability_missing() {
        let pack: RulePack = serde_json::from_value(json!({
            "pack_id": "team",
            "layer": "project",
            "version": "1.0.0",
            "owner": "test",
            "rules": [
                {"id": "gate", "when": {"event": "finish"}, "do": {"refuse": "run tests"}}
            ]
        }))
        .unwrap();
        let manifest: AdapterManifest = serde_json::from_value(json!({
            "adapter_id": "opencode",
            "adapter_version": "0.1.0",
            "capabilities": {"tell": true}
        }))
        .unwrap();
        let check = validate_activation(&manifest, &[pack]);
        assert!(!check.ok);
        assert!(check.errors.iter().any(|e| e.contains("refuse_finish")));
    }

    #[test]
    fn manifest_roundtrip_validation() {
        let db = Db::open_in_memory().unwrap();
        let manifest: AdapterManifest = serde_json::from_value(json!({
            "adapter_id": "test-adapter",
            "adapter_version": "1.0.0",
            "capabilities": {"tell": true, "isolated_review": true}
        }))
        .unwrap();
        register(&db, &manifest).unwrap();
        assert_eq!(get(&db, "test-adapter").unwrap(), manifest);
    }
}
