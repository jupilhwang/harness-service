//! Experiment and paired-trial registry with deterministic summaries.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::db::{now_rfc3339, Db};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Experiment {
    pub id: u64,
    pub name: String,
    pub hypothesis: String,
    pub variants: Vec<String>,
    pub model: Option<String>,
    pub metric: String,
    pub holdout: bool,
    pub budget_usd: Option<f64>,
    pub status: String,
    pub created_at: String,
    pub updated_at: String,
    pub runs: Vec<ExperimentRun>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ExperimentRun {
    pub variant: String,
    pub model: Option<String>,
    pub holdout: bool,
    pub success: bool,
    pub score: Option<f64>,
    pub tokens: Option<u64>,
    pub cost_usd: Option<f64>,
    pub latency_ms: Option<u64>,
    pub notes: Option<String>,
    pub created_at: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct VariantSummary {
    pub variant: String,
    pub runs: usize,
    pub success_rate: f64,
    pub mean_score: f64,
    pub mean_cost_usd: f64,
    pub mean_latency_ms: f64,
    pub total_tokens: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct VariantComparison {
    pub variant: String,
    pub baseline: String,
    pub success_rate_delta: f64,
    pub score_delta: f64,
    pub cost_delta_usd: f64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ExperimentReport {
    pub experiment: Experiment,
    pub variants: Vec<VariantSummary>,
    pub holdout: Vec<VariantSummary>,
    pub comparisons: Vec<VariantComparison>,
    pub recommendation: String,
}

fn experiment_key(id: u64) -> String {
    format!("trial:{id}")
}

fn next_id(db: &Db) -> Result<u64, String> {
    let next = db
        .kv_get("trial:next_id")
        .map_err(|e| e.to_string())?
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(1);
    db.kv_set("trial:next_id", &(next + 1).to_string())
        .map_err(|e| e.to_string())?;
    Ok(next)
}

#[allow(clippy::too_many_arguments)]
pub fn create(
    db: &Db,
    name: String,
    hypothesis: String,
    variants: Vec<String>,
    model: Option<String>,
    metric: Option<String>,
    holdout: bool,
    budget_usd: Option<f64>,
) -> Result<Experiment, String> {
    if name.trim().is_empty() {
        return Err("name is required".to_string());
    }
    let mut variants = variants;
    if variants.is_empty() {
        variants = vec!["baseline".to_string(), "variant".to_string()];
    }
    if variants.len() > 8 || variants.iter().any(|v| v.trim().is_empty()) {
        return Err("variants must be 1-8 non-empty names".to_string());
    }
    let id = next_id(db)?;
    let now = now_rfc3339();
    let experiment = Experiment {
        id,
        name,
        hypothesis,
        variants,
        model,
        metric: metric.unwrap_or_else(|| "score".to_string()),
        holdout,
        budget_usd,
        status: "running".to_string(),
        created_at: now.clone(),
        updated_at: now,
        runs: Vec::new(),
    };
    save(db, &experiment)?;
    Ok(experiment)
}

pub fn save(db: &Db, experiment: &Experiment) -> Result<(), String> {
    let raw = serde_json::to_string(experiment).map_err(|e| e.to_string())?;
    db.kv_set(&experiment_key(experiment.id), &raw)
        .map_err(|e| e.to_string())
}

pub fn get(db: &Db, id: u64) -> Option<Experiment> {
    db.kv_get(&experiment_key(id))
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str(&raw).ok())
}

pub fn list(db: &Db) -> Vec<Experiment> {
    let mut items: Vec<Experiment> = db
        .kv_list_prefix("trial:")
        .unwrap_or_default()
        .into_iter()
        .filter(|(k, _)| k != "trial:next_id")
        .filter_map(|(_, raw)| serde_json::from_str::<Experiment>(&raw).ok())
        .collect();
    items.sort_by_key(|e| e.id);
    items
}

/// Pick the least-sampled variant (ties follow registration order) unless the
/// caller requested a specific variant. Rejects non-running experiments.
pub fn assign_variant(
    db: &Db,
    id: u64,
    requested: Option<&str>,
) -> Result<(String, Option<String>), String> {
    let experiment = get(db, id).ok_or_else(|| format!("experiment {id} not found"))?;
    if experiment.status != "running" {
        return Err(format!(
            "experiment {id} is not running (status={})",
            experiment.status
        ));
    }
    if let Some(variant) = requested.map(str::trim).filter(|v| !v.is_empty()) {
        if !experiment.variants.iter().any(|v| v == variant) {
            return Err(format!(
                "variant '{}' is not registered (expected {:?})",
                variant, experiment.variants
            ));
        }
        return Ok((variant.to_string(), experiment.model));
    }
    let variant = experiment
        .variants
        .iter()
        .min_by_key(|v| experiment.runs.iter().filter(|r| &r.variant == *v).count())
        .cloned()
        .ok_or_else(|| format!("experiment {id} has no variants"))?;
    Ok((variant, experiment.model))
}

pub fn add_run(db: &Db, id: u64, run: ExperimentRun) -> Result<Experiment, String> {
    let mut experiment = get(db, id).ok_or_else(|| format!("experiment {id} not found"))?;
    if !experiment.variants.iter().any(|v| v == &run.variant) {
        return Err(format!(
            "variant '{}' is not registered (expected {:?})",
            run.variant, experiment.variants
        ));
    }
    experiment.runs.push(run);
    experiment.updated_at = now_rfc3339();
    save(db, &experiment)?;
    Ok(experiment)
}

pub fn set_status(db: &Db, id: u64, status: &str) -> Result<Experiment, String> {
    if !["running", "completed", "archived"].contains(&status) {
        return Err("status must be running|completed|archived".to_string());
    }
    let mut experiment = get(db, id).ok_or_else(|| format!("experiment {id} not found"))?;
    experiment.status = status.to_string();
    experiment.updated_at = now_rfc3339();
    save(db, &experiment)?;
    Ok(experiment)
}

fn summarize(runs: &[&ExperimentRun]) -> BTreeMap<String, VariantSummary> {
    let mut grouped: BTreeMap<String, Vec<&ExperimentRun>> = BTreeMap::new();
    for run in runs {
        grouped.entry(run.variant.clone()).or_default().push(run);
    }
    let mut out = BTreeMap::new();
    for (variant, items) in grouped {
        let n = items.len() as f64;
        let successes = items.iter().filter(|r| r.success).count() as f64;
        let score_sum: f64 = items.iter().filter_map(|r| r.score).sum();
        let score_count = items.iter().filter(|r| r.score.is_some()).count() as f64;
        let cost_sum: f64 = items.iter().filter_map(|r| r.cost_usd).sum();
        let cost_count = items.iter().filter(|r| r.cost_usd.is_some()).count() as f64;
        let latency_sum: f64 = items
            .iter()
            .filter_map(|r| r.latency_ms.map(|v| v as f64))
            .sum();
        let latency_count = items.iter().filter(|r| r.latency_ms.is_some()).count() as f64;
        let total_tokens = items.iter().filter_map(|r| r.tokens).sum();
        out.insert(
            variant.clone(),
            VariantSummary {
                variant,
                runs: items.len(),
                success_rate: if n > 0.0 { successes / n } else { 0.0 },
                mean_score: if score_count > 0.0 {
                    score_sum / score_count
                } else {
                    0.0
                },
                mean_cost_usd: if cost_count > 0.0 {
                    cost_sum / cost_count
                } else {
                    0.0
                },
                mean_latency_ms: if latency_count > 0.0 {
                    latency_sum / latency_count
                } else {
                    0.0
                },
                total_tokens,
            },
        );
    }
    out
}

pub fn report(db: &Db, id: u64) -> Result<ExperimentReport, String> {
    let experiment = get(db, id).ok_or_else(|| format!("experiment {id} not found"))?;
    let all_refs: Vec<&ExperimentRun> = experiment.runs.iter().collect();
    let train_refs: Vec<&ExperimentRun> = experiment.runs.iter().filter(|r| !r.holdout).collect();
    let holdout_refs: Vec<&ExperimentRun> = experiment.runs.iter().filter(|r| r.holdout).collect();
    let variant_map = summarize(&all_refs);
    let holdout_map = summarize(&holdout_refs);
    let variants: Vec<VariantSummary> = experiment
        .variants
        .iter()
        .map(|name| {
            variant_map
                .get(name)
                .cloned()
                .unwrap_or_else(|| VariantSummary {
                    variant: name.clone(),
                    runs: 0,
                    success_rate: 0.0,
                    mean_score: 0.0,
                    mean_cost_usd: 0.0,
                    mean_latency_ms: 0.0,
                    total_tokens: 0,
                })
        })
        .collect();
    let holdout: Vec<VariantSummary> = experiment
        .variants
        .iter()
        .filter_map(|name| holdout_map.get(name).cloned())
        .collect();
    let baseline = variants.first().cloned().unwrap_or(VariantSummary {
        variant: "baseline".into(),
        runs: 0,
        success_rate: 0.0,
        mean_score: 0.0,
        mean_cost_usd: 0.0,
        mean_latency_ms: 0.0,
        total_tokens: 0,
    });
    let comparisons: Vec<VariantComparison> = variants
        .iter()
        .skip(1)
        .map(|v| VariantComparison {
            variant: v.variant.clone(),
            baseline: baseline.variant.clone(),
            success_rate_delta: v.success_rate - baseline.success_rate,
            score_delta: v.mean_score - baseline.mean_score,
            cost_delta_usd: v.mean_cost_usd - baseline.mean_cost_usd,
        })
        .collect();
    let enough = variants.len() >= 2 && variants.iter().all(|v| v.runs >= 2);
    let recommendation = if !enough {
        "not_enough_runs"
    } else {
        let best = comparisons
            .iter()
            .max_by(|a, b| {
                (a.success_rate_delta, a.score_delta)
                    .partial_cmp(&(b.success_rate_delta, b.score_delta))
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .unwrap();
        if best.success_rate_delta < -0.05
            || (best.score_delta < -0.05 && best.cost_delta_usd >= 0.0)
        {
            "drop"
        } else if best.success_rate_delta >= 0.10 || best.score_delta >= 0.10 {
            "keep"
        } else {
            "revise"
        }
    };
    let _ = train_refs;
    Ok(ExperimentReport {
        experiment,
        variants,
        holdout,
        comparisons,
        recommendation: recommendation.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trial_registry_computes_paired_report_and_holdout() {
        let db = Db::open_in_memory().unwrap();
        let exp = create(
            &db,
            "verification gate".into(),
            "isolated review reduces failures".into(),
            vec!["baseline".into(), "verify".into()],
            Some("model-a".into()),
            Some("score".into()),
            true,
            Some(5.0),
        )
        .unwrap();
        for (variant, success, score) in [
            ("baseline", false, 0.2),
            ("baseline", false, 0.3),
            ("verify", true, 0.8),
            ("verify", true, 0.9),
        ] {
            add_run(
                &db,
                exp.id,
                ExperimentRun {
                    variant: variant.into(),
                    model: Some("model-a".into()),
                    holdout: variant == "verify",
                    success,
                    score: Some(score),
                    tokens: Some(100),
                    cost_usd: Some(0.01),
                    latency_ms: Some(50),
                    notes: None,
                    created_at: now_rfc3339(),
                },
            )
            .unwrap();
        }
        let report = report(&db, exp.id).unwrap();
        assert_eq!(report.recommendation, "keep");
        assert_eq!(report.variants.len(), 2);
        assert_eq!(report.holdout.len(), 1);
        assert!(report.comparisons[0].score_delta > 0.5);
    }

    #[test]
    fn assign_variant_balances_runs_and_rejects_non_running() {
        let db = Db::open_in_memory().unwrap();
        let exp = create(
            &db,
            "auto assign".into(),
            "".into(),
            vec!["baseline".into(), "variant".into()],
            Some("model-a".into()),
            None,
            false,
            None,
        )
        .unwrap();
        assert_eq!(
            assign_variant(&db, exp.id, None).unwrap(),
            ("baseline".into(), Some("model-a".into()))
        );
        add_run(
            &db,
            exp.id,
            ExperimentRun {
                variant: "baseline".into(),
                model: None,
                holdout: false,
                success: true,
                score: Some(1.0),
                tokens: None,
                cost_usd: None,
                latency_ms: None,
                notes: None,
                created_at: now_rfc3339(),
            },
        )
        .unwrap();
        assert_eq!(
            assign_variant(&db, exp.id, None).unwrap().0,
            "variant".to_string()
        );
        assert_eq!(
            assign_variant(&db, exp.id, Some("baseline")).unwrap().0,
            "baseline".to_string()
        );
        assert!(assign_variant(&db, exp.id, Some("unknown")).is_err());
        set_status(&db, exp.id, "completed").unwrap();
        assert!(assign_variant(&db, exp.id, None).is_err());
    }
}
