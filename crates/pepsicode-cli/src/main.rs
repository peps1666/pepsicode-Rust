//! Unified single-binary entrypoint for PepsiCode (Rust native core + TUI + WS server).
//!
//! Usage:
//! - `pepsicode`                              -> Launch full-screen `ratatui` TUI
//! - `pepsicode serve --port 8765`            -> Launch WebSocket JSON-RPC server
//! - `pepsicode --port 8765 --log-level INFO` -> Drop-in Electron `pepsicode-server.exe` contract
//! - `pepsicode run "<prompt>"`               -> Headless single-turn execution
//! - `pepsicode config check`                 -> Validate settings and print diagnostics
//! - `pepsicode sessions list`                -> List persisted sessions
//! - `pepsicode --self-test`                  -> Sidecar smoke check

use std::collections::BTreeMap;
use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::{Arc, Mutex};

use clap::{Parser, Subcommand};
use pepsicode_config::{
    ConfigPaths, format_config_diagnostic, load_runtime_config, validate_config,
};
use pepsicode_core::{
    AgentEvent, AgentTurnOptions, AutoApproveBackend, ContextManager, HookEngine,
    PermissionManager, ToolRegistry, run_agent_turn_stream,
};
use pepsicode_execution::{
    ExecutionJournal, ExecutionScope, FileSystemService, RequestBudget, execution_journal_dir,
};
use pepsicode_llm::{AnthropicConfig, AnthropicModelAdapter};
use pepsicode_protocol::{Envelope, Event, EventName};
use pepsicode_server::{ServerConfig, serve};
use pepsicode_session::SessionStore;
use serde_json::{Map, json};

#[derive(Debug, Parser)]
#[command(
    name = "pepsicode",
    version = env!("CARGO_PKG_VERSION"),
    about = "PepsiCode local coding agent (Rust native core + TUI + WS server)"
)]
struct Cli {
    /// Run built-in runtime self-check and exit 0 on success (Electron sidecar contract).
    #[arg(long)]
    self_test: bool,

    /// Drop-in server port flag (matches `pepsicode-server.exe --port <port>` launched by Electron).
    #[arg(long)]
    port: Option<u16>,

    /// Bind host when using top-level `--port`.
    #[arg(long, default_value = "127.0.0.1")]
    host: String,

    /// Accepted for Electron backend CLI parity (`--log-level INFO`).
    #[arg(long)]
    log_level: Option<String>,

    /// Working directory override.
    #[arg(long)]
    cwd: Option<PathBuf>,

    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Start the WebSocket JSON-RPC server for Electron desktop & QQ clients.
    Serve {
        #[arg(long, default_value = "127.0.0.1")]
        host: String,
        #[arg(long, default_value_t = 8765)]
        port: u16,
        #[arg(long)]
        log_level: Option<String>,
    },
    /// Run the ACP v1 JSON-RPC 2.0 server over stdin/stdout for IDE integration.
    Acp,
    /// Execute a single headless prompt in the current workspace.
    Run {
        /// Prompt text to execute.
        prompt: String,
    },
    /// Inspect and validate effective PepsiCode configuration.
    Config {
        #[command(subcommand)]
        action: ConfigAction,
    },
    /// Inspect persisted sessions from ~/.pepsi-code/sessions_index.json.
    Sessions {
        #[command(subcommand)]
        action: SessionsAction,
    },
}

#[derive(Debug, Subcommand)]
enum ConfigAction {
    /// Validate settings and print diagnostic summary.
    Check,
}

#[derive(Debug, Subcommand)]
enum SessionsAction {
    /// List persisted sessions sorted by most recently updated.
    List {
        /// Maximum number of sessions to show.
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
}

fn run_self_test() -> Result<(), String> {
    let mut ready_data = Map::new();
    ready_data.insert("version".into(), json!(env!("CARGO_PKG_VERSION")));
    let envelope = Envelope::Event(Event::new(EventName::ConnectionReady, ready_data));
    let encoded = serde_json::to_string(&envelope).map_err(|e| e.to_string())?;
    let _: Envelope = serde_json::from_str(&encoded).map_err(|e| e.to_string())?;

    let budget = RequestBudget::new(None, 200, 0).map_err(|e| e.to_string())?;
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    let scope = ExecutionScope::new(&cwd, Some(budget), None, None);
    scope.check_cancelled().map_err(|e| e.to_string())?;
    let registry = ToolRegistry::default();
    if registry.list_names().is_empty() {
        return Err("Tool registry is empty".into());
    }
    let _ = ExecutionJournal::new(std::env::temp_dir().join("pepsicode-self-test.jsonl"));
    println!(
        "pepsicode rust core self-test OK (v{}, tools={})",
        env!("CARGO_PKG_VERSION"),
        registry.list_names().len()
    );
    Ok(())
}

async fn run_headless(cwd: PathBuf, prompt: String) -> Result<(), String> {
    let paths = ConfigPaths::default_paths();
    let env_map: BTreeMap<String, String> = std::env::vars().collect();
    let cfg = load_runtime_config(&paths, &cwd, &env_map).map_err(|e| e.to_string())?;

    let acfg = AnthropicConfig::from_runtime_config(&cfg);
    let model = AnthropicModelAdapter::new(acfg).map_err(|e| e.to_string())?;

    let budget = RequestBudget::new(cfg.budget_limit_usd, cfg.model_request_limit, 0)
        .map_err(|e| e.to_string())?;
    let journal = Arc::new(ExecutionJournal::new(
        execution_journal_dir(&paths, &cwd).join("headless.jsonl"),
    ));
    let scope = ExecutionScope::new(&cwd, Some(budget), Some(journal), None);
    let fs_svc = FileSystemService::new(paths.clone());
    let permissions = PermissionManager::new(&cwd, Arc::new(AutoApproveBackend));
    let hooks = HookEngine::default();
    let mut ctx = ContextManager::new(paths);
    let registry = ToolRegistry::default();
    let todos = Mutex::new(Vec::new());
    let mut messages = Vec::new();

    run_agent_turn_stream(
        &model,
        &scope,
        &fs_svc,
        &permissions,
        &hooks,
        &mut ctx,
        &registry,
        &todos,
        &mut messages,
        &prompt,
        &AgentTurnOptions::default(),
        |ev| match ev {
            AgentEvent::MessageDelta(d) => {
                print!("{d}");
                let _ = std::io::stdout().flush();
            }
            AgentEvent::ToolCall { tool_name, .. } => {
                eprintln!("[tool] {tool_name}");
            }
            AgentEvent::TurnEnd { .. } => {
                println!();
            }
            _ => {}
        },
    )
    .await
    .map_err(|e| e.to_string())?;
    Ok(())
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();

    if cli.self_test {
        return match run_self_test() {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("Self-test failed: {err}");
                ExitCode::FAILURE
            }
        };
    }

    let cwd = cli
        .cwd
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));

    // Drop-in Electron sidecar mode (`pepsicode-server.exe --port <port> --log-level INFO`)
    if let Some(port) = cli.port {
        return match ServerConfig::from_env(cli.host, port) {
            Ok(mut cfg) => {
                cfg.default_cwd = cwd;
                match serve(cfg).await {
                    Ok(()) => ExitCode::SUCCESS,
                    Err(e) => {
                        eprintln!("Server error: {e}");
                        ExitCode::FAILURE
                    }
                }
            }
            Err(e) => {
                eprintln!("Server config error: {e}");
                ExitCode::FAILURE
            }
        };
    }

    let paths = ConfigPaths::default_paths();
    let env_map: BTreeMap<String, String> = std::env::vars().collect();

    match cli.command {
        Some(Commands::Serve { host, port, .. }) => match ServerConfig::from_env(host, port) {
            Ok(mut cfg) => {
                cfg.default_cwd = cwd;
                match serve(cfg).await {
                    Ok(()) => ExitCode::SUCCESS,
                    Err(e) => {
                        eprintln!("Server error: {e}");
                        ExitCode::FAILURE
                    }
                }
            }
            Err(e) => {
                eprintln!("Server config error: {e}");
                ExitCode::FAILURE
            }
        },
        Some(Commands::Acp) => match pepsicode_server::acp::run_acp_stdio(cwd).await {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("ACP error: {e}");
                ExitCode::FAILURE
            }
        },
        Some(Commands::Run { prompt }) => match run_headless(cwd, prompt).await {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("Run failed: {e}");
                ExitCode::FAILURE
            }
        },
        Some(Commands::Config {
            action: ConfigAction::Check,
        }) => {
            println!("{}", format_config_diagnostic(&paths, &cwd, &env_map));
            let (ok, _) = validate_config(&paths, &cwd, &env_map);
            if ok {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            }
        }
        Some(Commands::Sessions {
            action: SessionsAction::List { limit },
        }) => {
            let store = SessionStore::new(paths);
            let sessions = store.list_sessions();
            if sessions.is_empty() {
                println!("No persisted sessions found.");
            } else {
                for meta in sessions.into_iter().take(limit) {
                    let preview = if meta.first_message.is_empty() {
                        "(empty)"
                    } else {
                        meta.first_message.as_str()
                    };
                    println!(
                        "{}  msgs={:<4}  ws={}  {}",
                        &meta.session_id[..meta.session_id.len().min(12)],
                        meta.message_count,
                        meta.workspace,
                        preview
                    );
                }
            }
            ExitCode::SUCCESS
        }
        None => match pepsicode_tui::run_tui(cwd).await {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("TUI error: {e}");
                ExitCode::FAILURE
            }
        },
    }
}
