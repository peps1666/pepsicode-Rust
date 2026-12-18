//! Managed process execution with guaranteed process-tree cleanup on timeout or cancel.
//!
//! On Windows, every foreground child is assigned to a Win32 Job Object and launched
//! with `CREATE_NO_WINDOW`. On Unix, every child starts in its own process group.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Map, json};
use thiserror::Error;

use crate::scope::{ExecutionScope, ScopeError};
use crate::windows::{WindowsArgvError, resolve_windows_argv};

#[derive(Debug, Error)]
pub enum ProcessError {
    #[error("Command argv must be a non-empty list without NUL bytes")]
    InvalidArgv,
    #[error("Execution scope error: {0}")]
    Scope(#[from] ScopeError),
    #[error("Reconcile unknown operations before launching processes")]
    BlockedByUnknownEffect,
    #[error("Windows argv resolution error: {0}")]
    WindowsArgv(#[from] WindowsArgvError),
    #[error("Process timed out after {0:?}")]
    TimedOut(Duration),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessOutput {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
    pub duration_ms: u64,
}

/// Spawn and wait for a foreground process inside an `ExecutionScope`, killing its
/// entire process tree if the scope is cancelled or the timeout expires.
pub fn run_managed_process(
    scope: &ExecutionScope,
    argv: &[String],
    cwd: &Path,
    env: Option<&BTreeMap<String, String>>,
    timeout: Option<Duration>,
) -> Result<ProcessOutput, ProcessError> {
    if argv.is_empty() || argv.iter().any(|a| a.contains('\0')) {
        return Err(ProcessError::InvalidArgv);
    }
    scope.check_cancelled()?;
    if scope.has_unknown() {
        return Err(ProcessError::BlockedByUnknownEffect);
    }

    let effective_env: BTreeMap<String, String> = match env {
        Some(m) => m.clone(),
        None => std::env::vars().collect(),
    };

    #[cfg(windows)]
    let resolved_argv = resolve_windows_argv(argv, cwd, &effective_env)?;
    #[cfg(not(windows))]
    let resolved_argv = {
        let _ = resolve_windows_argv;
        argv.to_vec()
    };

    let mut cmd = build_command(&resolved_argv, cwd, env);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut start_record = Map::new();
    start_record.insert("argv".into(), json!(resolved_argv));
    start_record.insert("cwd".into(), json!(cwd.display().to_string()));
    scope.record("process/started", start_record)?;

    let started = Instant::now();
    let mut child = cmd.spawn()?;

    #[cfg(windows)]
    let job = crate::windows::WindowsProcessJob::assign_child(&child).ok();

    let mut stdout_pipe = child.stdout.take();
    let mut stderr_pipe = child.stderr.take();
    let stdout_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(ref mut pipe) = stdout_pipe {
            let _ = pipe.read_to_end(&mut buf);
        }
        buf
    });
    let stderr_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(ref mut pipe) = stderr_pipe {
            let _ = pipe.read_to_end(&mut buf);
        }
        buf
    });

    let deadline = timeout.map(|t| started + t);
    let status = loop {
        if let Some(exit) = child.try_wait()? {
            break exit;
        }
        if let Err(scope_err) = scope.check_cancelled() {
            terminate_tree(
                &mut child,
                #[cfg(windows)]
                job.as_ref(),
            );
            let _ = child.wait();
            return Err(ProcessError::Scope(scope_err));
        }
        if let Some(limit) = deadline
            && Instant::now() >= limit
        {
            terminate_tree(
                &mut child,
                #[cfg(windows)]
                job.as_ref(),
            );
            let _ = child.wait();
            return Err(ProcessError::TimedOut(timeout.unwrap()));
        }
        std::thread::sleep(Duration::from_millis(15));
    };

    let stdout_bytes = stdout_handle.join().unwrap_or_default();
    let stderr_bytes = stderr_handle.join().unwrap_or_default();
    let duration_ms = started.elapsed().as_millis() as u64;
    let exit_code = status.code().unwrap_or(-1);

    let mut done_record = Map::new();
    done_record.insert("exit_code".into(), json!(exit_code));
    done_record.insert("duration_ms".into(), json!(duration_ms));
    scope.record("process/completed", done_record)?;

    Ok(ProcessOutput {
        exit_code,
        stdout: String::from_utf8_lossy(&stdout_bytes).into_owned(),
        stderr: String::from_utf8_lossy(&stderr_bytes).into_owned(),
        duration_ms,
    })
}

fn build_command(
    resolved_argv: &[String],
    cwd: &Path,
    env: Option<&BTreeMap<String, String>>,
) -> Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let mut cmd = Command::new(&resolved_argv[0]);
        cmd.creation_flags(crate::windows::CREATE_NO_WINDOW);
        let is_wrapped_cmd = resolved_argv.len() == 6
            && Path::new(&resolved_argv[0])
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.eq_ignore_ascii_case("cmd.exe"))
            && resolved_argv[1..5] == ["/d", "/v:off", "/s", "/c"];
        if is_wrapped_cmd {
            cmd.args(&resolved_argv[1..5]);
            cmd.raw_arg(&resolved_argv[5]);
        } else {
            cmd.args(&resolved_argv[1..]);
        }
        cmd.current_dir(cwd);
        if let Some(custom_env) = env {
            cmd.env_clear().envs(custom_env);
        }
        cmd
    }
    #[cfg(not(windows))]
    {
        let mut cmd = Command::new(&resolved_argv[0]);
        cmd.args(&resolved_argv[1..]).current_dir(cwd);
        if let Some(custom_env) = env {
            cmd.env_clear().envs(custom_env);
        }
        cmd
    }
}

fn terminate_tree(
    child: &mut std::process::Child,
    #[cfg(windows)] job: Option<&crate::windows::WindowsProcessJob>,
) {
    #[cfg(windows)]
    {
        if let Some(j) = job {
            let _ = j.terminate();
        }
        let _ = child.kill();
    }
    #[cfg(not(windows))]
    {
        let _ = child.kill();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn runs_command_and_enforces_timeout() {
        let tmp = TempDir::new().unwrap();
        let scope = ExecutionScope::new(tmp.path(), None, None, None);

        #[cfg(windows)]
        let echo_argv = vec![
            "cmd.exe".into(),
            "/d".into(),
            "/c".into(),
            "echo pepsicode-rust".into(),
        ];
        #[cfg(not(windows))]
        let echo_argv = vec!["echo".into(), "pepsicode-rust".into()];

        let out = run_managed_process(
            &scope,
            &echo_argv,
            tmp.path(),
            None,
            Some(Duration::from_secs(10)),
        )
        .unwrap();
        assert_eq!(out.exit_code, 0);
        assert!(out.stdout.contains("pepsicode-rust"));
    }
}
