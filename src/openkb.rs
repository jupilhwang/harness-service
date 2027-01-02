use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;

use async_trait::async_trait;
use serde::Serialize;
use serde_json::Value;
use tokio::process::Command;

#[derive(Clone, Debug, Serialize)]
pub struct RelatedLink {
    pub label: String,
    pub relation: String,
}

#[derive(Clone, Debug)]
pub struct NewBlock {
    pub label: String,
    pub content: String,
    pub description: Option<String>,
    pub tags: Vec<String>,
    pub importance: f64,
    pub memory_type: String,
    pub durability: Option<String>,
    pub prediction: Option<String>,
    pub verify_by: Option<String>,
    pub outcome: Option<String>,
    pub project: Option<String>,
    pub related_to: Vec<RelatedLink>,
}

#[async_trait]
pub trait OpenKb: Send + Sync {
    async fn memory_set(&self, block: &NewBlock) -> Result<(), String>;
    async fn memory_get(&self, label: &str) -> Result<Option<Value>, String>;
    async fn memory_update_outcome(&self, label: &str, outcome: &str) -> Result<(), String>;
    async fn memory_archive(&self, label: &str, archived: bool) -> Result<(), String>;
    async fn traverse(
        &self,
        label: &str,
        depth: u32,
        relation: Option<&str>,
    ) -> Result<Vec<Value>, String>;
    /// Project-scoped traversal; global (project-less) blocks are included.
    /// Default delegates so lightweight test backends stay compatible.
    async fn traverse_scoped(
        &self,
        label: &str,
        depth: u32,
        relation: Option<&str>,
        project: Option<&str>,
    ) -> Result<Vec<Value>, String> {
        let _ = project;
        self.traverse(label, depth, relation).await
    }
    async fn recall(&self, trigger: &str, project: Option<&str>) -> Result<Value, String>;
    async fn recall_query(
        &self,
        trigger: &str,
        project: Option<&str>,
        query: Option<&str>,
    ) -> Result<Value, String> {
        let _ = query;
        self.recall(trigger, project).await
    }
}

#[derive(Clone)]
pub struct CliOpenKb {
    bin: String,
}

impl CliOpenKb {
    pub fn new(bin: impl Into<String>) -> Self {
        Self { bin: bin.into() }
    }

    async fn run(&self, args: &[String]) -> Result<(bool, String, String), String> {
        let fut = Command::new(&self.bin)
            .args(args)
            .kill_on_drop(true)
            .output();
        let output = match tokio::time::timeout(std::time::Duration::from_secs(30), fut).await {
            Ok(Ok(output)) => output,
            Ok(Err(e)) => return Err(format!("failed to invoke {}: {e}", self.bin)),
            Err(_) => return Err(format!("{} timed out after 30s", self.bin)),
        };
        Ok((
            output.status.success(),
            String::from_utf8_lossy(&output.stdout).to_string(),
            String::from_utf8_lossy(&output.stderr).to_string(),
        ))
    }
}

pub const MAX_MEMORY_CONTENT_CHARS: usize = 8000;

fn truncate(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

/// Bound memory writes before they reach openkb, keeping an explicit marker
/// when content is truncated so oversized data cannot bloat future recalls.
pub fn bounded_content(s: &str, max_chars: usize) -> (String, Option<usize>) {
    let max_chars = max_chars.max(1);
    if s.len() <= max_chars {
        return (s.to_string(), None);
    }
    let original = s.chars().count();
    if original <= max_chars {
        return (s.to_string(), None);
    }
    let marker = format!("\n… [truncated: {original} chars]");
    let marker_len = marker.chars().count();
    if max_chars <= marker_len + 1 {
        return (s.chars().take(max_chars).collect(), Some(original));
    }
    let mut out: String = s.chars().take(max_chars - marker_len).collect();
    out.push_str(&marker);
    (out, Some(original))
}

fn tag_json(tags: &[String]) -> String {
    serde_json::to_string(tags).unwrap_or_else(|_| "[]".to_string())
}

#[async_trait]
impl OpenKb for CliOpenKb {
    async fn memory_set(&self, block: &NewBlock) -> Result<(), String> {
        let (content, _) = bounded_content(&block.content, MAX_MEMORY_CONTENT_CHARS);
        let mut args: Vec<String> = vec![
            "memory".into(),
            "set".into(),
            "--json".into(),
            "--label".into(),
            block.label.clone(),
            "--content".into(),
            content,
            "--importance".into(),
            format!("{:.2}", block.importance),
            "--tags".into(),
            tag_json(&block.tags),
            "--memory-type".into(),
            block.memory_type.clone(),
        ];
        if let Some(desc) = &block.description {
            args.extend(["--description".into(), desc.clone()]);
        }
        if let Some(d) = &block.durability {
            args.extend(["--durability".into(), d.clone()]);
        }
        if let Some(p) = &block.prediction {
            args.extend(["--prediction".into(), p.clone()]);
        }
        if let Some(v) = &block.verify_by {
            args.extend(["--verify-by".into(), v.clone()]);
        }
        if let Some(o) = &block.outcome {
            args.extend(["--outcome".into(), o.clone()]);
        }
        if let Some(p) = &block.project {
            args.extend([
                "--scope".into(),
                "project".into(),
                "--project".into(),
                p.clone(),
            ]);
        }
        if !block.related_to.is_empty() {
            let links =
                serde_json::to_string(&block.related_to).unwrap_or_else(|_| "[]".to_string());
            args.extend(["--related-to".into(), links]);
        }
        let (ok, stdout, stderr) = self.run(&args).await?;
        if ok {
            Ok(())
        } else {
            Err(format!(
                "openkb memory set failed: {} {}",
                truncate(&stderr, 300),
                truncate(&stdout, 300)
            ))
        }
    }

    async fn memory_get(&self, label: &str) -> Result<Option<Value>, String> {
        let args: Vec<String> = vec![
            "memory".into(),
            "get".into(),
            "--json".into(),
            "--label".into(),
            label.into(),
        ];
        let (ok, stdout, _stderr) = self.run(&args).await?;
        if !ok {
            return Ok(None);
        }
        let trimmed = stdout.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        match serde_json::from_str::<Value>(trimmed) {
            Ok(v) => Ok(Some(v)),
            Err(_) => Ok(None),
        }
    }

    async fn memory_update_outcome(&self, label: &str, outcome: &str) -> Result<(), String> {
        let args: Vec<String> = vec![
            "memory".into(),
            "update".into(),
            "--json".into(),
            "--label".into(),
            label.into(),
            "--outcome".into(),
            outcome.into(),
        ];
        let (ok, stdout, stderr) = self.run(&args).await?;
        if ok {
            Ok(())
        } else {
            Err(format!(
                "openkb memory update failed: {} {}",
                truncate(&stderr, 300),
                truncate(&stdout, 300)
            ))
        }
    }

    async fn memory_archive(&self, label: &str, archived: bool) -> Result<(), String> {
        let args: Vec<String> = vec![
            "memory".into(),
            "update".into(),
            "--json".into(),
            "--label".into(),
            label.into(),
            "--archived".into(),
            archived.to_string(),
        ];
        let (ok, stdout, stderr) = self.run(&args).await?;
        if ok {
            Ok(())
        } else {
            Err(format!(
                "openkb memory archive failed: {} {}",
                truncate(&stderr, 300),
                truncate(&stdout, 300)
            ))
        }
    }

    async fn traverse(
        &self,
        label: &str,
        depth: u32,
        relation: Option<&str>,
    ) -> Result<Vec<Value>, String> {
        self.traverse_scoped(label, depth, relation, None).await
    }

    async fn traverse_scoped(
        &self,
        label: &str,
        depth: u32,
        relation: Option<&str>,
        project: Option<&str>,
    ) -> Result<Vec<Value>, String> {
        let mut args: Vec<String> = vec![
            "memory".into(),
            "traverse".into(),
            "--json".into(),
            "--label".into(),
            label.into(),
            "--depth".into(),
            depth.to_string(),
        ];
        if let Some(relation) = relation {
            args.extend(["--relation".into(), relation.into()]);
        }
        if let Some(project) = project.map(str::trim).filter(|p| !p.is_empty()) {
            args.extend(["--project".into(), project.into()]);
        }
        let (ok, stdout, stderr) = self.run(&args).await?;
        if !ok {
            return Err(format!(
                "openkb memory traverse failed: {} {}",
                truncate(&stderr, 300),
                truncate(&stdout, 300)
            ));
        }
        parse_traverse(&stdout)
    }

    async fn recall(&self, trigger: &str, project: Option<&str>) -> Result<Value, String> {
        self.recall_query(trigger, project, None).await
    }

    async fn recall_query(
        &self,
        trigger: &str,
        project: Option<&str>,
        query: Option<&str>,
    ) -> Result<Value, String> {
        let mut args: Vec<String> = vec![
            "memory".into(),
            "recall".into(),
            "--json".into(),
            "--trigger".into(),
            trigger.into(),
        ];
        if let Some(project) = project {
            args.extend(["--project".into(), project.into()]);
        }
        if let Some(query) = query.map(str::trim).filter(|q| !q.is_empty()) {
            args.extend(["--query".into(), query.into()]);
        }
        let (ok, stdout, stderr) = self.run(&args).await?;
        if !ok {
            return Err(format!(
                "openkb memory recall failed: {} {}",
                truncate(&stderr, 300),
                truncate(&stdout, 300)
            ));
        }
        serde_json::from_str(stdout.trim()).map_err(|e| format!("invalid recall JSON: {e}"))
    }
}

fn parse_traverse(stdout: &str) -> Result<Vec<Value>, String> {
    let parsed: Value =
        serde_json::from_str(stdout.trim()).map_err(|e| format!("invalid traverse JSON: {e}"))?;
    match parsed.get("result") {
        Some(Value::Array(items)) => Ok(items.clone()),
        _ => Err(format!(
            "invalid traverse result: {}",
            truncate(stdout, 200)
        )),
    }
}

fn block_project(block: &Value) -> Option<&str> {
    block
        .get("project")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|p| !p.is_empty())
}

fn block_archived(block: &Value) -> bool {
    block.get("archived").and_then(Value::as_bool) == Some(true)
}

fn related_links(block: &Value) -> Vec<(String, String)> {
    block
        .get("related_to")
        .and_then(Value::as_array)
        .map(|links| {
            links
                .iter()
                .filter_map(|l| {
                    let label = l.get("label")?.as_str()?.to_string();
                    let relation = l
                        .get("relation")
                        .and_then(Value::as_str)
                        .unwrap_or("related_to")
                        .to_string();
                    Some((label, relation))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Deterministic in-memory backend used by unit/integration tests.
#[derive(Default)]
pub struct MemoryOpenKb {
    blocks: Mutex<HashMap<String, Value>>,
}

impl MemoryOpenKb {
    pub fn get_sync(&self, label: &str) -> Option<Value> {
        self.blocks.lock().unwrap().get(label).cloned()
    }

    pub fn labels(&self) -> Vec<String> {
        let mut labels: Vec<String> = self.blocks.lock().unwrap().keys().cloned().collect();
        labels.sort();
        labels
    }

    pub fn count(&self) -> usize {
        self.blocks.lock().unwrap().len()
    }
}

#[async_trait]
impl OpenKb for MemoryOpenKb {
    async fn memory_set(&self, block: &NewBlock) -> Result<(), String> {
        let (content, _) = bounded_content(&block.content, MAX_MEMORY_CONTENT_CHARS);
        let value = serde_json::json!({
            "label": block.label,
            "content": content,
            "description": block.description,
            "tags": block.tags,
            "importance": block.importance,
            "memory_type": block.memory_type,
            "durability": block.durability,
            "prediction": block.prediction,
            "verify_by": block.verify_by,
            "outcome": block.outcome,
            "project": block.project,
            "related_to": block.related_to,
        });
        self.blocks
            .lock()
            .unwrap()
            .insert(block.label.clone(), value);
        Ok(())
    }

    async fn memory_get(&self, label: &str) -> Result<Option<Value>, String> {
        Ok(self.blocks.lock().unwrap().get(label).cloned())
    }

    async fn memory_update_outcome(&self, label: &str, outcome: &str) -> Result<(), String> {
        if let Some(v) = self.blocks.lock().unwrap().get_mut(label) {
            if let Some(obj) = v.as_object_mut() {
                obj.insert("outcome".into(), Value::String(outcome.to_string()));
            }
        }
        Ok(())
    }

    async fn memory_archive(&self, label: &str, archived: bool) -> Result<(), String> {
        if let Some(v) = self.blocks.lock().unwrap().get_mut(label) {
            if let Some(obj) = v.as_object_mut() {
                obj.insert("archived".into(), Value::Bool(archived));
            }
        }
        Ok(())
    }

    async fn traverse(
        &self,
        label: &str,
        depth: u32,
        relation: Option<&str>,
    ) -> Result<Vec<Value>, String> {
        self.traverse_scoped(label, depth, relation, None).await
    }

    async fn traverse_scoped(
        &self,
        label: &str,
        depth: u32,
        relation: Option<&str>,
        project: Option<&str>,
    ) -> Result<Vec<Value>, String> {
        let project = project.map(str::trim).filter(|p| !p.is_empty());
        let blocks = self.blocks.lock().unwrap();
        if let Some(start) = blocks.get(label) {
            if block_archived(start)
                || project.is_some_and(|p| block_project(start).is_some_and(|sp| sp != p))
            {
                return Ok(vec![]);
            }
        }
        let mut hits: Vec<(String, u32, String)> = Vec::new();
        let mut visited: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut queue: VecDeque<(String, u32)> = VecDeque::new();
        visited.insert(label.to_string());
        queue.push_back((label.to_string(), 0));
        while let Some((current, d)) = queue.pop_front() {
            if d >= depth {
                continue;
            }
            let Some(block) = blocks.get(&current) else {
                continue;
            };
            for (next, rel) in related_links(block) {
                if relation.is_some_and(|r| r != rel) {
                    continue;
                }
                if let Some(next_block) = blocks.get(&next) {
                    if block_archived(next_block) {
                        continue;
                    }
                    if project.is_some_and(|p| block_project(next_block).is_some_and(|np| np != p))
                    {
                        continue;
                    }
                }
                if visited.insert(next.clone()) {
                    hits.push((next.clone(), d + 1, rel));
                    queue.push_back((next, d + 1));
                }
            }
        }
        hits.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
        Ok(hits
            .into_iter()
            .map(|(label, depth, relation)| {
                serde_json::json!({"label": label, "depth": depth, "relation": relation})
            })
            .collect())
    }

    async fn recall(&self, trigger: &str, project: Option<&str>) -> Result<Value, String> {
        let mut blocks: Vec<Value> = self
            .blocks
            .lock()
            .unwrap()
            .values()
            .filter(|block| block.get("archived").and_then(Value::as_bool) != Some(true))
            .cloned()
            .collect();
        blocks.sort_by(|a, b| {
            a.get("label")
                .and_then(Value::as_str)
                .cmp(&b.get("label").and_then(Value::as_str))
        });
        Ok(serde_json::json!({
            "trigger": trigger,
            "project": project,
            "blocks": blocks,
        }))
    }

    async fn recall_query(
        &self,
        trigger: &str,
        project: Option<&str>,
        query: Option<&str>,
    ) -> Result<Value, String> {
        let mut value = self.recall(trigger, project).await?;
        let terms: Vec<String> = query
            .map(|q| {
                q.to_ascii_lowercase()
                    .split_whitespace()
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        if !terms.is_empty() {
            if let Some(blocks) = value.get_mut("blocks").and_then(Value::as_array_mut) {
                blocks.sort_by_key(|block| {
                    let text = block
                        .get("content")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_ascii_lowercase();
                    let score = terms.iter().filter(|t| text.contains(*t)).count();
                    std::cmp::Reverse(score)
                });
            }
        }
        Ok(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block(label: &str, links: Vec<(&str, &str)>) -> NewBlock {
        NewBlock {
            label: label.into(),
            content: format!("content for {label}"),
            description: None,
            tags: vec![],
            importance: 0.5,
            memory_type: "analysis".into(),
            durability: None,
            prediction: None,
            verify_by: None,
            outcome: None,
            project: None,
            related_to: links
                .into_iter()
                .map(|(label, relation)| RelatedLink {
                    label: label.into(),
                    relation: relation.into(),
                })
                .collect(),
        }
    }

    #[tokio::test]
    async fn memory_traverse_is_depth_and_relation_limited() {
        let kb = MemoryOpenKb::default();
        kb.memory_set(&block(
            "a",
            vec![("b", "evidenced_by"), ("c", "derived_from")],
        ))
        .await
        .unwrap();
        kb.memory_set(&block("b", vec![("d", "evidenced_by")]))
            .await
            .unwrap();
        let all = kb.traverse("a", 2, None).await.unwrap();
        assert_eq!(all.len(), 3);
        let one = kb.traverse("a", 1, None).await.unwrap();
        assert_eq!(one.len(), 2);
        let typed = kb.traverse("a", 2, Some("evidenced_by")).await.unwrap();
        assert_eq!(typed.len(), 2);
        assert_eq!(typed[0]["label"], "b");
        assert_eq!(typed[0]["relation"], "evidenced_by");
        assert_eq!(typed[1]["depth"], 2);
    }

    #[tokio::test]
    async fn memory_traverse_scoped_filters_projects_and_archived() {
        let kb = MemoryOpenKb::default();
        let mut a = block("a", vec![("other", "evidenced_by"), ("global", "related")]);
        a.project = Some("projA".into());
        let mut other = block("other", vec![]);
        other.project = Some("projB".into());
        let global = block("global", vec![]);
        kb.memory_set(&a).await.unwrap();
        kb.memory_set(&other).await.unwrap();
        kb.memory_set(&global).await.unwrap();

        let hits = kb
            .traverse_scoped("a", 1, None, Some("projA"))
            .await
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0]["label"], "global");
        assert_eq!(hits[0]["relation"], "related");
        assert!(kb
            .traverse_scoped("a", 1, None, Some("projB"))
            .await
            .unwrap()
            .is_empty());

        kb.memory_archive("global", true).await.unwrap();
        assert!(kb
            .traverse_scoped("a", 1, None, Some("projA"))
            .await
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn memory_recall_query_ranks_matching_terms_first() {
        let kb = MemoryOpenKb::default();
        let mut a = block("a", vec![]);
        a.content = "database migration notes".into();
        let mut b = block("b", vec![]);
        b.content = "retrieval query rerank details".into();
        kb.memory_set(&a).await.unwrap();
        kb.memory_set(&b).await.unwrap();
        let value = kb
            .recall_query("before_task", None, Some("rerank query"))
            .await
            .unwrap();
        let labels: Vec<&str> = value["blocks"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|v| v["label"].as_str())
            .collect();
        assert_eq!(labels, vec!["b", "a"]);
    }

    #[tokio::test]
    async fn memory_archive_marks_block() {
        let kb = MemoryOpenKb::default();
        kb.memory_set(&block("a", vec![])).await.unwrap();
        kb.memory_archive("a", true).await.unwrap();
        assert_eq!(kb.get_sync("a").unwrap()["archived"], true);
        assert!(kb.recall("before_task", None).await.unwrap()["blocks"]
            .as_array()
            .unwrap()
            .is_empty());
        kb.memory_archive("a", false).await.unwrap();
        assert_eq!(kb.get_sync("a").unwrap()["archived"], false);
        assert_eq!(
            kb.recall("before_task", None).await.unwrap()["blocks"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
    }

    #[tokio::test]
    async fn memory_set_bounds_oversized_content() {
        let kb = MemoryOpenKb::default();
        let huge = "x".repeat(MAX_MEMORY_CONTENT_CHARS + 500);
        let mut oversized = block("big", vec![]);
        oversized.content = huge;
        kb.memory_set(&oversized).await.unwrap();
        let stored = kb.get_sync("big").unwrap();
        let content = stored["content"].as_str().unwrap();
        assert!(content.chars().count() <= MAX_MEMORY_CONTENT_CHARS);
        assert!(content.contains(&format!(
            "[truncated: {} chars]",
            MAX_MEMORY_CONTENT_CHARS + 500
        )));
        let (short, none) = bounded_content("small", MAX_MEMORY_CONTENT_CHARS);
        assert_eq!(short, "small");
        assert!(none.is_none());
    }
}
