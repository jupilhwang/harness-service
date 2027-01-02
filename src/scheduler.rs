use std::sync::Arc;
use std::time::Duration;

use tokio::process::Command;

use crate::engine;
use crate::state::AppState;

/// Periodic maintenance: promote pending learnings, notify due reviews,
/// consolidate openkb memory and sync Claude skill symlinks.
pub fn spawn_scheduler(state: Arc<AppState>) {
    let configured = state.config.scheduler_interval_secs;
    // interval=0 disables the fast improvement cadence but keeps maintenance
    // (review/verify/retention/quarantine) alive on a conservative default.
    let interval = if configured == 0 { 300 } else { configured };
    tokio::spawn(async move {
        // Run shortly after startup, then keep the configured cadence. This
        // avoids missing all periodic improvement when the service restarts
        // more often than the full interval.
        let first_delay = Duration::from_secs(interval.min(60).max(1));
        tokio::time::sleep(first_delay).await;
        loop {
            if state.config.auto_improve {
                if let Err(err) = engine::run_improve(&state, true).await {
                    tracing::warn!("[scheduler] improve failed: {err}");
                }
                match crate::mining::run(
                    &state,
                    true,
                    state.config.features.failure_min_occurrences.max(1),
                    20,
                ) {
                    Ok(report) if !report.drafts.is_empty() || report.skipped > 0 => {
                        tracing::info!(
                            "[scheduler] mining drafts={:?} skipped={}",
                            report.drafts,
                            report.skipped
                        );
                    }
                    Ok(_) => {}
                    Err(err) => tracing::warn!("[scheduler] mining failed: {err}"),
                }
            }
            engine::notify_due_reviews(&state).await;
            let verified = engine::auto_verify_due(&state).await;
            if verified.checked > 0 || !verified.errors.is_empty() {
                tracing::info!(
                    "[scheduler] auto-verify checked={} confirmed={} refuted={} skipped={} errors={:?}",
                    verified.checked,
                    verified.confirmed.len(),
                    verified.refuted.len(),
                    verified.skipped,
                    verified.errors
                );
            }
            consolidate(&state).await;
            if let Ok(q) = crate::registry::quarantine_invalid(&state.db, &state.config) {
                if !q.is_empty() {
                    tracing::info!("[scheduler] quarantined skills: {:?}", q);
                }
            }
            sync_claude_skills(&state).await;
            crate::vault::maybe_refresh_upnote(&state).await;
            crate::vault::maybe_run_vault_lint(&state).await;
            let resumed = state.gateway.resume_due_jobs();
            if resumed > 0 {
                tracing::info!("[scheduler] resumed {resumed} due durable jobs");
            }
            let now_epoch = chrono::Utc::now().timestamp().max(0) as u64;
            if let Ok(n) = state.db.purge_expired_recall_cache(now_epoch) {
                if n > 0 {
                    tracing::info!("[scheduler] purged {n} expired recall cache entries");
                }
            }
            let cutoff = (chrono::Utc::now()
                - chrono::Duration::days(state.config.features.maintenance_retention_days as i64))
            .to_rfc3339();
            if let Ok(n) = state.db.purge_old_logs(&cutoff) {
                if n > 0 {
                    tracing::info!("[scheduler] pruned {n} old log rows");
                }
            }
            let pruned_outputs = crate::offload::purge_old_outputs(
                &state.config.features.offload_dir,
                state.config.features.maintenance_retention_days,
            );
            if pruned_outputs > 0 {
                tracing::info!("[scheduler] pruned {pruned_outputs} old output files");
            }
            let _ = state
                .db
                .kv_set("scheduler:last_run", &crate::db::now_rfc3339());
            tokio::time::sleep(Duration::from_secs(interval)).await;
        }
    });
}

async fn consolidate(state: &AppState) {
    let fut = Command::new(&state.config.openkb_bin)
        .args(["memory", "consolidate", "--json"])
        .kill_on_drop(true)
        .output();
    match tokio::time::timeout(Duration::from_secs(120), fut).await {
        Ok(Ok(out)) if out.status.success() => {}
        Ok(Ok(out)) => tracing::warn!(
            "[scheduler] openkb consolidate failed: {}",
            String::from_utf8_lossy(&out.stderr)
        ),
        Ok(Err(err)) => tracing::warn!("[scheduler] openkb consolidate spawn failed: {err}"),
        Err(_) => tracing::warn!("[scheduler] openkb consolidate timed out"),
    }
}

async fn sync_claude_skills(state: &AppState) {
    let script = state
        .config
        .agents_dir
        .join("bin")
        .join("sync-claude-skills.sh");
    if !script.exists() {
        return;
    }
    let fut = Command::new(&script).kill_on_drop(true).output();
    match tokio::time::timeout(Duration::from_secs(60), fut).await {
        Ok(Ok(out)) if out.status.success() => {}
        Ok(Ok(out)) => tracing::warn!(
            "[scheduler] skill sync failed: {}",
            String::from_utf8_lossy(&out.stderr)
        ),
        Ok(Err(err)) => tracing::warn!("[scheduler] skill sync spawn failed: {err}"),
        Err(_) => tracing::warn!("[scheduler] skill sync timed out"),
    }
}
