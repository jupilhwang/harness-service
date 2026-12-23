use std::collections::HashMap;
use std::sync::Mutex;

use async_trait::async_trait;
use serde_json::Value;
use tokio::process::Command;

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
}

#[async_trait]
pub trait OpenKb: Send + Sync {
    async fn memory_set(&self, block: &NewBlock) -> Result<(), String>;
    async fn memory_get(&self, label: &str) -> Result<Option<Value>, String>;
    async fn memory_update_outcome(&self, label: &str, outcome: &str) -> Result<(), String>;
    async fn recall(&self, trigger: &str, project: Option<&str>) -> Result<Value, String>;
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
        let output = Command::new(&self.bin)
            .args(args)
            .output()
            .await
            .map_err(|e| format!("failed to invoke {}: {e}", self.bin))?;
        Ok((
            output.status.success(),
            String::from_utf8_lossy(&output.stdout).to_string(),
            String::from_utf8_lossy(&output.stderr).to_string(),
        ))
    }
}

fn truncate(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

fn tag_json(tags: &[String]) -> String {
    serde_json::to_string(tags).unwrap_or_else(|_| "[]".to_string())
}

#[async_trait]
impl OpenKb for CliOpenKb {
    async fn memory_set(&self, block: &NewBlock) -> Result<(), String> {
        let mut args: Vec<String> = vec![
            "memory".into(),
            "set".into(),
            "--json".into(),
            "--label".into(),
            block.label.clone(),
            "--content".into(),
            block.content.clone(),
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
            args.extend(["--scope".into(), "project".into(), "--project".into(), p.clone()]);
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

    async fn recall(&self, trigger: &str, project: Option<&str>) -> Result<Value, String> {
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
        let (ok, stdout, stderr) = self.run(&args).await?;
        if !ok {
            return Err(format!(
                "openkb memory recall failed: {} {}",
                truncate(&stderr, 300),
                truncate(&stdout, 300)
            ));
        }
        serde_json::from_str(stdout.trim())
            .map_err(|e| format!("invalid recall JSON: {e}"))
    }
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
        let value = serde_json::json!({
            "label": block.label,
            "content": block.content,
            "description": block.description,
            "tags": block.tags,
            "importance": block.importance,
            "memory_type": block.memory_type,
            "durability": block.durability,
            "prediction": block.prediction,
            "verify_by": block.verify_by,
            "outcome": block.outcome,
            "project": block.project,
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

    async fn recall(&self, trigger: &str, project: Option<&str>) -> Result<Value, String> {
        let blocks: Vec<Value> = self.blocks.lock().unwrap().values().cloned().collect();
        Ok(serde_json::json!({
            "trigger": trigger,
            "project": project,
            "blocks": blocks,
        }))
    }
}
