use std::path::PathBuf;

#[derive(Clone, Debug)]
pub struct Config {
    pub bind: String,
    pub state_db: PathBuf,
    pub agents_dir: PathBuf,
    pub openkb_bin: String,
    pub openkb_mcp_url: String,
    pub opencode_bin: String,
    pub claude_bin: String,
    pub api_token: Option<String>,
    pub llm_base_url: Option<String>,
    pub llm_model: Option<String>,
    pub llm_api_key: Option<String>,
    pub telegram_token: Option<String>,
    pub telegram_allowlist: Vec<i64>,
    pub telegram_chat_id: Option<i64>,
    pub compute_runtime: String,
    pub compute_image: Option<String>,
    pub compute_network: String,
    pub workspace_roots: Vec<PathBuf>,
    pub max_concurrency: usize,
    pub job_timeout_secs: u64,
    pub min_errors: usize,
    pub min_skills: usize,
    pub auto_improve: bool,
    pub scheduler_interval_secs: u64,
}

fn env_nonempty(key: &str) -> Option<String> {
    std::env::var(key).ok().filter(|v| !v.trim().is_empty())
}

fn home_dir() -> PathBuf {
    env_nonempty("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

impl Config {
    pub fn from_env() -> Self {
        let home = home_dir();
        let agents_dir = env_nonempty("HARNESS_AGENTS_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".agents"));
        let state_db = env_nonempty("HARNESS_STATE_DB")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".local/state/harness-service/state.sqlite3"));
        let telegram_allowlist = env_nonempty("HARNESS_TELEGRAM_ALLOWLIST")
            .map(|v| {
                v.split(',')
                    .filter_map(|s| s.trim().parse::<i64>().ok())
                    .collect()
            })
            .unwrap_or_default();
        let workspace_roots = env_nonempty("HARNESS_WORKSPACE_ROOTS")
            .map(|v| v.split(':').map(PathBuf::from).collect())
            .unwrap_or_default();
        Self {
            bind: env_nonempty("HARNESS_BIND").unwrap_or_else(|| "127.0.0.1:7788".to_string()),
            state_db,
            agents_dir,
            openkb_bin: env_nonempty("HARNESS_OPENKB_BIN").unwrap_or_else(|| "openkb".to_string()),
            openkb_mcp_url: env_nonempty("HARNESS_OPENKB_MCP_URL")
                .unwrap_or_else(|| "http://127.0.0.1:7777/mcp".to_string()),
            opencode_bin: env_nonempty("HARNESS_OPENCODE_BIN")
                .unwrap_or_else(|| "opencode".to_string()),
            claude_bin: env_nonempty("HARNESS_CLAUDE_BIN").unwrap_or_else(|| "claude".to_string()),
            api_token: env_nonempty("HARNESS_API_TOKEN"),
            llm_base_url: env_nonempty("HARNESS_LLM_BASE_URL"),
            llm_model: env_nonempty("HARNESS_LLM_MODEL"),
            llm_api_key: env_nonempty("HARNESS_LLM_API_KEY"),
            telegram_token: env_nonempty("HARNESS_TELEGRAM_TOKEN"),
            telegram_allowlist,
            telegram_chat_id: env_nonempty("HARNESS_TELEGRAM_CHAT_ID")
                .and_then(|v| v.parse::<i64>().ok()),
            compute_runtime: env_nonempty("HARNESS_COMPUTE_RUNTIME")
                .unwrap_or_else(|| "docker".to_string()),
            compute_image: env_nonempty("HARNESS_COMPUTE_IMAGE"),
            compute_network: env_nonempty("HARNESS_COMPUTE_NETWORK")
                .unwrap_or_else(|| "none".to_string()),
            workspace_roots,
            max_concurrency: env_nonempty("HARNESS_MAX_CONCURRENCY")
                .and_then(|v| v.parse().ok())
                .unwrap_or(2)
                .max(1),
            job_timeout_secs: env_nonempty("HARNESS_JOB_TIMEOUT_SECS")
                .and_then(|v| v.parse().ok())
                .unwrap_or(300)
                .max(1),
            min_errors: env_nonempty("HARNESS_MIN_ERRORS")
                .and_then(|v| v.parse().ok())
                .unwrap_or(2)
                .max(1),
            min_skills: env_nonempty("HARNESS_MIN_SKILLS")
                .and_then(|v| v.parse().ok())
                .unwrap_or(3)
                .max(1),
            auto_improve: env_nonempty("HARNESS_AUTO_IMPROVE")
                .map(|v| v != "0" && !v.eq_ignore_ascii_case("false"))
                .unwrap_or(true),
            scheduler_interval_secs: env_nonempty("HARNESS_SCHEDULER_INTERVAL_SECS")
                .and_then(|v| v.parse().ok())
                .unwrap_or(3600),
        }
    }

    pub fn rules_file(&self) -> PathBuf {
        self.agents_dir.join("AGENTS.md")
    }

    pub fn skills_dir(&self) -> PathBuf {
        self.agents_dir.join("skills")
    }
}
