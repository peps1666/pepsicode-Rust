//! Configuration loading, merging, validation, and atomic JSON persistence.
//!
//! Matches the exact precedence and validation rules in `pepsicode/config.py`:
//! `pepsicode settings.json > project .mcp.json > global mcp.json > claude settings.json`,
//! with environment variable overrides on top.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON parse error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("{0}")]
    Validation(String),
    #[error("{0}")]
    MissingConfig(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProcessSandboxMode {
    #[serde(rename = "danger-full-access")]
    DangerFullAccess,
    #[serde(rename = "workspace-write")]
    WorkspaceWrite,
    #[serde(rename = "read-only")]
    ReadOnly,
}

impl ProcessSandboxMode {
    pub fn parse(raw: &str) -> Result<Self, ConfigError> {
        match raw {
            "danger-full-access" => Ok(Self::DangerFullAccess),
            "workspace-write" => Ok(Self::WorkspaceWrite),
            "read-only" => Ok(Self::ReadOnly),
            _ => Err(ConfigError::Validation(
                "processSandboxMode must be danger-full-access, workspace-write, or read-only"
                    .into(),
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GithubConnectorSettings {
    pub enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub poll_interval_seconds: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token_env: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ServiceSettings {
    pub port: u16,
    #[serde(default)]
    pub connectors: BTreeMap<String, GithubConnectorSettings>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrchestrationSettings {
    pub enabled: bool,
    pub execution_mode: String,
    pub worker_isolation: String,
    pub max_repair_attempts: u32,
    pub max_concurrent_workers: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_total_active_workers: Option<u32>,
    pub max_queued_work_items: u32,
    pub max_active_work_items_per_run: u32,
    pub max_auto_retries: u32,
    pub max_coordinator_activations: u32,
    pub event_batch_limit: u32,
    pub event_context_chars: u32,
    pub event_debounce_ms: f64,
    pub event_max_delay_ms: f64,
    pub coordinator_reserve_requests: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub environment_retention_seconds: Option<u32>,
    pub worker_timeout_seconds: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthType {
    Bearer,
    ApiKey,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderProfile {
    pub provider: String,
    pub provider_name: String,
    pub auth_type: AuthType,
    pub base_url: String,
    pub api_key: Option<String>,
    pub auth_token: Option<String>,
    pub model: String,
    pub reasoning_effort: String,
    pub max_output_tokens: Option<u32>,
    pub fallback_model: Option<String>,
    pub prompt_caching: bool,
    pub model_source: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeConfig {
    pub provider: Option<String>,
    pub provider_name: Option<String>,
    pub auth_type: AuthType,
    pub providers: BTreeMap<String, ProviderProfile>,
    pub model: String,
    pub model_source: String,
    pub reasoning_effort: String,
    pub fallback_model: Option<String>,
    pub base_url: String,
    pub auth_token: Option<String>,
    pub api_key: Option<String>,
    pub max_output_tokens: Option<u32>,
    pub governance: bool,
    pub mcp_servers: Map<String, Value>,
    pub budget_limit_usd: Option<f64>,
    pub model_request_limit: u32,
    pub subagent_request_limit: Option<u32>,
    pub task_timeout: Option<f64>,
    pub process_sandbox_mode: ProcessSandboxMode,
    pub max_iterations: u32,
    pub verifier_enabled: bool,
    pub verification_mode: String,
    pub orchestration: OrchestrationSettings,
    pub service: ServiceSettings,
    pub prompt_caching: bool,
    pub source_summary: String,
}

#[derive(Debug, Clone)]
pub struct ConfigPaths {
    pub pepsi_code_dir: PathBuf,
    pub claude_settings_path: PathBuf,
}

impl ConfigPaths {
    pub fn default_paths() -> Self {
        let home = home_dir().unwrap_or_else(|| PathBuf::from("."));
        Self {
            pepsi_code_dir: home.join(".pepsi-code"),
            claude_settings_path: home.join(".claude").join("settings.json"),
        }
    }

    pub fn from_home(home: impl Into<PathBuf>) -> Self {
        let home = home.into();
        Self {
            pepsi_code_dir: home.join(".pepsi-code"),
            claude_settings_path: home.join(".claude").join("settings.json"),
        }
    }

    pub fn settings_path(&self) -> PathBuf {
        self.pepsi_code_dir.join("settings.json")
    }

    pub fn history_path(&self) -> PathBuf {
        self.pepsi_code_dir.join("history.json")
    }

    pub fn permissions_path(&self) -> PathBuf {
        self.pepsi_code_dir.join("permissions.json")
    }

    pub fn mcp_path(&self) -> PathBuf {
        self.pepsi_code_dir.join("mcp.json")
    }

    pub fn mcp_tokens_path(&self) -> PathBuf {
        self.pepsi_code_dir.join("mcp-tokens.json")
    }

    pub fn sessions_dir(&self) -> PathBuf {
        self.pepsi_code_dir.join("sessions")
    }

    pub fn sessions_index_path(&self) -> PathBuf {
        self.pepsi_code_dir.join("sessions_index.json")
    }

    pub fn executions_dir(&self) -> PathBuf {
        self.pepsi_code_dir.join("executions")
    }
}

pub fn home_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        if let Some(p) = std::env::var_os("USERPROFILE")
            && !p.is_empty()
        {
            return Some(PathBuf::from(p));
        }
        if let (Some(drive), Some(path)) =
            (std::env::var_os("HOMEDRIVE"), std::env::var_os("HOMEPATH"))
        {
            let mut full = PathBuf::from(drive);
            full.push(path);
            return Some(full);
        }
        std::env::var_os("HOME").map(PathBuf::from)
    }
    #[cfg(not(windows))]
    {
        std::env::var_os("HOME").map(PathBuf::from)
    }
}

pub fn project_mcp_path(cwd: &Path) -> PathBuf {
    cwd.join(".mcp.json")
}

/// Atomically write text to a file via sibling temporary file + `sync_all` + rename/replace.
pub fn atomic_write_bytes(path: &Path, data: &[u8], fsync: bool) -> Result<(), std::io::Error> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("pepsicode");
    let pid = std::process::id();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp_path = path.with_file_name(format!(".{file_name}.{pid}.{nanos}.tmp"));

    let write_res = (|| {
        let mut file = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&tmp_path)?;
        file.write_all(data)?;
        file.flush()?;
        if fsync {
            file.sync_all()?;
        }
        drop(file);
        replace_file(&tmp_path, path)
    })();

    if write_res.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    write_res
}

fn replace_file(src: &Path, dst: &Path) -> Result<(), std::io::Error> {
    #[cfg(windows)]
    {
        // std::fs::rename uses MoveFileExW(MOVEFILE_REPLACE_EXISTING) on modern Rust,
        // which atomically replaces an existing file on NTFS.
        fs::rename(src, dst)
    }
    #[cfg(not(windows))]
    {
        fs::rename(src, dst)
    }
}

pub fn atomic_write_json<T: Serialize>(path: &Path, value: &T) -> Result<(), ConfigError> {
    let mut bytes = serde_json::to_vec_pretty(value)?;
    bytes.push(b'\n');
    atomic_write_bytes(path, &bytes, true)?;
    Ok(())
}

pub fn read_json_object(path: &Path) -> Result<Map<String, Value>, ConfigError> {
    if !path.exists() {
        return Ok(Map::new());
    }
    let raw = fs::read_to_string(path)?;
    let parsed: Value = serde_json::from_str(&raw)?;
    Ok(parsed.as_object().cloned().unwrap_or_default())
}

pub fn read_mcp_config_file(path: &Path) -> Result<Map<String, Value>, ConfigError> {
    let parsed = read_json_object(path)?;
    Ok(parsed
        .get("mcpServers")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default())
}

/// Merge two settings objects, recursively merging `env` and `mcpServers`
/// (including per-server `env`) identically to `pepsicode.config.merge_settings`.
pub fn merge_settings(
    base: &Map<String, Value>,
    override_map: &Map<String, Value>,
) -> Map<String, Value> {
    let mut merged_mcp = base
        .get("mcpServers")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();

    if let Some(override_mcp) = override_map.get("mcpServers").and_then(Value::as_object) {
        for (name, server_val) in override_mcp {
            let mut current = merged_mcp
                .get(name)
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            let base_server_env = current
                .get("env")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            let next_server = server_val.as_object().cloned().unwrap_or_default();
            let next_server_env = next_server
                .get("env")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();

            for (k, v) in &next_server {
                current.insert(k.clone(), v.clone());
            }
            let mut combined_server_env = base_server_env;
            for (k, v) in next_server_env {
                combined_server_env.insert(k, v);
            }
            current.insert("env".into(), Value::Object(combined_server_env));
            merged_mcp.insert(name.clone(), Value::Object(current));
        }
    }

    let mut merged = base.clone();
    for (k, v) in override_map {
        merged.insert(k.clone(), v.clone());
    }

    let mut merged_env = base
        .get("env")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    if let Some(override_env) = override_map.get("env").and_then(Value::as_object) {
        for (k, v) in override_env {
            merged_env.insert(k.clone(), v.clone());
        }
    }
    merged.insert("env".into(), Value::Object(merged_env));
    merged.insert("mcpServers".into(), Value::Object(merged_mcp));
    merged
}

pub fn load_effective_settings(
    paths: &ConfigPaths,
    cwd: &Path,
) -> Result<Map<String, Value>, ConfigError> {
    let claude = read_json_object(&paths.claude_settings_path)?;
    let global_mcp = read_mcp_config_file(&paths.mcp_path())?;
    let project_mcp = read_mcp_config_file(&project_mcp_path(cwd))?;
    let pepsi = read_json_object(&paths.settings_path())?;

    let mut global_mcp_wrap = Map::new();
    global_mcp_wrap.insert("mcpServers".into(), Value::Object(global_mcp));
    let mut project_mcp_wrap = Map::new();
    project_mcp_wrap.insert("mcpServers".into(), Value::Object(project_mcp));

    let step1 = merge_settings(&claude, &global_mcp_wrap);
    let step2 = merge_settings(&step1, &project_mcp_wrap);
    let mut effective = merge_settings(&step2, &pepsi);

    if pepsi
        .get("model")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty())
    {
        effective.insert(
            "_modelSource".into(),
            json!(paths.settings_path().display().to_string()),
        );
    } else if claude
        .get("model")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty())
    {
        effective.insert(
            "_modelSource".into(),
            json!(paths.claude_settings_path.display().to_string()),
        );
    }

    if pepsi.contains_key("providers") {
        // A Claude alias / thinking default must never leak into a domestic provider profile.
        for key in [
            "model",
            "reasoningEffort",
            "fallbackModel",
            "models",
            "modelsUrl",
            "maxOutputTokens",
        ] {
            if !pepsi.contains_key(key) {
                effective.remove(key);
            }
        }
    }
    Ok(effective)
}

fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|x| x != 0.0),
        Some(Value::String(s)) => matches!(
            s.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        ),
        _ => false,
    }
}

fn validate_strict_u32(
    map: &Map<String, Value>,
    key: &str,
    default: u32,
    min: u32,
    err_msg: &str,
) -> Result<u32, ConfigError> {
    match map.get(key) {
        None => Ok(default),
        Some(Value::Number(n)) if n.is_u64() => {
            let v = n.as_u64().unwrap();
            let v_u32 = u32::try_from(v).map_err(|_| ConfigError::Validation(err_msg.into()))?;
            if v_u32 < min {
                Err(ConfigError::Validation(err_msg.into()))
            } else {
                Ok(v_u32)
            }
        }
        _ => Err(ConfigError::Validation(err_msg.into())),
    }
}

fn validate_finite_f64(
    map: &Map<String, Value>,
    key: &str,
    default: f64,
    min: f64,
    strictly_greater: bool,
    err_msg: &str,
) -> Result<f64, ConfigError> {
    match map.get(key) {
        None => Ok(default),
        Some(Value::Number(n)) => {
            let v = n
                .as_f64()
                .ok_or_else(|| ConfigError::Validation(err_msg.into()))?;
            let ok = v.is_finite() && if strictly_greater { v > min } else { v >= min };
            if ok {
                Ok(v)
            } else {
                Err(ConfigError::Validation(err_msg.into()))
            }
        }
        _ => Err(ConfigError::Validation(err_msg.into())),
    }
}

pub fn validate_service_settings(raw: Option<&Value>) -> Result<ServiceSettings, ConfigError> {
    let obj = match raw {
        None | Some(Value::Null) => Map::new(),
        Some(Value::Object(m)) => m.clone(),
        _ => return Err(ConfigError::Validation("service must be an object".into())),
    };

    let port_u32 = validate_strict_u32(
        &obj,
        "port",
        0,
        0,
        "service.port must be an integer between 0 and 65535",
    )?;
    let port = u16::try_from(port_u32).map_err(|_| {
        ConfigError::Validation("service.port must be an integer between 0 and 65535".into())
    })?;

    let connectors_raw = match obj.get("connectors") {
        None => Map::new(),
        Some(Value::Object(m)) => m.clone(),
        _ => {
            return Err(ConfigError::Validation(
                "service.connectors must be an object".into(),
            ));
        }
    };

    let mut connectors = BTreeMap::new();
    for (name, settings_val) in connectors_raw {
        if name != "github" {
            return Err(ConfigError::Validation(format!(
                "service.connectors.{name} is not a supported connector"
            )));
        }
        let settings = settings_val.as_object().ok_or_else(|| {
            ConfigError::Validation(format!("service.connectors.{name} must be an object"))
        })?;
        let enabled = match settings.get("enabled") {
            None => false,
            Some(Value::Bool(b)) => *b,
            _ => {
                return Err(ConfigError::Validation(format!(
                    "service.connectors.{name}.enabled must be a boolean"
                )));
            }
        };
        if enabled {
            let repository = settings
                .get("repository")
                .and_then(Value::as_str)
                .filter(|r| r.contains('/'))
                .map(ToString::to_string)
                .ok_or_else(|| {
                    ConfigError::Validation(format!(
                        "service.connectors.{name}.repository must be 'owner/name'"
                    ))
                })?;
            let poll_interval = validate_finite_f64(
                settings,
                "pollIntervalSeconds",
                60.0,
                5.0,
                false,
                &format!("service.connectors.{name}.pollIntervalSeconds must be a number >= 5"),
            )?;
            let token_env = match settings.get("tokenEnv") {
                None => "GITHUB_TOKEN".to_string(),
                Some(Value::String(s)) if !s.trim().is_empty() => s.clone(),
                _ => {
                    return Err(ConfigError::Validation(format!(
                        "service.connectors.{name}.tokenEnv must be a non-empty string"
                    )));
                }
            };
            connectors.insert(
                name,
                GithubConnectorSettings {
                    enabled: true,
                    repository: Some(repository),
                    poll_interval_seconds: Some(poll_interval),
                    token_env: Some(token_env),
                },
            );
        } else {
            connectors.insert(
                name,
                GithubConnectorSettings {
                    enabled: false,
                    repository: None,
                    poll_interval_seconds: None,
                    token_env: None,
                },
            );
        }
    }

    Ok(ServiceSettings { port, connectors })
}

pub fn validate_orchestration_settings(
    raw: Option<&Value>,
    request_limit: u32,
) -> Result<OrchestrationSettings, ConfigError> {
    let obj = match raw {
        None | Some(Value::Null) => Map::new(),
        Some(Value::Object(m)) => m.clone(),
        _ => {
            return Err(ConfigError::Validation(
                "orchestration.enabled must be a boolean".into(),
            ));
        }
    };

    let enabled = match obj.get("enabled") {
        None => false,
        Some(Value::Bool(b)) => *b,
        _ => {
            return Err(ConfigError::Validation(
                "orchestration.enabled must be a boolean".into(),
            ));
        }
    };

    let execution_mode = match obj.get("executionMode") {
        None => "interactive".to_string(),
        Some(Value::String(s)) if s == "interactive" || s == "service" => s.clone(),
        _ => {
            return Err(ConfigError::Validation(
                "orchestration.executionMode must be interactive or service".into(),
            ));
        }
    };

    let worker_isolation = match obj.get("workerIsolation") {
        None => "shared".to_string(),
        Some(Value::String(s)) if matches!(s.as_str(), "shared" | "workspace" | "hardened") => {
            s.clone()
        }
        _ => {
            return Err(ConfigError::Validation(
                "orchestration.workerIsolation must be shared, workspace, or hardened".into(),
            ));
        }
    };

    let max_repair_attempts = validate_strict_u32(
        &obj,
        "maxRepairAttempts",
        2,
        0,
        "orchestration.maxRepairAttempts must be an integer between 0 and 5",
    )?;
    if max_repair_attempts > 5 {
        return Err(ConfigError::Validation(
            "orchestration.maxRepairAttempts must be an integer between 0 and 5".into(),
        ));
    }

    let max_concurrent_workers = validate_strict_u32(
        &obj,
        "maxConcurrentWorkers",
        3,
        1,
        "orchestration.maxConcurrentWorkers must be a positive integer",
    )?;
    let max_total_active_workers = match obj.get("maxTotalActiveWorkers") {
        None | Some(Value::Null) => None,
        Some(_) => Some(validate_strict_u32(
            &obj,
            "maxTotalActiveWorkers",
            max_concurrent_workers,
            1,
            "orchestration.maxTotalActiveWorkers must be a positive integer",
        )?),
    };
    let max_queued_work_items = validate_strict_u32(
        &obj,
        "maxQueuedWorkItems",
        32,
        1,
        "orchestration.maxQueuedWorkItems must be a positive integer",
    )?;
    let max_active_work_items_per_run = validate_strict_u32(
        &obj,
        "maxActiveWorkItemsPerRun",
        32,
        1,
        "orchestration.maxActiveWorkItemsPerRun must be a positive integer",
    )?;
    let max_auto_retries = validate_strict_u32(
        &obj,
        "maxAutoRetries",
        1,
        0,
        "orchestration.maxAutoRetries must be a non-negative integer",
    )?;
    let max_coordinator_activations = validate_strict_u32(
        &obj,
        "maxCoordinatorActivations",
        20,
        1,
        "orchestration.maxCoordinatorActivations must be a positive integer",
    )?;
    let event_batch_limit = validate_strict_u32(
        &obj,
        "eventBatchLimit",
        8,
        1,
        "orchestration.eventBatchLimit must be a positive integer",
    )?;
    let event_context_chars = validate_strict_u32(
        &obj,
        "eventContextChars",
        12_000,
        1,
        "orchestration.eventContextChars must be a positive integer",
    )?;
    let event_debounce_ms = validate_finite_f64(
        &obj,
        "eventDebounceMs",
        250.0,
        0.0,
        false,
        "orchestration.eventDebounceMs must be a non-negative finite number of milliseconds",
    )?;
    let event_max_delay_ms = validate_finite_f64(
        &obj,
        "eventMaxDelayMs",
        1000.0,
        0.0,
        false,
        "orchestration.eventMaxDelayMs must be a non-negative finite number of milliseconds",
    )?;
    if event_max_delay_ms < event_debounce_ms {
        return Err(ConfigError::Validation(
            "orchestration.eventMaxDelayMs must be >= orchestration.eventDebounceMs".into(),
        ));
    }
    let coordinator_reserve_requests = validate_strict_u32(
        &obj,
        "coordinatorReserveRequests",
        2,
        0,
        "orchestration.coordinatorReserveRequests must be a non-negative integer",
    )?;
    let environment_retention_seconds = match obj.get("environmentRetentionSeconds") {
        None | Some(Value::Null) => None,
        Some(_) => Some(validate_strict_u32(
            &obj,
            "environmentRetentionSeconds",
            3600,
            0,
            "orchestration.environmentRetentionSeconds must be a non-negative integer",
        )?),
    };
    let worker_timeout_seconds = validate_finite_f64(
        &obj,
        "workerTimeoutSeconds",
        300.0,
        0.0,
        true,
        "orchestration.workerTimeoutSeconds must be a positive finite duration in seconds",
    )?;

    if enabled && coordinator_reserve_requests >= request_limit {
        return Err(ConfigError::Validation(
            "orchestration.coordinatorReserveRequests must be less than modelRequestLimit".into(),
        ));
    }

    Ok(OrchestrationSettings {
        enabled,
        execution_mode,
        worker_isolation,
        max_repair_attempts,
        max_concurrent_workers,
        max_total_active_workers,
        max_queued_work_items,
        max_active_work_items_per_run,
        max_auto_retries,
        max_coordinator_activations,
        event_batch_limit,
        event_context_chars,
        event_debounce_ms,
        event_max_delay_ms,
        coordinator_reserve_requests,
        environment_retention_seconds,
        worker_timeout_seconds,
    })
}

pub fn load_runtime_config(
    paths: &ConfigPaths,
    cwd: &Path,
    process_env: &BTreeMap<String, String>,
) -> Result<RuntimeConfig, ConfigError> {
    let effective = load_effective_settings(paths, cwd)?;

    let mut env = BTreeMap::new();
    if let Some(cfg_env) = effective.get("env").and_then(Value::as_object) {
        for (k, v) in cfg_env {
            if let Some(s) = v.as_str() {
                env.insert(k.clone(), s.to_string());
            } else if !v.is_null() {
                env.insert(k.clone(), v.to_string());
            }
        }
    }
    for (k, v) in process_env {
        env.insert(k.clone(), v.clone());
    }

    let env_model = process_env
        .get("PEPSI_CODE_MODEL")
        .filter(|s| !s.is_empty());
    let effective_model = effective
        .get("model")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    let anthropic_model = env
        .get("ANTHROPIC_MODEL")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty());

    let model = env_model
        .map(String::as_str)
        .or(effective_model)
        .or(anthropic_model)
        .unwrap_or("")
        .to_string();

    let model_source = if env_model.is_some() {
        "环境变量 PEPSI_CODE_MODEL".to_string()
    } else if effective_model.is_some() {
        effective
            .get("_modelSource")
            .and_then(Value::as_str)
            .unwrap_or("settings.json")
            .to_string()
    } else {
        "ANTHROPIC_MODEL".to_string()
    };

    let base_url = env
        .get("ANTHROPIC_BASE_URL")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or("https://api.anthropic.com")
        .to_string();

    let auth_token = env
        .get("ANTHROPIC_AUTH_TOKEN")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let api_key = env
        .get("ANTHROPIC_API_KEY")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    let max_output_tokens = process_env
        .get("PEPSI_CODE_MAX_OUTPUT_TOKENS")
        .and_then(|s| s.parse::<u32>().ok())
        .or_else(|| {
            effective
                .get("maxOutputTokens")
                .and_then(Value::as_u64)
                .and_then(|v| u32::try_from(v).ok())
        })
        .or_else(|| {
            env.get("PEPSI_CODE_MAX_OUTPUT_TOKENS")
                .and_then(|s| s.parse::<u32>().ok())
        })
        .filter(|v| *v > 0);

    let fallback_model = process_env
        .get("PEPSI_CODE_FALLBACK_MODEL")
        .filter(|s| !s.is_empty())
        .cloned()
        .or_else(|| {
            effective
                .get("fallbackModel")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
        })
        .or_else(|| {
            env.get("ANTHROPIC_FALLBACK_MODEL")
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
        });

    let budget_limit_usd = process_env
        .get("PEPSI_CODE_BUDGET_LIMIT")
        .and_then(|s| s.parse::<f64>().ok())
        .or_else(|| effective.get("budgetLimitUsd").and_then(Value::as_f64));

    let max_iterations = process_env
        .get("PEPSI_CODE_MAX_ITERATIONS")
        .and_then(|s| s.parse::<u32>().ok())
        .or_else(|| {
            effective
                .get("maxIterations")
                .and_then(Value::as_u64)
                .and_then(|v| u32::try_from(v).ok())
        })
        .filter(|v| *v > 0)
        .unwrap_or(3);

    let verifier_enabled = if let Some(v) = process_env.get("PEPSI_CODE_VERIFIER_ENABLED") {
        truthy(Some(&Value::String(v.clone())))
    } else {
        truthy(effective.get("verifierEnabled"))
    };

    let reasoning_effort = process_env
        .get("PEPSI_CODE_REASONING_EFFORT")
        .filter(|s| !s.is_empty())
        .cloned()
        .or_else(|| {
            effective
                .get("reasoningEffort")
                .and_then(Value::as_str)
                .map(ToString::to_string)
        })
        .unwrap_or_else(|| "default".to_string());

    if reasoning_effort.is_empty() || reasoning_effort.chars().any(char::is_whitespace) {
        return Err(ConfigError::Validation(
            "reasoningEffort must be a non-empty API effort level".into(),
        ));
    }

    let model_request_limit = validate_strict_u32(
        &effective,
        "modelRequestLimit",
        200,
        1,
        "modelRequestLimit must be a positive integer",
    )?;
    let subagent_request_limit = match effective.get("subagentRequestLimit") {
        None | Some(Value::Null) => None,
        Some(_) => Some(validate_strict_u32(
            &effective,
            "subagentRequestLimit",
            1,
            1,
            "subagentRequestLimit must be a positive integer",
        )?),
    };
    let task_timeout = match effective.get("taskTimeout") {
        None | Some(Value::Null) => None,
        Some(_) => Some(validate_finite_f64(
            &effective,
            "taskTimeout",
            0.0,
            0.0,
            true,
            "taskTimeout must be a positive finite duration in seconds",
        )?),
    };

    let sandbox_mode_raw = effective
        .get("processSandboxMode")
        .and_then(Value::as_str)
        .unwrap_or("danger-full-access");
    let process_sandbox_mode = ProcessSandboxMode::parse(sandbox_mode_raw)?;

    let orchestration =
        validate_orchestration_settings(effective.get("orchestration"), model_request_limit)?;
    let service = validate_service_settings(effective.get("service"))?;

    let verification_mode = effective
        .get("verificationMode")
        .and_then(Value::as_str)
        .map(ToString::to_string)
        .unwrap_or_else(|| {
            if verifier_enabled {
                "always".into()
            } else if effective.contains_key("verifierEnabled") {
                "off".into()
            } else {
                "auto".into()
            }
        });

    let mut provider_id: Option<String> = None;
    let mut provider_name: Option<String> = None;
    let mut auth_type = if auth_token.is_some() && api_key.is_none() {
        AuthType::Bearer
    } else {
        AuthType::ApiKey
    };
    let mut providers_map: BTreeMap<String, ProviderProfile> = BTreeMap::new();

    let mut final_model = model;
    let mut final_model_source = model_source;
    let mut final_reasoning_effort = reasoning_effort;
    let mut final_fallback_model = fallback_model;
    let mut final_base_url = base_url;
    let mut final_auth_token = auth_token;
    let mut final_api_key = api_key;
    let mut final_max_output_tokens = max_output_tokens;
    let mut final_prompt_caching = effective
        .get("promptCaching")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    if let Some(entries_val) = effective.get("providers") {
        let entries = entries_val
            .as_object()
            .filter(|m| !m.is_empty())
            .ok_or_else(|| {
                ConfigError::Validation(
                    "providers must be a non-empty object of provider configs".into(),
                )
            })?;

        let env_max_override = env
            .get("PEPSI_CODE_MAX_OUTPUT_TOKENS")
            .filter(|s| !s.is_empty())
            .map(|s| {
                s.parse::<u32>().ok().filter(|&v| v > 0).ok_or_else(|| {
                    ConfigError::Validation(
                        "PEPSI_CODE_MAX_OUTPUT_TOKENS must be a positive integer".into(),
                    )
                })
            })
            .transpose()?;

        for (id, entry_val) in entries {
            let (preset_name, preset_url, preset_key_env) = match id.as_str() {
                "deepseek" => (
                    "DeepSeek",
                    "https://api.deepseek.com/anthropic",
                    "DEEPSEEK_API_KEY",
                ),
                "kimi" => (
                    "Kimi",
                    "https://api.moonshot.cn/anthropic",
                    "MOONSHOT_API_KEY",
                ),
                "glm" => (
                    "GLM（智谱）",
                    "https://open.bigmodel.cn/api/anthropic",
                    "ZHIPU_API_KEY",
                ),
                "qwen" => (
                    "千问（百炼）",
                    "https://dashscope.aliyuncs.com/apps/anthropic",
                    "DASHSCOPE_API_KEY",
                ),
                "custom" => ("自定义厂商", "", ""),
                _ => {
                    return Err(ConfigError::Validation(
                        "Supported providers: deepseek, kimi, glm, qwen, custom".into(),
                    ));
                }
            };
            let entry = entry_val.as_object().ok_or_else(|| {
                ConfigError::Validation(format!("providers.{id} must be an object"))
            })?;
            let key_env = entry
                .get("apiKeyEnv")
                .and_then(Value::as_str)
                .unwrap_or(preset_key_env);
            let token_env = entry
                .get("authTokenEnv")
                .and_then(Value::as_str)
                .unwrap_or("");

            let p_key = (!key_env.is_empty())
                .then(|| env.get(key_env).cloned())
                .flatten()
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    entry
                        .get("apiKey")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(ToString::to_string)
                });
            let p_token = (!token_env.is_empty())
                .then(|| env.get(token_env).cloned())
                .flatten()
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    entry
                        .get("authToken")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(ToString::to_string)
                });
            let p_auth_type = match entry
                .get("authType")
                .and_then(Value::as_str)
                .unwrap_or("bearer")
            {
                "bearer" => AuthType::Bearer,
                "api_key" => AuthType::ApiKey,
                _ => {
                    return Err(ConfigError::Validation(format!(
                        "providers.{id}.authType must be 'bearer' or 'api_key'"
                    )));
                }
            };
            let p_base_url = entry
                .get("baseUrl")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or(preset_url)
                .to_string();
            if p_base_url.is_empty() {
                return Err(ConfigError::Validation(format!(
                    "providers.{id} requires a non-empty baseUrl"
                )));
            }
            let p_model = entry
                .get("model")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let p_reasoning = entry
                .get("reasoningEffort")
                .and_then(Value::as_str)
                .unwrap_or("default")
                .to_string();
            let p_max_out = env_max_override.or_else(|| {
                entry
                    .get("maxOutputTokens")
                    .and_then(Value::as_u64)
                    .and_then(|v| u32::try_from(v).ok())
                    .filter(|&v| v > 0)
            });
            let p_fallback = entry
                .get("fallbackModel")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            let p_caching = entry
                .get("promptCaching")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let p_name = entry
                .get("name")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or(preset_name)
                .to_string();

            providers_map.insert(
                id.clone(),
                ProviderProfile {
                    provider: id.clone(),
                    provider_name: p_name,
                    auth_type: p_auth_type,
                    base_url: p_base_url,
                    api_key: p_key,
                    auth_token: p_token,
                    model: p_model,
                    reasoning_effort: p_reasoning,
                    max_output_tokens: p_max_out,
                    fallback_model: p_fallback,
                    prompt_caching: p_caching,
                    model_source: format!("settings.json providers.{id}"),
                },
            );
        }

        let fallback_provider = if providers_map.contains_key("deepseek") {
            "deepseek".to_string()
        } else {
            providers_map.keys().next().cloned().unwrap_or_default()
        };
        let active = process_env
            .get("PEPSI_CODE_PROVIDER")
            .filter(|s| !s.is_empty())
            .cloned()
            .or_else(|| {
                effective
                    .get("provider")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
            })
            .unwrap_or(fallback_provider);

        let selected = providers_map.get(&active).cloned().ok_or_else(|| {
            ConfigError::Validation(format!("Provider '{active}' is not configured"))
        })?;

        provider_id = Some(selected.provider.clone());
        provider_name = Some(selected.provider_name.clone());
        auth_type = selected.auth_type;
        final_base_url = selected.base_url;
        final_api_key = selected.api_key;
        final_auth_token = selected.auth_token;
        final_model = selected.model;
        final_reasoning_effort = selected.reasoning_effort;
        final_max_output_tokens = selected.max_output_tokens;
        final_fallback_model = selected.fallback_model;
        final_prompt_caching = selected.prompt_caching;
        final_model_source = selected.model_source;

        if effective.get("provider").and_then(Value::as_str) == Some(active.as_str()) {
            if let Some(m) = effective.get("model").and_then(Value::as_str)
                && !m.is_empty()
            {
                final_model = m.to_string();
            }
            if let Some(r) = effective.get("reasoningEffort").and_then(Value::as_str)
                && !r.is_empty()
            {
                final_reasoning_effort = r.to_string();
            }
        }
        if let Some(m) = process_env
            .get("PEPSI_CODE_MODEL")
            .filter(|s| !s.is_empty())
        {
            final_model = m.clone();
            final_model_source = "环境变量 PEPSI_CODE_MODEL".into();
        }
        if let Some(r) = process_env
            .get("PEPSI_CODE_REASONING_EFFORT")
            .filter(|s| !s.is_empty())
        {
            final_reasoning_effort = r.clone();
        }
    }

    if final_model.is_empty() {
        return Err(ConfigError::MissingConfig(
            "No model configured. Set ~/.pepsi-code/settings.json or ANTHROPIC_MODEL.".into(),
        ));
    }
    if final_auth_token.is_none() && final_api_key.is_none() {
        return Err(ConfigError::MissingConfig(
            "No auth configured. Configure the selected provider's API Key.".into(),
        ));
    }

    Ok(RuntimeConfig {
        provider: provider_id,
        provider_name,
        auth_type,
        providers: providers_map,
        model: final_model,
        model_source: final_model_source,
        reasoning_effort: final_reasoning_effort,
        fallback_model: final_fallback_model,
        base_url: final_base_url,
        auth_token: final_auth_token,
        api_key: final_api_key,
        max_output_tokens: final_max_output_tokens,
        governance: effective
            .get("governance")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        mcp_servers: effective
            .get("mcpServers")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default(),
        budget_limit_usd,
        model_request_limit,
        subagent_request_limit,
        task_timeout,
        process_sandbox_mode,
        max_iterations,
        verifier_enabled,
        verification_mode,
        orchestration,
        service,
        prompt_caching: final_prompt_caching,
        source_summary: format!(
            "config: {} > {} > process.env",
            paths.settings_path().display(),
            paths.claude_settings_path.display()
        ),
    })
}

pub fn validate_config(
    paths: &ConfigPaths,
    cwd: &Path,
    process_env: &BTreeMap<String, String>,
) -> (bool, Vec<String>) {
    let mut errors = Vec::new();
    match load_runtime_config(paths, cwd, process_env) {
        Ok(cfg) => {
            for (name, server) in &cfg.mcp_servers {
                let has_cmd = server
                    .get("command")
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.is_empty());
                let has_url = server
                    .get("url")
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.is_empty());
                if !has_cmd && !has_url {
                    errors.push(format!(
                        "MCP server '{name}' has neither command nor url configured"
                    ));
                }
            }
            (errors.is_empty(), errors)
        }
        Err(err) => (false, vec![err.to_string()]),
    }
}

pub fn format_config_diagnostic(
    paths: &ConfigPaths,
    cwd: &Path,
    process_env: &BTreeMap<String, String>,
) -> String {
    let (ok, messages) = validate_config(paths, cwd, process_env);
    let mut lines = vec![
        "Configuration Diagnostics".to_string(),
        "=".repeat(40),
        String::new(),
    ];
    if ok {
        lines.push("Status: OK".into());
    } else {
        lines.push("Status: ERRORS".into());
        lines.push(String::new());
        lines.push("Errors:".into());
        for msg in &messages {
            lines.push(format!("  [x] {msg}"));
        }
    }
    if let Ok(cfg) = load_runtime_config(paths, cwd, process_env) {
        lines.push(String::new());
        lines.push("Current Configuration".into());
        lines.push("-".repeat(40));
        if let Some(pname) = &cfg.provider_name {
            lines.push(format!(
                "  Provider: {} ({})",
                pname,
                cfg.provider.as_deref().unwrap_or("")
            ));
        }
        lines.push(format!("  Model: {}", cfg.model));
        lines.push(format!("  Base URL: {}", cfg.base_url));
        let auth = match cfg.auth_type {
            AuthType::ApiKey if cfg.api_key.is_some() || cfg.auth_token.is_some() => "x-api-key",
            AuthType::Bearer if cfg.auth_token.is_some() || cfg.api_key.is_some() => "Bearer",
            _ => "not set",
        };
        lines.push(format!("  Auth: {auth}"));
        lines.push(format!("  MCP Servers: {}", cfg.mcp_servers.len()));
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn merges_claude_mcp_and_pepsicode_settings_with_precedence() {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path().join("home");
        let cwd = tmp.path().join("project");
        fs::create_dir_all(&cwd).unwrap();
        let paths = ConfigPaths::from_home(&home);

        atomic_write_json(
            &paths.claude_settings_path,
            &json!({
                "model": "claude-sonnet-4-20250514",
                "env": {"ANTHROPIC_API_KEY": "sk-claude", "FOO": "from-claude"}
            }),
        )
        .unwrap();
        atomic_write_json(
            &paths.mcp_path(),
            &json!({
                "mcpServers": {
                    "docs": {"command": "npx", "env": {"A": "1", "B": "2"}}
                }
            }),
        )
        .unwrap();
        atomic_write_json(
            &project_mcp_path(&cwd),
            &json!({
                "mcpServers": {
                    "docs": {"env": {"B": "override", "C": "3"}}
                }
            }),
        )
        .unwrap();
        atomic_write_json(
            &paths.settings_path(),
            &json!({
                "modelRequestLimit": 50,
                "processSandboxMode": "workspace-write",
                "env": {"FOO": "from-pepsi"}
            }),
        )
        .unwrap();

        let cfg = load_runtime_config(&paths, &cwd, &BTreeMap::new()).unwrap();
        assert_eq!(cfg.model, "claude-sonnet-4-20250514");
        assert_eq!(cfg.api_key.as_deref(), Some("sk-claude"));
        assert_eq!(cfg.model_request_limit, 50);
        assert_eq!(cfg.process_sandbox_mode, ProcessSandboxMode::WorkspaceWrite);
        assert_eq!(cfg.mcp_servers["docs"]["env"]["A"], "1");
        assert_eq!(cfg.mcp_servers["docs"]["env"]["B"], "override");
        assert_eq!(cfg.mcp_servers["docs"]["env"]["C"], "3");
    }

    #[test]
    fn rejects_invalid_timeout_and_sandbox_mode() {
        let tmp = TempDir::new().unwrap();
        let paths = ConfigPaths::from_home(tmp.path());
        atomic_write_json(
            &paths.settings_path(),
            &json!({
                "model": "m",
                "env": {"ANTHROPIC_API_KEY": "k"},
                "taskTimeout": -5
            }),
        )
        .unwrap();
        let err = load_runtime_config(&paths, tmp.path(), &BTreeMap::new()).unwrap_err();
        assert!(err.to_string().contains("taskTimeout"));

        atomic_write_json(
            &paths.settings_path(),
            &json!({
                "model": "m",
                "env": {"ANTHROPIC_API_KEY": "k"},
                "processSandboxMode": "invalid"
            }),
        )
        .unwrap();
        let err = load_runtime_config(&paths, tmp.path(), &BTreeMap::new()).unwrap_err();
        assert!(err.to_string().contains("processSandboxMode"));
    }
}
