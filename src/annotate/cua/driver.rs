//! Runs Cua Driver as a child that speaks MCP over its stdin and stdout, so no other program can
//! reach it. macOS counts a child's Accessibility and Screen Recording use as Bespoke's. The
//! driver exits when its stdin closes, so it can't outlive Bespoke.

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

const ANSWER: Duration = Duration::from_secs(20);

pub struct Driver {
    _child: Child,
    stdin: ChildStdin,
    lines: Lines<BufReader<ChildStdout>>,
    last_id: u64,
}

/// What a tool returned.
#[derive(Debug, Default)]
pub struct Answer {
    pub content: Vec<Value>,
    pub structured: Value,
    pub failed: bool,
}

impl Answer {
    /// Why the driver sent no input, like `background_unavailable`.
    pub fn refusal(&self) -> Option<&str> {
        self.structured["refusal"]["code"].as_str()
    }
}

/// The driver's command line and environment. It gets none of Bespoke's own variables, and
/// `DO_NOT_TRACK` turns its usage reporting off before any saved setting can turn it on. The
/// other switches say the same to a version that doesn't read that one. Its own `state` folder
/// keeps it apart from a Cua the user installed.
fn command(binary: &Path, state: &Path) -> Command {
    let mut command = Command::new(binary);
    command
        .args(["mcp", "--embedded", "--direct", "--no-overlay"])
        .env_clear()
        .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
        .env("DO_NOT_TRACK", "1")
        .env("CUA_DRIVER_RS_TELEMETRY_ENABLED", "false")
        .env("CUA_TELEMETRY_ENABLED", "false")
        // Bespoke pins the version. 0.88.2 never looks for a newer one, and others did.
        .env("CUA_DRIVER_RS_UPDATE_CHECK", "false")
        .env("CUA_DRIVER_EMBEDDED", "1")
        .env(
            "CUA_DRIVER_HOST_BUNDLE_ID",
            crate::app_handle::APP_IDENTIFIER,
        )
        .env("CUA_DRIVER_RS_HOME", state)
        .env("CUA_HOME", state)
        .current_dir("/")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    for name in ["HOME", "TMPDIR", "USER", "LOGNAME", "LANG"] {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    command
}

impl Driver {
    pub async fn start(binary: &Path, state: &Path) -> Result<Self> {
        let path = binary.to_owned();
        crate::runtime::spawn_blocking(move || super::check_signature(&path)).await??;
        std::fs::create_dir_all(state)?;
        Self::open(command(binary, state)).await
    }

    async fn open(mut command: Command) -> Result<Self> {
        let mut child = command.spawn().context("Couldn't start Cua Driver")?;
        let stdin = child.stdin.take().context("No stdin")?;
        let stdout = child.stdout.take().context("No stdout")?;
        let mut driver = Self {
            _child: child,
            stdin,
            lines: BufReader::new(stdout).lines(),
            last_id: 0,
        };
        let hello = json!({
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": {"name": "bespoke", "version": env!("CARGO_PKG_VERSION")},
        });
        driver.request("initialize", hello).await?;
        driver
            .send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
            .await?;
        Ok(driver)
    }

    pub async fn call(&mut self, tool: &str, arguments: Value) -> Result<Answer> {
        let params = json!({"name": tool, "arguments": arguments});
        let mut result = self.request("tools/call", params).await?;
        Ok(Answer {
            content: match result["content"].take() {
                Value::Array(content) => content,
                _ => Vec::new(),
            },
            structured: result["structuredContent"].take(),
            failed: result["isError"] == true,
        })
    }

    async fn request(&mut self, method: &str, params: Value) -> Result<Value> {
        self.last_id += 1;
        let id = self.last_id;
        self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
            .await?;
        let answer = async {
            while let Some(line) = self.lines.next_line().await? {
                let Ok(mut message) = serde_json::from_str::<Value>(&line) else {
                    continue;
                };
                if message["id"] != id {
                    continue;
                }
                if let Some(why) = message["error"]["message"].as_str() {
                    bail!("Cua Driver: {why}");
                }
                return Ok(message["result"].take());
            }
            bail!("Cua Driver stopped")
        };
        tokio::time::timeout(ANSWER, answer)
            .await
            .context("Cua Driver didn't answer")?
    }

    async fn send(&mut self, message: &Value) -> Result<()> {
        let line = format!("{message}\n");
        self.stdin
            .write_all(line.as_bytes())
            .await
            .context("Cua Driver stopped")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use tokio::net::TcpListener;

    fn binary() -> PathBuf {
        std::env::var_os("BESPOKE_TEST_CUA")
            .expect("set BESPOKE_TEST_CUA to a cua-driver")
            .into()
    }

    /// Runs the driver through a proxy that answers nothing, and reports whether it called out.
    async fn calls_out(telemetry: bool) -> bool {
        let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}", proxy.local_addr().unwrap());
        let state = tempfile::tempdir().unwrap();
        let mut command = command(&binary(), state.path());
        for name in ["HTTPS_PROXY", "HTTP_PROXY", "ALL_PROXY"] {
            command.env(name, &address);
        }
        if telemetry {
            command
                .env_remove("DO_NOT_TRACK")
                .env("CUA_DRIVER_RS_TELEMETRY_ENABLED", "true")
                .env("CUA_TELEMETRY_ENABLED", "true");
        }
        let mut driver = Driver::open(command).await.unwrap();
        driver
            .call("list_windows", json!({"pid": std::process::id()}))
            .await
            .unwrap();
        let called = tokio::time::timeout(Duration::from_secs(8), proxy.accept())
            .await
            .is_ok();
        drop(driver);
        called
    }

    #[tokio::test]
    #[ignore = "needs BESPOKE_TEST_CUA"]
    async fn the_driver_reports_nothing() {
        // With reporting on it does call out, so the proxy would have caught it.
        let (off, on) = tokio::join!(calls_out(false), calls_out(true));
        assert!(on, "the proxy can't see the driver's requests");
        assert!(!off, "the driver called out with reporting off");
    }

    #[tokio::test]
    async fn a_driver_that_exits_says_so() {
        let mut command = Command::new("/usr/bin/true");
        command.stdin(Stdio::piped()).stdout(Stdio::piped());
        let error = Driver::open(command).await.err().unwrap();
        assert!(error.to_string().contains("stopped"), "{error}");
    }
}
