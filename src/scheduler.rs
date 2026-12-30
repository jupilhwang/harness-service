use std::sync::Arc;
use std::time::Duration;

use tokio::process::Command;

use crate::engine;
use crate::state::AppState;

/// Periodic maintenance: promote pending learnings, notify due reviews,
/// consolidate openkb memory and sync Claude skill symlinks.
pub fn spawn_scheduler(state: Arc<AppState>) {
    let interval = state.config.scheduler_interval_secs;
    if interval == 0 {
        return;
    }
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(interval));
        // skip the immediate tick
        ticker.tick().await;
        loop {
            ticker.tick().await;
            if let Err(err) = engine::run_improve(&state, true).await {
                tracing::warn!("[scheduler] improve failed: {err}");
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
            sync_claude_skills(&state).await;
            crate::vault::maybe_refresh_upnote(&state).await;
            crate::vault::maybe_run_vault_lint(&state).await;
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
    let script = state.config.agents_dir.join("bin").join("sync-claude-skills.sh");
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
