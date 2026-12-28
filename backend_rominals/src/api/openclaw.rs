//! Sends WhatsApp group messages through the OpenClaw CLI, the same way the
//! LeetCode tracker does: `openclaw message send --channel whatsapp`, run
//! either natively or inside a Docker container (`docker exec <container>
//! node dist/index.js ...`).
//!
//! Delivery rules (also the tracker's):
//! - A send is retried, with backoff, only when the CLI could not be started.
//! - Once the CLI has started, a timeout or non-zero exit is not retried:
//!   WhatsApp may already have received the message, and a retry could post
//!   it twice.

use crate::env::env_value;
use std::error::Error;
use std::io::{self, Read};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

const SEND_TIMEOUT: Duration = Duration::from_secs(60);
const LAUNCH_RETRIES: u32 = 3;
const DOCKER_DESKTOP_CLI: &str = r"Programs\DockerDesktop\resources\bin\docker.exe";

#[derive(Clone, Debug)]
pub struct OpenClawSender {
    bin: String,
    container: Option<String>,
    target: String,
    dry_run: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum SendOutcome {
    Sent {
        detail: String,
    },
    /// `attempted` is true when the CLI started, so the message may still
    /// have been delivered.
    Failed {
        attempted: bool,
        detail: String,
    },
}

/// A WhatsApp group JID: digits and hyphens, ending in `@g.us`. Invite
/// links and phone numbers are rejected.
pub fn is_group_jid(target: &str) -> bool {
    match target.strip_suffix("@g.us") {
        Some(id) => !id.is_empty() && id.chars().all(|c| c.is_ascii_digit() || c == '-'),
        None => false,
    }
}

/// `docker` from PATH, or Docker Desktop's CLI where the installer puts it.
fn default_docker_bin() -> String {
    if let Some(local) = env_value("LOCALAPPDATA") {
        let candidate = std::path::Path::new(&local).join(DOCKER_DESKTOP_CLI);
        if candidate.is_file() {
            return candidate.to_string_lossy().into_owned();
        }
    }
    "docker".to_string()
}

/// Keeps the program away from the console the dashboard is drawn in.
fn hide_window(command: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    let _ = command;
}

/// Whoever sets it wants no messages, so a value that can't be read, such as
/// `ture`, holds them back too.
fn means_dry_run(raw: &str) -> bool {
    crate::env::parse_env_bool(raw).unwrap_or(true)
}

impl OpenClawSender {
    pub fn from_env() -> Result<Self, Box<dyn Error>> {
        let target = env_value("ROMINALS_WHATSAPP_GROUP_JID").ok_or_else(|| {
            io::Error::other(
                "Set ROMINALS_WHATSAPP_GROUP_JID to the group's ID (it ends in @g.us). \
                 List groups with: openclaw directory groups list --channel whatsapp --json",
            )
        })?;
        if !is_group_jid(&target) {
            return Err(io::Error::other(format!(
                "ROMINALS_WHATSAPP_GROUP_JID '{target}' is not a group ID ending in @g.us. \
                 An invite link is not the group ID."
            ))
            .into());
        }
        let container = env_value("ROMINALS_OPENCLAW_CONTAINER");
        let bin = env_value("ROMINALS_OPENCLAW_BIN").unwrap_or_else(|| {
            if container.is_some() {
                default_docker_bin()
            } else {
                "openclaw".to_string()
            }
        });
        let dry_run = env_value("ROMINALS_ALERTS_DRY_RUN").is_some_and(|raw| means_dry_run(&raw));
        Ok(Self {
            bin,
            container,
            target,
            dry_run,
        })
    }

    pub fn target(&self) -> &str {
        &self.target
    }

    pub fn dry_run(&self) -> bool {
        self.dry_run
    }

    pub fn describe(&self) -> String {
        match &self.container {
            Some(container) => format!("OpenClaw in Docker container '{container}'"),
            None => format!("OpenClaw CLI '{}'", self.bin),
        }
    }

    fn args(&self, text: &str) -> Vec<String> {
        let mut args: Vec<String> = Vec::new();
        if let Some(container) = &self.container {
            args.extend(["exec", container, "node", "dist/index.js"].map(str::to_string));
        }
        args.extend(
            [
                "message",
                "send",
                "--channel",
                "whatsapp",
                "--target",
                &self.target,
                "--message",
                text,
                "--json",
            ]
            .map(str::to_string),
        );
        if self.dry_run {
            args.push("--dry-run".to_string());
        }
        args
    }

    /// Checks that the gateway's container is running, when one is used.
    pub fn preflight(&self) -> Result<(), Box<dyn Error>> {
        let Some(container) = &self.container else {
            return Ok(());
        };
        let mut command = Command::new(&self.bin);
        command
            .args(["inspect", "-f", "{{.State.Running}}", container])
            .stdin(Stdio::null());
        hide_window(&mut command);
        let output = command.output().map_err(|err| {
            io::Error::other(format!(
                "Could not run '{}': {err}. Install or start Docker Desktop.",
                self.bin
            ))
        })?;
        if String::from_utf8_lossy(&output.stdout).trim() == "true" {
            Ok(())
        } else {
            Err(io::Error::other(format!(
                "OpenClaw container '{container}' is not running. Start Docker Desktop, \
                 then run: docker start {container}"
            ))
            .into())
        }
    }

    pub fn send(&self, text: &str) -> SendOutcome {
        let mut detail = String::new();
        for attempt in 0..=LAUNCH_RETRIES {
            match self.run_once(text) {
                Ok(outcome) => return outcome,
                Err(err) => detail = format!("could not start {}: {err}", self.bin),
            }
            if attempt < LAUNCH_RETRIES {
                thread::sleep(Duration::from_secs(1 << attempt));
            }
        }
        SendOutcome::Failed {
            attempted: false,
            detail,
        }
    }

    /// `Err` only when the process could not be started.
    fn run_once(&self, text: &str) -> io::Result<SendOutcome> {
        let mut command = Command::new(&self.bin);
        command
            .args(self.args(text))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        hide_window(&mut command);
        let mut child = command.spawn()?;

        // Drain both pipes on their own threads so a chatty CLI can't block
        // on a full pipe while we wait for it to exit.
        let drain = |pipe: Option<Box<dyn Read + Send>>| {
            thread::spawn(move || {
                let mut buffer = String::new();
                if let Some(mut pipe) = pipe {
                    let _ = pipe.read_to_string(&mut buffer);
                }
                buffer
            })
        };
        let stdout = drain(
            child
                .stdout
                .take()
                .map(|p| Box::new(p) as Box<dyn Read + Send>),
        );
        let stderr = drain(
            child
                .stderr
                .take()
                .map(|p| Box::new(p) as Box<dyn Read + Send>),
        );

        let started = Instant::now();
        let status = loop {
            match child.try_wait()? {
                Some(status) => break Some(status),
                None if started.elapsed() >= SEND_TIMEOUT => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                None => thread::sleep(Duration::from_millis(100)),
            }
        };
        let out = stdout.join().unwrap_or_default();
        let err = stderr.join().unwrap_or_default();
        let mut detail = format!("stdout: {}\nstderr: {}", out.trim(), err.trim());
        if detail.len() > 4000 {
            let mut cut = detail.len() - 4000;
            while !detail.is_char_boundary(cut) {
                cut += 1;
            }
            detail = detail[cut..].to_string();
        }

        Ok(match status {
            Some(status) if status.success() => SendOutcome::Sent { detail },
            Some(status) => SendOutcome::Failed {
                attempted: true,
                detail: format!("exit={:?}\n{detail}", status.code()),
            },
            None => SendOutcome::Failed {
                attempted: true,
                detail: format!("timed out after {}s\n{detail}", SEND_TIMEOUT.as_secs()),
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sender(container: Option<&str>, dry_run: bool) -> OpenClawSender {
        OpenClawSender {
            bin: "docker".to_string(),
            container: container.map(str::to_string),
            target: "120363000000000000@g.us".to_string(),
            dry_run,
        }
    }

    #[test]
    fn a_dry_run_that_is_misspelled_still_sends_nothing() {
        for raw in ["1", "true", "YES", "on", "ture", "enabled"] {
            assert!(means_dry_run(raw), "{raw}");
        }
        for raw in ["0", "false", "No", "off"] {
            assert!(!means_dry_run(raw), "{raw}");
        }
    }

    #[test]
    fn group_jid_validation_rejects_links_and_numbers() {
        assert!(is_group_jid("120363000000000000@g.us"));
        assert!(is_group_jid("1234-5678@g.us"));
        assert!(!is_group_jid("@g.us"));
        assert!(!is_group_jid("+14165550123"));
        assert!(!is_group_jid("14165550123@s.whatsapp.net"));
        assert!(!is_group_jid("https://chat.whatsapp.com/ABC"));
    }

    #[test]
    fn docker_args_run_cli_inside_container() {
        let args = sender(Some("leetcode-openclaw"), false).args("hi");
        assert_eq!(
            args,
            [
                "exec",
                "leetcode-openclaw",
                "node",
                "dist/index.js",
                "message",
                "send",
                "--channel",
                "whatsapp",
                "--target",
                "120363000000000000@g.us",
                "--message",
                "hi",
                "--json"
            ]
        );
    }

    #[test]
    fn native_args_add_dry_run_flag() {
        let args = sender(None, true).args("hi");
        assert_eq!(args.first().map(String::as_str), Some("message"));
        assert_eq!(args.last().map(String::as_str), Some("--dry-run"));
    }

    #[test]
    fn missing_binary_is_reported_as_not_attempted() {
        let mut s = sender(None, true);
        s.bin = "rominals-no-such-binary-xyz".to_string();
        // Avoid the backoff sleeps by calling run_once directly.
        assert!(s.run_once("hi").is_err());
    }
}
