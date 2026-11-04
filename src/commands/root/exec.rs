use crate::cmd;
use std::process::Stdio;
use std::time::Duration;
use tokio::process::Command;
use tokio::time::timeout;

const EXEC_TIMEOUT: Duration = Duration::from_secs(45);
const MAX_OUTPUT_CHARS: usize = 4000;

cmd!(
    Exec,
    name: "exec",
    aliases: ["$"],
    category: "root",
    access: { owner_only: true },
    execute: |ctx| {
        let command = ctx.body.trim();
        if command.is_empty() {
            ctx.reply("Input command to execute.").await?;
            return Ok(());
        }

        let child = match Command::new("bash")
            .kill_on_drop(true)
            .arg("-c")
            .arg(command)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
        {
            Ok(child) => child,
            Err(e) => {
                ctx.reply(&format!("Failed to spawn process: {}", e)).await?;
                return Ok(());
            }
        };

        let output = match timeout(EXEC_TIMEOUT, child.wait_with_output()).await {
            Ok(Ok(output)) => output,
            Ok(Err(e)) => return Err(e.into()),
            Err(_) => {
                ctx.reply("Command execution timed out (limit: 45s). Process terminated.")
                    .await?;
                return Ok(());
            }
        };

        let result = if output.status.success() {
            let stdout = String::from_utf8_lossy(&output.stdout);
            if stdout.trim().is_empty() {
                String::from_utf8_lossy(&output.stderr)
            } else {
                stdout
            }
        } else {
            let stderr = String::from_utf8_lossy(&output.stderr);
            if stderr.trim().is_empty() {
                String::from_utf8_lossy(&output.stdout)
            } else {
                stderr
            }
        };

        let trimmed = result.trim();
        let final_reply = if trimmed.is_empty() {
            "Command executed with no output.".to_string()
        } else if trimmed.chars().count() > MAX_OUTPUT_CHARS {
            let truncated: String = trimmed.chars().take(MAX_OUTPUT_CHARS).collect();
            format!("{}...\n\n_(Output truncated)_", truncated)
        } else {
            trimmed.to_string()
        };

        ctx.reply(&final_reply).await?;
    }
);
