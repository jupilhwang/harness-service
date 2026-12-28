use std::sync::Arc;

use crate::config::Config;
use crate::db::Db;
use crate::gateway::Gateway;
use crate::notify::TelegramClient;
use crate::openkb::OpenKb;

pub struct AppState {
    pub config: Config,
    pub db: Db,
    pub openkb: Arc<dyn OpenKb>,
    pub gateway: Arc<Gateway>,
    pub telegram: Option<Arc<TelegramClient>>,
    pub started_at: chrono::DateTime<chrono::Utc>,
}

pub fn build_state(config: Config, openkb: Arc<dyn OpenKb>) -> Result<Arc<AppState>, String> {
    let db = Db::open(&config.state_db).map_err(|e| format!("state db open failed: {e}"))?;
    let telegram = config
        .telegram_token
        .clone()
        .filter(|t| !t.trim().is_empty())
        .map(|t| Arc::new(TelegramClient::new(t)));
    let gateway = Arc::new(Gateway::new(
        config.clone(),
        db.clone(),
        telegram.clone(),
        openkb.clone(),
    ));
    Ok(Arc::new(AppState {
        config,
        db,
        openkb,
        gateway,
        telegram,
        started_at: chrono::Utc::now(),
    }))
}
