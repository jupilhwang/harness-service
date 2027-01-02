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
    pub recall_max_chars: usize,
    pub recall_max_block_chars: usize,
    pub recall_max_blocks: usize,
    pub recall_max_section_blocks: usize,
    pub openkb_memory_db: PathBuf,
    pub openkb_doc_db: PathBuf,
    pub vault_lint_interval_secs: u64,
    pub upnote_refresh_interval_secs: u64,
    pub note_writeback_dir: PathBuf,
    pub vault_tag_schema: Vec<String>,
    pub vault_relation_schema: Vec<String>,
    pub features: FeatureConfig,
}

#[derive(Clone, Debug)]
pub struct FeatureConfig {
    pub collector_root: std::path::PathBuf,
    pub plugins_dir: std::path::PathBuf,
    pub approval_policy_json: String,
    pub default_max_attempts: u32,
    pub retry_backoff_secs: u64,
    pub recall_cache_ttl_secs: u64,
    pub maintenance_retention_days: u64,
    pub revoked_skills: Vec<String>,
    pub offload_dir: PathBuf,
    pub offload_threshold_chars: usize,
    pub verification_max_rounds: u32,
    pub failure_min_occurrences: usize,
}

impl FeatureConfig {
    pub fn for_dir(dir: &std::path::Path) -> Self {
        Self {
            collector_root: dir.join("vfs"),
            plugins_dir: dir.join("plugins"),
            approval_policy_json: "[]".to_string(),
            default_max_attempts: 3,
            retry_backoff_secs: 30,
            recall_cache_ttl_secs: 300,
            maintenance_retention_days: 30,
            revoked_skills: Vec::new(),
            offload_dir: dir.join("outputs"),
            offload_threshold_chars: 16_000,
            verification_max_rounds: 1,
            failure_min_occurrences: 2,
        }
    }

    fn from_env(home: &std::path::Path, agents_dir: &std::path::Path) -> Self {
        let split_list = |raw: Option<String>| -> Vec<String> {
            raw.unwrap_or_default()
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        };
        Self {
            collector_root: env_nonempty("HARNESS_COLLECTOR_ROOT")
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| home.join(".cache/openkb/vfs")),
            plugins_dir: env_nonempty("HARNESS_PLUGINS_DIR")
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| agents_dir.join("plugins")),
            approval_policy_json: env_nonempty("HARNESS_APPROVAL_POLICY_JSON")
                .unwrap_or_else(|| "[]".to_string()),
            default_max_attempts: env_parse("HARNESS_DEFAULT_MAX_ATTEMPTS", 3u32).max(1),
            retry_backoff_secs: env_parse("HARNESS_RETRY_BACKOFF_SECS", 30u64),
            recall_cache_ttl_secs: env_parse("HARNESS_RECALL_CACHE_TTL_SECS", 300u64),
            maintenance_retention_days: env_parse("HARNESS_MAINTENANCE_RETENTION_DAYS", 30u64),
            revoked_skills: split_list(env_nonempty("HARNESS_REVOKED_SKILLS")),
            offload_dir: env_nonempty("HARNESS_OFFLOAD_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join(".local/state/harness-service/outputs")),
            offload_threshold_chars: env_parse("HARNESS_OFFLOAD_THRESHOLD_CHARS", 16_000usize)
                .max(256),
            verification_max_rounds: env_parse("HARNESS_VERIFICATION_MAX_ROUNDS", 1u32).min(3),
            failure_min_occurrences: env_parse("HARNESS_FAILURE_MIN_OCCURRENCES", 2usize).max(1),
        }
    }
}

fn env_parse<T: std::str::FromStr>(key: &str, default: T) -> T {
    env_nonempty(key)
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

fn env_nonempty(key: &str) -> Option<String> {
    std::env::var(key).ok().filter(|v| !v.trim().is_empty())
}

fn home_dir() -> PathBuf {
    env_nonempty("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

fn parse_dotenv(content: &str) -> Vec<(String, String)> {
    content
        .lines()
        .filter_map(|line| {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                return None;
            }
            let (key, val) = line.split_once('=')?;
            let val = val.trim();
            let val = if (val.starts_with('"') && val.ends_with('"') && val.len() >= 2)
                || (val.starts_with('\'') && val.ends_with('\'') && val.len() >= 2)
            {
                &val[1..val.len() - 1]
            } else {
                val
            };
            Some((key.trim().to_string(), val.to_string()))
        })
        .collect()
}

fn dotenv_telegram_token(dotenv: &[(String, String)]) -> Option<String> {
    // .env의 telegram_bot이 봇 사용자명(@ 유무 허용)일 때만 그 파일의 api_token을 BotFather 토큰으로 간주한다.
    let has_bot_handle = dotenv.iter().any(|(k, v)| {
        if k != "telegram_bot" {
            return false;
        }
        let handle = v.trim().trim_start_matches('@');
        let mut chars = handle.chars();
        chars.next().is_some_and(|c| c.is_ascii_alphabetic())
            && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
    });
    if !has_bot_handle {
        return None;
    }
    dotenv
        .iter()
        .find(|(k, _)| k == "api_token")
        .map(|(_, v)| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

fn dotenv_vars() -> Vec<(String, String)> {
    let path = env_nonempty("HARNESS_DOTENV")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(".env"));
    std::fs::read_to_string(path)
        .map(|s| parse_dotenv(&s))
        .unwrap_or_default()
}

fn split_schema(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

fn default_tag_schema() -> Vec<String> {
    [
        "error-pattern*",
        "auto-rule",
        "user-preference",
        "protected",
        "pinned",
        "skill-draft*",
        "auto-generated",
        "reasoning-trace",
        "event-log",
        "analysis",
        "handoff",
        "snapshot",
        "onboarding",
        "error-event",
        "auto-captured",
        "project/*",
        "concept/*",
        "decision/*",
        "meta/*",
        "rule/*",
        "doc/*",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

fn default_relation_schema() -> Vec<String> {
    [
        "evidenced_by",
        "derived_from",
        "applies_to",
        "prevents",
        "supersedes",
        "related",
        "references",
        "links_to",
        "mentions",
        "possible_duplicate",
        "not_duplicate",
        "superseded_by",
        "pending_reference",
        "merged_from",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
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
            .unwrap_or_else(|| {
                // Avoid defaulting to the entire home directory. Prefer the
                // conventional ~/works roots; otherwise fail closed (empty).
                let works = home.join("works");
                if works.is_dir() {
                    vec![works]
                } else {
                    Vec::new()
                }
            });
        let dotenv = dotenv_vars();
        let telegram_token =
            env_nonempty("HARNESS_TELEGRAM_TOKEN").or_else(|| dotenv_telegram_token(&dotenv));
        Self {
            bind: env_nonempty("HARNESS_BIND").unwrap_or_else(|| "127.0.0.1:7788".to_string()),
            state_db,
            agents_dir: agents_dir.clone(),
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
            telegram_token,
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
            recall_max_chars: env_nonempty("HARNESS_RECALL_MAX_CHARS")
                .and_then(|v| v.parse().ok())
                .unwrap_or(32000)
                .max(1),
            recall_max_block_chars: env_nonempty("HARNESS_RECALL_MAX_BLOCK_CHARS")
                .and_then(|v| v.parse().ok())
                .unwrap_or(2000)
                .max(1),
            recall_max_blocks: env_nonempty("HARNESS_RECALL_MAX_BLOCKS")
                .and_then(|v| v.parse().ok())
                .unwrap_or(24)
                .max(1),
            recall_max_section_blocks: env_nonempty("HARNESS_RECALL_MAX_SECTION_BLOCKS")
                .and_then(|v| v.parse().ok())
                .unwrap_or(8)
                .max(1),
            openkb_memory_db: env_nonempty("HARNESS_OPENKB_MEMORY_DB")
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join(".cache/openkb/memory.sqlite")),
            openkb_doc_db: env_nonempty("HARNESS_OPENKB_DOC_DB")
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join(".cache/openkb/index.sqlite")),
            vault_lint_interval_secs: env_nonempty("HARNESS_VAULT_LINT_INTERVAL_SECS")
                .and_then(|v| v.parse().ok())
                .unwrap_or(604800),
            upnote_refresh_interval_secs: env_nonempty("HARNESS_UPNOTE_REFRESH_INTERVAL_SECS")
                .and_then(|v| v.parse().ok())
                .unwrap_or(3600),
            note_writeback_dir: env_nonempty("HARNESS_NOTE_WRITEBACK_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join(".cache/openkb/vfs/resources/notes")),
            vault_tag_schema: env_nonempty("HARNESS_VAULT_TAG_SCHEMA")
                .map(|v| split_schema(&v))
                .unwrap_or_else(default_tag_schema),
            vault_relation_schema: env_nonempty("HARNESS_VAULT_RELATION_SCHEMA")
                .map(|v| split_schema(&v))
                .unwrap_or_else(default_relation_schema),
            features: FeatureConfig::from_env(&home, &agents_dir),
        }
    }

    /// Refuse to expose the unauthenticated API on a non-loopback address.
    pub fn ensure_bind_safe(&self) -> Result<(), String> {
        let host = self
            .bind
            .rsplit_once(':')
            .map(|(h, _)| h.trim().trim_matches(|c| c == '[' || c == ']'))
            .unwrap_or("");
        let loopback = matches!(host, "localhost" | "::1") || host.starts_with("127.");
        if !loopback && self.api_token.as_deref().unwrap_or("").trim().is_empty() {
            return Err(format!(
                "refusing non-loopback bind '{}' without HARNESS_API_TOKEN",
                self.bind
            ));
        }
        Ok(())
    }

    pub fn rules_file(&self) -> PathBuf {
        self.agents_dir.join("AGENTS.md")
    }

    pub fn skills_dir(&self) -> PathBuf {
        self.agents_dir.join("skills")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_dotenv_handles_quotes_and_comments() {
        let vars = parse_dotenv(
            "# comment\ntelegram_bot=\"@OpenCodeJhwangBot\"\napi_token='123:abc'\nEMPTY=\nBAD_LINE\n",
        );
        assert!(vars.contains(&("telegram_bot".into(), "@OpenCodeJhwangBot".into())));
        assert!(vars.contains(&("api_token".into(), "123:abc".into())));
        assert!(vars.contains(&("EMPTY".into(), String::new())));
        assert_eq!(vars.len(), 3);
    }

    #[test]
    fn dotenv_telegram_token_requires_valid_bot_username() {
        let bare = parse_dotenv("telegram_bot=OpenCodeJhwangBot\napi_token=123:abc\n");
        assert_eq!(dotenv_telegram_token(&bare).as_deref(), Some("123:abc"));
        let no_handle = parse_dotenv("api_token=123:abc\n");
        assert_eq!(dotenv_telegram_token(&no_handle), None);
        let numeric = parse_dotenv("telegram_bot=12345\napi_token=123:abc\n");
        assert_eq!(dotenv_telegram_token(&numeric), None);
    }
}
