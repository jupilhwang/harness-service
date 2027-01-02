use std::sync::Arc;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use serde_json::Value;
use tracing_subscriber::EnvFilter;

use harness_service::api::build_router;
use harness_service::config::Config;
use harness_service::openkb::CliOpenKb;
use harness_service::state::build_state;
use harness_service::{scheduler, telegram};

#[derive(Parser)]
#[command(
    name = "harness-service",
    version,
    about = "Self-improvement harness and execution gateway"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Run the HTTP service, Telegram bot and scheduler
    Serve,
    /// Query service status
    Status,
    /// Run improvement (dry-run by default)
    Improve {
        #[arg(long)]
        apply: bool,
    },
    /// List verification reviews
    Review {
        #[arg(long)]
        due: bool,
    },
    /// Check openkb and service health
    Doctor,
}

fn base_url(cfg: &Config) -> String {
    if let Ok(url) = std::env::var("HARNESS_BASE_URL") {
        if !url.trim().is_empty() {
            return url;
        }
    }
    let addr = cfg.bind.replace("0.0.0.0", "127.0.0.1");
    format!("http://{addr}")
}

fn client_with_auth(cfg: &Config) -> reqwest::Client {
    let mut headers = reqwest::header::HeaderMap::new();
    if let Some(token) = cfg.api_token.as_deref() {
        if let Ok(val) = reqwest::header::HeaderValue::from_str(&format!("Bearer {token}")) {
            headers.insert(reqwest::header::AUTHORIZATION, val);
        }
    }
    reqwest::Client::builder()
        .default_headers(headers)
        .build()
        .unwrap_or_else(|_| reqwest::Client::new())
}

async fn print_json_response(resp: reqwest::Response) -> Result<()> {
    let status = resp.status();
    let text = resp.text().await?;
    let value: Value = serde_json::from_str(&text).unwrap_or(Value::String(text));
    println!("{}", serde_json::to_string_pretty(&value)?);
    if !status.is_success() {
        anyhow::bail!("request failed with status {status}");
    }
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    let cfg = Config::from_env();

    match cli.command.unwrap_or(Command::Serve) {
        Command::Serve => {
            let filter = std::env::var("RUST_LOG")
                .unwrap_or_else(|_| "info,harness_service=info".to_string());
            let _ = tracing_subscriber::fmt()
                .with_env_filter(EnvFilter::new(filter))
                .try_init();
            cfg.ensure_bind_safe().map_err(|e| anyhow::anyhow!(e))?;
            let openkb = Arc::new(CliOpenKb::new(cfg.openkb_bin.clone()));
            let state = build_state(cfg.clone(), openkb).map_err(|e| anyhow::anyhow!(e))?;
            let app = build_router(state.clone());
            let listener = tokio::net::TcpListener::bind(&cfg.bind)
                .await
                .with_context(|| format!("failed to bind {}", cfg.bind))?;
            tracing::info!("harness-service listening on {}", cfg.bind);
            let recovered = state.gateway.recover_unfinished_telegram_jobs();
            if recovered > 0 {
                tracing::info!("recovered {recovered} queued Telegram jobs");
            }
            telegram::spawn_poller(state.clone());
            scheduler::spawn_scheduler(state.clone());
            axum::serve(listener, app).await?;
        }
        Command::Status => {
            let resp = client_with_auth(&cfg)
                .get(format!("{}/v1/status", base_url(&cfg)))
                .send()
                .await?;
            print_json_response(resp).await?;
        }
        Command::Improve { apply } => {
            let resp = client_with_auth(&cfg)
                .post(format!("{}/v1/improve", base_url(&cfg)))
                .json(&serde_json::json!({ "apply": apply }))
                .send()
                .await?;
            print_json_response(resp).await?;
        }
        Command::Review { due } => {
            let filter = if due { "due" } else { "all" };
            let resp = client_with_auth(&cfg)
                .get(format!("{}/v1/reviews?filter={filter}", base_url(&cfg)))
                .send()
                .await?;
            print_json_response(resp).await?;
        }
        Command::Doctor => {
            let output = tokio::process::Command::new(&cfg.openkb_bin)
                .args(["doctor", "--json"])
                .output()
                .await;
            match output {
                Ok(out) => {
                    let text = String::from_utf8_lossy(&out.stdout);
                    println!("openkb doctor:\n{}", text.trim());
                    if !out.status.success() {
                        println!("stderr: {}", String::from_utf8_lossy(&out.stderr));
                    }
                }
                Err(err) => println!("openkb doctor failed to run: {err}"),
            }
            match client_with_auth(&cfg)
                .get(format!("{}/v1/status", base_url(&cfg)))
                .send()
                .await
            {
                Ok(resp) => {
                    println!("\nharness status:");
                    print_json_response(resp).await?;
                }
                Err(err) => {
                    println!("\nharness service unavailable: {err}");
                    anyhow::bail!("service unavailable");
                }
            }
        }
    }
    Ok(())
}
