//! `hex slippy` control types, CLI subcommands, and human-readable output.

use std::time::Duration;

use clap::Subcommand;
use serde::{Deserialize, Serialize};

use super::cli::{self, Output};
use super::{ControlCommand, ControlError};
use crate::slippy::{Message, Role, Status, Task};

/// Default `--wait` timeout for `hex slippy send --wait`.
pub const SLIPPY_DEFAULT_WAIT_SECS: u64 = 120;
/// Maximum `--timeout` allowed for `hex slippy send --wait`.
pub const SLIPPY_MAX_WAIT_SECS: u64 = 600;
/// Control transport deadline for non-waiting Slippy network calls.
pub const SLIPPY_NETWORK_DEADLINE: Duration = Duration::from_secs(30);
/// Default thread count returned by `hex slippy list`.
pub const SLIPPY_DEFAULT_LIST_LIMIT: usize = 20;
/// Maximum thread count returned by `hex slippy list`.
pub const SLIPPY_MAX_LIST_LIMIT: usize = 100;

/// Live SSE streaming snapshot for an in-flight Slippy thread.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SlippyLiveReport {
    pub status: Status,
    pub phase: String,
    pub text: String,
}

/// Reply for `hex slippy send`.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SlippySendReport {
    pub ts: String,
    pub task_status: Status,
    pub waited: bool,
    pub answer: Option<String>,
    pub answer_ts: Option<String>,
    pub submit_ms: f64,
    pub first_token_ms: Option<f64>,
    pub final_render_ms: Option<f64>,
    pub task: Task,
    #[serde(default)]
    pub messages: Vec<Message>,
}

/// Reply for `hex slippy get <ts>` and `hex slippy status <ts>`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SlippyThreadReport {
    pub ts: String,
    pub task_status: Status,
    pub answer: Option<String>,
    pub answer_ts: Option<String>,
    pub live: Option<SlippyLiveReport>,
    pub task: Task,
    #[serde(default)]
    pub messages: Vec<Message>,
}

/// Reply for `hex slippy status` (without a thread timestamp).
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SlippyStatusReport {
    pub active: bool,
    pub signed_in: bool,
    pub needs_reauth: bool,
    pub origin: Option<String>,
    pub task_count: usize,
    pub active_count: usize,
    pub waiting_count: usize,
    pub unread_count: usize,
    pub error: Option<String>,
}

/// `hex slippy`: headless Slippy requests and thread inspection through the running Hex.
#[derive(Subcommand, Debug)]
pub enum SlippyCommand {
    /// Submit a Slippy prompt (or follow-up reply with `--thread`) without opening the HUD.
    Send {
        /// Prompt text to send to Slippy.
        prompt: String,
        /// Existing thread timestamp (`ts`) to send a follow-up reply to.
        #[arg(long, value_name = "TS")]
        thread: Option<String>,
        /// Wait for Slippy to reach a terminal state and return the answer and timings.
        #[arg(long)]
        wait: bool,
        /// Maximum seconds to wait when `--wait` is set (default 120, max 600).
        #[arg(long, value_name = "SECS", requires = "wait")]
        timeout: Option<u64>,
        #[command(flatten)]
        output: Output,
    },
    /// Inspect one Slippy thread by timestamp without opening the HUD.
    #[command(visible_alias = "show")]
    Get {
        /// Thread timestamp (`ts`).
        #[arg(value_name = "TS")]
        ts: String,
        #[command(flatten)]
        output: Output,
    },
    /// Show Slippy worker status, or inspect one thread when given a timestamp.
    Status {
        /// Optional thread timestamp (`ts`); when given, behaves like `hex slippy get <ts>`.
        #[arg(value_name = "TS")]
        ts: Option<String>,
        #[command(flatten)]
        output: Output,
    },
    /// List recent Slippy threads, newest first.
    List {
        /// Maximum threads to return (default 20, max 100).
        #[arg(long)]
        limit: Option<usize>,
        #[command(flatten)]
        output: Output,
    },
}

pub fn check_timeout(timeout: Option<u64>) -> Result<u64, ControlError> {
    let secs = timeout.unwrap_or(SLIPPY_DEFAULT_WAIT_SECS);
    if secs == 0 || secs > SLIPPY_MAX_WAIT_SECS {
        return Err(ControlError::new(
            "invalid-value",
            format!("--timeout must be between 1 and {SLIPPY_MAX_WAIT_SECS} seconds"),
        ));
    }
    Ok(secs)
}

pub fn check_limit(limit: Option<usize>) -> Result<u8, ControlError> {
    let limit = limit.unwrap_or(SLIPPY_DEFAULT_LIST_LIMIT);
    if limit == 0 || limit > SLIPPY_MAX_LIST_LIMIT {
        return Err(ControlError::new(
            "invalid-value",
            format!("--limit must be between 1 and {SLIPPY_MAX_LIST_LIMIT}"),
        ));
    }
    Ok(limit as u8)
}

pub fn wait_deadline(timeout: Option<u64>) -> Duration {
    let secs = timeout
        .unwrap_or(SLIPPY_DEFAULT_WAIT_SECS)
        .clamp(1, SLIPPY_MAX_WAIT_SECS);
    Duration::from_secs(secs + 15)
}

pub fn run_cli(command: SlippyCommand) -> u8 {
    match command {
        SlippyCommand::Send {
            prompt,
            thread,
            wait,
            timeout,
            output,
        } => {
            if wait && let Err(error) = check_timeout(timeout) {
                eprintln!("hex: {}", error.message);
                return 2;
            }
            cli::send(
                ControlCommand::SlippySend {
                    prompt,
                    thread,
                    wait,
                    timeout_secs: timeout,
                },
                output,
            )
        }
        SlippyCommand::Get { ts, output } => cli::send(ControlCommand::SlippyGet { ts }, output),
        SlippyCommand::Status {
            ts: Some(ts),
            output,
        } => cli::send(ControlCommand::SlippyGet { ts }, output),
        SlippyCommand::Status { ts: None, output } => {
            cli::send(ControlCommand::SlippyStatus, output)
        }
        SlippyCommand::List { limit, output } => {
            if let Err(error) = check_limit(limit) {
                eprintln!("hex: {}", error.message);
                return 2;
            }
            cli::send(ControlCommand::SlippyList { limit }, output)
        }
    }
}

fn status_word(status: Status) -> &'static str {
    match status {
        Status::Queued => "queued",
        Status::Running => "running",
        Status::Waiting => "waiting",
        Status::Done => "done",
        Status::Failed => "failed",
    }
}

pub(crate) fn human_send(report: &SlippySendReport) -> String {
    if !report.waited {
        return format!(
            "{}  {}  ({:.0} ms)\n",
            report.ts,
            status_word(report.task_status),
            report.submit_ms
        );
    }
    let mut timings = vec![format!("submit {:.0} ms", report.submit_ms)];
    if let Some(ms) = report.first_token_ms {
        timings.push(format!("first token {:.0} ms", ms));
    }
    if let Some(ms) = report.final_render_ms {
        timings.push(format!("final {:.0} ms", ms));
    }
    let mut out = format!(
        "Thread: {} ({} · {})\n",
        report.ts,
        status_word(report.task_status),
        timings.join(", ")
    );
    if let Some(answer) = &report.answer
        && !answer.trim().is_empty()
    {
        out.push('\n');
        out.push_str(answer.trim_end());
        out.push('\n');
    }
    out
}

pub(crate) fn human_thread(report: &SlippyThreadReport) -> String {
    let mut out = format!(
        "{}  {}  {}  ({} messages)\n",
        report.ts,
        status_word(report.task_status),
        report.task.title,
        report.messages.len()
    );
    for msg in &report.messages {
        let role = match msg.role {
            Role::User => "user",
            Role::Assistant => "assistant",
        };
        out.push_str(&format!("\n[{role}] {}\n", msg.text.trim_end()));
    }
    if let Some(live) = &report.live {
        let phase = if live.phase.is_empty() {
            status_word(live.status)
        } else {
            live.phase.as_str()
        };
        if live.text.trim().is_empty() {
            out.push_str(&format!("\n[streaming · {phase}]\n"));
        } else {
            out.push_str(&format!(
                "\n[streaming · {phase}] {}\n",
                live.text.trim_end()
            ));
        }
    }
    out
}

pub(crate) fn human_list(tasks: &[Task]) -> String {
    if tasks.is_empty() {
        return "No Slippy threads\n".into();
    }
    tasks
        .iter()
        .map(|task| {
            format!(
                "{}  {:7}  {}  {}\n",
                task.ts,
                status_word(task.status),
                format_minute(task.updated_at),
                task.title
            )
        })
        .collect()
}

pub(crate) fn human_status(report: &SlippyStatusReport) -> String {
    let mut out = if report.active {
        format!(
            "Slippy  active ({} threads: {} active, {} waiting, {} unread)\n",
            report.task_count, report.active_count, report.waiting_count, report.unread_count
        )
    } else if report.needs_reauth {
        "Slippy  sign-in required\n".to_string()
    } else {
        "Slippy  inactive (not signed in or disabled)\n".to_string()
    };
    if let Some(origin) = &report.origin {
        out.push_str(&format!("Origin  {origin}\n"));
    }
    if let Some(error) = &report.error {
        out.push_str(&format!("Error   {error}\n"));
    }
    out
}

fn format_minute(ms: u64) -> String {
    let iso = crate::meeting::query::iso_local(ms);
    iso.get(..16)
        .map_or(iso.clone(), |minute| minute.replace('T', " "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::slippy::Origin;

    #[test]
    fn timeout_and_limit_bounds_are_checked() {
        assert_eq!(check_timeout(None).unwrap(), SLIPPY_DEFAULT_WAIT_SECS);
        assert_eq!(check_timeout(Some(1)).unwrap(), 1);
        assert_eq!(
            check_timeout(Some(SLIPPY_MAX_WAIT_SECS)).unwrap(),
            SLIPPY_MAX_WAIT_SECS
        );
        assert_eq!(check_timeout(Some(0)).unwrap_err().code, "invalid-value");
        assert_eq!(
            check_timeout(Some(SLIPPY_MAX_WAIT_SECS + 1))
                .unwrap_err()
                .code,
            "invalid-value"
        );

        assert_eq!(check_limit(None).unwrap(), SLIPPY_DEFAULT_LIST_LIMIT as u8);
        assert_eq!(check_limit(Some(1)).unwrap(), 1);
        assert_eq!(
            check_limit(Some(SLIPPY_MAX_LIST_LIMIT)).unwrap(),
            SLIPPY_MAX_LIST_LIMIT as u8
        );
        assert_eq!(check_limit(Some(0)).unwrap_err().code, "invalid-value");
        assert_eq!(
            check_limit(Some(SLIPPY_MAX_LIST_LIMIT + 1))
                .unwrap_err()
                .code,
            "invalid-value"
        );
    }

    #[test]
    fn human_formatters_render_concise_output() {
        let task = Task {
            change_seq: 0,
            meta_version: 0,
            archived: false,
            attention_seq: None,
            latest_assistant_seq: None,
            title_source: None,
            ts: "1796000001.000001".into(),
            origin: Origin::Dictation,
            title: "What is 2 + 2?".into(),
            status: Status::Done,
            seq: 2,
            created_at: 1_796_000_001_000,
            updated_at: 1_796_000_002_000,
            active_tasks: vec![],
        };
        let send = SlippySendReport {
            ts: task.ts.clone(),
            task_status: Status::Done,
            waited: true,
            answer: Some("4".into()),
            answer_ts: Some("1796000001.000002".into()),
            submit_ms: 142.3,
            first_token_ms: Some(612.8),
            final_render_ms: Some(1245.1),
            task: task.clone(),
            messages: vec![],
        };
        let rendered = human_send(&send);
        assert!(rendered.contains(
            "Thread: 1796000001.000001 (done · submit 142 ms, first token 613 ms, final 1245 ms)"
        ));
        assert!(rendered.ends_with("\n\n4\n"));

        let listed = human_list(&[task]);
        assert!(listed.contains("1796000001.000001"));
        assert!(listed.contains("done"));
        assert!(listed.contains("What is 2 + 2?"));
        assert_eq!(human_list(&[]), "No Slippy threads\n");
    }
}
