//! Local CLI agent auto-detection (`claude`, `agy`, `codex`, `gemini`),
//! non-interactive turn execution, and cross-platform clipboard copying.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Instant;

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

    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(prompt.as_bytes());
    }

    let output = child
        .wait_with_output()
        .map_err(|e| format!("{} execution failed: {e}", agent.kind.label()))?;

    let elapsed_ms = started.elapsed().as_millis() as u64;
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();

    if !output.status.success() && stdout.is_empty() {
        return Err(format!(
            "{} exited with {}: {}",
            agent.kind.label(),
            output.status,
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
            stdin
                .write_all(text.as_bytes())
                .map_err(|e| format!("pbcopy write failed: {e}"))?;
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
            if wrote && child.wait().is_ok_and(|st| st.success()) {
                return Ok(());
            }
        }
        let mut child = Command::new("clip")
            .stdin(Stdio::piped())
            .spawn()
            .map_err(|e| format!("clip.exe unavailable: {e}"))?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin
                .write_all(text.as_bytes())
                .map_err(|e| format!("clip.exe write failed: {e}"))?;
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
