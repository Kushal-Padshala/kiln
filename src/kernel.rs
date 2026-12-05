//! One persistent Python kernel per room (the `python` tool). kiln owns it, not the agent,
//! so variables survive the agent being put to sleep, resumed or switched to another model.

use serde_json::{json, Value};
use std::process::Stdio;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, oneshot};

const SCRIPT: &str = include_str!("kernel.py");

pub type Reply = oneshot::Sender<Value>;

/// A running kernel: cells go in one at a time; dropping it ends the kernel (its own
/// background commands are killed as it exits).
pub struct Kernel {
    tx: mpsc::UnboundedSender<(String, Reply)>,
    pid: Option<u32>,
}

pub fn available() -> bool {
    crate::provider::which("python3")
}

impl Kernel {
    pub fn start(cwd: &std::path::Path) -> Option<Kernel> {
        let mut child = tokio::process::Command::new("python3")
            .arg("-u")
            .arg("-c")
            .arg(SCRIPT)
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let pid = child.id();
        let mut stdin = child.stdin.take()?;
        let mut lines = BufReader::new(child.stdout.take()?).lines();
        let (tx, mut rx) = mpsc::unbounded_channel::<(String, Reply)>();
        tokio::spawn(async move {
            let mut n = 0u64;
            while let Some((code, reply)) = rx.recv().await {
                n += 1;
                let mut line = json!({"id": n, "code": code}).to_string();
                line.push('\n');
                if stdin.write_all(line.as_bytes()).await.is_err() {
                    let _ = reply.send(json!({"error": "the python kernel has exited"}));
                    break;
                }
                let got = loop {
                    match lines.next_line().await {
                        Ok(Some(l)) => match serde_json::from_str::<Value>(&l) {
                            Ok(v) if v["id"] == n => break Some(v),
                            _ => continue,
                        },
                        _ => break None,
                    }
                };
                let Some(v) = got else {
                    let _ = reply.send(json!({"error": "the python kernel exited (variables are gone; the next cell starts a fresh one)"}));
                    break;
                };
                let out = v["out"].as_str().unwrap_or("").to_string();
                let text = if v["error"] == true { format!("Error:\n{out}") } else { out };
                let _ = reply.send(json!({"text": text}));
            }
            // Closing stdin lets the kernel kill its background commands and exit.
            drop(stdin);
            let _ = tokio::time::timeout(std::time::Duration::from_secs(3), child.wait()).await;
            let _ = child.kill().await;
        });
        Some(Kernel { tx, pid })
    }

    /// Run one cell; the answer goes to `reply`. Fails if the kernel has gone.
    pub fn run(&self, code: String, reply: Reply) -> Result<(), Reply> {
        self.tx.send((code, reply)).map_err(|e| e.0 .1)
    }

    pub fn alive(&self) -> bool {
        !self.tx.is_closed()
    }

    /// Stop the cell that's running (Ctrl-C in the kernel); variables stay.
    pub fn interrupt(&self) {
        if let Some(pid) = self.pid {
            let _ = std::process::Command::new("kill").args(["-INT", &pid.to_string()]).status();
        }
    }
}
