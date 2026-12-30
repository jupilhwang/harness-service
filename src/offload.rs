//! Offload large job output to an artifact file and retain a short summary.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde_json::json;

pub fn safe_job_id(job_id: &str) -> String {
    let cleaned: String = job_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .take(120)
        .collect();
    if cleaned.is_empty() {
        "job".to_string()
    } else {
        cleaned
    }
}

/// Writes the full output to `dir/<job>.txt` and returns a bounded head/tail
/// summary pointing at the file, or None when under threshold.
pub fn maybe_offload(
    dir: &Path,
    job_id: &str,
    output: &str,
    threshold_chars: usize,
) -> Result<Option<String>, String> {
    let chars = output.chars().count();
    if chars <= threshold_chars.max(1) {
        return Ok(None);
    }
    std::fs::create_dir_all(dir).map_err(|e| format!("offload dir failed: {e}"))?;
    let path = dir.join(format!("{}.txt", safe_job_id(job_id)));
    let tmp = dir.join(format!(
        ".{}.tmp-{}",
        safe_job_id(job_id),
        std::process::id()
    ));
    {
        let mut file =
            std::fs::File::create(&tmp).map_err(|e| format!("offload write failed: {e}"))?;
        file.write_all(output.as_bytes())
            .map_err(|e| format!("offload write failed: {e}"))?;
    }
    std::fs::rename(&tmp, &path).map_err(|e| format!("offload rename failed: {e}"))?;
    let head: String = output.chars().take(2000).collect();
    let tail: String = output
        .chars()
        .rev()
        .take(2000)
        .collect::<String>()
        .chars()
        .rev()
        .collect();
    Ok(Some(format!(
        "{head}\n\n... [output offloaded: {} chars, {} bytes -> {}] ...\n\n{tail}",
        chars,
        output.len(),
        path.display()
    )))
}

pub fn purge_old_outputs(dir: &Path, retention_days: u64) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let cutoff = SystemTime::now()
        .checked_sub(Duration::from_secs(
            retention_days.max(1).saturating_mul(86_400),
        ))
        .unwrap_or(SystemTime::UNIX_EPOCH);
    let mut removed = 0;
    for entry in entries.flatten() {
        let path: PathBuf = entry.path();
        if !path.is_file() {
            continue;
        }
        let is_output = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|ext| ext == "txt");
        if !is_output {
            continue;
        }
        if let Ok(meta) = entry.metadata() {
            if meta.modified().ok().is_some_and(|m| m < cutoff)
                && std::fs::remove_file(&path).is_ok()
            {
                removed += 1;
            }
        }
    }
    removed
}

pub fn maintenance_payload(outputs_pruned: usize) -> serde_json::Value {
    json!({"outputs_pruned": outputs_pruned})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offloads_and_references_file_when_large() {
        let dir = std::env::temp_dir().join(format!("harness-offload-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let big = "x".repeat(200);
        let summary = maybe_offload(&dir, "job/1:2", &big, 100).unwrap().unwrap();
        assert!(summary.contains("output offloaded"));
        assert!(summary.contains("200 chars"));
        let file = dir.join("job_1_2.txt");
        assert!(file.exists());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), big);
        assert!(maybe_offload(&dir, "small", "ok", 100).unwrap().is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
