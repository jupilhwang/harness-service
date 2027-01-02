use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum PolicyDecision {
    Allow,
    Ask,
    Deny,
}

impl PolicyDecision {
    fn strictness(self) -> u8 {
        match self {
            Self::Allow => 1,
            Self::Ask => 2,
            Self::Deny => 3,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PolicyRule {
    #[serde(default)]
    pub executor: Option<String>,
    #[serde(default)]
    pub tool: Option<String>,
    #[serde(default)]
    pub action: Option<String>,
    pub decision: PolicyDecision,
}

#[derive(Clone, Debug, Default)]
pub struct ApprovalPolicy {
    rules: Vec<PolicyRule>,
}

impl PolicyDecision {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Ask => "ask",
            Self::Deny => "deny",
        }
    }
}

impl ApprovalPolicy {
    pub fn from_json(raw: &str) -> Self {
        if raw.trim().is_empty() {
            return Self::default();
        }
        let rules = serde_json::from_str(raw).unwrap_or_else(|err| {
            tracing::warn!("[policy] invalid approval_policy_json: {err}");
            Vec::new()
        });
        Self { rules }
    }

    pub fn rules(&self) -> &[PolicyRule] {
        &self.rules
    }

    pub fn evaluate(&self, executor: &str, options: &Value) -> PolicyDecision {
        self.evaluate_with_default(executor, options, PolicyDecision::Allow)
    }

    pub fn evaluate_with_default(
        &self,
        executor: &str,
        options: &Value,
        default: PolicyDecision,
    ) -> PolicyDecision {
        let tool = options.get("tool").and_then(Value::as_str).unwrap_or("");
        let action = options.get("action").and_then(Value::as_str).unwrap_or("");
        let mut decision = default;
        let mut matched = false;
        for rule in &self.rules {
            if !pattern_matches(rule.executor.as_deref(), executor)
                || !pattern_matches(rule.tool.as_deref(), tool)
                || !pattern_matches(rule.action.as_deref(), action)
            {
                continue;
            }
            if !matched || rule.decision.strictness() > decision.strictness() {
                decision = rule.decision;
                matched = true;
            }
        }
        decision
    }
}

fn pattern_matches(pattern: Option<&str>, value: &str) -> bool {
    let Some(pattern) = pattern.map(str::trim).filter(|p| !p.is_empty()) else {
        return true;
    };
    if pattern == "*" {
        return true;
    }
    if let Some(prefix) = pattern.strip_suffix('*') {
        return value
            .to_ascii_lowercase()
            .starts_with(&prefix.to_ascii_lowercase());
    }
    pattern.eq_ignore_ascii_case(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn strictest_matching_rule_wins() {
        let policy = ApprovalPolicy::from_json(
            r#"[
              {"executor":"opencode","decision":"allow"},
              {"executor":"opencode","tool":"bash","decision":"ask"},
              {"executor":"opencode","tool":"bash","action":"rm*","decision":"deny"}
            ]"#,
        );
        assert_eq!(
            policy.evaluate("opencode", &json!({"tool":"bash","action":"ls"})),
            PolicyDecision::Ask
        );
        assert_eq!(
            policy.evaluate("opencode", &json!({"tool":"bash","action":"rm -rf"})),
            PolicyDecision::Deny
        );
        assert_eq!(
            policy.evaluate("llm", &json!({"tool":"bash"})),
            PolicyDecision::Allow
        );
    }

    #[test]
    fn explicit_allow_overrides_ask_default_and_unmatched_stays_default() {
        let policy = ApprovalPolicy::from_json(
            r#"[{"executor":"opencode","tool":"read*","decision":"allow"}]"#,
        );
        assert_eq!(
            policy.evaluate_with_default(
                "opencode",
                &json!({"tool":"read_file","action":"src/main.rs"}),
                PolicyDecision::Ask
            ),
            PolicyDecision::Allow
        );
        assert_eq!(
            policy.evaluate_with_default(
                "opencode",
                &json!({"tool":"bash","action":"rm -rf"}),
                PolicyDecision::Ask
            ),
            PolicyDecision::Ask
        );
    }
}
