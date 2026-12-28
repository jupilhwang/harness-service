/// Minimal ontology shared by harness-service graph writes and reads.
/// Storage stays in openkb; this only names the entity kinds and edge types
/// that the harness emits, so graph links are validated before writing.
pub const ENTITY_KINDS: [&str; 7] = [
    "rule",
    "skill",
    "trace",
    "evidence",
    "analysis",
    "preference",
    "reflexion",
];

pub const RELATIONS: [&str; 6] = [
    "evidenced_by",
    "derived_from",
    "applies_to",
    "prevents",
    "supersedes",
    "related",
];

pub fn valid_entity_kind(kind: &str) -> bool {
    ENTITY_KINDS.contains(&kind)
}

pub fn valid_relation(relation: &str) -> bool {
    RELATIONS.contains(&relation)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ontology_registry_rejects_unknown_kinds_and_relations() {
        assert!(valid_entity_kind("rule"));
        assert!(valid_entity_kind("reflexion"));
        assert!(!valid_entity_kind("database"));
        assert!(valid_relation("evidenced_by"));
        assert!(valid_relation("derived_from"));
        assert!(!valid_relation("owns"));
        assert_eq!(ENTITY_KINDS.len(), 7);
        assert_eq!(RELATIONS.len(), 6);
    }
}
