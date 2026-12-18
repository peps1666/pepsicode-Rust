//! Windows `.cmd` / `.bat` shim resolution and Job Object process-tree management.
//!
//! 1:1 aligned with `pepsicode/execution/windows.py` and `pepsicode/subprocess_utils.py`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use thiserror::Error;

#[derive(Debug, Error)]
pub enum WindowsArgvError {
    #[error(
        "Windows batch arguments contain shell control characters; use an explicit shell command"
    )]
    UnsafeBatchArgument,
    #[error("cmd.exe was not found on PATH")]
    CmdNotFound,
}

/// Characters that `cmd.exe` or `.bat`/`.cmd` (`%*`, `CALL`) can interpret as
/// shell syntax or variable expansion.
const FORBIDDEN_BATCH_CHARS: &[char] = &['"', '&', '|', '<', '>', '^', '%', '!', '\r', '\n'];

fn which_in_env(command: &str, cwd: &Path, env: &BTreeMap<String, String>) -> Option<PathBuf> {
    let pathext = env
        .get("PATHEXT")
        .map(String::as_str)
        .unwrap_or(".COM;.EXE;.BAT;.CMD");
    let cmd_path = Path::new(command);
    let has_ext = cmd_path.extension().is_some();

    let names: Vec<String> = if has_ext {
        vec![command.to_string()]
    } else {
        pathext
            .split(';')
            .filter(|ext| !ext.is_empty())
            .map(|ext| format!("{command}{ext}"))
            .collect()
    };

    let has_parent = cmd_path
        .parent()
        .is_some_and(|p| !p.as_os_str().is_empty() && p != Path::new("."));
    let mut roots = vec![cwd.to_path_buf()];
    if !has_parent && !command.starts_with('.') {
        let path_var = env.get("PATH").map(String::as_str).unwrap_or("");
        for entry in path_var.split(';') {
            let cleaned = entry.trim().trim_matches('"');
            if cleaned.is_empty() {
                continue;
            }
            let p = Path::new(cleaned);
            roots.push(if p.is_absolute() {
                p.to_path_buf()
            } else {
                cwd.join(p)
            });
        }
    }

    for root in roots {
        for name in &names {
            let candidate = root.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// Resolve `.cmd` / `.bat` shims into an explicit `cmd.exe /d /v:off /s /c` invocation
/// before approval, rejecting any shell control characters in batch arguments.
pub fn resolve_windows_argv(
    argv: &[String],
    cwd: &Path,
    env: &BTreeMap<String, String>,
) -> Result<Vec<String>, WindowsArgvError> {
    if argv.is_empty() {
        return Ok(Vec::new());
    }
    let Some(resolved) = which_in_env(&argv[0], cwd, env) else {
        return Ok(argv.to_vec());
    };
    let ext = resolved
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase());
    if !matches!(ext.as_deref(), Some("cmd") | Some("bat")) {
        return Ok(argv.to_vec());
    }

    let canonical = std::fs::canonicalize(&resolved).unwrap_or(resolved);
    let resolved_str = crate::journal::strip_windows_verbatim_prefix(&canonical.to_string_lossy());
    let mut values = Vec::with_capacity(argv.len());
    values.push(resolved_str);
    values.extend(argv[1..].iter().cloned());

    if values
        .iter()
        .any(|v| v.chars().any(|c| FORBIDDEN_BATCH_CHARS.contains(&c)))
    {
        return Err(WindowsArgvError::UnsafeBatchArgument);
    }

    let shell = which_in_env("cmd.exe", cwd, env).ok_or(WindowsArgvError::CmdNotFound)?;
    let shell_canonical = std::fs::canonicalize(&shell).unwrap_or(shell);
    let shell_str =
        crate::journal::strip_windows_verbatim_prefix(&shell_canonical.to_string_lossy());

    let inner = values
        .iter()
        .map(|v| format!("\"{v}\""))
        .collect::<Vec<_>>()
        .join(" ");
    let payload = format!("\"{inner}\"");

    Ok(vec![
        shell_str,
        "/d".into(),
        "/v:off".into(),
        "/s".into(),
        "/c".into(),
        payload,
    ])
}

/// Windows console suppression flag (`CREATE_NO_WINDOW`).
#[cfg(windows)]
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// RAII wrapper around a Win32 Job Object so cancelling/timing out a command
/// deterministically terminates its entire descendant process tree.
#[cfg(windows)]
pub struct WindowsProcessJob {
    handle: windows_sys::Win32::Foundation::HANDLE,
}

#[cfg(windows)]
impl WindowsProcessJob {
    pub fn assign_child(child: &std::process::Child) -> Result<Self, std::io::Error> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::JobObjects::{AssignProcessToJobObject, CreateJobObjectW};

        // SAFETY: Win32 CreateJobObjectW with null security attributes & unnamed job.
        let handle = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if handle.is_null() {
            return Err(std::io::Error::last_os_error());
        }
        let proc_handle = child.as_raw_handle() as windows_sys::Win32::Foundation::HANDLE;
        // SAFETY: Both handles are valid Win32 handles owned for the duration of this call.
        let ok = unsafe { AssignProcessToJobObject(handle, proc_handle) };
        if ok == 0 {
            let err = std::io::Error::last_os_error();
            unsafe {
                CloseHandle(handle);
            }
            return Err(err);
        }
        Ok(Self { handle })
    }

    pub fn terminate(&self) -> Result<(), std::io::Error> {
        use windows_sys::Win32::System::JobObjects::TerminateJobObject;
        // SAFETY: `self.handle` is a valid job object handle until Drop.
        let ok = unsafe { TerminateJobObject(self.handle, 1) };
        if ok == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }
}

#[cfg(windows)]
impl Drop for WindowsProcessJob {
    fn drop(&mut self) {
        use windows_sys::Win32::Foundation::CloseHandle;
        if !self.handle.is_null() {
            // SAFETY: Close owned Win32 job object handle once on drop.
            unsafe {
                CloseHandle(self.handle);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn resolves_cmd_shim_and_blocks_shell_injection_chars() {
        let tmp = TempDir::new().unwrap();
        let shim = tmp.path().join("demo.cmd");
        std::fs::write(&shim, "@echo hi\r\n").unwrap();
        let fake_cmd = tmp.path().join("cmd.exe");
        std::fs::write(&fake_cmd, b"").unwrap();

        let mut env = BTreeMap::new();
        env.insert("PATH".into(), tmp.path().display().to_string());
        env.insert("PATHEXT".into(), ".EXE;.CMD;.BAT".into());

        let safe =
            resolve_windows_argv(&["demo".into(), "hello world".into()], tmp.path(), &env).unwrap();
        assert_eq!(safe.len(), 6);
        assert_eq!(&safe[1..5], &["/d", "/v:off", "/s", "/c"]);
        assert!(safe[5].contains("\"hello world\""));

        let unsafe_err =
            resolve_windows_argv(&["demo".into(), "foo & calc.exe".into()], tmp.path(), &env)
                .unwrap_err();
        assert!(matches!(unsafe_err, WindowsArgvError::UnsafeBatchArgument));
    }
}
