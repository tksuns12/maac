//! Local CLI agent auto-detection (`claude`, `agy`, `codex`, `gemini`),
//! non-interactive turn execution, and cross-platform clipboard copying.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Default bounded timeout for a single non-interactive local CLI agent turn.
pub const DEFAULT_CLI_AGENT_TIMEOUT: Duration = Duration::from_secs(300);
/// Alias kept for callers referencing `DEFAULT_AGENT_TIMEOUT`.
pub const DEFAULT_AGENT_TIMEOUT: Duration = DEFAULT_CLI_AGENT_TIMEOUT;

/// Supported local CLI agent backends auto-detected on the user's machine.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AgentKind {
    Claude,
    Agy,
    Codex,
    Gemini,
}

impl AgentKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Claude => "Claude",
            Self::Agy => "AGY",
            Self::Codex => "Codex",
            Self::Gemini => "Gemini",
        }
    }

    pub fn binary_name(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Agy => "agy",
            Self::Codex => "codex",
            Self::Gemini => "gemini",
        }
    }
}

#[derive(Clone, Debug)]
pub struct DetectedAgent {
    pub kind: AgentKind,
    pub path: PathBuf,
}

/// Search `$PATH` plus standard macOS/Linux/Windows user bin directories for
/// installed agent CLIs.
pub fn detect_local_agents() -> Vec<DetectedAgent> {
    let mut search_dirs: Vec<PathBuf> = Vec::new();
    if let Ok(path_env) = std::env::var("PATH") {
        search_dirs.extend(std::env::split_paths(&path_env));
    }
    if let Ok(home) = std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE")) {
        let home_p = PathBuf::from(home);
        search_dirs.push(home_p.join(".local").join("bin"));
        search_dirs.push(home_p.join(".cargo").join("bin"));
        search_dirs.push(home_p.join("bin"));
    }
    #[cfg(not(target_os = "windows"))]
    {
        search_dirs.push(PathBuf::from("/opt/homebrew/bin"));
        search_dirs.push(PathBuf::from("/usr/local/bin"));
    }

    let mut found = Vec::new();
    for kind in [
        AgentKind::Claude,
        AgentKind::Agy,
        AgentKind::Codex,
        AgentKind::Gemini,
    ] {
        let bin = kind.binary_name();
        let names: Vec<String> = if cfg!(target_os = "windows") {
            vec![
                format!("{bin}.exe"),
                format!("{bin}.cmd"),
                format!("{bin}.bat"),
                bin.to_owned(),
            ]
        } else {
            vec![bin.to_owned()]
        };
        'search: for dir in &search_dirs {
            for name in &names {
                let cand = dir.join(name);
                if cand.is_file() {
                    found.push(DetectedAgent { kind, path: cand });
                    break 'search;
                }
            }
        }
    }
    found
}

/// Run one non-interactive prompt turn against a local agent CLI in
/// `working_dir`, returning `(reply_text, elapsed_ms)`.
pub fn run_cli_agent_prompt(
    agent: &DetectedAgent,
    working_dir: &Path,
    prompt: &str,
) -> Result<(String, u64), String> {
    run_cli_agent_prompt_with_timeout(agent, working_dir, prompt, DEFAULT_AGENT_TIMEOUT)
}

/// Run one non-interactive prompt turn against a local agent CLI with an
/// explicit timeout, writing `prompt` on a background thread while concurrently
/// draining stdout/stderr to avoid stdin/stdout pipe deadlocks on large prompts.
pub fn run_cli_agent_prompt_with_timeout(
    agent: &DetectedAgent,
    working_dir: &Path,
    prompt: &str,
    timeout: Duration,
) -> Result<(String, u64), String> {
    let mut cmd = Command::new(&agent.path);
    cmd.current_dir(working_dir);

    match agent.kind {
        AgentKind::Claude => {
            cmd.args(["-p", "--permission-mode", "acceptEdits"]);
        }
        AgentKind::Agy => {
            cmd.args(["-p", "--mode", "accept-edits"]);
        }
        AgentKind::Codex => {
            cmd.args(["exec", "-"]);
        }
        AgentKind::Gemini => {
            cmd.args(["-p"]);
        }
    }

    run_command_with_stdin_and_timeout(
        cmd,
        agent.kind.label(),
        &agent.path.display().to_string(),
        prompt,
        timeout,
    )
}

fn run_command_with_stdin_and_timeout(
    mut cmd: Command,
    label: &str,
    binary_display: &str,
    prompt: &str,
    timeout: Duration,
) -> Result<(String, u64), String> {
    let started = Instant::now();
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed to launch {label} ({binary_display}): {e}"))?;

    let stdin_handle = child.stdin.take().map(|mut stdin| {
        let payload = prompt.as_bytes().to_vec();
        std::thread::spawn(move || {
            let _ = stdin.write_all(&payload);
            let _ = stdin.flush();
            drop(stdin);
        })
    });

    let stdout_handle = child.stdout.take().map(|mut stdout| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = stdout.read_to_end(&mut buf);
            buf
        })
    });

    let stderr_handle = child.stderr.take().map(|mut stderr| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = stderr.read_to_end(&mut buf);
            buf
        })
    });

    let deadline = started + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                let now = Instant::now();
                if now >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!(
                        "{label} timed out after {:.1}s",
                        timeout.as_secs_f64()
                    ));
                }
                let remaining = deadline.saturating_duration_since(now);
                std::thread::sleep(remaining.min(Duration::from_millis(20)));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("{label} execution failed: {e}"));
            }
        }
    };

    if let Some(handle) = stdin_handle {
        let _ = handle.join();
    }
    let stdout_bytes = stdout_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();
    let stderr_bytes = stderr_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();

    let elapsed_ms = started.elapsed().as_millis() as u64;
    let stdout = String::from_utf8_lossy(&stdout_bytes).trim().to_owned();
    let stderr = String::from_utf8_lossy(&stderr_bytes).trim().to_owned();

    if !status.success() && stdout.is_empty() {
        return Err(format!(
            "{label} exited with {status}: {}",
            if stderr.is_empty() {
                "no error output"
            } else {
                &stderr
            }
        ));
    }

    let reply_text = if !stdout.is_empty() {
        stdout
    } else if !stderr.is_empty() {
        stderr
    } else {
        format!("{label} completed.")
    };
    Ok((reply_text, elapsed_ms))
}

/// Run one non-interactive prompt turn against a local agent CLI in
/// `working_dir` with a bounded `timeout` and optional cooperative `cancel`
/// flag, returning `(reply_text, elapsed_ms)`.
///
/// If `cancel` becomes `true` (e.g. plugin unload) or `timeout` elapses, the
/// child subprocess is killed and reaped promptly so no orphan remains.
pub fn run_cli_agent_prompt_cancellable(
    agent: &DetectedAgent,
    working_dir: &Path,
    prompt: &str,
    timeout: Duration,
    cancel: Option<&AtomicBool>,
) -> Result<(String, u64), String> {
    if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
        return Err(format!("{} cancelled before launch", agent.kind.label()));
    }

    let started = Instant::now();
    let mut cmd = Command::new(&agent.path);
    cmd.current_dir(working_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    match agent.kind {
        AgentKind::Claude => {
            cmd.args(["-p", "--permission-mode", "acceptEdits"]);
        }
        AgentKind::Agy => {
            cmd.args(["-p", "--mode", "accept-edits"]);
        }
        AgentKind::Codex => {
            cmd.args(["exec", "-"]);
        }
        AgentKind::Gemini => {
            cmd.args(["-p"]);
        }
    }

    let mut child = cmd.spawn().map_err(|e| {
        format!(
            "failed to launch {} ({}): {e}",
            agent.kind.label(),
            agent.path.display()
        )
    })?;

    let stdin_handle = child.stdin.take().map(|mut stdin| {
        let prompt_bytes = prompt.as_bytes().to_vec();
        std::thread::spawn(move || {
            let _ = stdin.write_all(&prompt_bytes);
        })
    });

    let stdout_handle = child.stdout.take().map(|mut out| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = out.read_to_end(&mut buf);
            buf
        })
    });

    let stderr_handle = child.stderr.take().map(|mut err| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = err.read_to_end(&mut buf);
            buf
        })
    });

    let status = loop {
        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("{} cancelled", agent.kind.label()));
        }
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {
                if started.elapsed() >= timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!(
                        "{} timed out after {:.1}s",
                        agent.kind.label(),
                        timeout.as_secs_f64()
                    ));
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("{} execution failed: {e}", agent.kind.label()));
            }
        }
    };

    if let Some(h) = stdin_handle {
        let _ = h.join();
    }
    let stdout_bytes = stdout_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();
    let stderr_bytes = stderr_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();

    let elapsed_ms = started.elapsed().as_millis() as u64;
    let stdout = String::from_utf8_lossy(&stdout_bytes).trim().to_owned();
    let stderr = String::from_utf8_lossy(&stderr_bytes).trim().to_owned();

    if !status.success() && stdout.is_empty() {
        return Err(format!(
            "{} exited with {}: {}",
            agent.kind.label(),
            status,
            if stderr.is_empty() {
                "no error output"
            } else {
                &stderr
            }
        ));
    }

    let reply_text = if !stdout.is_empty() {
        stdout
    } else if !stderr.is_empty() {
        stderr
    } else {
        format!("{} completed.", agent.kind.label())
    };
    Ok((reply_text, elapsed_ms))
}

/// Extract `[RESOLVED #N]` pin IDs from an agent reply.
pub fn extract_resolved_pin_ids(reply: &str) -> Vec<u64> {
    let mut ids = Vec::new();
    let upper = reply.to_ascii_uppercase();
    let bytes = upper.as_bytes();
    let needle = b"RESOLVED #";
    let mut i = 0;
    while i + needle.len() < bytes.len() {
        if &bytes[i..i + needle.len()] == needle {
            let mut j = i + needle.len();
            let mut num: u64 = 0;
            let mut digits = 0;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                num = num
                    .saturating_mul(10)
                    .saturating_add(u64::from(bytes[j] - b'0'));
                digits += 1;
                j += 1;
            }
            if digits > 0 && !ids.contains(&num) {
                ids.push(num);
            }
            i = j;
        } else {
            i += 1;
        }
    }
    ids
}

/// Copy text to the system clipboard (`pbcopy` on macOS; `wl-copy`, `xclip`, or
/// `xsel` on Linux; PowerShell `Set-Clipboard` or `clip.exe` on Windows).
pub fn copy_to_clipboard(text: &str) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        let mut child = Command::new("pbcopy")
            .stdin(Stdio::piped())
            .spawn()
            .map_err(|e| format!("pbcopy unavailable: {e}"))?;
        if let Some(mut stdin) = child.stdin.take() {
            if let Err(e) = stdin.write_all(text.as_bytes()) {
                drop(stdin);
                let _ = child.wait();
                return Err(format!("pbcopy write failed: {e}"));
            }
        }
        let st = child
            .wait()
            .map_err(|e| format!("pbcopy wait failed: {e}"))?;
        if !st.success() {
            return Err("pbcopy failed".into());
        }
        Ok(())
    }
    #[cfg(target_os = "linux")]
    {
        let candidates: &[(&str, &[&str])] = &[
            ("wl-copy", &[]),
            ("xclip", &["-selection", "clipboard"]),
            ("xsel", &["--clipboard", "--input"]),
        ];
        for &(cmd, args) in candidates {
            if let Ok(mut child) = Command::new(cmd).args(args).stdin(Stdio::piped()).spawn() {
                if let Some(mut stdin) = child.stdin.take() {
                    if stdin.write_all(text.as_bytes()).is_err() {
                        drop(stdin);
                        let _ = child.wait();
                        continue;
                    }
                }
                if child.wait().is_ok_and(|st| st.success()) {
                    return Ok(());
                }
            }
        }
        Err("clipboard copy requires wl-copy, xclip, or xsel on Linux".into())
    }
    #[cfg(target_os = "windows")]
    {
        let ps_args = [
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "[Console]::InputEncoding = [System.Text.Encoding]::UTF8; Set-Clipboard -Value ([Console]::In.ReadToEnd())",
        ];
        if let Ok(mut child) = Command::new("powershell")
            .args(ps_args)
            .stdin(Stdio::piped())
            .spawn()
        {
            let wrote = child
                .stdin
                .take()
                .is_some_and(|mut stdin| stdin.write_all(text.as_bytes()).is_ok());
            let waited_ok = child.wait().is_ok_and(|st| st.success());
            if wrote && waited_ok {
                return Ok(());
            }
        }
        let mut child = Command::new("clip")
            .stdin(Stdio::piped())
            .spawn()
            .map_err(|e| format!("clip.exe unavailable: {e}"))?;
        if let Some(mut stdin) = child.stdin.take() {
            if let Err(e) = stdin.write_all(text.as_bytes()) {
                drop(stdin);
                let _ = child.wait();
                return Err(format!("clip.exe write failed: {e}"));
            }
        }
        let st = child
            .wait()
            .map_err(|e| format!("clip.exe wait failed: {e}"))?;
        if !st.success() {
            return Err("clip.exe failed".into());
        }
        Ok(())
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        let _ = text;
        Err("clipboard copy helper is implemented for macOS, Linux, and Windows".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    fn write_exec_script(dir: &Path, name: &str, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join(name);
        std::fs::write(&path, body).expect("write test script");
        let mut perms = std::fs::metadata(&path).expect("stat script").permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&path, perms).expect("chmod script");
        path
    }

    #[cfg(unix)]
    #[test]
    fn cancellable_agent_kills_sleeping_subprocess_promptly_on_cancel() {
        let dir =
            std::env::temp_dir().join(format!("maac_agent_cancel_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let script = write_exec_script(&dir, "fake_sleep.sh", "#!/bin/sh\nexec sleep 30\n");

        let agent = DetectedAgent {
            kind: AgentKind::Claude,
            path: script,
        };
        let cancel = std::sync::Arc::new(AtomicBool::new(false));
        let cancel_trigger = std::sync::Arc::clone(&cancel);
        let trigger_thread = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            cancel_trigger.store(true, Ordering::Relaxed);
        });

        let started = Instant::now();
        let res = run_cli_agent_prompt_cancellable(
            &agent,
            &dir,
            "arrange drums",
            Duration::from_secs(30),
            Some(cancel.as_ref()),
        );
        let elapsed = started.elapsed();
        trigger_thread.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);

        let err = res.expect_err("cancelled subprocess must return Err");
        assert!(
            err.contains("cancelled"),
            "expected cancellation error, got: {err}"
        );
        assert!(
            elapsed < Duration::from_secs(3),
            "expected prompt termination on cancel, took {elapsed:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn cancellable_agent_enforces_timeout_and_echoes_on_success() {
        let dir =
            std::env::temp_dir().join(format!("maac_agent_timeout_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let sleep_script = write_exec_script(&dir, "sleep.sh", "#!/bin/sh\nexec sleep 30\n");
        let sleep_agent = DetectedAgent {
            kind: AgentKind::Codex,
            path: sleep_script,
        };
        let started = Instant::now();
        let timeout_res = run_cli_agent_prompt_cancellable(
            &sleep_agent,
            &dir,
            "hello",
            Duration::from_millis(120),
            None,
        );
        let elapsed = started.elapsed();
        let timeout_err = timeout_res.expect_err("timed out subprocess must fail");
        assert!(
            timeout_err.contains("timed out"),
            "expected timeout error, got: {timeout_err}"
        );
        assert!(
            elapsed < Duration::from_secs(3),
            "timeout took unexpectedly long: {elapsed:?}"
        );

        let echo_script = write_exec_script(&dir, "echo.sh", "#!/bin/sh\ncat\n");
        let echo_agent = DetectedAgent {
            kind: AgentKind::Gemini,
            path: echo_script,
        };
        let cancel = AtomicBool::new(false);
        let (reply, _) = run_cli_agent_prompt_cancellable(
            &echo_agent,
            &dir,
            "hello from plugin",
            Duration::from_secs(5),
            Some(&cancel),
        )
        .expect("echo script should succeed");
        assert_eq!(reply, "hello from plugin");

        cancel.store(true, Ordering::Relaxed);
        let pre_cancelled = run_cli_agent_prompt_cancellable(
            &echo_agent,
            &dir,
            "should not launch",
            Duration::from_secs(5),
            Some(&cancel),
        );
        assert!(pre_cancelled.is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn large_stdin_and_stdout_pipe_does_not_deadlock() {
        // 256 KiB exceeds the 64 KiB OS pipe buffer on both macOS and Linux;
        // `/bin/cat` echoes stdin directly to stdout, which would deadlock if
        // stdin were written synchronously before draining stdout.
        let large_prompt = "maac-prompt-line-0123456789abcdef\n".repeat(8_000);
        assert!(large_prompt.len() > 256 * 1024);

        let cmd = Command::new("/bin/cat");
        let (reply, _elapsed_ms) = run_command_with_stdin_and_timeout(
            cmd,
            "CatTest",
            "/bin/cat",
            &large_prompt,
            Duration::from_secs(10),
        )
        .expect("large prompt roundtrip should not deadlock");
        assert_eq!(reply.len(), large_prompt.trim().len());
    }

    #[cfg(unix)]
    #[test]
    fn hung_agent_subprocess_is_killed_on_timeout() {
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", "exec sleep 30"]);
        let started = Instant::now();
        let err = run_command_with_stdin_and_timeout(
            cmd,
            "HangTest",
            "/bin/sh",
            "hello",
            Duration::from_millis(150),
        )
        .expect_err("hung subprocess should time out");
        assert!(
            err.contains("timed out"),
            "expected timeout message, got: {err}"
        );
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "timeout took too long: {:?}",
            started.elapsed()
        );
    }
}
