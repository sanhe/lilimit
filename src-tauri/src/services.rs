//! Services besides Codex and Claude. lilimit asks the command-line tool that
//! each of them provides, so it never sees a sign-in.

use std::{
    env, fs,
    io::{self, Read},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicU32, Ordering},
        Arc, Mutex, PoisonError,
    },
    thread,
    time::{Duration, Instant},
};

use chrono::{DateTime, Months, NaiveDate, NaiveTime, Utc};
use serde::Deserialize;
use serde_json::Value;

use crate::quota::UsageRow;

const TOOL_TIMEOUT: Duration = Duration::from_secs(60);
const LAST_OUTPUT_TIMEOUT: Duration = Duration::from_secs(1);
const MAX_OUTPUT_BYTES: u64 = 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Service {
    Copilot,
    Antigravity,
}

#[derive(Debug, PartialEq)]
pub struct Reading {
    pub plan: Option<String>,
    pub rows: Vec<UsageRow>,
}

#[derive(Debug, PartialEq)]
pub enum ServiceError {
    /// Something the user has to do first. The text says what.
    Setup(String),
    /// May pass by itself.
    Temporary(String),
}

struct ToolOutput {
    code: Option<i32>,
    stdout: String,
    /// Only searched for known phrases. It may name the account.
    stderr: String,
}

impl Service {
    pub fn name(self) -> &'static str {
        match self {
            Self::Copilot => "Copilot",
            Self::Antigravity => "Antigravity",
        }
    }

    pub fn tool(self) -> &'static str {
        match self {
            Self::Copilot => "gh",
            Self::Antigravity => "agy",
        }
    }

    fn args(self) -> &'static [&'static str] {
        match self {
            Self::Copilot => &["api", "--hostname", "github.com", "copilot_internal/user"],
            Self::Antigravity => &["usage", "--json"],
        }
    }

    /// Asks the tool at `binary`, which may take a while.
    pub fn read(self, binary: Option<&Path>, now: DateTime<Utc>) -> Result<Reading, ServiceError> {
        let Some(binary) = binary else {
            return Err(ServiceError::Setup(match self {
                Self::Copilot => {
                    "Install the GitHub CLI, then run \"gh auth login\" in a terminal.".to_string()
                }
                Self::Antigravity => {
                    "Install the Antigravity CLI, then run \"agy login\" in a terminal.".to_string()
                }
            }));
        };
        let output = run_tool(binary, self.args(), TOOL_TIMEOUT)
            .map_err(|error| ServiceError::Temporary(format!("{}: {error}", self.tool())))?;
        match self {
            Self::Copilot => read_copilot(&output, now),
            Self::Antigravity => read_antigravity(&output, now),
        }
    }

    fn unreachable(self) -> ServiceError {
        ServiceError::Temporary(format!("no connection to {}", self.name()))
    }
}

// ---------------------------------------------------------------------------
// GitHub Copilot
// ---------------------------------------------------------------------------

/// What `gh` exits with when nobody is signed in.
const GH_NEEDS_SIGN_IN: i32 = 4;

/// The quotas that Copilot reports, with the row each of them becomes. Premium
/// requests are what paid plans run out of.
const COPILOT_QUOTAS: [(&str, &str, &str); 3] = [
    ("premium_interactions", "monthly", "Premium"),
    ("chat", "copilot-chat", "Chat"),
    ("completions", "copilot-completions", "Completions"),
];

fn read_copilot(output: &ToolOutput, now: DateTime<Utc>) -> Result<Reading, ServiceError> {
    if output.code != Some(0) {
        let has_status = |status: &str| output.stderr.contains(&format!("HTTP {status}"));
        return Err(
            if output.code == Some(GH_NEEDS_SIGN_IN) || has_status("401") {
                ServiceError::Setup(
                    "Run \"gh auth login\" in a terminal to see Copilot.".to_string(),
                )
            } else if has_status("403") || has_status("404") {
                ServiceError::Setup("GitHub shows no Copilot limits for this account.".to_string())
            } else {
                Service::Copilot.unreachable()
            },
        );
    }
    let user = serde_json::from_str::<Value>(&output.stdout)
        .map_err(|_| Service::Copilot.unreachable())?;

    let resets_at = ["quota_reset_date_utc", "quota_reset_date"]
        .iter()
        .find_map(|key| parse_date(user.get(key)?.as_str()?));
    let window_minutes = resets_at.and_then(|resets_at| {
        let start = resets_at.checked_sub_months(Months::new(1))?;
        Some((resets_at - start).num_minutes() as f64)
    });
    let rows = COPILOT_QUOTAS
        .iter()
        .filter_map(|(key, id, title)| {
            let quota = user.get("quota_snapshots")?.get(key)?;
            let percent_left = copilot_percent_left(quota)?;
            Some(
                UsageRow::new(
                    *id,
                    *title,
                    100.0 - percent_left,
                    window_minutes,
                    resets_at,
                    now,
                )
                .with_detail(copilot_amount(quota)),
            )
        })
        .collect();
    Ok(Reading {
        plan: copilot_plan(&user),
        rows,
    })
}

fn copilot_percent_left(quota: &Value) -> Option<f64> {
    let number = |key: &str| quota.get(key).and_then(Value::as_f64);
    let flag = |key: &str| quota.get(key).and_then(Value::as_bool);
    let is_limited = flag("unlimited") != Some(true)
        && flag("has_quota") != Some(false)
        && number("entitlement") != Some(0.0);
    let percent = number("percent_remaining")?;
    // GitHub can report a full quota next to paid overage. One of them is wrong.
    let is_contradictory = percent >= 100.0
        && number("overage_count").is_some_and(|count| count > 0.0)
        && number("credits_used") == Some(0.0);
    (is_limited && !is_contradictory).then_some(percent)
}

/// `215 of 2,000`
fn copilot_amount(quota: &Value) -> Option<String> {
    let entitlement = quota.get("entitlement")?.as_f64()?;
    let remaining = quota
        .get("quota_remaining")
        .or_else(|| quota.get("remaining"))?
        .as_f64()?;
    let used = (entitlement - remaining).max(0.0);
    Some(format!(
        "{} of {}",
        group_thousands(used),
        group_thousands(entitlement)
    ))
}

fn copilot_plan(user: &Value) -> Option<String> {
    let text = |key: &str| user.get(key).and_then(Value::as_str);
    if text("access_type_sku").is_some_and(|sku| sku.starts_with("free")) {
        return Some("Free".to_string());
    }
    let plan = text("copilot_plan")?.replace('_', " ");
    let mut letters = plan.chars();
    let first = letters.next()?;
    Some(first.to_uppercase().chain(letters).collect())
}

fn parse_date(value: &str) -> Option<DateTime<Utc>> {
    if let Ok(time) = DateTime::parse_from_rfc3339(value) {
        return Some(time.with_timezone(&Utc));
    }
    let day = value.parse::<NaiveDate>().ok()?;
    Some(day.and_time(NaiveTime::MIN).and_utc())
}

fn group_thousands(value: f64) -> String {
    let digits = format!("{:.0}", value.round());
    let mut text = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            text.push(',');
        }
        text.push(digit);
    }
    text
}

// ---------------------------------------------------------------------------
// Antigravity
// ---------------------------------------------------------------------------

/// What `agy usage --json` prints. Documented by Google since agy 1.5.22.
#[derive(Deserialize)]
struct AntigravityReport {
    status: String,
    command: AntigravityCommand,
}

#[derive(Deserialize)]
struct AntigravityCommand {
    data: AntigravityUsage,
}

#[derive(Deserialize)]
struct AntigravityUsage {
    #[serde(default)]
    groups: Vec<AntigravityGroup>,
}

#[derive(Deserialize)]
struct AntigravityGroup {
    #[serde(alias = "display_name")]
    name: String,
    #[serde(default)]
    buckets: Vec<AntigravityBucket>,
}

#[derive(Deserialize)]
struct AntigravityBucket {
    #[serde(alias = "bucket_id")]
    id: String,
    #[serde(default)]
    window: Option<String>,
    #[serde(default)]
    remaining_fraction: Option<f64>,
    #[serde(default)]
    reset_time: Option<String>,
    #[serde(default)]
    disabled: bool,
}

const ANTIGRAVITY_SIGNED_OUT: [&str; 7] = [
    "select login method",
    "not logged in",
    "not signed in",
    "unauthenticated",
    "authentication required",
    "login required",
    "invalid_grant",
];

fn read_antigravity(output: &ToolOutput, now: DateTime<Utc>) -> Result<Reading, ServiceError> {
    let report = serde_json::from_str::<AntigravityReport>(&output.stdout);
    let report = match report {
        Ok(report) if output.code == Some(0) => report,
        _ => {
            let text = format!("{}\n{}", output.stderr, output.stdout).to_lowercase();
            return Err(
                if ANTIGRAVITY_SIGNED_OUT
                    .iter()
                    .any(|phrase| text.contains(phrase))
                {
                    ServiceError::Setup(
                        "Run \"agy login\" in a terminal to see Antigravity.".to_string(),
                    )
                } else if output.code == Some(0) || text.contains("unknown") {
                    ServiceError::Setup("Update agy to version 1.5.22 or later.".to_string())
                } else {
                    Service::Antigravity.unreachable()
                },
            );
        }
    };
    if report.status != "SUCCESS" {
        return Err(Service::Antigravity.unreachable());
    }

    let mut rows = Vec::new();
    for group in &report.command.data.groups {
        let family = group
            .name
            .trim_end_matches(" Models")
            .trim_end_matches(" models");
        for bucket in group.buckets.iter().filter(|bucket| !bucket.disabled) {
            let Some(left) = bucket.remaining_fraction else {
                continue;
            };
            let (window, minutes) = match bucket.window.as_deref() {
                Some("weekly") => (" weekly", Some(7.0 * 24.0 * 60.0)),
                Some("5h") => (" session", Some(5.0 * 60.0)),
                _ => ("", None),
            };
            let resets_at = bucket
                .reset_time
                .as_deref()
                .and_then(parse_date)
                // Zero stands for a window that has not started.
                .filter(|time| time.timestamp() > 0);
            rows.push(UsageRow::new(
                format!("antigravity-{}", bucket.id),
                format!("{family}{window}"),
                100.0 - left * 100.0,
                minutes,
                resets_at,
                now,
            ));
        }
    }
    Ok(Reading { plan: None, rows })
}

// ---------------------------------------------------------------------------
// Running a tool
// ---------------------------------------------------------------------------

/// An empty directory of our own. It also holds stand-ins for the commands
/// that open a browser, so that a signed-out tool cannot start a login.
struct Workspace(PathBuf);

impl Workspace {
    fn new() -> io::Result<Self> {
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
        static COUNT: AtomicU32 = AtomicU32::new(0);

        let path = env::temp_dir().join(format!(
            "lilimit-{}-{}-{}",
            std::process::id(),
            COUNT.fetch_add(1, Ordering::Relaxed),
            Utc::now().timestamp_micros()
        ));
        fs::DirBuilder::new().mode(0o700).create(&path)?;
        let workspace = Self(path);
        for command in ["open", "xdg-open"] {
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o700)
                .open(workspace.0.join(command))?;
            io::Write::write_all(&mut file, b"#!/bin/sh\nexit 1\n")?;
        }
        Ok(workspace)
    }

    /// The search path with our stand-ins first and the directory of the tool
    /// after them. Apps started from the desktop often lack the latter.
    fn search_path(&self, binary: &Path) -> Option<std::ffi::OsString> {
        let mut directories = vec![self.0.clone()];
        directories.extend(binary.parent().map(Path::to_path_buf));
        directories.extend(env::split_paths(&env::var_os("PATH").unwrap_or_default()));
        env::join_paths(directories).ok()
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn run_tool(binary: &Path, args: &[&str], timeout: Duration) -> Result<ToolOutput, String> {
    let workspace = Workspace::new().map_err(|error| error.to_string())?;
    let mut command = Command::new(binary);
    command
        .args(args)
        .current_dir(&workspace.0)
        .env("BROWSER", workspace.0.join("open"))
        .env("GH_PROMPT_DISABLED", "1")
        .env("GH_NO_UPDATE_NOTIFIER", "1")
        .env("AGY_CLI_DISABLE_AUTO_UPDATE", "true")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(path) = workspace.search_path(binary) {
        command.env("PATH", path);
    }
    let mut child = command.spawn().map_err(|error| error.to_string())?;

    // Read while the tool runs, or a full pipe would block it.
    let stdout = Capture::start(child.stdout.take());
    let stderr = Capture::start(child.stderr.take());
    let deadline = Instant::now() + timeout;
    let status = loop {
        if let Some(status) = child.try_wait().map_err(|error| error.to_string())? {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err("timed out".to_string());
        }
        thread::sleep(Duration::from_millis(50));
    };
    Ok(ToolOutput {
        code: status.code(),
        stdout: stdout.finish(),
        stderr: stderr.finish(),
    })
}

/// Collects what a tool prints.
struct Capture {
    bytes: Arc<Mutex<Vec<u8>>>,
    reader: thread::JoinHandle<()>,
}

impl Capture {
    fn start(stream: Option<impl Read + Send + 'static>) -> Self {
        let bytes = Arc::new(Mutex::new(Vec::new()));
        let target = Arc::clone(&bytes);
        let reader = thread::spawn(move || {
            let Some(stream) = stream else { return };
            let mut stream = stream.take(MAX_OUTPUT_BYTES);
            let mut block = [0; 8192];
            while let Ok(count @ 1..) = stream.read(&mut block) {
                let mut bytes = target.lock().unwrap_or_else(PoisonError::into_inner);
                bytes.extend_from_slice(&block[..count]);
            }
        });
        Self { bytes, reader }
    }

    /// Everything printed until the tool ended. A process that it left behind
    /// can keep the stream open, so the end of the stream is not waited for.
    fn finish(self) -> String {
        let deadline = Instant::now() + LAST_OUTPUT_TIMEOUT;
        while !self.reader.is_finished() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        let bytes = self.bytes.lock().unwrap_or_else(PoisonError::into_inner);
        String::from_utf8_lossy(&bytes).into_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> DateTime<Utc> {
        "2026-12-25T12:00:00Z".parse().unwrap()
    }

    fn output(code: i32, stdout: &str, stderr: &str) -> ToolOutput {
        ToolOutput {
            code: Some(code),
            stdout: stdout.to_string(),
            stderr: stderr.to_string(),
        }
    }

    fn summary(reading: &Reading) -> Vec<(&str, &str, f64, Option<&str>)> {
        reading
            .rows
            .iter()
            .map(|row| {
                (
                    row.id.as_str(),
                    row.title.as_str(),
                    row.percent_left.unwrap(),
                    row.detail.as_deref(),
                )
            })
            .collect()
    }

    #[test]
    fn reads_the_free_copilot_plan() {
        let body = r#"{
            "access_type_sku": "free_limited_copilot",
            "copilot_plan": "individual",
            "quota_snapshots": {
                "chat": {"percent_remaining": 100.0, "quota_remaining": 200.0, "entitlement": 200, "unlimited": false, "has_quota": true, "overage_count": 0, "credits_used": 0},
                "completions": {"percent_remaining": 89.2, "quota_remaining": 1785.0, "entitlement": 2000, "unlimited": false, "has_quota": true, "overage_count": 0, "credits_used": 215},
                "premium_interactions": {"percent_remaining": 0.0, "quota_remaining": 0.0, "entitlement": 0, "unlimited": false, "has_quota": false}
            },
            "quota_reset_date": "2027-01-01",
            "quota_reset_date_utc": "2027-01-01T00:00:00.000Z"
        }"#;
        let reading = read_copilot(&output(0, body, ""), now()).unwrap();
        assert_eq!(reading.plan.as_deref(), Some("Free"));
        assert_eq!(
            summary(&reading),
            [
                ("copilot-chat", "Chat", 100.0, Some("0 of 200")),
                (
                    "copilot-completions",
                    "Completions",
                    89.2,
                    Some("215 of 2,000")
                ),
            ]
        );
        let completions = &reading.rows[1];
        assert_eq!(
            completions.resets_at,
            Some("2027-01-01T00:00:00Z".parse().unwrap())
        );
        // December has 31 days.
        assert_eq!(completions.window_minutes, Some(31.0 * 24.0 * 60.0));
        assert!(completions.pace.is_some());
    }

    #[test]
    fn reads_a_paid_copilot_plan() {
        let body = |premium: &str| {
            format!(
                r#"{{"copilot_plan": "individual_pro", "quota_reset_date": "2027-01-01",
                    "quota_snapshots": {{"chat": {{"unlimited": true, "percent_remaining": 100.0}}, "premium_interactions": {premium}}}}}"#
            )
        };
        let used = body(r#"{"percent_remaining": 40.0, "remaining": 600, "entitlement": 1500}"#);
        let reading = read_copilot(&output(0, &used, ""), now()).unwrap();
        assert_eq!(reading.plan.as_deref(), Some("Individual pro"));
        assert_eq!(
            summary(&reading),
            [("monthly", "Premium", 40.0, Some("900 of 1,500"))]
        );

        let contradictory = body(
            r#"{"percent_remaining": 100.0, "remaining": 1500, "entitlement": 1500, "overage_count": 12, "credits_used": 0}"#,
        );
        let reading = read_copilot(&output(0, &contradictory, ""), now()).unwrap();
        assert!(reading.rows.is_empty());
    }

    #[test]
    fn explains_what_copilot_needs() {
        let error = |code, stderr| read_copilot(&output(code, "", stderr), now()).unwrap_err();
        let sign_in =
            ServiceError::Setup("Run \"gh auth login\" in a terminal to see Copilot.".to_string());
        assert_eq!(error(4, ""), sign_in);
        assert_eq!(error(1, "gh: Bad credentials (HTTP 401)"), sign_in);
        assert!(matches!(
            error(1, "gh: Not Found (HTTP 404)"),
            ServiceError::Setup(_)
        ));
        assert_eq!(
            error(1, "error connecting to api.github.com"),
            ServiceError::Temporary("no connection to Copilot".to_string())
        );
    }

    #[test]
    fn reads_the_antigravity_report() {
        let body = r#"{
            "status": "SUCCESS",
            "command": {"name": "usage", "data": {"groups": [
                {"name": "Gemini Models", "buckets": [
                    {"id": "gemini-weekly", "window": "weekly", "remaining_fraction": 0.86, "reset_time": "2026-12-28T18:40:27Z"},
                    {"id": "gemini-5h", "window": "5h", "remaining_fraction": 0.95, "reset_time": "1970-01-01T00:00:00Z"}
                ]},
                {"name": "Claude and GPT models", "buckets": [
                    {"id": "3p-weekly", "window": "weekly", "remaining_fraction": 0.25},
                    {"id": "3p-5h", "window": "5h", "remaining_fraction": 1.0, "disabled": true},
                    {"id": "3p-other", "window": "daily"}
                ]}
            ]}}
        }"#;
        let reading = read_antigravity(&output(0, body, ""), now()).unwrap();
        assert_eq!(
            summary(&reading),
            [
                ("antigravity-gemini-weekly", "Gemini weekly", 86.0, None),
                ("antigravity-gemini-5h", "Gemini session", 95.0, None),
                ("antigravity-3p-weekly", "Claude and GPT weekly", 25.0, None),
            ]
        );
        assert!(reading.rows[0].pace.is_some());
        assert_eq!(reading.rows[1].resets_at, None);
    }

    #[test]
    fn explains_what_antigravity_needs() {
        let error = |code, stdout, stderr| {
            read_antigravity(&output(code, stdout, stderr), now()).unwrap_err()
        };
        assert_eq!(
            error(1, "", "Select login method:"),
            ServiceError::Setup("Run \"agy login\" in a terminal to see Antigravity.".to_string())
        );
        let update = ServiceError::Setup("Update agy to version 1.5.22 or later.".to_string());
        assert_eq!(error(1, "", "unknown command \"usage\""), update);
        assert_eq!(error(0, "Weekly limit: 86%", ""), update);
        assert_eq!(
            error(1, "", "dial tcp: i/o timeout"),
            ServiceError::Temporary("no connection to Antigravity".to_string())
        );
    }

    #[test]
    fn runs_a_tool_away_from_the_browser() {
        let shell = Path::new("/bin/sh");
        let result = run_tool(
            shell,
            &[
                "-c",
                "command -v open; echo problem >&2; pwd; \"$BROWSER\" || exit 4",
            ],
            Duration::from_secs(10),
        )
        .unwrap();
        assert_eq!(result.code, Some(4));
        assert_eq!(result.stderr.trim(), "problem");
        let mut lines = result.stdout.lines();
        let (open, directory) = (lines.next().unwrap(), lines.next().unwrap());
        assert!(open.contains("lilimit-"), "{open}");
        assert!(directory.contains("lilimit-"), "{directory}");
        assert!(!Path::new(open).exists());

        // Something the tool left running does not hold up its answer.
        let started = Instant::now();
        let result = run_tool(
            shell,
            &["-c", "echo done; sleep 20 &"],
            Duration::from_secs(10),
        );
        assert_eq!(result.unwrap().stdout.trim(), "done");
        assert!(started.elapsed() < Duration::from_secs(8));

        let slow = run_tool(shell, &["-c", "sleep 5"], Duration::from_millis(100));
        assert_eq!(slow.err().as_deref(), Some("timed out"));
    }

    #[test]
    #[ignore = "needs the network and a signed-in gh"]
    fn reads_the_copilot_limits_of_this_account() {
        let gh = crate::tool_candidates("gh")
            .into_iter()
            .find(|path| path.is_file());
        let reading = Service::Copilot.read(gh.as_deref(), Utc::now());
        println!("{reading:#?}");
        assert!(reading.is_ok());
    }

    #[test]
    fn a_missing_tool_says_what_to_install() {
        let error = Service::Copilot.read(None, now()).unwrap_err();
        assert!(matches!(error, ServiceError::Setup(text) if text.contains("gh auth login")));
    }
}
