//! LLM backends that turn a raw transcript into clean text.

use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

use crate::config::{LlmConfig, resolve_secret};

/// Sends one system + user exchange and returns the model's reply text.
pub async fn complete(
    http: &reqwest::Client,
    config: &LlmConfig,
    system: &str,
    user: &str,
) -> Result<String> {
    match config {
        LlmConfig::Openai { base_url, model, api_key_env, api_key_file, extra, timeout_secs, .. } => {
            let mut body = json!({
                "model": model,
                "stream": false,
                "messages": [
                    { "role": "system", "content": system },
                    { "role": "user", "content": user },
                ],
            });
            for (name, value) in extra {
                body[name] = value.clone();
            }
            let url = format!("{}/chat/completions", base_url.trim_end_matches('/'));
            let mut request = http.post(&url).json(&body).timeout(Duration::from_secs(*timeout_secs));
            if let Some(key) = resolve_secret(api_key_env.as_deref(), api_key_file.as_deref())? {
                request = request.bearer_auth(key);
            }
            let response = request.send().await?;
            let status = response.status();
            let text = response.text().await?;
            if !status.is_success() {
                bail!("{url} returned {status}: {}", text.trim());
            }
            let reply: Value = serde_json::from_str(&text)
                .with_context(|| format!("unexpected chat response: {text}"))?;
            reply["choices"][0]["message"]["content"]
                .as_str()
                .map(str::to_owned)
                .ok_or_else(|| anyhow!("chat response has no message content: {text}"))
        }
        LlmConfig::ClaudeCli { command, model, timeout_secs } => {
            let run = claude_cli(command, model, system, user);
            tokio::time::timeout(Duration::from_secs(*timeout_secs), run)
                .await
                .map_err(|_| anyhow!("`{command}` timed out after {timeout_secs}s"))?
        }
    }
}

/// Runs the unmodified `claude` CLI as a plain text-in, text-out model: the
/// default system prompt is replaced, and tools, MCP servers, skills, settings
/// files, and session history are all switched off.
async fn claude_cli(command: &str, model: &str, system: &str, user: &str) -> Result<String> {
    let mut child = Command::new(command)
        .args(["--print", "--output-format", "text", "--model", model])
        .args(["--system-prompt", system])
        .args(["--tools", "", "--setting-sources", ""])
        .args(["--strict-mcp-config", "--disable-slash-commands", "--no-session-persistence"])
        // A neutral directory, so no project CLAUDE.md is picked up.
        .current_dir(std::env::temp_dir())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .with_context(|| format!("starting `{command}`"))?;
    let mut stdin = child.stdin.take().expect("stdin is piped");
    stdin.write_all(user.as_bytes()).await?;
    drop(stdin);
    let output = child.wait_with_output().await?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    if !output.status.success() {
        // In print mode, failures inside the run are reported on stdout.
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!("`{command}` failed ({}): {} {}", output.status, stdout.trim(), stderr.trim());
    }
    Ok(stdout.into_owned())
}
