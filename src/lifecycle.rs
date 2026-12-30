//! Silent-trial metrics and rule lifecycle decisions.

use serde::{Deserialize, Serialize};

use crate::db::{now_rfc3339, Db};
use crate::rulepack::{self, RuleInput};

pub const STATUSES: &[&str] = &["candidate", "pilot", "active", "revoked"];

#[derive(Clone, Debug, Serialize, Deserialize, Default, PartialEq)]
pub struct RuleMetric {
    pub pack_id: String,
    pub rule_id: String,
    pub status: String,
    pub opportunities: u64,
    pub delivered: u64,
    pub suppressed: u64,
    pub successes: u64,
    pub failures: u64,
    pub updated_at: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LifecycleResult {
    pub evaluation: rulepack::RuleEvaluation,
    pub delivered: Vec<rulepack::RuleMatch>,
    pub observed: Vec<String>,
}

fn key(pack_id: &str, rule_id: &str) -> String {
    format!("rulemetric:{pack_id}:{rule_id}")
}

pub fn get_metric(db: &Db, pack_id: &str, rule_id: &str) -> RuleMetric {
    db.kv_get(&key(pack_id, rule_id))
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str::<RuleMetric>(&raw).ok())
        .filter(|m| !m.status.is_empty())
        .unwrap_or_else(|| RuleMetric {
            pack_id: pack_id.to_string(),
            rule_id: rule_id.to_string(),
            status: "candidate".to_string(),
            ..Default::default()
        })
}

pub fn list_metrics(db: &Db) -> Vec<RuleMetric> {
    db.kv_list_prefix("rulemetric:")
        .unwrap_or_default()
        .into_iter()
        .filter_map(|(_, raw)| serde_json::from_str::<RuleMetric>(&raw).ok())
        .collect()
}

pub fn save_metric(db: &Db, metric: &RuleMetric) -> Result<(), String> {
    let raw = serde_json::to_string(metric).map_err(|e| e.to_string())?;
    db.kv_set(&key(&metric.pack_id, &metric.rule_id), &raw)
        .map_err(|e| e.to_string())
}

pub fn set_status(
    db: &Db,
    pack_id: &str,
    rule_id: &str,
    status: &str,
) -> Result<RuleMetric, String> {
    if !STATUSES.contains(&status) {
        return Err(format!(
            "invalid lifecycle status '{status}'; expected candidate|pilot|active|revoked"
        ));
    }
    let mut metric = get_metric(db, pack_id, rule_id);
    metric.status = status.to_string();
    metric.updated_at = now_rfc3339();
    save_metric(db, &metric)?;
    Ok(metric)
}

/// Evaluate with lifecycle gating. Candidate rules are observed silently (no
/// actions returned); pilot/active rules deliver actions; revoked rules do not
/// run. Optional `outcome` records success/failure for delivered rules.
pub fn evaluate(
    db: &Db,
    input: &RuleInput,
    mode: &str,
    outcome: Option<&str>,
) -> Result<LifecycleResult, String> {
    let packs = rulepack::trusted_packs(db);
    let evaluation = rulepack::evaluate(&packs, input);
    let mut delivered = Vec::new();
    let mut observed = Vec::new();
    for matched in &evaluation.matches {
        let mut metric = get_metric(db, &matched.pack_id, &matched.rule_id);
        if metric.status.is_empty() {
            metric.status = "candidate".to_string();
        }
        if metric.status == "revoked" {
            continue;
        }
        metric.opportunities += 1;
        observed.push(matched.rule_id.clone());
        let active = matches!(metric.status.as_str(), "pilot" | "active") && mode != "silent";
        if let Some(outcome) = outcome {
            match outcome.to_ascii_lowercase().as_str() {
                "success" | "succeeded" | "pass" => metric.successes += 1,
                "failure" | "failed" | "fail" => metric.failures += 1,
                _ => {}
            }
        }
        if active {
            metric.delivered += 1;
            delivered.push(matched.clone());
        } else {
            metric.suppressed += 1;
        }
        metric.updated_at = now_rfc3339();
        save_metric(db, &metric)?;
    }
    let decision = delivered
        .iter()
        .map(|m| m.action.as_str())
        .max_by_key(|a| match *a {
            "refuse" => 4,
            "review" => 3,
            "change" => 2,
            "tell" => 1,
            _ => 0,
        })
        .unwrap_or("allow")
        .to_string();
    Ok(LifecycleResult {
        evaluation: rulepack::RuleEvaluation {
            decision,
            matches: delivered.clone(),
        },
        delivered,
        observed,
    })
}

pub fn recommendation(metric: &RuleMetric) -> &'static str {
    if metric.status == "revoked" {
        return "drop";
    }
    if metric.failures >= 2 && metric.failures > metric.successes {
        return "drop";
    }
    if metric.opportunities >= 5 && metric.failures == 0 {
        return "keep";
    }
    if metric.opportunities >= 5 && metric.successes > metric.failures {
        return "keep";
    }
    if metric.failures > 0 {
        return "revise";
    }
    "observe"
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rulepack::RulePack;
    use serde_json::json;
    use std::collections::BTreeMap;

    fn input() -> RuleInput {
        RuleInput {
            event: "start".into(),
            role: Some("chat".into()),
            tool: None,
            action: None,
            facts: BTreeMap::new(),
        }
    }

    #[test]
    fn candidate_is_silent_until_activated_then_measured() {
        let db = Db::open_in_memory().unwrap();
        let pack: RulePack = serde_json::from_value(json!({
            "pack_id": "team",
            "layer": "project",
            "version": "1.0.0",
            "owner": "test",
            "rules": [{"id": "greet", "when": {"event": "start"}, "do": {"tell": "hello"}}]
        }))
        .unwrap();
        rulepack::trust_pack(&db, &pack).unwrap();

        let silent = evaluate(&db, &input(), "active", None).unwrap();
        assert!(silent.delivered.is_empty());
        assert_eq!(silent.observed, vec!["greet"]);
        let m = get_metric(&db, "team", "greet");
        assert_eq!(m.opportunities, 1);
        assert_eq!(m.delivered, 0);
        assert_eq!(m.suppressed, 1);

        set_status(&db, "team", "greet", "active").unwrap();
        let active = evaluate(&db, &input(), "active", Some("success")).unwrap();
        assert_eq!(active.delivered.len(), 1);
        let m = get_metric(&db, "team", "greet");
        assert_eq!(m.delivered, 1);
        assert_eq!(m.successes, 1);
    }

    #[test]
    fn failure_heavy_rule_recommends_drop() {
        let metric = RuleMetric {
            status: "active".into(),
            opportunities: 8,
            failures: 4,
            successes: 1,
            ..Default::default()
        };
        assert_eq!(recommendation(&metric), "drop");
    }
}
