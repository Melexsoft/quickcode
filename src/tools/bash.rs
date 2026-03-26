use std::io::Read as _;
use std::time::Duration;

use async_trait::async_trait;
use portable_pty::{CommandBuilder, PtySize};
use serde_json::Value;

use super::{Tool, ToolContext, ToolOutput};
use crate::errors::*;

const DEFAULT_TIMEOUT_MS: u64 = 60_000;
const MAX_TIMEOUT_MS: u64 = 600_000;
const MAX_OUTPUT_BYTES: usize = 30 * 1024; // 30 KB

pub struct BashTool;

#[async_trait]
impl Tool for BashTool {
    fn name(&self) -> &str {
        "bash"
    }

    fn description(&self) -> &str {
        "Execute a shell command. Returns stdout, stderr, and exit code."
    }

    fn parameters_schema(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "command": {
                    "type": "string",
                    "description": "Shell command to execute"
                },
                "timeout_ms": {
                    "type": "integer",
                    "description": "Timeout in milliseconds (default 60000, max 600000)"
                },
                "description": {
                    "type": "string",
                    "description": "Description of what the command does"
                }
            },
            "required": ["command"]
        })
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput> {
        let command = args["command"]
            .as_str()
            .ok_or_else(|| QuickcodeError::Tool("missing required argument: command".into()))?;

        let timeout_ms = args["timeout_ms"]
            .as_u64()
            .unwrap_or(DEFAULT_TIMEOUT_MS)
            .min(MAX_TIMEOUT_MS);

        // Check bash permission
        ctx.permission
            .check(
                &ctx.session_id,
                crate::permission::PERM_BASH,
                command,
                &ctx.permission_rules,
                None,
            )
            .await?;

        // Run inside a PTY so interactive programs (editors, REPLs, etc.) behave
        // correctly (spec §8.1 / `bun-pty` reference).
        let instance_dir = ctx.instance_dir.clone();
        let command_str = command.to_string();
        let timeout_dur = Duration::from_millis(timeout_ms);

        let pty_result: Result<(i32, Vec<u8>)> = tokio::task::spawn_blocking(move || {
            let pty_system = portable_pty::native_pty_system();
            let pair = pty_system
                .openpty(PtySize {
                    rows: 24,
                    cols: 200,
                    pixel_width: 0,
                    pixel_height: 0,
                })
                .map_err(|e| QuickcodeError::Tool(format!("PTY open failed: {}", e)))?;

            let mut cmd = CommandBuilder::new("bash");
            cmd.args(["-c", &command_str]);
            cmd.cwd(&instance_dir);

            let mut child = pair
                .slave
                .spawn_command(cmd)
                .map_err(|e| QuickcodeError::Tool(format!("PTY spawn failed: {}", e)))?;

            // Drop the slave end so the master gets EOF when the child exits
            drop(pair.slave);

            let mut reader = pair
                .master
                .try_clone_reader()
                .map_err(|e| QuickcodeError::Tool(format!("PTY reader failed: {}", e)))?;

            let start = std::time::Instant::now();
            let mut output_buf = Vec::new();
            let mut tmp = [0u8; 4096];

            loop {
                // Check for timeout
                if start.elapsed() >= timeout_dur {
                    let _ = child.kill();
                    return Err(QuickcodeError::Tool(format!(
                        "Command timed out after {}ms",
                        timeout_dur.as_millis()
                    )));
                }

                // Check if child has exited
                if let Ok(Some(_)) = child.try_wait() {
                    // Drain remaining output
                    loop {
                        match reader.read(&mut tmp) {
                            Ok(0) | Err(_) => break,
                            Ok(n) => output_buf.extend_from_slice(&tmp[..n]),
                        }
                    }
                    break;
                }

                // Read available output (non-blocking via short read)
                match reader.read(&mut tmp) {
                    Ok(0) => break,
                    Ok(n) => output_buf.extend_from_slice(&tmp[..n]),
                    Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(std::time::Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }

            let exit_code = child
                .wait()
                .ok()
                .map(|s| s.exit_code() as i32)
                .unwrap_or(-1);

            Ok((exit_code, output_buf))
        })
        .await
        .map_err(|e| QuickcodeError::Other(anyhow::anyhow!("PTY task failed: {}", e)))?;

        let (exit_code, stdout_bytes) = match pty_result {
            Ok(r) => r,
            Err(e) => return Err(e),
        };

        // PTY merges stdout+stderr; present as stdout with empty stderr
        let stderr_bytes: Vec<u8> = vec![];

        // Truncate combined output to MAX_OUTPUT_BYTES
        let stdout_str = String::from_utf8_lossy(&stdout_bytes).into_owned();
        let stderr_str = String::from_utf8_lossy(&stderr_bytes).into_owned();

        let (stdout_display, stderr_display) = truncate_combined(&stdout_str, &stderr_str);

        let output = format!(
            "Exit code: {}\nStdout:\n{}\nStderr:\n{}",
            exit_code, stdout_display, stderr_display
        );

        Ok(ToolOutput::text(output))
    }
}

/// Truncate stdout + stderr so their combined byte length does not exceed
/// MAX_OUTPUT_BYTES. Stdout is given priority; stderr is truncated if needed.
fn truncate_combined(stdout: &str, stderr: &str) -> (String, String) {
    let stdout_bytes = stdout.len();
    let stderr_bytes = stderr.len();

    if stdout_bytes + stderr_bytes <= MAX_OUTPUT_BYTES {
        return (stdout.to_string(), stderr.to_string());
    }

    // Allocate up to half each, prioritising stdout
    let half = MAX_OUTPUT_BYTES / 2;

    let (stdout_limit, stderr_limit) = if stdout_bytes <= half {
        let remaining = MAX_OUTPUT_BYTES - stdout_bytes;
        (stdout_bytes, remaining)
    } else if stderr_bytes <= half {
        let remaining = MAX_OUTPUT_BYTES - stderr_bytes;
        (remaining, stderr_bytes)
    } else {
        (half, half)
    };

    let out = truncate_str(stdout, stdout_limit);
    let err = truncate_str(stderr, stderr_limit);
    (out, err)
}

fn truncate_str(s: &str, limit: usize) -> String {
    if s.len() <= limit {
        return s.to_string();
    }
    // Find a valid UTF-8 boundary
    let mut boundary = limit;
    while !s.is_char_boundary(boundary) {
        boundary -= 1;
    }
    format!("{}\n[...truncated]", &s[..boundary])
}
