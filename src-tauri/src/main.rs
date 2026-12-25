mod alerts;
mod history;
mod notify;
mod pricing;
mod quota;
mod services;
mod updates;

use std::{
    collections::HashSet,
    env, fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Condvar, Mutex, MutexGuard, PoisonError,
    },
    thread,
    time::{Duration, Instant, SystemTime},
};

use chrono::{DateTime, Local, SecondsFormat, Timelike, Utc};
use serde::{Deserialize, Serialize};
#[cfg(test)]
use serde_json::json;
use serde_json::Value;
use tauri::{
    image::Image,
    menu::{Menu, MenuItem, PredefinedMenuItem},
    tray::TrayIconBuilder,
    AppHandle, Emitter, LogicalSize, Manager, PhysicalPosition, Position, Runtime, Size,
    WebviewWindow, WindowEvent,
};
use tauri_plugin_global_shortcut::{GlobalShortcutExt, ShortcutState};

use alerts::AlertState;
use history::{HistoryRoots, HistoryStore, ProviderHistory};
use notify::AlertPermission;
use quota::{countdown, headline, SavedResets, UsageRow};
use services::{Service, ServiceError};
use updates::UpdateStatus;

const TOGGLE_WIDGET_ID: &str = "toggle_widget";
const SHOW_WIDGET_ID: &str = "show_widget";
const REFRESH_ID: &str = "refresh";
const SETTINGS_ID: &str = "settings";
const QUIT_ID: &str = "quit";
const UPDATE_ID: &str = "update";
const TRAY_ID: &str = "lilimit";
const TOGGLE_SHORTCUT: &str = "CommandOrControl+Shift+L";
/// Whether the system gave lilimit the shortcut. The menu names it only then.
/// Kept here because asking the shortcut plugin from its own handler, which
/// rebuilds the menu, would wait forever for a lock that the plugin holds.
static HAS_TOGGLE_SHORTCUT: AtomicBool = AtomicBool::new(false);
/// How soon after a toggle from the menu the shortcut, or the other way round,
/// is taken for the same key press.
const SAME_PRESS_INTERVAL: Duration = Duration::from_millis(500);
const SETTINGS_FILE: &str = "settings.json";
const COLLECTED_USAGE_FILE: &str = "collected_snapshot.json";
const COLLECTOR_STATE_FILE: &str = "collector_state.json";
const HISTORY_DIR: &str = "history";
const SIMPLE_WIDTH: f64 = 280.0;
const SIMPLE_HEIGHT: f64 = 140.0;
/// What a second row of providers adds to the mini view.
const SIMPLE_ROW_HEIGHT: f64 = 100.0;
const FULL_WIDTH: f64 = 360.0;
const FULL_HEIGHT: f64 = 600.0;
#[cfg(target_os = "macos")]
const WINDOW_CORNER_RADIUS: f64 = 12.0;
const MIN_SCALE: f64 = 0.8;
const MAX_SCALE: f64 = 2.0;
const DEFAULT_SCALE: f64 = 1.0;
const COLLECTION_REFRESH_INTERVAL: Duration = Duration::from_secs(5 * 60);
const LOW_POWER_REFRESH_INTERVAL: Duration = Duration::from_secs(30 * 60);
/// How often lilimit checks whether a refresh is due. Comparing clock times
/// this often also catches up soon after the computer wakes from sleep.
const REFRESH_CHECK_INTERVAL: Duration = Duration::from_secs(30);
/// Shortest pause before a refresh that is only due because a window reset.
const RESET_REFRESH_DELAY: Duration = Duration::from_secs(2 * 60);
/// `updated_at` is stamped when a collection finishes, a few seconds after it
/// became due. Without some tolerance the next one would find that reading a
/// little too young and skip it.
const COLLECTION_FRESHNESS_TOLERANCE: Duration = Duration::from_secs(45);
const WINDOW_POSITION_FLUSH_DELAY: Duration = Duration::from_millis(500);
const CLAUDE_REFRESH_INTERVAL: Duration = Duration::from_secs(5 * 60);
const LOCAL_HISTORY_REFRESH_INTERVAL: Duration = Duration::from_secs(15 * 60);
/// Longest stretch of reading logs before the numbers so far are shown.
const HISTORY_PASS_BUDGET: Duration = Duration::from_secs(3);
const HISTORY_SAVE_INTERVAL: Duration = Duration::from_secs(30);
const CLAUDE_RATE_LIMIT_BASE_BACKOFF: Duration = Duration::from_secs(5 * 60);
const CLAUDE_RATE_LIMIT_MAX_BACKOFF: Duration = Duration::from_secs(6 * 60 * 60);
const CLAUDE_WEEK_MINUTES: f64 = 7.0 * 24.0 * 60.0;
const CLI_STATUS_TIMEOUT: Duration = Duration::from_secs(5);
const CLI_LOGIN_TIMEOUT: Duration = Duration::from_secs(5 * 60);
#[cfg(target_os = "linux")]
const LINUX_BUNDLED_CODEX_CLI: &str = "/usr/lib/chatgpt/resources/codex";
const CODEX_DEFAULT_CHATGPT_BASE_URL: &str = "https://chatgpt.com/backend-api";
const CODEX_PAT_WHOAMI_URL: &str =
    "https://auth.openai.com/api/accounts/v1/user-auth-credential/whoami";
const CODEX_RESET_CREDITS_TIMEOUT: Duration = Duration::from_secs(4);
const CLAUDE_OAUTH_USAGE_URL: &str = "https://api.anthropic.com/api/oauth/usage";
/// More saved resets than this means the response is not what it seems.
const MAX_SAVED_RESETS: u32 = 50;
const CLAUDE_OAUTH_PROFILE_URL: &str = "https://api.anthropic.com/api/oauth/profile";
#[cfg(target_os = "macos")]
const CLAUDE_KEYCHAIN_SERVICE: &str = "Claude Code-credentials";
#[cfg(target_os = "macos")]
const CLAUDE_KEYCHAIN_READ_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
enum DisplayMode {
    Simple,
    Full,
}

fn default_display_mode() -> DisplayMode {
    DisplayMode::Simple
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
enum WidgetBackground {
    Auto,
    Dark,
    Light,
}

fn default_background() -> WidgetBackground {
    WidgetBackground::Auto
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
enum KeychainAccess {
    Off,
    Allow,
}

fn default_keychain_access() -> KeychainAccess {
    KeychainAccess::Off
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
enum LowPowerMode {
    Off,
    On,
    Automatic,
}

fn default_low_power_mode() -> LowPowerMode {
    LowPowerMode::Off
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
enum ToolbarDisplay {
    Text,
    Bars,
}

fn default_toolbar_display() -> ToolbarDisplay {
    ToolbarDisplay::Bars
}

/// Whether percentages count what is left or what is used.
#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
enum QuotaDisplay {
    #[default]
    Left,
    Used,
}

impl QuotaDisplay {
    fn percent(self, percent_left: f64) -> f64 {
        match self {
            Self::Left => percent_left,
            Self::Used => 100.0 - percent_left,
        }
    }

    fn word(self) -> &'static str {
        match self {
            Self::Left => "left",
            Self::Used => "used",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
enum ResetDisplay {
    #[default]
    Countdown,
    Clock,
}

fn default_check_updates() -> bool {
    true
}

fn default_scale() -> f64 {
    DEFAULT_SCALE
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct WindowPosition {
    x: i32,
    y: i32,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
struct WidgetSettings {
    #[serde(default = "default_display_mode")]
    display_mode: DisplayMode,
    #[serde(default = "default_background")]
    background: WidgetBackground,
    #[serde(default = "default_keychain_access")]
    keychain_access: KeychainAccess,
    #[serde(default = "default_low_power_mode")]
    low_power_mode: LowPowerMode,
    #[serde(default)]
    hide_claude_routines: bool,
    #[serde(default)]
    hide_email: bool,
    /// Whether to show the limits of these services as well.
    #[serde(default)]
    copilot: bool,
    #[serde(default)]
    antigravity: bool,
    #[serde(default)]
    alerts: bool,
    /// Whether to look for newer versions of lilimit.
    #[serde(default = "default_check_updates")]
    check_updates: bool,
    #[serde(default)]
    quota_display: QuotaDisplay,
    #[serde(default)]
    reset_display: ResetDisplay,
    #[serde(default = "default_toolbar_display")]
    toolbar_display: ToolbarDisplay,
    // UI scale factor applied as native webview zoom plus a matching window
    // resize, so fonts, meters, and charts grow together. Clamped on read and
    // save to MIN_SCALE..=MAX_SCALE.
    #[serde(default = "default_scale")]
    scale: f64,
    #[serde(default)]
    window_position: Option<WindowPosition>,
}

impl Default for WidgetSettings {
    fn default() -> Self {
        Self {
            display_mode: DisplayMode::Simple,
            background: WidgetBackground::Auto,
            keychain_access: KeychainAccess::Off,
            low_power_mode: LowPowerMode::Off,
            hide_claude_routines: false,
            hide_email: false,
            copilot: false,
            antigravity: false,
            alerts: false,
            check_updates: default_check_updates(),
            quota_display: QuotaDisplay::Left,
            reset_display: ResetDisplay::Countdown,
            toolbar_display: ToolbarDisplay::Bars,
            scale: DEFAULT_SCALE,
            window_position: None,
        }
    }
}

impl WidgetSettings {
    fn services(&self) -> Vec<Service> {
        [
            (self.copilot, Service::Copilot),
            (self.antigravity, Service::Antigravity),
        ]
        .into_iter()
        .filter_map(|(is_on, service)| is_on.then_some(service))
        .collect()
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct ProviderUsage {
    name: String,
    #[serde(default)]
    account_email: Option<String>,
    #[serde(default)]
    plan_text: Option<String>,
    /// When the quota was read. Stays behind while a refresh keeps failing.
    #[serde(default)]
    updated_at: Option<String>,
    #[serde(default)]
    usage_rows: Vec<UsageRow>,
    /// The row that stands for the provider where there is room for one.
    #[serde(default)]
    headline_id: Option<String>,
    #[serde(default)]
    credits_remaining: Option<f64>,
    #[serde(default)]
    saved_resets: Option<SavedResets>,
    #[serde(default)]
    history: Option<ProviderHistory>,
    #[serde(default)]
    stale: bool,
    #[serde(default)]
    error: Option<String>,
}

impl ProviderUsage {
    /// A successful reading made at `now`.
    fn read(name: &str, usage_rows: Vec<UsageRow>, now: DateTime<Utc>) -> Self {
        Self {
            name: name.to_string(),
            updated_at: Some(now.to_rfc3339_opts(SecondsFormat::Secs, true)),
            headline_id: headline(&usage_rows).map(|row| row.id.clone()),
            usage_rows,
            ..Self::default()
        }
    }

    fn headline(&self) -> Option<&UsageRow> {
        let id = self.headline_id.as_deref()?;
        self.usage_rows.iter().find(|row| row.id == id)
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct UsageSnapshotFile {
    updated_at: String,
    providers: Vec<ProviderUsage>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct CollectorState {
    #[serde(default)]
    claude_next_attempt_at: Option<String>,
    #[serde(default)]
    claude_rate_limit_failures: u32,
    #[serde(default)]
    alerts: AlertState,
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
enum SnapshotStatus {
    Ready,
    /// Nothing was read yet. `error` says why, once an attempt has failed.
    Missing,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct UsageSnapshotResponse {
    status: SnapshotStatus,
    /// Grows with every response, so that a window can drop one that was
    /// overtaken by a newer one.
    revision: u64,
    updated_at: Option<String>,
    providers: Vec<ProviderUsage>,
    error: Option<String>,
}

impl UsageSnapshotResponse {
    fn new(snapshot: Option<UsageSnapshotFile>, error: Option<String>) -> Self {
        static REVISION: AtomicU64 = AtomicU64::new(1);
        let revision = REVISION.fetch_add(1, Ordering::Relaxed);
        match snapshot {
            Some(snapshot) => Self {
                status: SnapshotStatus::Ready,
                revision,
                updated_at: Some(snapshot.updated_at),
                providers: snapshot.providers,
                error,
            },
            None => Self {
                status: SnapshotStatus::Missing,
                revision,
                updated_at: None,
                providers: Vec::new(),
                error,
            },
        }
    }
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
enum ProviderPage {
    Usage,
    Status,
}

/// Everything that has pages of its own to open.
#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum PageOwner {
    Codex,
    Claude,
    Copilot,
    Antigravity,
}

impl PageOwner {
    fn page_url(self, page: ProviderPage) -> &'static str {
        match (self, page) {
            (Self::Codex, ProviderPage::Usage) => "https://chatgpt.com/settings/usage?tab=overview",
            (Self::Codex, ProviderPage::Status) => "https://status.openai.com/",
            (Self::Claude, ProviderPage::Usage) => "https://claude.ai/settings/usage",
            (Self::Claude, ProviderPage::Status) => "https://status.claude.com/",
            (Self::Copilot, ProviderPage::Usage) => "https://github.com/settings/copilot",
            (Self::Copilot, ProviderPage::Status) => "https://www.githubstatus.com/",
            (Self::Antigravity, ProviderPage::Usage) => {
                "https://antigravity.google/docs/cli/commands/usage/"
            }
            (Self::Antigravity, ProviderPage::Status) => {
                "https://www.google.com/appsstatus/dashboard/"
            }
        }
    }
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum LoginProvider {
    Codex,
    Claude,
}

impl LoginProvider {
    fn label(self) -> &'static str {
        match self {
            Self::Codex => "Codex",
            Self::Claude => "Claude",
        }
    }

    fn executable(self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::Claude => "claude",
        }
    }

    fn status_args(self) -> &'static [&'static str] {
        match self {
            Self::Codex => &["login", "status"],
            Self::Claude => &["auth", "status"],
        }
    }

    fn login_args(self) -> &'static [&'static str] {
        match self {
            Self::Codex => &["login"],
            Self::Claude => &["auth", "login", "--claudeai"],
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct ProviderAuthStatus {
    provider: String,
    cli_available: bool,
    logged_in: bool,
    auth_method: Option<String>,
    account_email: Option<String>,
    plan_text: Option<String>,
    detail: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ProviderLoginResponse {
    auth_statuses: Vec<ProviderAuthStatus>,
    snapshot: Option<UsageSnapshotResponse>,
    refresh_error: Option<String>,
}

struct CliCommandOutput {
    success: bool,
    stdout: String,
}

fn lilimit_config_dir() -> Result<PathBuf, String> {
    let home = env::var_os("HOME").ok_or_else(|| "HOME is not set".to_string())?;
    let home = PathBuf::from(home);

    #[cfg(target_os = "macos")]
    {
        Ok(home
            .join("Library")
            .join("Application Support")
            .join("lilimit"))
    }

    #[cfg(not(target_os = "macos"))]
    {
        Ok(home.join(".config").join("lilimit"))
    }
}

fn widget_settings_path() -> Result<PathBuf, String> {
    Ok(lilimit_config_dir()?.join(SETTINGS_FILE))
}

/// Guards every read-change-write of the settings file. The window position is
/// saved from another thread.
fn lock_settings() -> MutexGuard<'static, ()> {
    static SETTINGS: Mutex<()> = Mutex::new(());
    SETTINGS.lock().unwrap_or_else(PoisonError::into_inner)
}

fn read_widget_settings() -> Result<WidgetSettings, String> {
    let path = widget_settings_path()?;
    let contents = match fs::read_to_string(&path) {
        Ok(contents) => contents,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(WidgetSettings::default());
        }
        Err(error) => return Err(error.to_string()),
    };

    let mut settings =
        serde_json::from_str::<WidgetSettings>(&contents).map_err(|error| error.to_string())?;
    settings.scale = clamp_scale(settings.scale);
    Ok(settings)
}

fn write_widget_settings(settings: &WidgetSettings) -> Result<(), String> {
    let path = widget_settings_path()?;
    let contents = serde_json::to_string_pretty(settings).map_err(|error| error.to_string())?;
    write_atomic(&path, &contents, 0o644)
}

// Write via a same-directory temp file and rename so a crash mid-write can
// never leave a truncated file behind. This matters most for Codex's
// auth.json, which the Codex CLI also reads and writes.
fn write_atomic(path: &Path, contents: &str, default_mode: u32) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| format!("{} has no parent directory", path.display()))?;
    fs::create_dir_all(parent).map_err(|error| error.to_string())?;

    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("file");
    let temp_path = parent.join(format!(".{file_name}.{}.tmp", std::process::id()));

    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        // Contents can hold OAuth tokens, so the temp file must never be
        // readable by other users: create it 0o600 before writing any bytes,
        // and only then widen to the target mode. A leftover temp file from a
        // crashed run is removed first so the restrictive create mode applies.
        let _ = fs::remove_file(&temp_path);
        let write_result = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temp_path)
            .and_then(|mut file| file.write_all(contents.as_bytes()));
        if let Err(error) = write_result {
            let _ = fs::remove_file(&temp_path);
            return Err(error.to_string());
        }
        let mode = fs::metadata(path)
            .map(|metadata| metadata.permissions().mode() & 0o777)
            .unwrap_or(default_mode);
        if mode != 0o600 {
            if let Err(error) = fs::set_permissions(&temp_path, fs::Permissions::from_mode(mode)) {
                let _ = fs::remove_file(&temp_path);
                return Err(error.to_string());
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = default_mode;
        fs::write(&temp_path, contents).map_err(|error| error.to_string())?;
    }

    fs::rename(&temp_path, path).map_err(|error| {
        let _ = fs::remove_file(&temp_path);
        error.to_string()
    })
}

fn collector_state_path() -> Result<PathBuf, String> {
    Ok(lilimit_config_dir()?.join(COLLECTOR_STATE_FILE))
}

/// The latest state, also when it could not be written. Otherwise an alert
/// would repeat with every refresh.
static COLLECTOR_STATE: Mutex<Option<CollectorState>> = Mutex::new(None);

fn store_collector_state(state: CollectorState) {
    if let Err(error) = write_collector_state(&state) {
        eprintln!("lilimit could not save its collector state: {error}");
    }
    *COLLECTOR_STATE
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = Some(state);
}

fn read_collector_state() -> CollectorState {
    let latest = COLLECTOR_STATE
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    if let Some(state) = latest {
        return state;
    }
    let Ok(path) = collector_state_path() else {
        return CollectorState::default();
    };
    let Ok(contents) = fs::read_to_string(&path) else {
        return CollectorState::default();
    };

    serde_json::from_str::<CollectorState>(&contents).unwrap_or_default()
}

fn write_collector_state(state: &CollectorState) -> Result<(), String> {
    let path = collector_state_path()?;
    let contents = serde_json::to_string_pretty(state).map_err(|error| error.to_string())?;
    write_atomic(&path, &contents, 0o644)
}

fn read_collected_usage_snapshot_file() -> Result<Option<UsageSnapshotFile>, String> {
    let path = collected_usage_snapshot_path()?;
    match fs::read_to_string(&path) {
        Ok(contents) => serde_json::from_str::<UsageSnapshotFile>(&contents)
            .map(Some)
            .map_err(|error| error.to_string()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.to_string()),
    }
}

fn resolve_cli_binary(provider: LoginProvider) -> Option<PathBuf> {
    cli_binary_candidates(provider)
        .into_iter()
        .find(|path| path.is_file())
}

fn cli_binary_candidates(provider: LoginProvider) -> Vec<PathBuf> {
    #[cfg_attr(not(target_os = "linux"), allow(unused_mut))]
    let mut candidates = tool_candidates(provider.executable());
    // Desktop sessions often lack the Node version-manager directory that
    // holds `codex`, but the ChatGPT desktop app ships a native Codex CLI that
    // supports `codex login`. Keep it last so user installs take priority.
    #[cfg(target_os = "linux")]
    if provider == LoginProvider::Codex {
        candidates.push(PathBuf::from(LINUX_BUNDLED_CODEX_CLI));
    }

    candidates
}

/// Where a command-line tool may be. Apps started from the desktop often get a
/// short `PATH`.
fn tool_candidates(executable: &str) -> Vec<PathBuf> {
    let mut candidates = env::var_os("PATH")
        .map(|path| {
            env::split_paths(&path)
                .map(|directory| directory.join(executable))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();

    candidates.extend([
        PathBuf::from("/opt/homebrew/bin").join(executable),
        PathBuf::from("/usr/local/bin").join(executable),
        PathBuf::from("/usr/bin").join(executable),
        PathBuf::from("/snap/bin").join(executable),
        PathBuf::from("/home/linuxbrew/.linuxbrew/bin").join(executable),
    ]);
    if let Ok(home) = home_dir() {
        candidates.extend([
            home.join(".local").join("bin").join(executable),
            home.join(".claude").join("local").join(executable),
            home.join(".npm-global").join("bin").join(executable),
        ]);
    }
    candidates
}

fn run_cli_command(
    binary: &Path,
    args: &[&str],
    timeout: Duration,
    capture_stdout: bool,
    send_enter: bool,
) -> Result<CliCommandOutput, String> {
    let mut command = Command::new(binary);
    command.args(args);
    run_configured_cli_command(command, timeout, capture_stdout, send_enter)
}

/// The version of the installed Claude Code. The tool is only asked again after
/// an update has replaced it.
fn claude_cli_version() -> Option<String> {
    static KNOWN: Mutex<Option<(PathBuf, SystemTime, String)>> = Mutex::new(None);
    let binary = fs::canonicalize(resolve_cli_binary(LoginProvider::Claude)?).ok()?;
    let modified = fs::metadata(&binary)
        .and_then(|meta| meta.modified())
        .ok()?;
    let mut known = KNOWN.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((path, time, version)) = known.as_ref() {
        if *path == binary && *time == modified {
            return Some(version.clone());
        }
    }
    let output = run_cli_command(&binary, &["--version"], CLI_STATUS_TIMEOUT, true, false).ok()?;
    let version = parse_cli_version(&output.stdout)?;
    *known = Some((binary, modified, version.clone()));
    Some(version)
}

/// `2.1.353` from `2.1.353 (Claude Code)`.
fn parse_cli_version(output: &str) -> Option<String> {
    let version = output.split_whitespace().next()?;
    let is_version = version.split('.').count() == 3
        && version
            .split('.')
            .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()));
    is_version.then(|| version.to_string())
}

fn run_cli_login(binary: &Path, provider: LoginProvider) -> Result<CliCommandOutput, String> {
    #[cfg(target_os = "macos")]
    let mut command = if provider == LoginProvider::Claude {
        // Claude's interactive login expects a terminal. CodexBar runs this
        // flow through a PTY too; macOS `script` provides one without adding a
        // bundled OAuth implementation or exposing the browser URL to the UI.
        let mut command = Command::new("/usr/bin/script");
        command.args(["-q", "/dev/null"]).arg(binary);
        command
    } else {
        Command::new(binary)
    };
    #[cfg(not(target_os = "macos"))]
    let mut command = Command::new(binary);

    command.args(provider.login_args());
    run_configured_cli_command(
        command,
        CLI_LOGIN_TIMEOUT,
        false,
        provider == LoginProvider::Claude,
    )
}

fn run_configured_cli_command(
    mut command: Command,
    timeout: Duration,
    capture_stdout: bool,
    send_enter: bool,
) -> Result<CliCommandOutput, String> {
    command
        .stdin(if send_enter {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(if capture_stdout {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        // Login output can contain a short-lived URL or code. It belongs in
        // the official CLI/browser flow and must never enter lilimit logs.
        .stderr(Stdio::null());

    let mut child = command.spawn().map_err(|error| error.to_string())?;
    let mut stdin = child.stdin.take();
    if send_enter {
        // Claude Code versions that ask for confirmation before opening the
        // browser accept Enter here. Keeping the pipe alive also avoids an
        // immediate EOF while the browser callback is pending.
        if let Some(stdin) = stdin.as_mut() {
            let _ = stdin.write_all(b"\n");
            let _ = stdin.flush();
        }
    }
    let mut stdout = child.stdout.take();
    let deadline = Instant::now() + timeout;

    loop {
        if let Some(status) = child.try_wait().map_err(|error| error.to_string())? {
            let mut output = String::new();
            if let Some(mut stdout) = stdout.take() {
                stdout
                    .read_to_string(&mut output)
                    .map_err(|error| error.to_string())?;
            }
            return Ok(CliCommandOutput {
                success: status.success(),
                stdout: output,
            });
        }

        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err("command timed out".to_string());
        }
        thread::sleep(Duration::from_millis(50));
    }
}

fn local_provider_credentials_present(provider: LoginProvider) -> bool {
    match provider {
        LoginProvider::Codex => load_codex_credentials().is_ok(),
        // Do not trigger a Keychain prompt just by opening settings. The
        // official Claude status command reads its own credential store; this
        // fallback covers file- and environment-based credentials.
        LoginProvider::Claude => load_claude_credentials(KeychainAccess::Off)
            .map(|credentials| !claude_credentials_are_expired(&credentials))
            .unwrap_or(false),
    }
}

fn parse_provider_cli_status(
    provider: LoginProvider,
    output: &CliCommandOutput,
) -> (bool, Option<String>) {
    match provider {
        LoginProvider::Codex => {
            let lower = output.stdout.to_lowercase();
            let logged_in = lower.contains("logged in") && !lower.contains("not logged in");
            let method = if logged_in && lower.contains("chatgpt") {
                Some("ChatGPT".to_string())
            } else if logged_in && lower.contains("api key") {
                Some("API key".to_string())
            } else {
                None
            };
            (logged_in, method)
        }
        LoginProvider::Claude => {
            let value = serde_json::from_str::<Value>(&output.stdout).unwrap_or(Value::Null);
            let logged_in = value
                .get("loggedIn")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let method = string_at(&value, &["authMethod"])
                .filter(|method| !method.eq_ignore_ascii_case("none"));
            (logged_in, method)
        }
    }
}

fn provider_auth_status(
    provider: LoginProvider,
    snapshot: Option<&UsageSnapshotFile>,
) -> ProviderAuthStatus {
    let binary = resolve_cli_binary(provider);
    let cli_status = binary.as_ref().and_then(|binary| {
        run_cli_command(
            binary,
            provider.status_args(),
            CLI_STATUS_TIMEOUT,
            true,
            false,
        )
        .ok()
    });
    let (mut logged_in, auth_method) = cli_status
        .as_ref()
        .map(|output| parse_provider_cli_status(provider, output))
        .unwrap_or((false, None));
    if !logged_in {
        logged_in = local_provider_credentials_present(provider);
    }

    let provider_usage = snapshot
        .and_then(|snapshot| snapshot_provider(snapshot, provider.label()))
        .filter(|_| logged_in);
    let usage_needs_reauthentication = provider_usage
        .and_then(|usage| usage.error.as_deref())
        .is_some_and(|error| {
            let lower = error.to_lowercase();
            lower.contains("credentials are expired")
                || lower.contains("credentials were rejected")
                || lower.contains("re-authenticate")
                || lower.contains("unauthorized")
        });
    let detail = if usage_needs_reauthentication {
        "Usage needs re-authentication".to_string()
    } else if logged_in {
        match auth_method.as_deref() {
            Some(method) => format!("Signed in with {method}"),
            None if binary.is_none() => "Credential found; CLI unavailable".to_string(),
            None => "Signed in".to_string(),
        }
    } else if binary.is_some() {
        "Not signed in".to_string()
    } else {
        format!("{} CLI not found", provider.label())
    };

    ProviderAuthStatus {
        provider: provider.label().to_string(),
        cli_available: binary.is_some(),
        logged_in,
        auth_method,
        account_email: provider_usage.and_then(|usage| usage.account_email.clone()),
        plan_text: provider_usage.and_then(|usage| usage.plan_text.clone()),
        detail,
    }
}

fn provider_auth_statuses(snapshot: Option<&UsageSnapshotFile>) -> Vec<ProviderAuthStatus> {
    [LoginProvider::Codex, LoginProvider::Claude]
        .into_iter()
        .map(|provider| provider_auth_status(provider, snapshot))
        .collect()
}

#[tauri::command]
async fn get_provider_auth_statuses() -> Result<Vec<ProviderAuthStatus>, String> {
    let snapshot = read_collected_usage_snapshot_file().unwrap_or(None);
    tauri::async_runtime::spawn_blocking(move || provider_auth_statuses(snapshot.as_ref()))
        .await
        .map_err(|error| error.to_string())
}

#[tauri::command]
fn get_widget_settings() -> WidgetSettings {
    read_widget_settings().unwrap_or_default()
}

#[tauri::command]
fn save_widget_settings(
    settings: WidgetSettings,
    app: AppHandle,
) -> Result<WidgetSettings, String> {
    let mut next = settings;
    next.scale = clamp_scale(next.scale);
    flush_pending_window_position(app.state::<Arc<PendingWindowPosition>>().inner());
    let guard = lock_settings();
    let existing = read_widget_settings().unwrap_or_default();
    // The backend owns the window position: the UI's copy goes stale whenever
    // the user drags the widget, so positions echoed back here are ignored.
    next.window_position = existing.window_position;
    // Anchor the right edge only when switching display modes (so an expanding
    // widget near the screen edge stays visible). Scale changes — whether from
    // the stepper here or the resize grip — grow from the top-left, so both
    // scale controls move the window the same way.
    let display_mode_changed = next.display_mode != existing.display_mode;

    write_widget_settings(&next)?;

    if let Some(window) = app.get_webview_window("main") {
        if let Some(position) = apply_window_settings(&window, &next, display_mode_changed) {
            let adjusted_position = WindowPosition {
                x: position.x,
                y: position.y,
            };
            if next.window_position != Some(adjusted_position) {
                next.window_position = Some(adjusted_position);
                write_widget_settings(&next)?;
            }
        }
    }
    drop(guard);
    let _ = app.emit("settings-changed", &next);
    sync_tray_from_stored_snapshot(&app);
    if next.alerts && !existing.alerts {
        notify::send(
            "Alerts are on",
            "lilimit tells you when a limit runs low or resets.",
        );
    }
    let reads_keychain_anew = next.keychain_access != existing.keychain_access;
    if reads_keychain_anew || next.services() != existing.services() {
        let app = app.clone();
        tauri::async_runtime::spawn(async move {
            let _ = collect_usage_snapshot(app, reads_keychain_anew, false).await;
        });
    }

    Ok(next)
}

/// Asks the system whether lilimit may show notifications. The system shows
/// its question once; later calls only report the answer.
#[tauri::command]
async fn request_alert_permission() -> Result<AlertPermission, String> {
    tauri::async_runtime::spawn_blocking(notify::request_permission)
        .await
        .map_err(|error| error.to_string())
}

#[tauri::command]
fn show_settings_window(app: AppHandle) -> Result<(), String> {
    open_settings_window(&app)
}

fn open_settings_window(app: &AppHandle) -> Result<(), String> {
    let window = app
        .get_webview_window("settings")
        .ok_or_else(|| "Settings window is unavailable.".to_string())?;
    window.show().map_err(|error| error.to_string())?;
    window.set_focus().map_err(|error| error.to_string())
}

fn persist_window_position(x: i32, y: i32) -> Result<(), String> {
    let _guard = lock_settings();
    let mut settings = read_widget_settings().unwrap_or_default();
    settings.window_position = Some(WindowPosition { x, y });
    write_widget_settings(&settings)
}

#[derive(Default)]
struct PendingWindowPosition {
    position: Mutex<Option<WindowPosition>>,
    flush_scheduled: AtomicBool,
}

// Move events arrive for every pixel of a drag; writing settings.json each
// time would hammer the disk, so writes are coalesced behind a short delay.
fn queue_window_position_persist(pending: &Arc<PendingWindowPosition>, x: i32, y: i32) {
    if let Ok(mut slot) = pending.position.lock() {
        *slot = Some(WindowPosition { x, y });
    }
    if pending.flush_scheduled.swap(true, Ordering::SeqCst) {
        return;
    }

    let pending = Arc::clone(pending);
    thread::spawn(move || {
        thread::sleep(WINDOW_POSITION_FLUSH_DELAY);
        pending.flush_scheduled.store(false, Ordering::SeqCst);
        flush_pending_window_position(&pending);
    });
}

/// To be called before lilimit ends.
fn save_pending_window_position(app: &AppHandle) {
    flush_pending_window_position(app.state::<Arc<PendingWindowPosition>>().inner());
}

fn flush_pending_window_position(pending: &PendingWindowPosition) {
    let position = pending
        .position
        .lock()
        .ok()
        .and_then(|mut slot| slot.take());
    if let Some(position) = position {
        let _ = persist_window_position(position.x, position.y);
    }
}

fn base_window_size(display_mode: DisplayMode, provider_count: usize) -> (f64, f64) {
    match display_mode {
        DisplayMode::Simple => {
            let extra_rows = provider_count.div_ceil(2).saturating_sub(1);
            (
                SIMPLE_WIDTH,
                SIMPLE_HEIGHT + SIMPLE_ROW_HEIGHT * extra_rows as f64,
            )
        }
        DisplayMode::Full => (FULL_WIDTH, FULL_HEIGHT),
    }
}

/// The window at 100% with these settings.
fn configured_window_size(settings: &WidgetSettings, display_mode: DisplayMode) -> (f64, f64) {
    base_window_size(display_mode, 2 + settings.services().len())
}

// The largest fraction of the requested scale that still fits the current
// monitor's work area. The window is undecorated and non-resizable, so an
// oversized frame would push the bottom of the full view off-screen with no way
// to scroll or drag it back into view. base_height / work_area drives the cap;
// width never approaches the screen, but it is checked for completeness.
fn fit_scale_to_work_area<R: Runtime>(
    window: &WebviewWindow<R>,
    position: PhysicalPosition<i32>,
    settings: &WidgetSettings,
) -> f64 {
    let scale = clamp_scale(settings.scale);
    let (base_width, base_height) = configured_window_size(settings, settings.display_mode);
    let Some((left, top, right, bottom, scale_factor)) = work_area_for_position(window, position)
    else {
        return scale;
    };
    if scale_factor <= 0.0 {
        return scale;
    }

    // work_area_for_position reports physical pixels; convert to the logical
    // units set_size uses.
    let area_width = ((right - left) as f64) / scale_factor;
    let area_height = ((bottom - top) as f64) / scale_factor;
    let max_scale_w = if base_width > 0.0 {
        area_width / base_width
    } else {
        scale
    };
    let max_scale_h = if base_height > 0.0 {
        area_height / base_height
    } else {
        scale
    };

    // Shrink to fit when the requested scale is too tall/wide, but never below a
    // small floor so a misreported work area can't collapse the window.
    scale.min(max_scale_w).min(max_scale_h).max(0.5)
}

fn apply_window_settings<R: Runtime>(
    window: &WebviewWindow<R>,
    settings: &WidgetSettings,
    preserve_right_edge: bool,
) -> Option<PhysicalPosition<i32>> {
    let (base_width, base_height) = configured_window_size(settings, settings.display_mode);
    let current_position = window.outer_position().ok();
    let current_size = window.outer_size().ok();

    let stored_position = settings
        .window_position
        .map(|position| PhysicalPosition::new(position.x, position.y));
    let position = if preserve_right_edge {
        current_position.or(stored_position)
    } else {
        stored_position.or(current_position)
    }?;

    // Cap the requested scale to what this monitor can show so the window never
    // overflows the work area. The same effective scale drives both the resize
    // and the zoom so the content always fills the frame exactly.
    let effective_scale = fit_scale_to_work_area(window, position, settings);
    let width = base_width * effective_scale;
    let height = base_height * effective_scale;

    let position = clamp_window_position(
        window,
        position,
        current_size.map(|size| size.width),
        width,
        height,
        preserve_right_edge,
    );

    let _ = window.set_size(Size::Logical(LogicalSize::new(width, height)));

    // Zoom the webview to match the grown window so the fixed-pixel layout
    // (fonts, meters, charts) scales up to fill it instead of leaving the
    // content tiny in a larger frame. set_zoom is supported on Linux and
    // macOS 11+; a no-op fallback simply leaves the design at native size.
    let _ = window.set_zoom(effective_scale);

    // Tauri reports physical coordinates. They can be negative on macOS or
    // Linux multi-monitor layouts, so store and replay the raw values.
    let _ = window.set_position(Position::Physical(position));
    Some(position)
}

fn clamp_window_position<R: Runtime>(
    window: &WebviewWindow<R>,
    position: PhysicalPosition<i32>,
    current_width: Option<u32>,
    logical_width: f64,
    logical_height: f64,
    preserve_right_edge: bool,
) -> PhysicalPosition<i32> {
    let Some((left, top, right, bottom, scale_factor)) = work_area_for_position(window, position)
    else {
        return position;
    };
    let width = (logical_width * scale_factor).ceil() as i32;
    let height = (logical_height * scale_factor).ceil() as i32;
    let position = if preserve_right_edge {
        current_width
            .and_then(|width| i32::try_from(width).ok())
            .map(|current_width| right_edge_anchored_position(position, current_width, width))
            .unwrap_or(position)
    } else {
        position
    };

    clamp_position_to_bounds(position, width, height, left, top, right, bottom)
}

fn right_edge_anchored_position(
    position: PhysicalPosition<i32>,
    current_width: i32,
    target_width: i32,
) -> PhysicalPosition<i32> {
    PhysicalPosition::new(
        position
            .x
            .saturating_add(current_width)
            .saturating_sub(target_width),
        position.y,
    )
}

fn work_area_for_position<R: Runtime>(
    window: &WebviewWindow<R>,
    position: PhysicalPosition<i32>,
) -> Option<(i32, i32, i32, i32, f64)> {
    if let Ok(monitors) = window.available_monitors() {
        if let Some(monitor) = monitors
            .into_iter()
            .find(|monitor| work_area_contains(monitor.work_area(), position))
        {
            let area = monitor.work_area();
            return Some(work_area_bounds(
                area.position.x,
                area.position.y,
                area.size.width,
                area.size.height,
                monitor.scale_factor(),
            ));
        }
    }

    window.current_monitor().ok().flatten().map(|monitor| {
        let area = monitor.work_area();
        work_area_bounds(
            area.position.x,
            area.position.y,
            area.size.width,
            area.size.height,
            monitor.scale_factor(),
        )
    })
}

fn work_area_contains(
    area: &tauri::PhysicalRect<i32, u32>,
    position: PhysicalPosition<i32>,
) -> bool {
    let (left, top, right, bottom, _) = work_area_bounds(
        area.position.x,
        area.position.y,
        area.size.width,
        area.size.height,
        1.0,
    );

    position.x >= left && position.x < right && position.y >= top && position.y < bottom
}

fn work_area_bounds(
    left: i32,
    top: i32,
    width: u32,
    height: u32,
    scale_factor: f64,
) -> (i32, i32, i32, i32, f64) {
    let width = i32::try_from(width).unwrap_or(i32::MAX);
    let height = i32::try_from(height).unwrap_or(i32::MAX);

    (
        left,
        top,
        left.saturating_add(width),
        top.saturating_add(height),
        scale_factor,
    )
}

fn clamp_position_to_bounds(
    position: PhysicalPosition<i32>,
    width: i32,
    height: i32,
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
) -> PhysicalPosition<i32> {
    let max_x = right.saturating_sub(width);
    let max_y = bottom.saturating_sub(height);
    let x = clamp_axis(position.x, left, max_x);
    let y = clamp_axis(position.y, top, max_y);

    PhysicalPosition::new(x, y)
}

fn clamp_axis(value: i32, min: i32, max: i32) -> i32 {
    if max < min {
        return min;
    }
    value.clamp(min, max)
}

/// The last snapshot as it is on disk, without any network access.
#[tauri::command]
fn get_usage_snapshot() -> UsageSnapshotResponse {
    let _guard = lock_snapshot();
    let snapshot = read_collected_usage_snapshot_file().unwrap_or_else(|error| {
        eprintln!("lilimit could not read the stored snapshot: {error}");
        None
    });
    UsageSnapshotResponse::new(snapshot.map(with_current_history), last_collection_error())
}

/// Opens one of a fixed set of provider pages in the default browser.
#[tauri::command]
fn open_provider_page(provider: PageOwner, page: ProviderPage) -> Result<(), String> {
    open_in_browser(provider.page_url(page))
}

#[tauri::command]
fn open_release_page() -> Result<(), String> {
    open_in_browser(updates::RELEASES_URL)
}

#[tauri::command]
fn get_update_status(app: AppHandle) -> UpdateStatus {
    updates::status(&app)
}

#[tauri::command]
async fn check_for_update(app: AppHandle) -> UpdateStatus {
    updates::check(&app).await
}

#[tauri::command]
async fn install_update(app: AppHandle) -> UpdateStatus {
    updates::install(&app).await
}

fn open_in_browser(url: &'static str) -> Result<(), String> {
    let opener = if cfg!(target_os = "macos") {
        "/usr/bin/open"
    } else {
        "xdg-open"
    };
    let mut child = Command::new(opener)
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| format!("Could not open the browser: {error}"))?;
    thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

/// Codex treats the weekly window as a cap on the session window: whatever is
/// left of the session cannot be used until the week resets.
fn apply_codex_weekly_cap(rows: &mut [UsageRow], now: DateTime<Utc>) {
    let exhausted = rows
        .iter()
        .find(|row| row.id == "weekly" && row.is_exhausted());
    let Some(resets_at) = exhausted.map(|weekly| weekly.resets_at) else {
        return;
    };
    if resets_at.is_some_and(|resets_at| resets_at <= now) {
        return;
    }
    for row in rows.iter_mut().filter(|row| row.id == "session") {
        row.percent_left = Some(0.0);
        row.resets_at = resets_at.max(row.resets_at);
        row.pace = None;
    }
}

fn clamp_scale(value: f64) -> f64 {
    if !value.is_finite() {
        return DEFAULT_SCALE;
    }
    // Snap to whole-percent (0.01) steps and clamp to range. Whole percents keep
    // the rendered zoom in agreement with the percentage the UI shows and strip
    // binary-float dust like 1.2000000000000002, while still allowing the smooth
    // values the resize grip produces (the stepper buttons move in 0.1 jumps).
    let snapped = (value * 100.0).round() / 100.0;
    snapped.clamp(MIN_SCALE, MAX_SCALE)
}

fn optional_f64_from_json<'de, D>(deserializer: D) -> Result<Option<f64>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Option::<Value>::deserialize(deserializer)?;
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(number)) => number
            .as_f64()
            .ok_or_else(|| serde::de::Error::custom("expected finite number"))
            .map(Some),
        Some(Value::String(raw)) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                Ok(None)
            } else {
                trimmed
                    .parse::<f64>()
                    .map(Some)
                    .map_err(serde::de::Error::custom)
            }
        }
        _ => Err(serde::de::Error::custom(
            "expected number or numeric string",
        )),
    }
}

fn optional_i64_from_json<'de, D>(deserializer: D) -> Result<Option<i64>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Option::<Value>::deserialize(deserializer)?;
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(number)) => number
            .as_i64()
            .or_else(|| number.as_u64().and_then(|value| i64::try_from(value).ok()))
            .ok_or_else(|| serde::de::Error::custom("expected integer"))
            .map(Some),
        Some(Value::String(raw)) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                Ok(None)
            } else {
                trimmed
                    .parse::<i64>()
                    .map(Some)
                    .map_err(serde::de::Error::custom)
            }
        }
        _ => Err(serde::de::Error::custom(
            "expected integer or integer string",
        )),
    }
}

#[derive(Debug)]
enum UsageFetchError {
    Unauthorized,
    AuthenticationRequired(String),
    RateLimited(Option<DateTime<Utc>>),
    /// The provider could not be reached or sent something unexpected.
    Request(String),
    Message(String),
}

impl From<reqwest::Error> for UsageFetchError {
    fn from(error: reqwest::Error) -> Self {
        UsageFetchError::Request(error.without_url().to_string())
    }
}

impl std::fmt::Display for UsageFetchError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            UsageFetchError::Unauthorized => write!(formatter, "unauthorized"),
            UsageFetchError::AuthenticationRequired(message) => write!(formatter, "{message}"),
            UsageFetchError::RateLimited(Some(retry_at)) => write!(
                formatter,
                "rate limited; retry {}",
                countdown(*retry_at, Utc::now())
            ),
            UsageFetchError::RateLimited(None) => write!(formatter, "rate limited"),
            UsageFetchError::Request(message) | UsageFetchError::Message(message) => {
                write!(formatter, "{message}")
            }
        }
    }
}

#[derive(Debug, Clone)]
struct CodexCredentials {
    access_token: String,
    account_id: Option<String>,
    is_personal_access_token: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
struct CodexPatWhoami {
    #[serde(default)]
    chatgpt_account_id: Option<String>,
    #[serde(default)]
    chatgpt_plan_type: Option<String>,
    #[serde(default)]
    email: Option<String>,
}

#[derive(Debug, Clone)]
struct ClaudeCredentials {
    access_token: String,
    refresh_token: Option<String>,
    expires_at_ms: Option<f64>,
    rate_limit_tier: Option<String>,
    subscription_type: Option<String>,
    path: Option<PathBuf>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
struct CodexUsageApiResponse {
    #[serde(default, alias = "accountId")]
    account_id: Option<String>,
    #[serde(default)]
    email: Option<String>,
    #[serde(default)]
    plan_type: Option<String>,
    #[serde(default)]
    rate_limit: Option<CodexRateLimitDetails>,
    #[serde(default)]
    credits: Option<CodexCreditDetails>,
    #[serde(default, alias = "individualLimit")]
    individual_limit: Option<CodexSpendControlLimit>,
    #[serde(default, alias = "spendControl")]
    spend_control: Option<CodexSpendControlDetails>,
    #[serde(default)]
    additional_rate_limits: Option<Vec<CodexAdditionalRateLimit>>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
struct CodexRateLimitDetails {
    #[serde(default)]
    primary_window: Option<CodexUsageWindow>,
    #[serde(default)]
    secondary_window: Option<CodexUsageWindow>,
    #[serde(default, alias = "individualLimit")]
    individual_limit: Option<CodexSpendControlLimit>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "snake_case")]
struct CodexUsageWindow {
    #[serde(default, deserialize_with = "optional_f64_from_json")]
    used_percent: Option<f64>,
    #[serde(
        default,
        alias = "resets_at",
        alias = "resetsAt",
        deserialize_with = "optional_i64_from_json"
    )]
    reset_at: Option<i64>,
    #[serde(default)]
    limit_window_seconds: Option<i64>,
}

impl CodexUsageWindow {
    fn window_minutes(&self) -> Option<f64> {
        self.limit_window_seconds
            .map(|seconds| seconds as f64 / 60.0)
    }

    fn resets_at(&self) -> Option<DateTime<Utc>> {
        DateTime::from_timestamp(self.reset_at?, 0)
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "snake_case")]
struct CodexSpendControlLimit {
    #[serde(default, deserialize_with = "optional_f64_from_json")]
    limit: Option<f64>,
    #[serde(default, deserialize_with = "optional_f64_from_json")]
    used: Option<f64>,
    #[serde(
        default,
        alias = "remainingPercent",
        deserialize_with = "optional_f64_from_json"
    )]
    remaining_percent: Option<f64>,
    #[serde(
        default,
        alias = "resets_at",
        alias = "resetsAt",
        deserialize_with = "optional_i64_from_json"
    )]
    reset_at: Option<i64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
struct CodexSpendControlDetails {
    #[serde(default, alias = "individualLimit")]
    individual_limit: Option<CodexSpendControlLimit>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
struct CodexAdditionalRateLimit {
    #[serde(default)]
    limit_name: Option<String>,
    #[serde(default)]
    metered_feature: Option<String>,
    #[serde(default)]
    rate_limit: Option<CodexRateLimitDetails>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
struct CodexMonthlyUsageResponse {
    #[serde(default, deserialize_with = "optional_f64_from_json")]
    current_month_usage: Option<f64>,
    #[serde(default)]
    effective_monthly_limit: Option<CodexEffectiveMonthlyLimit>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
struct CodexEffectiveMonthlyLimit {
    #[serde(default, deserialize_with = "optional_f64_from_json")]
    limit: Option<f64>,
    #[serde(default)]
    enforcement_mode: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
struct CodexCreditDetails {
    #[serde(default, deserialize_with = "optional_f64_from_json")]
    balance: Option<f64>,
}

#[derive(Debug, Deserialize)]
struct ClaudeOAuthUsageResponse {
    #[serde(default)]
    five_hour: Option<ClaudeOAuthWindow>,
    #[serde(default)]
    seven_day: Option<ClaudeOAuthWindow>,
    #[serde(default)]
    seven_day_oauth_apps: Option<ClaudeOAuthWindow>,
    #[serde(default)]
    seven_day_opus: Option<ClaudeOAuthWindow>,
    #[serde(default)]
    seven_day_sonnet: Option<ClaudeOAuthWindow>,
    #[serde(default)]
    seven_day_routines: Option<ClaudeOAuthWindow>,
    #[serde(default)]
    seven_day_claude_routines: Option<ClaudeOAuthWindow>,
    #[serde(default)]
    claude_routines: Option<ClaudeOAuthWindow>,
    #[serde(default)]
    routines: Option<ClaudeOAuthWindow>,
    #[serde(default)]
    routine: Option<ClaudeOAuthWindow>,
    #[serde(default)]
    seven_day_cowork: Option<ClaudeOAuthWindow>,
    #[serde(default)]
    cowork: Option<ClaudeOAuthWindow>,
    #[serde(default)]
    limits: Vec<ClaudeOAuthLimit>,
    #[serde(default)]
    extra_usage: Option<ClaudeExtraUsage>,
    /// Saved limit resets, under the name the API uses for them.
    #[serde(default)]
    cedar_ember: Option<Value>,
}

impl ClaudeOAuthUsageResponse {
    fn routines_window(&self) -> Option<&ClaudeOAuthWindow> {
        let aliases = [
            &self.seven_day_routines,
            &self.seven_day_claude_routines,
            &self.claude_routines,
            &self.routines,
            &self.routine,
            &self.seven_day_cowork,
            &self.cowork,
        ];
        aliases.into_iter().find_map(Option::as_ref)
    }
}

#[derive(Debug, Deserialize)]
struct ClaudeOAuthLimit {
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    group: Option<String>,
    #[serde(default, deserialize_with = "optional_f64_from_json")]
    percent: Option<f64>,
    #[serde(default)]
    resets_at: Option<String>,
    #[serde(default)]
    scope: Option<ClaudeOAuthLimitScope>,
}

#[derive(Debug, Deserialize)]
struct ClaudeOAuthLimitScope {
    #[serde(default)]
    model: Option<ClaudeOAuthLimitModel>,
}

#[derive(Debug, Deserialize)]
struct ClaudeOAuthLimitModel {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    display_name: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct ClaudeOAuthWindow {
    #[serde(default)]
    utilization: Option<f64>,
    #[serde(default)]
    resets_at: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ClaudeExtraUsage {
    #[serde(default)]
    is_enabled: Option<bool>,
    #[serde(default, deserialize_with = "optional_f64_from_json")]
    monthly_limit: Option<f64>,
    #[serde(default, deserialize_with = "optional_f64_from_json")]
    used_credits: Option<f64>,
    #[serde(default, deserialize_with = "optional_f64_from_json")]
    utilization: Option<f64>,
    #[serde(default)]
    currency: Option<String>,
}

#[tauri::command]
async fn refresh_usage(app: AppHandle) -> Result<UsageSnapshotResponse, String> {
    request_history_scan();
    collect_usage_snapshot(app, true, false).await
}

/// Guards every read-change-write of the stored snapshot. The quota collector
/// and the history worker both update it.
fn lock_snapshot() -> MutexGuard<'static, ()> {
    static SNAPSHOT: Mutex<()> = Mutex::new(());
    SNAPSHOT.lock().unwrap_or_else(PoisonError::into_inner)
}

static LAST_COLLECTION_ERROR: Mutex<Option<String>> = Mutex::new(None);

fn last_collection_error() -> Option<String> {
    LAST_COLLECTION_ERROR
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

fn set_last_collection_error(error: Option<String>) {
    *LAST_COLLECTION_ERROR
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = error;
}

/// Reads all quotas, stores them, and shows them everywhere.
async fn collect_usage_snapshot(
    app: AppHandle,
    force: bool,
    bypass_claude_backoff: bool,
) -> Result<UsageSnapshotResponse, String> {
    static COLLECTION: tauri::async_runtime::Mutex<()> = tauri::async_runtime::Mutex::const_new(());
    let _running = COLLECTION.lock().await;

    let result = collect_provider_quotas(force, bypass_claude_backoff).await;
    let response = match result {
        Ok((providers, errors)) => {
            let error = (!errors.is_empty()).then(|| errors.join(" / "));
            if let Some(error) = error.as_deref() {
                eprintln!("lilimit collector warning: {error}");
            }
            set_last_collection_error(None);
            let _guard = lock_snapshot();
            let snapshot = with_current_history(UsageSnapshotFile {
                updated_at: now_iso_string(),
                providers,
            });
            if let Err(error) = write_collected_usage_snapshot(&snapshot) {
                eprintln!("lilimit could not store the snapshot: {error}");
            }
            UsageSnapshotResponse::new(Some(snapshot), error)
        }
        Err(error) => {
            set_last_collection_error(Some(error.clone()));
            let stored = read_collected_usage_snapshot_file().unwrap_or(None);
            publish_snapshot(
                &app,
                &UsageSnapshotResponse::new(stored, Some(error.clone())),
            );
            return Err(error);
        }
    };
    publish_snapshot(&app, &response);
    Ok(response)
}

fn http_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .user_agent("lilimit")
        .build()
        .map_err(|error| error.to_string())
}

async fn collect_provider_quotas(
    force: bool,
    bypass_claude_backoff: bool,
) -> Result<(Vec<ProviderUsage>, Vec<String>), String> {
    let settings = read_widget_settings().unwrap_or_default();
    let previous_snapshot = read_collected_usage_snapshot_file().unwrap_or(None);
    let client = http_client()?;

    let mut collector_state = read_collector_state();
    let previous = |name| {
        previous_snapshot
            .as_ref()
            .and_then(|snapshot| snapshot_provider(snapshot, name))
            .cloned()
    };
    let (previous_codex, previous_claude) = (previous("Codex"), previous("Claude"));

    // These tools take their time, so they run beside the other requests.
    let service_readings = settings
        .services()
        .into_iter()
        .map(|service| {
            let reading = tauri::async_runtime::spawn_blocking(move || {
                let binary = tool_candidates(service.tool())
                    .into_iter()
                    .find(|path| path.is_file());
                service.read(binary.as_deref(), Utc::now())
            });
            (service, reading)
        })
        .collect::<Vec<_>>();

    let codex_result = collect_codex_provider(&client, previous_codex).await;
    let claude_result = collect_claude_provider(
        &client,
        settings.keychain_access,
        previous_claude,
        &mut collector_state,
        force,
        bypass_claude_backoff,
    )
    .await;

    let mut results = vec![("Codex", codex_result), ("Claude", claude_result)];
    for (service, reading) in service_readings {
        let reading = reading
            .await
            .unwrap_or_else(|error| Err(ServiceError::Temporary(error.to_string())));
        let name = service.name();
        results.push((name, service_result(service, reading, previous(name))));
    }

    let now = Utc::now();
    for (_, result) in &results {
        let ProviderCollectionResult::Provider(provider) = result else {
            continue;
        };
        // Evaluated even while alerts are off, so that turning them on does
        // not announce old news.
        let alerts = collector_state
            .alerts
            .update(&provider.name, &provider.usage_rows, now);
        if settings.alerts {
            for alert in alerts {
                notify::send(&alert.title, &alert.body);
            }
        }
    }
    store_collector_state(collector_state);

    let any_available = results
        .iter()
        .any(|(_, result)| !matches!(result, ProviderCollectionResult::Unavailable(_)));
    let mut providers = Vec::new();
    let mut errors = Vec::new();
    for (name, result) in results {
        match result {
            ProviderCollectionResult::Provider(provider) => providers.push(provider),
            ProviderCollectionResult::Cached { provider, warning } => {
                providers.push(provider);
                errors.push(format!("{name}: {warning}"));
            }
            ProviderCollectionResult::Unavailable(error) => {
                if any_available || previous_snapshot.is_some() {
                    providers.push(unavailable_provider(name, error.clone()));
                }
                errors.push(format!("{name}: {error}"));
            }
        }
    }

    if providers.is_empty() {
        return Err(errors.join(" / "));
    }
    Ok((providers, errors))
}

fn publish_snapshot(app: &AppHandle, response: &UsageSnapshotResponse) {
    sync_tray(app, &response.providers);
    let _ = app.emit("usage-changed", response);
}

/// Whether a stored reading can wait for the next refresh. One with a failure,
/// or from before 0.2, which has no headline window, cannot.
fn is_complete_reading(provider: &ProviderUsage) -> bool {
    !provider.stale
        && provider.error.is_none()
        && (provider.usage_rows.is_empty() || provider.headline_id.is_some())
}

/// Refreshes the quotas on a timer. This runs here and not in the widget
/// because systems pause the timers of hidden web views.
fn start_refresh_loop(app: AppHandle) {
    thread::spawn(move || {
        let mut last_attempt = read_collected_usage_snapshot_file()
            .unwrap_or(None)
            .filter(|snapshot| snapshot.providers.iter().all(is_complete_reading))
            .and_then(|snapshot| parse_rfc3339_datetime(&snapshot.updated_at));
        loop {
            if refresh_is_due(
                last_attempt,
                next_reset_after(last_attempt),
                Utc::now(),
                || refresh_interval(COLLECTION_REFRESH_INTERVAL),
            ) {
                last_attempt = Some(Utc::now());
                let _ = tauri::async_runtime::block_on(collect_usage_snapshot(
                    app.clone(),
                    false,
                    false,
                ));
            }
            if is_history_from_another_day() {
                request_history_scan();
            }
            thread::sleep(REFRESH_CHECK_INTERVAL);
        }
    });
}

/// `normal`, or the low-power interval while low power mode is on.
fn refresh_interval(normal: Duration) -> Duration {
    let settings = read_widget_settings().unwrap_or_default();
    if low_power_mode_is_effective(settings.low_power_mode) {
        LOW_POWER_REFRESH_INTERVAL
    } else {
        normal
    }
}

/// The earliest moment after `last_attempt` when a known window resets.
fn next_reset_after(last_attempt: Option<DateTime<Utc>>) -> Option<DateTime<Utc>> {
    let last_attempt = last_attempt?;
    read_collected_usage_snapshot_file()
        .ok()??
        .providers
        .iter()
        .flat_map(|provider| &provider.usage_rows)
        .filter_map(|row| row.resets_at)
        .filter(|resets_at| *resets_at > last_attempt)
        .min()
}

fn refresh_is_due(
    last_attempt: Option<DateTime<Utc>>,
    next_reset: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
    interval: impl FnOnce() -> Duration,
) -> bool {
    // A last attempt in the future means the clock was changed.
    let Some(age) = last_attempt.and_then(|attempt| (now - attempt).to_std().ok()) else {
        return true;
    };
    if next_reset.is_some_and(|reset| reset <= now) && age >= RESET_REFRESH_DELAY {
        return true;
    }
    // Finding out the interval can start a process, so it waits until it can
    // make a difference.
    age >= COLLECTION_REFRESH_INTERVAL && age >= interval()
}

#[derive(Default)]
struct CurrentHistory {
    known: bool,
    codex: Option<ProviderHistory>,
    claude: Option<ProviderHistory>,
}

static HISTORY: Mutex<CurrentHistory> = Mutex::new(CurrentHistory {
    known: false,
    codex: None,
    claude: None,
});
static HISTORY_REQUEST: (Mutex<bool>, Condvar) = (Mutex::new(false), Condvar::new());

fn request_history_scan() {
    let (requested, wake) = &HISTORY_REQUEST;
    *requested.lock().unwrap_or_else(PoisonError::into_inner) = true;
    wake.notify_all();
}

/// Puts the newest history into a snapshot. Until the first scan of this run
/// has a result, history stored earlier today is good enough.
fn with_current_history(mut snapshot: UsageSnapshotFile) -> UsageSnapshotFile {
    let current = HISTORY.lock().unwrap_or_else(PoisonError::into_inner);
    let today = Local::now().date_naive();
    for provider in &mut snapshot.providers {
        if current.known {
            provider.history = match provider.name.as_str() {
                "Codex" => current.codex.clone(),
                "Claude" => current.claude.clone(),
                _ => None,
            };
        }
        // Yesterday's sums must not appear as today's.
        provider.history = provider
            .history
            .take()
            .filter(|history| history.as_of == today);
    }
    snapshot
}

/// The history worker sleeps on a clock that stops while the computer sleeps,
/// so it can miss midnight.
fn is_history_from_another_day() -> bool {
    let current = HISTORY.lock().unwrap_or_else(PoisonError::into_inner);
    let today = Local::now().date_naive();
    let is_outdated = |history: &Option<ProviderHistory>| {
        history
            .as_ref()
            .is_some_and(|history| history.as_of != today)
    };
    is_outdated(&current.codex) || is_outdated(&current.claude)
}

/// Keeps the token history up to date, independently of the quota requests:
/// the first scan of a machine can take a while.
fn start_history_worker(app: AppHandle) {
    thread::spawn(move || {
        let dir = match lilimit_config_dir() {
            Ok(dir) => dir.join(HISTORY_DIR),
            Err(error) => {
                eprintln!("lilimit cannot keep a history: {error}");
                return;
            }
        };
        let mut store = HistoryStore::load(dir);
        let mut last_save = Instant::now();
        loop {
            let today = Local::now().date_naive();
            let low_power = low_power_mode_is_effective(
                read_widget_settings().unwrap_or_default().low_power_mode,
            );
            let threads = if low_power {
                1
            } else {
                thread::available_parallelism().map_or(1, |cores| (cores.get() / 2).clamp(1, 4))
            };
            let progress = store.scan(&history_roots(), today, threads, HISTORY_PASS_BUDGET);
            publish_history(
                &app,
                store.codex_summary(today),
                store.claude_summary(today),
            );
            if progress.complete || last_save.elapsed() >= HISTORY_SAVE_INTERVAL {
                if let Err(error) = store.save() {
                    eprintln!("lilimit could not save its history: {error}");
                }
                last_save = Instant::now();
            }
            if progress.complete {
                wait_for_history_request(history_pause());
            }
        }
    });
}

/// The time until the next scan. "Today" also has to change at midnight.
fn history_pause() -> Duration {
    const DAY_SECONDS: u32 = 24 * 60 * 60;
    let until_midnight = DAY_SECONDS.saturating_sub(Local::now().num_seconds_from_midnight());
    refresh_interval(LOCAL_HISTORY_REFRESH_INTERVAL)
        .min(Duration::from_secs(u64::from(until_midnight) + 1))
}

fn wait_for_history_request(pause: Duration) {
    let (requested, wake) = &HISTORY_REQUEST;
    let requested = requested.lock().unwrap_or_else(PoisonError::into_inner);
    let (mut requested, _) = wake
        .wait_timeout_while(requested, pause, |requested| !*requested)
        .unwrap_or_else(PoisonError::into_inner);
    *requested = false;
}

fn history_roots() -> HistoryRoots {
    let codex = codex_home_dir()
        .map(|home| vec![home.join("sessions"), home.join("archived_sessions")])
        .unwrap_or_default();
    let mut claude = claude_config_root()
        .map(|root| vec![root.join("projects")])
        .unwrap_or_default();
    // Claude Code used this place for a while; old sessions stay there.
    if env::var_os("CLAUDE_CONFIG_DIR").is_none_or(|value| value.is_empty()) {
        if let Ok(home) = home_dir() {
            claude.push(home.join(".config").join("claude").join("projects"));
        }
    }
    HistoryRoots { codex, claude }
}

fn publish_history(
    app: &AppHandle,
    codex: Option<ProviderHistory>,
    claude: Option<ProviderHistory>,
) {
    let _guard = lock_snapshot();
    {
        let mut current = HISTORY.lock().unwrap_or_else(PoisonError::into_inner);
        if current.known && current.codex == codex && current.claude == claude {
            return;
        }
        *current = CurrentHistory {
            known: true,
            codex,
            claude,
        };
    }
    // Without a snapshot there is nothing to add to yet. The collector picks
    // the history up when it writes the first one.
    let Ok(Some(snapshot)) = read_collected_usage_snapshot_file() else {
        return;
    };
    let snapshot = with_current_history(snapshot);
    if let Err(error) = write_collected_usage_snapshot(&snapshot) {
        eprintln!("lilimit could not store its history summary: {error}");
    }
    let _ = app.emit(
        "usage-changed",
        &UsageSnapshotResponse::new(Some(snapshot), None),
    );
}

#[tauri::command]
async fn login_provider(
    app: AppHandle,
    provider: LoginProvider,
) -> Result<ProviderLoginResponse, String> {
    let binary = resolve_cli_binary(provider).ok_or_else(|| {
        format!(
            "{} CLI was not found. Install it before signing in.",
            provider.label()
        )
    })?;
    let login_result =
        tauri::async_runtime::spawn_blocking(move || run_cli_login(&binary, provider))
            .await
            .map_err(|error| error.to_string())?
            .map_err(|error| {
                if error == "command timed out" {
                    format!("{} sign-in timed out.", provider.label())
                } else {
                    format!("Could not start {} sign-in: {error}", provider.label())
                }
            })?;
    if !login_result.success {
        return Err(format!(
            "{} sign-in was cancelled or did not complete.",
            provider.label()
        ));
    }

    let verified =
        tauri::async_runtime::spawn_blocking(move || provider_auth_status(provider, None))
            .await
            .map_err(|error| error.to_string())?;
    if !verified.logged_in {
        return Err(format!(
            "{} did not report an active sign-in.",
            provider.label()
        ));
    }

    // Manual refreshes bypass the five-minute provider cache. A completed login
    // additionally bypasses the old credential's backoff so the new account is
    // loaded immediately.
    let refresh_result = collect_usage_snapshot(app, true, provider == LoginProvider::Claude).await;
    let (snapshot, refresh_error) = match refresh_result {
        Ok(snapshot) => {
            let selected_error = snapshot
                .providers
                .iter()
                .find(|usage| usage.name.eq_ignore_ascii_case(provider.label()))
                .and_then(|usage| usage.error.clone());
            (Some(snapshot), selected_error)
        }
        Err(error) => (None, Some(error)),
    };
    let stored_snapshot = read_collected_usage_snapshot_file().unwrap_or(None);
    let auth_statuses = tauri::async_runtime::spawn_blocking(move || {
        provider_auth_statuses(stored_snapshot.as_ref())
    })
    .await
    .map_err(|error| error.to_string())?;

    Ok(ProviderLoginResponse {
        auth_statuses,
        snapshot,
        refresh_error,
    })
}

fn collected_usage_snapshot_path() -> Result<PathBuf, String> {
    Ok(lilimit_config_dir()?.join(COLLECTED_USAGE_FILE))
}

fn write_collected_usage_snapshot(snapshot: &UsageSnapshotFile) -> Result<(), String> {
    let path = collected_usage_snapshot_path()?;
    let contents = serde_json::to_string_pretty(snapshot).map_err(|error| error.to_string())?;
    write_atomic(&path, &contents, 0o644)
}

fn unavailable_provider(name: &str, error: String) -> ProviderUsage {
    ProviderUsage {
        name: name.to_string(),
        stale: true,
        error: Some(error),
        ..ProviderUsage::default()
    }
}

fn timestamp_is_within(value: &str, interval: Duration) -> bool {
    let Some(timestamp) = parse_rfc3339_datetime(value) else {
        return false;
    };
    let age_seconds = Utc::now().signed_duration_since(timestamp).num_seconds();
    age_seconds >= 0 && age_seconds < interval.as_secs() as i64
}

fn low_power_mode_is_effective(mode: LowPowerMode) -> bool {
    match mode {
        LowPowerMode::Off => false,
        LowPowerMode::On => true,
        LowPowerMode::Automatic => system_low_power_mode_enabled(),
    }
}

#[cfg(target_os = "macos")]
fn system_low_power_mode_enabled() -> bool {
    Command::new("/usr/bin/pmset")
        .args(["-g"])
        .output()
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| String::from_utf8(output.stdout).ok())
        .is_some_and(|output| {
            output.lines().any(|line| {
                let mut fields = line.split_whitespace();
                fields.next() == Some("lowpowermode") && fields.next() == Some("1")
            })
        })
}

#[cfg(not(target_os = "macos"))]
fn system_low_power_mode_enabled() -> bool {
    false
}

fn snapshot_provider<'a>(snapshot: &'a UsageSnapshotFile, name: &str) -> Option<&'a ProviderUsage> {
    snapshot
        .providers
        .iter()
        .find(|provider| provider.name.eq_ignore_ascii_case(name))
}

enum ProviderCollectionResult {
    Provider(ProviderUsage),
    Cached {
        provider: ProviderUsage,
        warning: String,
    },
    Unavailable(String),
}

async fn collect_codex_provider(
    client: &reqwest::Client,
    previous: Option<ProviderUsage>,
) -> ProviderCollectionResult {
    match fetch_codex_provider(client).await {
        Ok(provider) => ProviderCollectionResult::Provider(provider),
        Err(error) => failed_result(&error, previous),
    }
}

fn service_result(
    service: Service,
    reading: Result<services::Reading, ServiceError>,
    previous: Option<ProviderUsage>,
) -> ProviderCollectionResult {
    match reading {
        Ok(reading) => ProviderCollectionResult::Provider(ProviderUsage {
            plan_text: reading.plan,
            ..ProviderUsage::read(service.name(), reading.rows, Utc::now())
        }),
        Err(ServiceError::Setup(message)) => {
            failed_result(&UsageFetchError::Message(message), previous)
        }
        Err(ServiceError::Temporary(message)) => {
            failed_result(&UsageFetchError::Request(message), previous)
        }
    }
}

/// The last numbers if they are still worth showing, else only the error.
fn failed_result(
    error: &UsageFetchError,
    previous: Option<ProviderUsage>,
) -> ProviderCollectionResult {
    let message = error.to_string();
    match previous {
        Some(provider) if should_preserve_cached_provider(error) => {
            ProviderCollectionResult::Cached {
                provider: stale_provider(provider, message.clone()),
                warning: format!("{message}; showing cached data"),
            }
        }
        _ => ProviderCollectionResult::Unavailable(message),
    }
}

/// Whether a window has reset after the numbers were read, which makes even a
/// recent reading wrong.
fn has_reset_since_reading(provider: &ProviderUsage, now: DateTime<Utc>) -> bool {
    let read_at = provider
        .updated_at
        .as_deref()
        .and_then(parse_rfc3339_datetime);
    provider
        .usage_rows
        .iter()
        .filter_map(|row| row.resets_at)
        .any(|resets_at| resets_at <= now && read_at.is_none_or(|read_at| resets_at > read_at))
}

async fn collect_claude_provider(
    client: &reqwest::Client,
    keychain_access: KeychainAccess,
    previous: Option<ProviderUsage>,
    collector_state: &mut CollectorState,
    bypass_cache: bool,
    bypass_backoff: bool,
) -> ProviderCollectionResult {
    if !bypass_cache {
        if let Some(provider) = previous.as_ref() {
            let is_recent = provider.updated_at.as_deref().is_some_and(|updated_at| {
                timestamp_is_within(
                    updated_at,
                    CLAUDE_REFRESH_INTERVAL.saturating_sub(COLLECTION_FRESHNESS_TOLERANCE),
                )
            });
            if is_recent && !provider.stale && !has_reset_since_reading(provider, Utc::now()) {
                return ProviderCollectionResult::Provider(provider.clone());
            }
        }
    }

    if !bypass_backoff {
        if let Some(next_attempt_at) = claude_backoff_until(collector_state) {
            let warning = format!(
                "rate limited; retry {}",
                countdown(next_attempt_at, Utc::now())
            );
            if let Some(provider) = previous {
                return ProviderCollectionResult::Cached {
                    provider: stale_provider(provider, warning.clone()),
                    warning,
                };
            };
            return ProviderCollectionResult::Unavailable(warning);
        }
    }

    match fetch_claude_provider(client, keychain_access).await {
        Ok(provider) => {
            collector_state.claude_next_attempt_at = None;
            collector_state.claude_rate_limit_failures = 0;
            ProviderCollectionResult::Provider(provider)
        }
        Err(error) => {
            if let UsageFetchError::RateLimited(retry_after) = &error {
                schedule_claude_backoff(collector_state, *retry_after);
            }

            failed_result(&error, previous)
        }
    }
}

fn stale_provider(mut provider: ProviderUsage, error: String) -> ProviderUsage {
    provider.stale = true;
    provider.error = Some(error);
    provider
}

fn claude_backoff_until(state: &CollectorState) -> Option<DateTime<Utc>> {
    let retry_at = state
        .claude_next_attempt_at
        .as_deref()
        .and_then(parse_rfc3339_datetime)?;
    if retry_at > Utc::now() {
        Some(retry_at)
    } else {
        None
    }
}

fn schedule_claude_backoff(state: &mut CollectorState, retry_after: Option<DateTime<Utc>>) {
    state.claude_rate_limit_failures = state.claude_rate_limit_failures.saturating_add(1).max(1);
    let backoff = claude_backoff_duration(state.claude_rate_limit_failures);
    let calculated_retry_at = Utc::now() + chrono::Duration::seconds(backoff.as_secs() as i64);
    let retry_at = retry_after
        .filter(|date| *date > Utc::now())
        .unwrap_or(calculated_retry_at);
    state.claude_next_attempt_at = Some(retry_at.to_rfc3339_opts(SecondsFormat::Secs, true));
}

fn claude_backoff_duration(failures: u32) -> Duration {
    let exponent = failures.saturating_sub(1).min(10);
    let multiplier = 1_u64.checked_shl(exponent).unwrap_or(u64::MAX);
    let seconds = CLAUDE_RATE_LIMIT_BASE_BACKOFF
        .as_secs()
        .saturating_mul(multiplier)
        .min(CLAUDE_RATE_LIMIT_MAX_BACKOFF.as_secs());
    Duration::from_secs(seconds)
}

/// Old numbers are better than none while the cause may pass by itself.
fn should_preserve_cached_provider(error: &UsageFetchError) -> bool {
    match error {
        UsageFetchError::AuthenticationRequired(_)
        | UsageFetchError::RateLimited(_)
        | UsageFetchError::Request(_) => true,
        UsageFetchError::Unauthorized => false,
        // Mostly missing credentials. The Keychain may only have been locked.
        UsageFetchError::Message(message) => message.contains("timed out"),
    }
}

async fn fetch_codex_provider(client: &reqwest::Client) -> Result<ProviderUsage, UsageFetchError> {
    let credentials = load_codex_credentials().map_err(UsageFetchError::Message)?;
    let mut identity = None;
    let account_id = if credentials.is_personal_access_token {
        let whoami = fetch_codex_pat_whoami(client, &credentials.access_token).await?;
        let account_id = non_empty_owned(whoami.chatgpt_account_id.clone());
        identity = Some(whoami);
        account_id
    } else {
        credentials.account_id.clone()
    };

    let mut response = fetch_codex_usage(client, &credentials.access_token, account_id.as_deref())
        .await
        .map_err(|error| match error {
            UsageFetchError::Unauthorized => UsageFetchError::AuthenticationRequired(
                "Codex credentials were rejected. Run `codex login` to refresh them.".to_string(),
            ),
            other => other,
        })?;
    if let Some(identity) = identity {
        response.email = non_empty_owned(identity.email).or(response.email);
        response.plan_type = non_empty_owned(identity.chatgpt_plan_type).or(response.plan_type);
    }
    if resolved_codex_spend_limit(&response).is_none()
        && response.spend_control.is_some()
        && codex_plan_supports_monthly_limit(response.plan_type.as_deref())
    {
        let monthly_account_id = response
            .account_id
            .as_deref()
            .or(account_id.as_deref())
            .or(credentials.account_id.as_deref());
        if let Some(monthly_account_id) = monthly_account_id {
            if let Ok(limit) =
                fetch_codex_monthly_limit(client, &credentials.access_token, monthly_account_id)
                    .await
            {
                response.individual_limit = limit;
            }
        }
    }

    let saved_resets =
        fetch_codex_saved_resets(client, &credentials.access_token, account_id.as_deref()).await;
    Ok(ProviderUsage {
        saved_resets,
        ..codex_provider_from_usage(response, Utc::now())
    })
}

/// Saved resets are an extra: any failure just leaves them out.
async fn fetch_codex_saved_resets(
    client: &reqwest::Client,
    access_token: &str,
    account_id: Option<&str>,
) -> Option<SavedResets> {
    // Only the ChatGPT backend has them.
    let usage_url = resolve_codex_usage_url();
    let base = usage_url.strip_suffix("/wham/usage")?;
    let mut request = client
        .get(format!("{base}/wham/rate-limit-reset-credits"))
        .timeout(CODEX_RESET_CREDITS_TIMEOUT)
        .bearer_auth(access_token)
        .header(reqwest::header::ACCEPT, "application/json")
        .header(reqwest::header::USER_AGENT, "codex_cli_rs/lilimit")
        .header("OpenAI-Beta", "codex-1")
        .header("originator", "Codex Desktop");
    if let Some(account_id) = account_id.filter(|value| !value.is_empty()) {
        request = request.header("ChatGPT-Account-Id", account_id);
    }
    let response = request.send().await.ok()?;
    if !response.status().is_success() {
        return None;
    }
    codex_saved_resets(&response.json::<Value>().await.ok()?, Utc::now())
}

fn codex_saved_resets(response: &Value, now: DateTime<Utc>) -> Option<SavedResets> {
    let expiries = response
        .get("credits")?
        .as_array()?
        .iter()
        .filter(|credit| credit.get("status").and_then(Value::as_str) == Some("available"))
        .map(|credit| {
            string_at(credit, &["expires_at"]).and_then(|date| parse_rfc3339_datetime(&date))
        });
    saved_resets(expiries.map(|expiry| (1, expiry)), now)
}

/// Adds up `(count, expiry)` pairs, leaving out what has expired.
fn saved_resets(
    grants: impl Iterator<Item = (u32, Option<DateTime<Utc>>)>,
    now: DateTime<Utc>,
) -> Option<SavedResets> {
    let mut resets = SavedResets {
        available: 0,
        next_expiry: None,
    };
    for (count, expiry) in grants {
        if count == 0 || expiry.is_some_and(|expiry| expiry <= now) {
            continue;
        }
        resets.available = resets.available.saturating_add(count);
        resets.next_expiry = [resets.next_expiry, expiry].into_iter().flatten().min();
    }
    (1..=MAX_SAVED_RESETS)
        .contains(&resets.available)
        .then_some(resets)
}

fn load_codex_credentials() -> Result<CodexCredentials, String> {
    let path = codex_home_dir()?.join("auth.json");
    let contents = fs::read_to_string(&path).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            "Codex auth.json not found. Run `codex` to log in.".to_string()
        } else {
            error.to_string()
        }
    })?;
    let value: Value = serde_json::from_str(&contents).map_err(|error| error.to_string())?;
    parse_codex_credentials_value(&value)
}

fn parse_codex_credentials_value(value: &Value) -> Result<CodexCredentials, String> {
    let personal_access_token = string_at(value, &["personal_access_token"])
        .or_else(|| string_at(value, &["personalAccessToken"]))
        .and_then(|value| non_empty_owned(Some(value)));
    if let Some(access_token) = personal_access_token {
        return Ok(CodexCredentials {
            access_token,
            account_id: None,
            is_personal_access_token: true,
        });
    }

    let tokens = value.get("tokens").ok_or_else(|| {
        if value.get("OPENAI_API_KEY").is_some() {
            "Codex is using API-key auth, but usage stats require ChatGPT OAuth tokens. Run `codex` and log in with ChatGPT.".to_string()
        } else {
            "Codex OAuth tokens missing. Run `codex` to log in.".to_string()
        }
    })?;
    let access_token = string_at(tokens, &["access_token"])
        .or_else(|| string_at(tokens, &["accessToken"]))
        .ok_or_else(|| "Codex OAuth access token missing. Run `codex` to log in.".to_string())?;
    Ok(CodexCredentials {
        access_token,
        account_id: string_at(tokens, &["account_id"])
            .or_else(|| string_at(tokens, &["accountId"])),
        is_personal_access_token: false,
    })
}

fn codex_home_dir() -> Result<PathBuf, String> {
    if let Some(path) = env::var_os("CODEX_HOME") {
        if !path.is_empty() {
            return Ok(PathBuf::from(path));
        }
    }

    let home = env::var_os("HOME").ok_or_else(|| "HOME is not set".to_string())?;
    Ok(PathBuf::from(home).join(".codex"))
}

async fn fetch_codex_pat_whoami(
    client: &reqwest::Client,
    token: &str,
) -> Result<CodexPatWhoami, UsageFetchError> {
    let response = client
        .get(CODEX_PAT_WHOAMI_URL)
        .bearer_auth(token)
        .header(reqwest::header::ACCEPT, "application/json")
        .header(reqwest::header::USER_AGENT, "codex_cli_rs/lilimit")
        .header("originator", "codex_cli_rs")
        .send()
        .await?;
    let status = response.status();
    if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
        return Err(UsageFetchError::Unauthorized);
    }
    if !status.is_success() {
        return Err(UsageFetchError::Request(format!(
            "Codex PAT identity API returned HTTP {}",
            status.as_u16()
        )));
    }
    response
        .json::<CodexPatWhoami>()
        .await
        .map_err(UsageFetchError::from)
}

async fn fetch_codex_usage(
    client: &reqwest::Client,
    access_token: &str,
    account_id: Option<&str>,
) -> Result<CodexUsageApiResponse, UsageFetchError> {
    let mut request = client
        .get(resolve_codex_usage_url())
        .bearer_auth(access_token)
        .header(reqwest::header::ACCEPT, "application/json")
        .header(reqwest::header::USER_AGENT, "codex_cli_rs/lilimit")
        .header("originator", "codex_cli_rs");

    if let Some(account_id) = account_id.filter(|value| !value.is_empty()) {
        request = request.header("ChatGPT-Account-Id", account_id);
    }

    let response = request.send().await?;
    let status = response.status();
    if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
        return Err(UsageFetchError::Unauthorized);
    }
    if !status.is_success() {
        return Err(UsageFetchError::Request(format!(
            "Codex usage API returned HTTP {}",
            status.as_u16()
        )));
    }

    response
        .json::<CodexUsageApiResponse>()
        .await
        .map_err(UsageFetchError::from)
}

async fn fetch_codex_monthly_limit(
    client: &reqwest::Client,
    access_token: &str,
    account_id: &str,
) -> Result<Option<CodexSpendControlLimit>, UsageFetchError> {
    let usage_url = resolve_codex_usage_url();
    let normalized = usage_url
        .strip_suffix("/wham/usage")
        .or_else(|| usage_url.strip_suffix("/api/codex/usage"))
        .unwrap_or(usage_url.trim_end_matches('/'));
    let url =
        format!("{normalized}/accounts/{account_id}/spend-controls/current-user/monthly-usage");
    let response = client
        .get(url)
        .bearer_auth(access_token)
        .header(reqwest::header::ACCEPT, "application/json")
        .header(reqwest::header::USER_AGENT, "codex_cli_rs/lilimit")
        .header("originator", "codex_cli_rs")
        .header("ChatGPT-Account-Id", account_id)
        .send()
        .await?;
    if !response.status().is_success() {
        return Ok(None);
    }
    let monthly = response.json::<CodexMonthlyUsageResponse>().await?;
    let effective = monthly.effective_monthly_limit;
    let limit = effective.as_ref().and_then(|value| value.limit);
    let inactive = effective
        .as_ref()
        .and_then(|value| value.enforcement_mode.as_deref())
        .is_some_and(|mode| {
            matches!(
                mode.trim().to_ascii_lowercase().as_str(),
                "none" | "off" | "disabled" | "no_limit"
            )
        });
    Ok(
        (!inactive && limit.is_some_and(|value| value > 0.0)).then_some(CodexSpendControlLimit {
            limit,
            used: monthly.current_month_usage,
            remaining_percent: None,
            reset_at: None,
        }),
    )
}

fn resolve_codex_usage_url() -> String {
    let base_url = codex_config_chatgpt_base_url()
        .unwrap_or_else(|| CODEX_DEFAULT_CHATGPT_BASE_URL.to_string());
    let mut normalized = base_url.trim().trim_end_matches('/').to_string();
    if normalized.is_empty() {
        normalized = CODEX_DEFAULT_CHATGPT_BASE_URL.to_string();
    }
    if (normalized.starts_with("https://chatgpt.com")
        || normalized.starts_with("https://chat.openai.com"))
        && !normalized.contains("/backend-api")
    {
        normalized.push_str("/backend-api");
    }

    let path = if normalized.contains("/backend-api") {
        "/wham/usage"
    } else {
        "/api/codex/usage"
    };
    format!("{normalized}{path}")
}

fn codex_config_chatgpt_base_url() -> Option<String> {
    let config = codex_home_dir().ok()?.join("config.toml");
    let contents = fs::read_to_string(config).ok()?;
    for raw_line in contents.lines() {
        let line = raw_line.split('#').next().unwrap_or("").trim();
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        if key.trim() != "chatgpt_base_url" {
            continue;
        }
        let trimmed = value.trim().trim_matches('"').trim_matches('\'').trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    None
}

fn codex_provider_from_usage(response: CodexUsageApiResponse, now: DateTime<Utc>) -> ProviderUsage {
    let windows = response.rate_limit.as_ref();
    let mut rows = [
        windows
            .and_then(|details| details.primary_window.as_ref())
            .and_then(|window| codex_usage_row(window, "session", now)),
        windows
            .and_then(|details| details.secondary_window.as_ref())
            .and_then(|window| codex_usage_row(window, "weekly", now)),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>();
    // Some plans send the weekly window first.
    rows.sort_by_key(|row| match row.id.as_str() {
        "session" => 0,
        "weekly" => 1,
        _ => 2,
    });
    apply_codex_weekly_cap(&mut rows, now);
    rows.extend(
        resolved_codex_spend_limit(&response).and_then(|limit| codex_monthly_row(limit, now)),
    );
    rows.extend(codex_additional_usage_rows(
        response
            .additional_rate_limits
            .as_deref()
            .unwrap_or_default(),
        now,
    ));

    ProviderUsage {
        account_email: response.email,
        plan_text: response
            .plan_type
            .as_deref()
            .and_then(codex_plan_display_text),
        credits_remaining: response.credits.and_then(|credits| credits.balance),
        ..ProviderUsage::read("Codex", rows, now)
    }
}

/// Names a window by its length; `fallback_id` is for lengths lilimit does not
/// know.
fn codex_usage_row(
    window: &CodexUsageWindow,
    fallback_id: &'static str,
    now: DateTime<Utc>,
) -> Option<UsageRow> {
    let minutes = window.window_minutes();
    let id = match minutes.map(|minutes| minutes.round() as i64) {
        Some(300) => "session",
        Some(10_080) => "weekly",
        Some(43_200) => "monthly",
        _ => fallback_id,
    };
    let title = match id {
        "session" => "Session",
        "weekly" => "Weekly",
        _ => "Monthly",
    };
    Some(UsageRow::new(
        id,
        title,
        window.used_percent?,
        minutes,
        window.resets_at(),
        now,
    ))
}

fn resolved_codex_spend_limit(response: &CodexUsageApiResponse) -> Option<&CodexSpendControlLimit> {
    response
        .individual_limit
        .as_ref()
        .or_else(|| {
            response
                .rate_limit
                .as_ref()
                .and_then(|details| details.individual_limit.as_ref())
        })
        .or_else(|| {
            response
                .spend_control
                .as_ref()
                .and_then(|details| details.individual_limit.as_ref())
        })
}

fn codex_plan_supports_monthly_limit(plan: Option<&str>) -> bool {
    !matches!(
        plan.map(|value| value.trim().to_ascii_lowercase())
            .as_deref(),
        Some("guest" | "free" | "go" | "plus" | "pro")
    )
}

fn codex_monthly_row(limit: &CodexSpendControlLimit, now: DateTime<Utc>) -> Option<UsageRow> {
    let cap = limit
        .limit
        .filter(|value| value.is_finite() && *value > 0.0)?;
    let used = limit
        .used
        .filter(|value| value.is_finite())
        .unwrap_or(0.0)
        .max(0.0);
    let used_percent = limit
        .remaining_percent
        .filter(|value| value.is_finite())
        .map_or(used / cap * 100.0, |remaining| 100.0 - remaining);
    let resets_at = limit
        .reset_at
        .and_then(|seconds| DateTime::from_timestamp(seconds, 0));
    let row = UsageRow::new(
        "monthly-credit",
        "Monthly credits",
        used_percent,
        Some(30.0 * 24.0 * 60.0),
        resets_at,
        now,
    );
    Some(row.with_detail(Some(format!("${used:.2} of ${cap:.2}"))))
}

fn codex_additional_usage_rows(
    limits: &[CodexAdditionalRateLimit],
    now: DateTime<Utc>,
) -> Vec<UsageRow> {
    let mut seen = HashSet::new();
    let mut rows = Vec::new();
    for limit in limits {
        let name = non_empty_trimmed(limit.limit_name.as_deref())
            .or_else(|| non_empty_trimmed(limit.metered_feature.as_deref()))
            .unwrap_or("Extra limit");
        let is_spark = [Some(name), limit.metered_feature.as_deref()]
            .into_iter()
            .flatten()
            .any(|value| value.to_ascii_lowercase().contains("spark"));
        let windows = limit.rate_limit.as_ref();
        let windows = [
            windows.and_then(|details| details.primary_window.as_ref()),
            windows.and_then(|details| details.secondary_window.as_ref()),
        ];
        for (index, window) in windows.into_iter().enumerate() {
            let Some((window, used_percent)) =
                window.and_then(|window| Some((window, window.used_percent?)))
            else {
                continue;
            };
            let minutes = window.window_minutes();
            let is_weekly = index == 1 || minutes.is_some_and(|minutes| minutes >= 6.0 * 1440.0);
            let (id, title) = match (is_spark, is_weekly) {
                (true, true) => ("codex-spark-weekly".to_string(), "Spark weekly".to_string()),
                (true, false) => ("codex-spark".to_string(), "Spark session".to_string()),
                (false, _) => {
                    let suffix = if index == 0 { "" } else { "-secondary" };
                    (
                        format!("codex-{}{suffix}", claude_limit_slug(name)),
                        name.to_string(),
                    )
                }
            };
            if seen.insert(id.clone()) {
                rows.push(UsageRow::new(
                    id,
                    title,
                    used_percent,
                    minutes,
                    window.resets_at(),
                    now,
                ));
            }
        }
    }
    rows
}

fn codex_plan_display_text(raw: &str) -> Option<String> {
    let normalized = raw.trim().to_lowercase();
    if normalized.is_empty() {
        return None;
    }
    let display = match normalized.as_str() {
        "free" => "Free".to_string(),
        "plus" => "Plus".to_string(),
        "go" => "Go".to_string(),
        "prolite" => "Pro 5x".to_string(),
        "pro" => "Pro 20x".to_string(),
        "team" => "Team".to_string(),
        "business" => "Business".to_string(),
        "free_workspace" => "Free workspace".to_string(),
        "education" | "edu" => "Education".to_string(),
        "enterprise" => "Enterprise".to_string(),
        _ => raw
            .split(|character: char| {
                character == '_' || character == '-' || character.is_whitespace()
            })
            .filter(|part| !part.is_empty())
            .map(|part| {
                let mut characters = part.chars();
                match characters.next() {
                    Some(first) => {
                        first.to_uppercase().collect::<String>()
                            + &characters.as_str().to_lowercase()
                    }
                    None => String::new(),
                }
            })
            .collect::<Vec<_>>()
            .join(" "),
    };
    Some(display)
}

fn claude_plan_display_text(
    subscription_type: Option<&str>,
    rate_limit_tier: Option<&str>,
) -> Option<String> {
    claude_plan_from_text(subscription_type)
        .or_else(|| claude_plan_from_text(rate_limit_tier))
        .map(ToString::to_string)
}

fn claude_plan_from_text(raw: Option<&str>) -> Option<&'static str> {
    let normalized = raw?.trim().to_lowercase();
    if normalized.is_empty() {
        return None;
    }
    if normalized.contains("max") {
        return Some("Max");
    }
    if normalized.contains("pro") {
        return Some("Pro");
    }
    if normalized.contains("team") {
        return Some("Team");
    }
    if normalized.contains("enterprise") {
        return Some("Enterprise");
    }
    if normalized.contains("ultra") {
        return Some("Ultra");
    }
    None
}

async fn fetch_claude_provider(
    client: &reqwest::Client,
    keychain_access: KeychainAccess,
) -> Result<ProviderUsage, UsageFetchError> {
    // The Keychain path can wait up to 10s on a user prompt; keep that off
    // the async runtime's worker threads.
    let credentials =
        tauri::async_runtime::spawn_blocking(move || load_claude_credentials(keychain_access))
            .await
            .map_err(|error| UsageFetchError::Message(error.to_string()))?
            .map_err(UsageFetchError::Message)?;
    if claude_credentials_are_expired(&credentials) {
        // Claude Code owns these credentials. Direct refreshes can be rejected
        // by Anthropic for CLI-owned tokens, so let `claude` refresh them.
        return Err(UsageFetchError::AuthenticationRequired(
            "Claude OAuth credentials are expired. Run `claude` to refresh Claude Code credentials."
                .to_string(),
        ));
    }

    let usage = fetch_claude_usage(client, &credentials).await?;
    let account_email = fetch_claude_profile_email(client, &credentials)
        .await
        .ok()
        .flatten();
    let plan_text = claude_plan_display_text(
        credentials.subscription_type.as_deref(),
        credentials.rate_limit_tier.as_deref(),
    )
    .or_else(|| Some("Pro".to_string()));
    Ok(ProviderUsage {
        account_email,
        plan_text,
        ..claude_provider_from_usage(usage, Utc::now())
    })
}

fn load_claude_credentials(keychain_access: KeychainAccess) -> Result<ClaudeCredentials, String> {
    if let Ok(token) = env::var("LILIMIT_CLAUDE_OAUTH_TOKEN") {
        let token = token.trim().to_string();
        if !token.is_empty() {
            return Ok(ClaudeCredentials {
                access_token: token,
                refresh_token: None,
                expires_at_ms: None,
                rate_limit_tier: None,
                subscription_type: None,
                path: None,
            });
        }
    }

    let path = claude_credentials_path()?;
    match fs::read_to_string(&path) {
        Ok(contents) => {
            let mut credentials = parse_claude_credentials(&contents)?;
            credentials.path = Some(path);
            Ok(credentials)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            if keychain_access == KeychainAccess::Allow {
                if let Some(contents) = read_claude_credentials_from_keychain()? {
                    return parse_claude_credentials(&contents);
                }
            }
            Err("Claude OAuth credentials not found. Run `claude` to authenticate.".to_string())
        }
        Err(error) => Err(error.to_string()),
    }
}

fn claude_config_root() -> Result<PathBuf, String> {
    if let Some(configured) = env::var_os("CLAUDE_CONFIG_DIR") {
        if !configured.is_empty() {
            return resolve_literal_config_path(PathBuf::from(configured));
        }
    }
    Ok(home_dir()?.join(".claude"))
}

fn claude_credentials_path() -> Result<PathBuf, String> {
    let root = match env::var_os("CLAUDE_SECURESTORAGE_CONFIG_DIR") {
        Some(value) if !value.is_empty() => resolve_literal_config_path(PathBuf::from(value))?,
        Some(_) => home_dir()?.join(".claude"),
        None => claude_config_root()?,
    };
    Ok(root.join(".credentials.json"))
}

fn resolve_literal_config_path(path: PathBuf) -> Result<PathBuf, String> {
    if path.is_absolute() {
        Ok(path)
    } else {
        Ok(env::current_dir()
            .map_err(|error| error.to_string())?
            .join(path))
    }
}

fn parse_claude_credentials(contents: &str) -> Result<ClaudeCredentials, String> {
    let value: Value = serde_json::from_str(contents).map_err(|error| error.to_string())?;
    let oauth = value.get("claudeAiOauth").ok_or_else(|| {
        "Claude OAuth credentials missing. Run `claude` to authenticate.".to_string()
    })?;
    let access_token = string_at(oauth, &["accessToken"]).ok_or_else(|| {
        "Claude OAuth access token missing. Run `claude` to authenticate.".to_string()
    })?;

    Ok(ClaudeCredentials {
        access_token,
        refresh_token: string_at(oauth, &["refreshToken"]),
        expires_at_ms: oauth.get("expiresAt").and_then(Value::as_f64),
        rate_limit_tier: string_at(oauth, &["rateLimitTier"]),
        subscription_type: string_at(oauth, &["subscriptionType"]),
        path: None,
    })
}

fn claude_credentials_are_expired(credentials: &ClaudeCredentials) -> bool {
    match credentials.expires_at_ms {
        Some(expires_at_ms) => {
            let now_ms = Utc::now().timestamp_millis() as f64;
            now_ms >= expires_at_ms
        }
        None => credentials.refresh_token.is_some(),
    }
}

async fn request_claude_usage(
    client: &reqwest::Client,
    credentials: &ClaudeCredentials,
    with_saved_resets: bool,
) -> Result<reqwest::Response, UsageFetchError> {
    // The server offers saved resets only to recent versions of Claude Code.
    let version = tauri::async_runtime::spawn_blocking(claude_cli_version)
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| "2.1.0".to_string());
    let (query, user_agent) = if with_saved_resets {
        (
            "?cedar_ember=1",
            format!("claude-cli/{version} (external, cli)"),
        )
    } else {
        ("", format!("claude-code/{version}"))
    };
    client
        .get(format!("{CLAUDE_OAUTH_USAGE_URL}{query}"))
        .bearer_auth(&credentials.access_token)
        .header(reqwest::header::ACCEPT, "application/json")
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .header("anthropic-beta", "oauth-2025-04-20")
        .header(reqwest::header::USER_AGENT, user_agent)
        .send()
        .await
        .map_err(UsageFetchError::from)
}

async fn fetch_claude_usage(
    client: &reqwest::Client,
    credentials: &ClaudeCredentials,
) -> Result<ClaudeOAuthUsageResponse, UsageFetchError> {
    let mut response = request_claude_usage(client, credentials, true).await?;
    // Accounts that may not ask for saved resets still get the plain usage.
    if matches!(response.status().as_u16(), 400 | 403) {
        response = request_claude_usage(client, credentials, false).await?;
    }

    let status = response.status();
    if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
        return Err(UsageFetchError::RateLimited(parse_retry_after(
            response.headers().get(reqwest::header::RETRY_AFTER),
        )));
    }
    if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
        return Err(UsageFetchError::AuthenticationRequired(
            "Claude OAuth credentials were rejected. Run `claude` to re-authenticate.".to_string(),
        ));
    }
    if !status.is_success() {
        return Err(UsageFetchError::Request(format!(
            "Claude usage API returned HTTP {}",
            status.as_u16()
        )));
    }

    response
        .json::<ClaudeOAuthUsageResponse>()
        .await
        .map_err(UsageFetchError::from)
}

async fn fetch_claude_profile_email(
    client: &reqwest::Client,
    credentials: &ClaudeCredentials,
) -> Result<Option<String>, UsageFetchError> {
    let response = client
        .get(CLAUDE_OAUTH_PROFILE_URL)
        .bearer_auth(&credentials.access_token)
        .header(reqwest::header::ACCEPT, "application/json")
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .send()
        .await?;
    if !response.status().is_success() {
        return Ok(None);
    }
    let value = response.json::<Value>().await?;
    let email = value
        .get("account")
        .and_then(|account| {
            string_at(account, &["emailAddress"])
                .or_else(|| string_at(account, &["email_address"]))
                .or_else(|| string_at(account, &["email"]))
        })
        .or_else(|| string_at(&value, &["emailAddress"]))
        .or_else(|| string_at(&value, &["email_address"]))
        .or_else(|| string_at(&value, &["email"]));
    Ok(non_empty_owned(email))
}

fn claude_provider_from_usage(
    response: ClaudeOAuthUsageResponse,
    now: DateTime<Utc>,
) -> ProviderUsage {
    let weekly = |id: &str, title: &str, window: &Option<ClaudeOAuthWindow>| {
        claude_usage_row(id, title, CLAUDE_WEEK_MINUTES, window.as_ref()?, now)
    };
    let mut rows = Vec::new();
    rows.extend(
        response
            .five_hour
            .as_ref()
            .and_then(|window| claude_usage_row("session", "Session", 300.0, window, now)),
    );
    rows.extend(weekly("weekly", "Weekly", &response.seven_day).or_else(|| {
        // Some accounts only report the limit shared by OAuth apps.
        rows.is_empty()
            .then(|| weekly("weekly", "Weekly", &response.seven_day_oauth_apps))
            .flatten()
    }));
    rows.extend(
        weekly("weekly-sonnet", "Sonnet weekly", &response.seven_day_sonnet)
            .or_else(|| weekly("weekly-opus", "Opus weekly", &response.seven_day_opus)),
    );
    rows.extend(claude_scoped_weekly_usage_rows(&response.limits, now));
    rows.extend(response.routines_window().and_then(|window| {
        claude_usage_row(
            "claude-routines",
            "Daily routines",
            CLAUDE_WEEK_MINUTES,
            window,
            now,
        )
    }));
    rows.extend(
        response
            .extra_usage
            .as_ref()
            .and_then(|extra| claude_extra_usage_row(extra, now)),
    );

    ProviderUsage {
        saved_resets: response
            .cedar_ember
            .as_ref()
            .and_then(|block| claude_saved_resets(block, now)),
        ..ProviderUsage::read("Claude", rows, now)
    }
}

fn claude_usage_row(
    id: &str,
    title: &str,
    window_minutes: f64,
    window: &ClaudeOAuthWindow,
    now: DateTime<Utc>,
) -> Option<UsageRow> {
    Some(UsageRow::new(
        id,
        title,
        window.utilization?,
        Some(window_minutes),
        window.resets_at.as_deref().and_then(parse_rfc3339_datetime),
        now,
    ))
}

/// Counts the grants that can be used now. One that is malformed is skipped,
/// since nothing in it can be trusted.
fn claude_saved_resets(block: &Value, now: DateTime<Utc>) -> Option<SavedResets> {
    if block.get("eligible")?.as_bool() != Some(true) {
        return None;
    }
    // `Err` stands for a date that is present but unreadable.
    let date_at = |grant: &Value, key: &str| match grant.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_str()
            .and_then(parse_rfc3339_datetime)
            .map(Some)
            .ok_or(()),
    };
    let grants = block.get("grants")?.as_array()?.iter().filter_map(|grant| {
        let left = u32::try_from(grant.get("resets_left")?.as_u64()?).ok()?;
        let starts_at = date_at(grant, "starts_at").ok()?;
        let ends_at = date_at(grant, "ends_at").ok()?;
        let is_paused = grant.get("paused")?.as_bool()?;
        let has_started = starts_at.is_none_or(|starts_at| starts_at <= now);
        (!is_paused && has_started).then_some((left, ends_at))
    });
    saved_resets(grants, now)
}

fn claude_scoped_weekly_usage_rows(
    limits: &[ClaudeOAuthLimit],
    now: DateTime<Utc>,
) -> Vec<UsageRow> {
    let mut seen_ids = HashSet::new();
    limits
        .iter()
        .filter_map(|limit| {
            if limit.kind.as_deref() != Some("weekly_scoped")
                || limit.group.as_deref() != Some("weekly")
            {
                return None;
            }
            let percent = limit.percent.filter(|value| value.is_finite())?;
            let model = limit.scope.as_ref()?.model.as_ref()?;
            let model_name = non_empty_trimmed(model.display_name.as_deref())?;
            let model_name_slug = claude_limit_slug(model_name);
            let model_id = non_empty_trimmed(model.id.as_deref());
            let model_id_slug = model_id.map(claude_limit_slug);
            if model_name_slug == "all-models"
                || model_id_slug
                    .as_deref()
                    .is_some_and(|slug| slug == "all-models" || slug.ends_with("-all-models"))
            {
                return None;
            }

            let identity = model_id.unwrap_or(model_name);
            let slug = claude_limit_slug(identity);
            if slug.is_empty() {
                return None;
            }
            let id = format!("claude-weekly-scoped-{slug}");
            if !seen_ids.insert(id.clone()) {
                return None;
            }

            Some(UsageRow::new(
                id,
                format!("{model_name} weekly"),
                percent,
                Some(CLAUDE_WEEK_MINUTES),
                limit.resets_at.as_deref().and_then(parse_rfc3339_datetime),
                now,
            ))
        })
        .collect()
}

fn non_empty_trimmed(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|value| !value.is_empty())
}

fn non_empty_owned(value: Option<String>) -> Option<String> {
    value
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

fn claude_limit_slug(value: &str) -> String {
    let mut slug = String::new();
    let mut last_was_dash = false;
    for character in value.trim().to_lowercase().chars() {
        if character.is_alphanumeric() {
            slug.push(character);
            last_was_dash = false;
        } else if !last_was_dash && !slug.is_empty() {
            slug.push('-');
            last_was_dash = true;
        }
    }
    while slug.ends_with('-') {
        slug.pop();
    }
    slug
}

fn claude_extra_usage_row(extra: &ClaudeExtraUsage, now: DateTime<Utc>) -> Option<UsageRow> {
    if extra.is_enabled != Some(true) {
        return None;
    }
    let used_percent = extra.utilization.or_else(|| {
        let used = extra.used_credits?;
        let limit = extra.monthly_limit?;
        (limit > 0.0).then_some((used / limit) * 100.0)
    })?;
    let amounts = extra.currency.as_ref().and_then(|currency| {
        let (used, limit) =
            normalize_claude_extra_usage_amounts(extra.used_credits?, extra.monthly_limit?);
        Some(format!(
            "{} of {}",
            format_currency_amount(used, currency),
            format_currency_amount(limit, currency)
        ))
    });
    let row = UsageRow::new("extra-usage", "Extra usage", used_percent, None, None, now);
    Some(row.with_detail(amounts))
}

fn normalize_claude_extra_usage_amounts(used: f64, limit: f64) -> (f64, f64) {
    // Claude returns extra usage amounts in minor currency units.
    (used / 100.0, limit / 100.0)
}

fn format_currency_amount(value: f64, currency: &str) -> String {
    match currency.trim().to_uppercase().as_str() {
        "EUR" => format!("\u{20ac}{value:.2}"),
        "USD" => format!("${value:.2}"),
        "GBP" => format!("\u{00a3}{value:.2}"),
        other if !other.is_empty() => format!("{value:.2} {other}"),
        _ => format!("{value:.2}"),
    }
}

fn parse_rfc3339_datetime(value: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|date| date.with_timezone(&Utc))
}

fn parse_retry_after(value: Option<&reqwest::header::HeaderValue>) -> Option<DateTime<Utc>> {
    let raw = value?.to_str().ok()?.trim();
    if let Ok(seconds) = raw.parse::<i64>() {
        return Some(Utc::now() + chrono::Duration::seconds(seconds.max(0)));
    }

    DateTime::parse_from_rfc2822(raw)
        .ok()
        .map(|date| date.with_timezone(&Utc))
}

fn now_iso_string() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true)
}

fn home_dir() -> Result<PathBuf, String> {
    env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or_else(|| "HOME is not set".to_string())
}

fn string_at(value: &Value, keys: &[&str]) -> Option<String> {
    let mut current = value;
    for key in keys {
        current = current.get(*key)?;
    }
    current
        .as_str()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToString::to_string)
}

#[cfg(target_os = "macos")]
fn read_claude_credentials_from_keychain() -> Result<Option<String>, String> {
    // This reads Claude Code's own OAuth item, not Chrome browser cookies.
    // Chrome cookie import requires decrypting browser storage and can trigger
    // macOS Keychain prompts, so lilimit keeps that path out of background
    // refreshes and only offers this explicit credential read.
    let mut child = Command::new("/usr/bin/security")
        .args(["find-generic-password", "-s", CLAUDE_KEYCHAIN_SERVICE, "-w"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| error.to_string())?;
    let mut stdout = child.stdout.take();
    // macOS may show a Keychain prompt for this subprocess. Give the user
    // enough time to approve it instead of failing the background refresh.
    let deadline = Instant::now() + CLAUDE_KEYCHAIN_READ_TIMEOUT;

    loop {
        if let Some(status) = child.try_wait().map_err(|error| error.to_string())? {
            if !status.success() {
                return Ok(None);
            }
            let mut output = String::new();
            if let Some(mut stdout) = stdout.take() {
                stdout
                    .read_to_string(&mut output)
                    .map_err(|error| error.to_string())?;
            }
            let trimmed = output.trim();
            return Ok((!trimmed.is_empty()).then_some(trimmed.to_string()));
        }

        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err("Claude Keychain read timed out.".to_string());
        }
        thread::sleep(Duration::from_millis(20));
    }
}

#[cfg(not(target_os = "macos"))]
fn read_claude_credentials_from_keychain() -> Result<Option<String>, String> {
    Err("Keychain credential reads are only implemented on macOS.".to_string())
}

fn show_main_window(app: &tauri::AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        let _ = window.set_focus();
    }
    refresh_tray_menu(app, None);
}

fn hide_main_window(app: &tauri::AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.hide();
    }
    refresh_tray_menu(app, None);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ToggleSource {
    Menu,
    Shortcut,
}

/// With the menu open, the item that names the shortcut takes the key press,
/// and macOS may deliver the same press as the global shortcut once the menu
/// closes. Two toggles would leave the widget as it was.
fn is_same_press(
    last: Option<(ToggleSource, Instant)>,
    source: ToggleSource,
    now: Instant,
) -> bool {
    last.is_some_and(|(last_source, at)| {
        last_source != source && now.duration_since(at) < SAME_PRESS_INTERVAL
    })
}

fn toggle_main_window(app: &tauri::AppHandle, source: ToggleSource) {
    static LAST: Mutex<Option<(ToggleSource, Instant)>> = Mutex::new(None);
    {
        let mut last = LAST.lock().unwrap_or_else(PoisonError::into_inner);
        let now = Instant::now();
        if is_same_press(*last, source, now) {
            return;
        }
        *last = Some((source, now));
    }
    if let Some(window) = app.get_webview_window("main") {
        match window.is_visible() {
            Ok(true) => {
                hide_main_window(app);
            }
            Ok(false) | Err(_) => {
                show_main_window(app);
            }
        }
    }
}

#[tauri::command]
fn hide_widget_window(app: AppHandle) {
    hide_main_window(&app);
}

// Re-assert the webview zoom once the frontend has loaded. The zoom is first
// applied from .setup(), which can run before the main webview finishes its
// initial navigation; some WebKitGTK builds drop a zoom set that early. The
// window is already sized by then, so this only re-applies the matching zoom
// (using the same work-area-capped scale) and never resizes or moves it.
#[tauri::command]
fn reapply_widget_scale(app: AppHandle) {
    let settings = read_widget_settings().unwrap_or_default();
    if let Some(window) = app.get_webview_window("main") {
        let effective_scale = match window.outer_position().ok() {
            Some(position) => fit_scale_to_work_area(&window, position, &settings),
            None => clamp_scale(settings.scale),
        };
        let _ = window.set_zoom(effective_scale);
    }
}

// Live feedback while the user drags the resize grip: resize and zoom the main
// window to the given scale without persisting or emitting. Persisting on every
// pointer move would hammer the disk, and emitting settings-changed mid-drag
// would re-render the widget and tear out the grip the pointer is captured on.
// The window is anchored top-left (preserve_right_edge = false) so it grows
// toward the bottom-right grip the pointer is dragging.
#[tauri::command]
fn preview_widget_scale(app: AppHandle, scale: f64) {
    // A drag that ended within the last 500ms may still be waiting on the
    // debounced position write; flush it so the stale on-disk position can't
    // snap the window back mid-resize (apply_window_settings prefers it).
    flush_pending_window_position(app.state::<Arc<PendingWindowPosition>>().inner());
    let mut settings = read_widget_settings().unwrap_or_default();
    settings.scale = clamp_scale(scale);
    if let Some(window) = app.get_webview_window("main") {
        apply_window_settings(&window, &settings, false);
    }
}

// Finalize a resize-grip drag: apply the scale, persist it together with the
// resulting (clamped) position, and emit settings-changed so the settings
// window's stepper readout and the tray catch up. Runs once on pointer-up.
#[tauri::command]
fn commit_widget_scale(app: AppHandle, scale: f64) -> Result<(), String> {
    flush_pending_window_position(app.state::<Arc<PendingWindowPosition>>().inner());
    let _guard = lock_settings();
    let mut settings = read_widget_settings().unwrap_or_default();
    settings.scale = clamp_scale(scale);
    if let Some(window) = app.get_webview_window("main") {
        if let Some(position) = apply_window_settings(&window, &settings, false) {
            settings.window_position = Some(WindowPosition {
                x: position.x,
                y: position.y,
            });
        }
    }
    write_widget_settings(&settings)?;
    let _ = app.emit("settings-changed", &settings);
    Ok(())
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
struct BaseWindowSize {
    width: f64,
    height: f64,
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
struct ScaleBounds {
    min_scale: f64,
    max_scale: f64,
    base_window_size: BaseWindowSizes,
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
struct BaseWindowSizes {
    simple: BaseWindowSize,
    full: BaseWindowSize,
}

// The frontend needs these for its stepper limits and resize-grip drag math.
// Serving them from the backend constants (rather than mirroring them in TS)
// keeps the two sides from drifting.
#[tauri::command]
fn get_scale_bounds() -> ScaleBounds {
    let settings = read_widget_settings().unwrap_or_default();
    let (simple_width, simple_height) = configured_window_size(&settings, DisplayMode::Simple);
    let (full_width, full_height) = configured_window_size(&settings, DisplayMode::Full);
    ScaleBounds {
        min_scale: MIN_SCALE,
        max_scale: MAX_SCALE,
        base_window_size: BaseWindowSizes {
            simple: BaseWindowSize {
                width: simple_width,
                height: simple_height,
            },
            full: BaseWindowSize {
                width: full_width,
                height: full_height,
            },
        },
    }
}

fn sync_tray_from_stored_snapshot(app: &AppHandle) {
    let providers = read_collected_usage_snapshot_file()
        .ok()
        .flatten()
        .map(|snapshot| snapshot.providers)
        .unwrap_or_default();
    sync_tray(app, &providers);
}

fn sync_tray(app: &AppHandle, providers: &[ProviderUsage]) {
    let settings = read_widget_settings().unwrap_or_default();
    let title = tray_usage_title(providers, settings.quota_display);
    let icon = match settings.toolbar_display {
        ToolbarDisplay::Text => None,
        ToolbarDisplay::Bars => tray_usage_bar_icon(providers, settings.quota_display),
    };
    match icon {
        Some(icon) => set_tray_usage_icon(app, icon, title),
        None => set_tray_usage_title(
            app,
            title.filter(|_| settings.toolbar_display == ToolbarDisplay::Text),
        ),
    }
    let now = Utc::now();
    refresh_tray_menu(
        app,
        Some(
            providers
                .iter()
                .map(|provider| tray_usage_line(provider, settings.quota_display, now))
                .collect(),
        ),
    );
}

fn tray_usage_title(providers: &[ProviderUsage], display: QuotaDisplay) -> Option<String> {
    let parts = providers
        .iter()
        .filter_map(|provider| {
            let percent = display.percent(provider.headline()?.percent_left?);
            Some(format!("{} {}%", provider.name, percent.round()))
        })
        .collect::<Vec<_>>();

    (!parts.is_empty()).then(|| parts.join("  "))
}

/// `Codex: weekly 45% left, resets in 3d 4h`
fn tray_usage_line(provider: &ProviderUsage, display: QuotaDisplay, now: DateTime<Utc>) -> String {
    let Some((row, percent_left)) = provider
        .headline()
        .and_then(|row| Some((row, row.percent_left?)))
    else {
        return format!("{}: no data", provider.name);
    };
    let mut line = format!(
        "{}: {} {}% {}",
        provider.name,
        row.title.to_lowercase(),
        display.percent(percent_left).round(),
        display.word()
    );
    if let Some(resets_at) = row.resets_at.filter(|resets_at| *resets_at > now) {
        line.push_str(&format!(", resets {}", countdown(resets_at, now)));
    }
    if provider.stale {
        line.push_str(" (old)");
    }
    line
}

#[derive(Debug, Clone, PartialEq)]
struct TrayUsageMetric {
    percent: f64,
    color: [u8; 4],
}

const MAX_TRAY_BARS: usize = 4;

fn tray_usage_metrics(providers: &[ProviderUsage], display: QuotaDisplay) -> Vec<TrayUsageMetric> {
    providers
        .iter()
        .filter_map(|provider| {
            let percent_left = provider.headline()?.percent_left?;
            Some(TrayUsageMetric {
                percent: display.percent(percent_left),
                color: tray_provider_bar_color(&provider.name, provider.stale),
            })
        })
        .take(MAX_TRAY_BARS)
        .collect()
}

fn tray_provider_bar_color(name: &str, stale: bool) -> [u8; 4] {
    let mut color = match name {
        "Codex" => [27, 163, 194, 255],
        "Copilot" => [154, 120, 224, 255],
        "Antigravity" => [134, 169, 47, 255],
        _ => [220, 125, 90, 255],
    };
    if stale {
        color[3] = 150;
    }
    color
}

fn tray_usage_bar_icon(
    providers: &[ProviderUsage],
    display: QuotaDisplay,
) -> Option<Image<'static>> {
    let metrics = tray_usage_metrics(providers, display);
    (!metrics.is_empty()).then(|| render_tray_usage_bar_icon(&metrics))
}

/// Drawn at twice the size of a menu bar icon, so it stays sharp on dense
/// displays.
fn render_tray_usage_bar_icon(metrics: &[TrayUsageMetric]) -> Image<'static> {
    const WIDTH: u32 = 104;
    const HEIGHT: u32 = 44;
    const TRACK_X: u32 = 6;
    const TRACK_WIDTH: u32 = 92;

    let mut rgba = vec![0_u8; (WIDTH * HEIGHT * 4) as usize];
    let rows: &[(u32, u32)] = match metrics.len() {
        1 => &[(16, 12)],
        2 => &[(9, 10), (25, 10)],
        3 => &[(5, 8), (18, 8), (31, 8)],
        _ => &[(4, 6), (14, 6), (24, 6), (34, 6)],
    };

    for (metric, (y, height)) in metrics.iter().zip(rows.iter().copied()) {
        let fill_width = (f64::from(TRACK_WIDTH) * metric.percent / 100.0).round() as u32;
        let fill_width = if metric.percent > 0.0 {
            fill_width.clamp(2, TRACK_WIDTH)
        } else {
            0
        };
        for (width, color) in [
            (TRACK_WIDTH, [128, 128, 128, 110]),
            (fill_width, metric.color),
        ] {
            fill_rect(&mut rgba, WIDTH, TRACK_X, y, width, height, color);
        }
        round_track_ends(&mut rgba, WIDTH, TRACK_X, y, TRACK_WIDTH, height);
    }

    Image::new_owned(rgba, WIDTH, HEIGHT)
}

/// Clears the corners of a track so that both ends are half circles.
fn round_track_ends(rgba: &mut [u8], image_width: u32, x: u32, y: u32, width: u32, height: u32) {
    let radius = f64::from(height) / 2.0;
    for row in 0..height {
        let from_center = (f64::from(row) + 0.5 - radius).abs();
        let inset = radius
            - (radius * radius - from_center * from_center)
                .max(0.0)
                .sqrt();
        for column in 0..height / 2 {
            // The share of this pixel that lies inside the half circle.
            let coverage = (f64::from(column) + 1.0 - inset).clamp(0.0, 1.0);
            for pixel_x in [x + column, x + width - 1 - column] {
                let alpha = (((y + row) * image_width + pixel_x) * 4 + 3) as usize;
                rgba[alpha] = (f64::from(rgba[alpha]) * coverage).round() as u8;
            }
        }
    }
}

fn fill_rect(
    rgba: &mut [u8],
    image_width: u32,
    x: u32,
    y: u32,
    width: u32,
    height: u32,
    color: [u8; 4],
) {
    for yy in y..y.saturating_add(height) {
        for xx in x..x.saturating_add(width) {
            let index = ((yy * image_width + xx) * 4) as usize;
            if index + 3 < rgba.len() {
                rgba[index..index + 4].copy_from_slice(&color);
            }
        }
    }
}

fn set_tray_usage_icon(app: &AppHandle, icon: Image<'static>, title: Option<String>) {
    let Some(tray) = app.tray_by_id(TRAY_ID) else {
        return;
    };

    let _ = tray.set_title(None::<&str>);
    let _ = tray.set_tooltip(Some(
        title
            .map(|value| format!("lilimit - {value}"))
            .unwrap_or_else(|| "lilimit".to_string()),
    ));
    let _ = tray.set_icon_with_as_template(Some(icon), false);
}

fn set_tray_usage_title(app: &AppHandle, title: Option<String>) {
    let Some(tray) = app.tray_by_id(TRAY_ID) else {
        return;
    };

    match title {
        Some(title) => {
            let _ = tray.set_title(Some(title.as_str()));
            let _ = tray.set_tooltip(Some(format!("lilimit - {title}")));

            // macOS can render a status item as text-only, which makes the
            // usage numbers visible in the menu bar instead of the lilimit
            // icon. Linux panels generally need the icon, and GNOME Wayland
            // may still hide the title depending on AppIndicator support.
            #[cfg(target_os = "macos")]
            {
                let _ = tray.set_icon(None);
            }
            #[cfg(not(target_os = "macos"))]
            {
                let _ = tray.set_icon_with_as_template(
                    Some(tauri::include_image!("./icons/tray-template.png")),
                    true,
                );
            }
        }
        None => {
            let _ = tray.set_title(None::<&str>);
            let _ = tray.set_tooltip(Some("lilimit"));

            let _ = tray.set_icon_with_as_template(
                Some(tauri::include_image!("./icons/tray-template.png")),
                true,
            );
        }
    }
}

fn main_window_is_visible<R: Runtime>(app: &AppHandle<R>) -> bool {
    app.get_webview_window("main")
        .and_then(|window| window.is_visible().ok())
        .unwrap_or(false)
}

/// Rebuilds the tray menu when its text changed. `usage` is `None` when only
/// the visibility of the widget may have changed.
fn refresh_tray_menu(app: &AppHandle, usage: Option<Vec<String>>) {
    type Shown = (Vec<String>, bool, Option<String>);
    static SHOWN: Mutex<Option<Shown>> = Mutex::new(None);
    let Some(tray) = app.tray_by_id(TRAY_ID) else {
        return;
    };
    let is_visible = main_window_is_visible(app);
    let update = updates::available_version();
    let usage = {
        let mut shown = SHOWN.lock().unwrap_or_else(PoisonError::into_inner);
        let usage = usage
            .or_else(|| shown.as_ref().map(|(usage, ..)| usage.clone()))
            .unwrap_or_default();
        let next = Some((usage.clone(), is_visible, update.clone()));
        if *shown == next {
            return;
        }
        *shown = next;
        usage
    };
    if let Ok(menu) = build_tray_menu(app, &usage, is_visible, update.as_deref()) {
        let _ = tray.set_menu(Some(menu));
    }
}

fn build_tray_menu<R: Runtime>(
    app: &AppHandle<R>,
    usage: &[String],
    is_visible: bool,
    update: Option<&str>,
) -> tauri::Result<Menu<R>> {
    let item = |id: &str, text: &str| MenuItem::with_id(app, id, text, true, None::<&str>);
    let menu = Menu::new(app)?;
    for (index, line) in usage.iter().enumerate() {
        menu.append(&item(&format!("{SHOW_WIDGET_ID}-{index}"), line)?)?;
    }
    if !usage.is_empty() {
        menu.append(&PredefinedMenuItem::separator(app)?)?;
    }
    menu.append(&MenuItem::with_id(
        app,
        TOGGLE_WIDGET_ID,
        if is_visible {
            "Hide widget"
        } else {
            "Show widget"
        },
        true,
        HAS_TOGGLE_SHORTCUT
            .load(Ordering::Relaxed)
            .then_some(TOGGLE_SHORTCUT),
    )?)?;
    menu.append(&item(REFRESH_ID, "Refresh now")?)?;
    menu.append(&item(SETTINGS_ID, "Settings…")?)?;
    menu.append(&PredefinedMenuItem::separator(app)?)?;
    if let Some(version) = update {
        let text = if updates::can_install() {
            format!("Update to {version} and restart")
        } else {
            format!("Download lilimit {version}")
        };
        menu.append(&item(UPDATE_ID, &text)?)?;
    }
    menu.append(&item(QUIT_ID, "Quit lilimit")?)?;
    Ok(menu)
}

fn handle_tray_menu(app: &AppHandle, id: &str) {
    match id {
        TOGGLE_WIDGET_ID => toggle_main_window(app, ToggleSource::Menu),
        REFRESH_ID => {
            let app = app.clone();
            tauri::async_runtime::spawn(async move {
                let _ = refresh_usage(app).await;
            });
        }
        SETTINGS_ID => {
            let _ = open_settings_window(app);
        }
        UPDATE_ID => {
            let app = app.clone();
            if !updates::can_install() {
                let _ = open_release_page();
                return;
            }
            tauri::async_runtime::spawn(async move {
                let status = updates::install(&app).await;
                if status.has_failed() {
                    let _ = open_settings_window(&app);
                }
            });
        }
        QUIT_ID => {
            save_pending_window_position(app);
            app.exit(0);
        }
        _ => show_main_window(app),
    }
}

fn setup_tray(app: &mut tauri::App) -> tauri::Result<()> {
    let menu = build_tray_menu(
        app.handle(),
        &[],
        main_window_is_visible(app.handle()),
        None,
    )?;

    // macOS can show a text status item. GNOME support depends on the
    // shell/session: X11 and AppIndicator-capable setups are more predictable
    // than stock GNOME Wayland, and tray titles may not be displayed there.
    TrayIconBuilder::with_id(TRAY_ID)
        .icon(tauri::include_image!("./icons/tray-template.png"))
        .icon_as_template(true)
        .tooltip("lilimit")
        .menu(&menu)
        .show_menu_on_left_click(true)
        .on_menu_event(|app, event| handle_tray_menu(app, event.id().as_ref()))
        .build(app)?;

    sync_tray_from_stored_snapshot(app.handle());

    Ok(())
}

/// Rounds the corners of an undecorated window. The layer of the content view
/// clips the web view, so no private API is needed.
#[cfg(target_os = "macos")]
fn round_window_corners(window: &WebviewWindow) {
    use objc2_app_kit::{NSColor, NSWindow};

    let Ok(pointer) = window.ns_window() else {
        return;
    };
    // SAFETY: Tauri returns the NSWindow behind this window, which lives as
    // long as `window`, and `setup` runs on the main thread.
    let Some(ns_window) = (unsafe { pointer.cast::<NSWindow>().as_ref() }) else {
        return;
    };
    ns_window.setOpaque(false);
    ns_window.setBackgroundColor(Some(&NSColor::clearColor()));
    if let Some(view) = ns_window.contentView() {
        view.setWantsLayer(true);
        if let Some(layer) = view.layer() {
            layer.setCornerRadius(WINDOW_CORNER_RADIUS);
            layer.setMasksToBounds(true);
        }
    }
    ns_window.invalidateShadow();
}

fn main() {
    tauri::Builder::default()
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(
            tauri_plugin_global_shortcut::Builder::new()
                .with_handler(|app, _shortcut, event| {
                    if event.state == ShortcutState::Pressed {
                        toggle_main_window(app, ToggleSource::Shortcut);
                    }
                })
                .build(),
        )
        .setup(|app| {
            // Registers Cmd+Shift+L on macOS and Ctrl+Shift+L on Linux.
            // Ubuntu GNOME Wayland may restrict global shortcuts at the
            // compositor level; X11 sessions are generally more predictable.
            // Another program may own the shortcut, which is no reason not to start.
            match app.global_shortcut().register(TOGGLE_SHORTCUT) {
                Ok(()) => HAS_TOGGLE_SHORTCUT.store(true, Ordering::Relaxed),
                Err(error) => eprintln!("lilimit could not register {TOGGLE_SHORTCUT}: {error}"),
            }
            app.manage(Arc::new(PendingWindowPosition::default()));
            let settings = read_widget_settings().unwrap_or_default();
            if let Some(window) = app.get_webview_window("main") {
                apply_window_settings(&window, &settings, false);
            }
            #[cfg(target_os = "macos")]
            for window in app.webview_windows().values() {
                round_window_corners(window);
            }
            setup_tray(app)?;
            notify::prepare();
            start_history_worker(app.handle().clone());
            start_refresh_loop(app.handle().clone());
            updates::start(app.handle().clone(), || {
                read_widget_settings().unwrap_or_default().check_updates
            });
            Ok(())
        })
        .on_window_event(|window, event| {
            if window.label() == "settings" {
                if let WindowEvent::CloseRequested { api, .. } = event {
                    api.prevent_close();
                    let _ = window.hide();
                }
            } else if window.label() == "main" {
                if let WindowEvent::Moved(position) = event {
                    // macOS and X11 usually report move events promptly. Some
                    // Wayland compositors may delay or limit programmatic
                    // positioning; persisting the last reported value is still
                    // the best local-only behavior Tauri exposes.
                    let pending = window.app_handle().state::<Arc<PendingWindowPosition>>();
                    queue_window_position_persist(pending.inner(), position.x, position.y);
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            refresh_usage,
            login_provider,
            open_provider_page,
            open_release_page,
            get_update_status,
            check_for_update,
            install_update,
            request_alert_permission,
            get_provider_auth_statuses,
            get_usage_snapshot,
            get_widget_settings,
            save_widget_settings,
            show_settings_window,
            hide_widget_window,
            reapply_widget_scale,
            preview_widget_scale,
            commit_widget_scale,
            get_scale_bounds
        ])
        .run(tauri::generate_context!())
        .expect("failed to run lilimit");
}

#[cfg(test)]
mod tests {
    use super::*;

    /// All reset times in the fixtures are later than this.
    fn now() -> DateTime<Utc> {
        "2099-12-31T22:00:00Z".parse().unwrap()
    }

    fn codex(json: &str) -> ProviderUsage {
        codex_provider_from_usage(serde_json::from_str(json).unwrap(), now())
    }

    fn claude(json: &str) -> ProviderUsage {
        claude_provider_from_usage(serde_json::from_str(json).unwrap(), now())
    }

    fn rows(provider: &ProviderUsage) -> Vec<(&str, &str, f64)> {
        provider
            .usage_rows
            .iter()
            .map(|row| {
                (
                    row.id.as_str(),
                    row.title.as_str(),
                    row.percent_left.unwrap(),
                )
            })
            .collect()
    }

    #[test]
    fn refreshes_on_time_and_soon_after_a_window_reset() {
        let minutes = |minutes: i64| now() + chrono::Duration::minutes(minutes);
        let due = |last_attempt, next_reset, interval_minutes: u64| {
            refresh_is_due(last_attempt, next_reset, now(), || {
                Duration::from_secs(interval_minutes * 60)
            })
        };
        assert!(due(None, None, 5));
        assert!(!due(Some(minutes(-4)), None, 5));
        assert!(due(Some(minutes(-5)), None, 5));
        assert!(!due(Some(minutes(-29)), None, 30));
        assert!(due(Some(minutes(-30)), None, 30));
        // The clock was set back.
        assert!(due(Some(minutes(60)), None, 5));

        assert!(due(Some(minutes(-3)), Some(minutes(-1)), 30));
        assert!(!due(Some(minutes(-1)), Some(minutes(-1)), 30));
        assert!(!due(Some(minutes(-3)), Some(minutes(1)), 30));
    }

    #[test]
    fn uses_official_subscription_login_commands() {
        assert_eq!(LoginProvider::Codex.login_args(), &["login"]);
        assert_eq!(
            LoginProvider::Claude.login_args(),
            &["auth", "login", "--claudeai"]
        );
    }

    #[test]
    fn parses_codex_cli_login_status_without_exposing_output() {
        let signed_in = CliCommandOutput {
            success: true,
            stdout: "Logged in using ChatGPT\n".to_string(),
        };
        assert_eq!(
            parse_provider_cli_status(LoginProvider::Codex, &signed_in),
            (true, Some("ChatGPT".to_string()))
        );

        let signed_out = CliCommandOutput {
            success: false,
            stdout: "Not logged in\n".to_string(),
        };
        assert_eq!(
            parse_provider_cli_status(LoginProvider::Codex, &signed_out),
            (false, None)
        );
    }

    #[test]
    fn bundled_codex_cli_is_lowest_priority_linux_fallback() {
        let bundled = PathBuf::from("/usr/lib/chatgpt/resources/codex");
        let candidates = cli_binary_candidates(LoginProvider::Codex);
        if cfg!(target_os = "linux") {
            assert_eq!(candidates.last(), Some(&bundled));
        } else {
            assert!(!candidates.contains(&bundled));
        }
    }

    #[test]
    fn parses_claude_cli_login_status_json() {
        let signed_in = CliCommandOutput {
            success: true,
            stdout: r#"{"loggedIn":true,"authMethod":"claude.ai"}"#.to_string(),
        };
        assert_eq!(
            parse_provider_cli_status(LoginProvider::Claude, &signed_in),
            (true, Some("claude.ai".to_string()))
        );

        let signed_out = CliCommandOutput {
            success: false,
            stdout: r#"{"loggedIn":false,"authMethod":"none"}"#.to_string(),
        };
        assert_eq!(
            parse_provider_cli_status(LoginProvider::Claude, &signed_out),
            (false, None)
        );
    }

    #[test]
    fn keeps_old_numbers_unless_the_credentials_are_gone() {
        // Port 9 of this computer refuses connections, like a missing network.
        let failed = tauri::async_runtime::block_on(async {
            http_client()
                .unwrap()
                .get("http://127.0.0.1:9/secret-path")
                .send()
                .await
        })
        .unwrap_err();
        let error = UsageFetchError::from(failed);
        assert!(should_preserve_cached_provider(&error));
        assert!(!error.to_string().contains("secret-path"));

        let message = |text: &str| UsageFetchError::Message(text.to_string());
        assert!(should_preserve_cached_provider(&message(
            "Claude Keychain read timed out."
        )));
        assert!(!should_preserve_cached_provider(&message(
            "Codex auth.json not found. Run `codex` to log in."
        )));
    }

    #[test]
    fn readings_with_gaps_are_refreshed_at_once() {
        let mut provider = tray_providers().remove(0);
        assert!(is_complete_reading(&provider));
        provider.headline_id = None;
        assert!(!is_complete_reading(&provider));
        provider.usage_rows.clear();
        assert!(is_complete_reading(&provider));
        provider.stale = true;
        assert!(!is_complete_reading(&provider));
    }

    #[test]
    fn a_reset_outdates_a_recent_reading() {
        let read_at = now();
        let provider = ProviderUsage::read(
            "Claude",
            vec![UsageRow::new(
                "session",
                "Session",
                100.0,
                Some(300.0),
                Some(read_at + chrono::Duration::minutes(1)),
                read_at,
            )],
            read_at,
        );
        let after = |seconds| read_at + chrono::Duration::seconds(seconds);
        assert!(!has_reset_since_reading(&provider, after(59)));
        assert!(has_reset_since_reading(&provider, after(120)));

        // The server may still report a window that has already ended. That
        // must not turn every refresh into a request.
        let late = ProviderUsage {
            updated_at: Some(after(90).to_rfc3339()),
            ..provider
        };
        assert!(!has_reset_since_reading(&late, after(120)));
    }

    #[test]
    fn maps_codex_oauth_usage_to_lilimit_provider() {
        let provider = codex(
            r#"{
              "email": "dev@example.com",
              "plan_type": "prolite",
              "rate_limit": {
                "primary_window": {
                  "used_percent": 25,
                  "reset_at": 4102444800,
                  "limit_window_seconds": 18000
                },
                "secondary_window": {
                  "used_percent": 40,
                  "reset_at": 4102963200,
                  "limit_window_seconds": 604800
                }
              },
              "credits": { "balance": "12.5" }
            }"#,
        );

        assert_eq!(provider.name, "Codex");
        assert_eq!(provider.account_email.as_deref(), Some("dev@example.com"));
        assert_eq!(provider.plan_text.as_deref(), Some("Pro 5x"));
        assert_eq!(provider.credits_remaining, Some(12.5));
        assert_eq!(
            rows(&provider),
            [("session", "Session", 75.0), ("weekly", "Weekly", 60.0)]
        );
        assert_eq!(provider.headline_id.as_deref(), Some("weekly"));
        let session = &provider.usage_rows[0];
        assert_eq!(session.window_minutes, Some(300.0));
        assert_eq!(
            session.resets_at,
            Some("2100-01-01T00:00:00Z".parse().unwrap())
        );
        assert_eq!(session.pace.unwrap().expected_used_percent, 60.0);
        assert!(!provider.stale);
        assert!(provider.error.is_none());
    }

    #[test]
    fn puts_the_codex_session_first() {
        let provider = codex(
            r#"{ "rate_limit": {
              "primary_window": { "used_percent": 1, "limit_window_seconds": 604800 },
              "secondary_window": { "used_percent": 2, "limit_window_seconds": 18000 }
            } }"#,
        );
        assert_eq!(
            rows(&provider),
            [("session", "Session", 98.0), ("weekly", "Weekly", 99.0)]
        );
    }

    #[test]
    fn exhausted_codex_weekly_window_caps_session_until_reset() {
        let json = r#"{ "rate_limit": {
          "primary_window": {
            "used_percent": 25, "reset_at": 4102444800, "limit_window_seconds": 18000
          },
          "secondary_window": {
            "used_percent": 100, "reset_at": 4102963200, "limit_window_seconds": 604800
          }
        } }"#;
        let capped = codex(json);
        assert_eq!(
            rows(&capped),
            [("session", "Session", 0.0), ("weekly", "Weekly", 0.0)]
        );
        // The session's own reset would not make it usable again.
        assert_eq!(
            capped.usage_rows[0].resets_at,
            capped.usage_rows[1].resets_at
        );

        let after_reset = "2100-02-01T00:00:00Z".parse().unwrap();
        let expired = codex_provider_from_usage(serde_json::from_str(json).unwrap(), after_reset);
        assert_eq!(expired.usage_rows[0].percent_left, Some(75.0));
    }

    #[test]
    fn maps_claude_oauth_usage_to_lilimit_provider() {
        let provider = claude(
            r#"{
              "five_hour": { "utilization": 58, "resets_at": "2100-01-01T00:00:00Z" },
              "seven_day": { "utilization": 20, "resets_at": "2100-01-06T00:00:00Z" },
              "seven_day_sonnet": { "utilization": 27, "resets_at": "2100-01-06T00:00:00Z" },
              "seven_day_routines": { "utilization": 0, "resets_at": "2100-01-06T00:00:00Z" },
              "limits": [{
                "kind": "weekly_scoped",
                "group": "weekly",
                "percent": 14,
                "resets_at": "2100-01-06T00:00:00Z",
                "scope": { "model": { "id": null, "display_name": "Fable" } },
                "is_active": false
              }],
              "extra_usage": {
                "is_enabled": true,
                "monthly_limit": 1700,
                "used_credits": 62,
                "utilization": 4,
                "currency": "EUR"
              }
            }"#,
        );

        assert_eq!(provider.name, "Claude");
        assert_eq!(
            rows(&provider),
            [
                ("session", "Session", 42.0),
                ("weekly", "Weekly", 80.0),
                ("weekly-sonnet", "Sonnet weekly", 73.0),
                ("claude-weekly-scoped-fable", "Fable weekly", 86.0),
                ("claude-routines", "Daily routines", 100.0),
                ("extra-usage", "Extra usage", 96.0),
            ]
        );
        assert_eq!(
            provider.usage_rows[5].detail.as_deref(),
            Some("\u{20ac}0.62 of \u{20ac}17.00")
        );
        assert_eq!(provider.saved_resets, None);
    }

    #[test]
    fn keeps_claude_window_names_when_five_hour_is_missing() {
        let provider = claude(
            r#"{
              "seven_day": { "utilization": 20, "resets_at": "2100-01-08T00:00:00Z" },
              "seven_day_sonnet": { "utilization": 27, "resets_at": "2100-01-08T00:00:00Z" }
            }"#,
        );
        assert_eq!(
            rows(&provider),
            [
                ("weekly", "Weekly", 80.0),
                ("weekly-sonnet", "Sonnet weekly", 73.0)
            ]
        );
        let provider = claude(r#"{ "seven_day_oauth_apps": { "utilization": 20 } }"#);
        assert_eq!(rows(&provider), [("weekly", "Weekly", 80.0)]);
    }

    #[test]
    fn ignores_legacy_design_window_and_null_routines_lane() {
        let provider = claude(
            r#"{
              "five_hour": { "utilization": 9, "resets_at": "2100-01-01T00:00:00Z" },
              "seven_day_omelette": null,
              "seven_day_cowork": null
            }"#,
        );
        assert_eq!(rows(&provider), [("session", "Session", 91.0)]);
    }

    #[test]
    fn prefers_populated_routines_alias_over_earlier_null_alias() {
        let provider = claude(
            r#"{
              "seven_day_routines": null,
              "seven_day_cowork": { "utilization": 14, "resets_at": "2100-01-08T00:00:00Z" }
            }"#,
        );
        assert_eq!(
            rows(&provider),
            [("claude-routines", "Daily routines", 86.0)]
        );
    }

    #[test]
    fn filters_invalid_duplicate_and_all_models_scoped_limits() {
        let provider = claude(
            r#"{ "limits": [
              {
                "kind": "weekly_scoped", "group": "weekly", "percent": 14,
                "scope": { "model": { "id": "claude/fable.5:promo", "display_name": "Fable" } }
              },
              {
                "kind": "weekly_scoped", "group": "weekly", "percent": 20,
                "scope": { "model": { "id": "claude/fable.5:promo", "display_name": "Renamed" } }
              },
              {
                "kind": "weekly_scoped", "group": "weekly", "percent": 5,
                "scope": { "model": { "id": "all-models", "display_name": "All models" } }
              },
              { "kind": "weekly_all", "group": "weekly", "percent": 9, "scope": null }
            ] }"#,
        );
        assert_eq!(
            rows(&provider),
            [(
                "claude-weekly-scoped-claude-fable-5-promo",
                "Fable weekly",
                86.0
            )]
        );
    }

    #[test]
    fn counts_saved_codex_resets_that_can_still_be_used() {
        let response = json!({ "available_count": 4, "credits": [
            { "id": "a", "status": "available", "expires_at": "2100-01-20T00:00:00Z" },
            { "id": "b", "status": "available", "expires_at": "2100-01-10T00:00:00Z" },
            { "id": "c", "status": "available", "expires_at": null },
            { "id": "d", "status": "available", "expires_at": "2099-01-01T00:00:00Z" },
            { "id": "e", "status": "redeemed", "expires_at": "2100-01-02T00:00:00Z" },
        ] });
        let resets = codex_saved_resets(&response, now()).unwrap();
        assert_eq!(resets.available, 3);
        assert_eq!(
            resets.next_expiry,
            Some("2100-01-10T00:00:00Z".parse().unwrap())
        );
        assert_eq!(codex_saved_resets(&json!({ "credits": [] }), now()), None);
        assert_eq!(codex_saved_resets(&json!({}), now()), None);
    }

    #[test]
    fn counts_saved_claude_resets_that_can_still_be_used() {
        let grant = |left: Value, paused: Value, starts: &str, ends: Value| {
            json!({
                "resets_left": left, "paused": paused, "starts_at": starts, "ends_at": ends,
            })
        };
        let past = "2099-01-01T00:00:00Z";
        let block = |eligible: bool| {
            json!({ "eligible": eligible, "grants": [
                grant(json!(2), json!(false), past, json!("2100-02-01T00:00:00Z")),
                grant(json!(1), json!(false), past, Value::Null),
                // Paused, not started, used, unknown pause state, broken date.
                grant(json!(1), json!(true), past, Value::Null),
                grant(json!(1), json!(false), "2100-01-05T00:00:00Z", Value::Null),
                grant(json!(0), json!(false), past, Value::Null),
                grant(json!(1), Value::Null, past, Value::Null),
                grant(json!(1), json!(false), past, json!("soon")),
            ] })
        };
        let resets = claude_saved_resets(&block(true), now()).unwrap();
        assert_eq!(resets.available, 3);
        assert_eq!(
            resets.next_expiry,
            Some("2100-02-01T00:00:00Z".parse().unwrap())
        );
        assert_eq!(claude_saved_resets(&block(false), now()), None);

        let too_many = json!({ "eligible": true, "grants": [
            { "resets_left": 51, "paused": false },
        ] });
        assert_eq!(claude_saved_resets(&too_many, now()), None);
    }

    #[test]
    fn one_key_press_toggles_the_widget_once() {
        let pressed = Instant::now();
        let soon = pressed + Duration::from_millis(100);
        let later = pressed + SAME_PRESS_INTERVAL;
        let from_menu = Some((ToggleSource::Menu, pressed));
        let from_shortcut = Some((ToggleSource::Shortcut, pressed));

        assert!(is_same_press(from_menu, ToggleSource::Shortcut, soon));
        assert!(is_same_press(from_shortcut, ToggleSource::Menu, soon));
        // Pressing the shortcut twice in a row is two wishes.
        assert!(!is_same_press(from_shortcut, ToggleSource::Shortcut, soon));
        assert!(!is_same_press(from_menu, ToggleSource::Shortcut, later));
        assert!(!is_same_press(None, ToggleSource::Shortcut, pressed));
    }

    fn tray_providers() -> Vec<ProviderUsage> {
        let resets_at = Some(now() + chrono::Duration::hours(2));
        let row = |id: &str, title: &str, used| {
            UsageRow::new(id, title, used, Some(300.0), resets_at, now())
        };
        vec![
            ProviderUsage::read("Codex", vec![row("weekly", "Weekly", 29.0)], now()),
            ProviderUsage {
                stale: true,
                ..ProviderUsage::read(
                    "Claude",
                    vec![
                        row("session", "Session", 58.0),
                        row("weekly", "Weekly", 3.0),
                    ],
                    now(),
                )
            },
            unavailable_provider("Other", "not signed in".to_string()),
        ]
    }

    #[test]
    fn describes_the_headline_windows_in_the_tray() {
        let providers = tray_providers();
        assert_eq!(
            tray_usage_title(&providers, QuotaDisplay::Used).as_deref(),
            Some("Codex 29%  Claude 58%")
        );
        assert_eq!(
            tray_usage_title(&providers, QuotaDisplay::Left).as_deref(),
            Some("Codex 71%  Claude 42%")
        );
        assert_eq!(tray_usage_title(&providers[2..], QuotaDisplay::Left), None);

        let lines = providers
            .iter()
            .map(|provider| tray_usage_line(provider, QuotaDisplay::Left, now()))
            .collect::<Vec<_>>();
        assert_eq!(
            lines,
            [
                "Codex: weekly 71% left, resets in 2h",
                "Claude: session 42% left, resets in 2h (old)",
                "Other: no data",
            ]
        );
    }

    #[test]
    fn draws_a_tray_bar_per_provider() {
        let metrics = tray_usage_metrics(&tray_providers(), QuotaDisplay::Used);
        assert_eq!(metrics.len(), 2);
        assert_eq!(metrics[0].percent, 29.0);
        assert_eq!(metrics[1].percent, 58.0);

        let icon = render_tray_usage_bar_icon(&metrics);
        let pixel = |x: u32, y: u32| {
            let start = ((y * icon.width() + x) * 4) as usize;
            icon.rgba()[start..start + 4].to_vec()
        };
        // The middle of the first bar, its rounded corner, and its empty part.
        assert_eq!(pixel(12, 14), [27, 163, 194, 255]);
        assert_eq!(pixel(6, 9)[3], 0);
        assert_eq!(pixel(80, 14), [128, 128, 128, 110]);
    }

    #[test]
    fn clamps_expanded_window_inside_screen_bounds() {
        let position =
            clamp_position_to_bounds(PhysicalPosition::new(600, 30), 360, 560, 0, 24, 668, 1200);

        assert_eq!(position, PhysicalPosition::new(308, 30));
    }

    #[test]
    fn anchors_right_edge_when_switching_display_modes() {
        let expanded = right_edge_anchored_position(PhysicalPosition::new(600, 30), 280, 360);
        let collapsed = right_edge_anchored_position(expanded, 360, 280);

        assert_eq!(expanded, PhysicalPosition::new(520, 30));
        assert_eq!(collapsed, PhysicalPosition::new(600, 30));
    }

    #[test]
    fn clamp_scale_constrains_and_sanitizes_values() {
        assert_eq!(clamp_scale(1.5), 1.5);
        assert_eq!(clamp_scale(0.1), MIN_SCALE);
        assert_eq!(clamp_scale(9.0), MAX_SCALE);
        // Non-finite inputs fall back to the default rather than a bound.
        assert_eq!(clamp_scale(f64::NAN), DEFAULT_SCALE);
        assert_eq!(clamp_scale(f64::INFINITY), DEFAULT_SCALE);
        assert_eq!(clamp_scale(f64::NEG_INFINITY), DEFAULT_SCALE);
    }

    #[test]
    fn clamp_scale_snaps_to_whole_percent_steps() {
        // Values snap to the nearest whole percent (0.01), matching the integer
        // percentage the UI shows while still allowing smooth resize-grip drags.
        assert_eq!(clamp_scale(1.234), 1.23);
        assert_eq!(clamp_scale(1.236), 1.24);
        assert_eq!(clamp_scale(0.85), 0.85);
        // Snapping does not introduce binary-float dust.
        assert_eq!(clamp_scale(1.2), 1.2);
    }

    #[test]
    fn base_window_size_matches_display_mode() {
        assert_eq!(
            base_window_size(DisplayMode::Simple, 2),
            (SIMPLE_WIDTH, SIMPLE_HEIGHT)
        );
        assert_eq!(
            base_window_size(DisplayMode::Full, 4),
            (FULL_WIDTH, FULL_HEIGHT)
        );
    }

    #[test]
    fn scaled_window_dimensions_track_the_clamped_scale() {
        // The effective scale multiplies both base dimensions; out-of-range
        // factors are clamped first. (apply_window_settings applies this same
        // base * effective_scale product after the work-area fit cap.)
        let (base_w, base_h) = base_window_size(DisplayMode::Full, 2);
        assert_eq!(
            (base_w * clamp_scale(1.5), base_h * clamp_scale(1.5)),
            (FULL_WIDTH * 1.5, FULL_HEIGHT * 1.5)
        );
        assert_eq!(
            (base_w * clamp_scale(10.0), base_h * clamp_scale(10.0)),
            (FULL_WIDTH * MAX_SCALE, FULL_HEIGHT * MAX_SCALE)
        );
    }

    #[test]
    fn widget_settings_default_scale_is_unity() {
        assert_eq!(WidgetSettings::default().scale, DEFAULT_SCALE);
    }

    #[test]
    fn widget_settings_deserialize_defaults_missing_scale() {
        let settings: WidgetSettings = serde_json::from_str("{}").unwrap();
        assert_eq!(settings.scale, DEFAULT_SCALE);
        assert_eq!(settings.low_power_mode, LowPowerMode::Off);
        assert!(!settings.hide_claude_routines);
    }

    #[test]
    fn codex_pat_is_preferred_without_treating_oauth_as_pat() {
        let value = json!({
            "personal_access_token": " at-test ",
            "tokens": { "access_token": "oauth-test", "account_id": "acct-oauth" }
        });
        let credentials = parse_codex_credentials_value(&value).unwrap();
        assert_eq!(credentials.access_token, "at-test");
        assert!(credentials.is_personal_access_token);
        assert!(credentials.account_id.is_none());

        let oauth = parse_codex_credentials_value(&json!({
            "tokens": { "access_token": "oauth-test", "account_id": "acct-oauth" }
        }))
        .unwrap();
        assert!(!oauth.is_personal_access_token);
        assert_eq!(oauth.account_id.as_deref(), Some("acct-oauth"));
    }

    #[test]
    fn maps_codex_monthly_credit_and_spark_windows() {
        let provider = codex(
            r#"{
              "plan_type": "business",
              "spend_control": { "individual_limit": { "limit": "100", "used": 27 } },
              "additional_rate_limits": [{
                "limit_name": "GPT-5.3-Codex-Spark",
                "metered_feature": "gpt_5_3_codex_spark",
                "rate_limit": {
                  "primary_window": {
                    "used_percent": "10", "reset_at": 4102444800, "limit_window_seconds": 18000
                  },
                  "secondary_window": {
                    "used_percent": 20, "reset_at": 4103049600, "limit_window_seconds": 604800
                  }
                }
              }]
            }"#,
        );
        assert_eq!(provider.plan_text.as_deref(), Some("Business"));
        assert_eq!(
            rows(&provider),
            [
                ("monthly-credit", "Monthly credits", 73.0),
                ("codex-spark", "Spark session", 90.0),
                ("codex-spark-weekly", "Spark weekly", 80.0),
            ]
        );
        assert_eq!(
            provider.usage_rows[0].detail.as_deref(),
            Some("$27.00 of $100.00")
        );
    }

    #[test]
    fn maps_codex_weekly_usage_with_null_or_absent_additional_limits() {
        for additional_limits in [None, Some(Value::Null), Some(json!([]))] {
            let mut payload = json!({
                "plan_type": "prolite",
                "rate_limit": {
                    "primary_window": {
                        "used_percent": 50,
                        "limit_window_seconds": 604800,
                        "reset_at": 4103049600i64
                    },
                    "secondary_window": null
                },
                "credits": { "balance": "0" },
                "spend_control": { "individual_limit": null }
            });
            if let Some(limits) = additional_limits {
                payload["additional_rate_limits"] = limits;
            }
            let response: CodexUsageApiResponse = serde_json::from_value(payload).unwrap();
            let provider = codex_provider_from_usage(response, now());

            assert_eq!(provider.usage_rows.len(), 1);
            assert_eq!(provider.usage_rows[0].id, "weekly");
            assert_eq!(provider.usage_rows[0].title, "Weekly");
            assert_eq!(provider.usage_rows[0].percent_left, Some(50.0));
            assert!(!provider.stale);
            assert!(provider.error.is_none());
        }
    }

    #[test]
    fn reads_settings_and_snapshots_of_older_versions() {
        let settings: WidgetSettings = serde_json::from_value(json!({
            "displayMode": "full",
            "background": "light",
            "keychainAccess": "allow",
            "toolbarDisplay": "bars",
            "scale": 0.8,
            "windowPosition": { "x": 1, "y": 2 },
        }))
        .unwrap();
        assert_eq!(settings.background, WidgetBackground::Light);
        assert_eq!(settings.quota_display, QuotaDisplay::Left);
        assert!(!settings.alerts);

        let snapshot: UsageSnapshotFile = serde_json::from_value(json!({
            "updatedAt": "2026-07-22T10:00:00Z",
            "providers": [{
                "name": "Codex",
                "resetText": "in 2h",
                "usageRows": [
                    { "id": "weekly", "title": "Weekly", "percentLeft": 50, "resetText": "in 2d" },
                ],
                "primary": null,
                "tokenUsage": { "sessionTokens": 5 },
                "dailyUsage": [{ "dayKey": "2026-07-22", "totalTokens": 5 }],
            }],
        }))
        .unwrap();
        assert_eq!(rows(&snapshot.providers[0]), [("weekly", "Weekly", 50.0)]);
        assert_eq!(snapshot.providers[0].history, None);
    }

    #[test]
    fn reads_only_plain_cli_versions() {
        let version = |output| parse_cli_version(output);
        assert_eq!(
            version("2.1.353 (Claude Code)\n").as_deref(),
            Some("2.1.353")
        );
        // This ends up in a request header.
        for output in ["", "error: 2.1.3", "2.1", "2.1.x", "2..1", "2.1.0-beta"] {
            assert_eq!(version(output), None, "{output}");
        }
    }

    #[test]
    fn the_mini_view_grows_with_the_services() {
        let size = |copilot, antigravity| {
            let settings = WidgetSettings {
                copilot,
                antigravity,
                ..WidgetSettings::default()
            };
            configured_window_size(&settings, DisplayMode::Simple)
        };
        let one_row = (SIMPLE_WIDTH, SIMPLE_HEIGHT);
        let two_rows = (SIMPLE_WIDTH, SIMPLE_HEIGHT + SIMPLE_ROW_HEIGHT);
        assert_eq!(size(false, false), one_row);
        assert_eq!(size(true, false), two_rows);
        assert_eq!(size(true, true), two_rows);
    }

    #[test]
    fn a_service_keeps_its_numbers_only_while_unreachable() {
        let previous = || {
            let rows = vec![UsageRow::new("monthly", "Premium", 40.0, None, None, now())];
            Some(ProviderUsage::read("Copilot", rows, now()))
        };
        let result = |reading| service_result(Service::Copilot, reading, previous());

        let unreachable = result(Err(ServiceError::Temporary("no connection".to_string())));
        let ProviderCollectionResult::Cached { provider, .. } = unreachable else {
            panic!("the last numbers are gone");
        };
        assert!(provider.stale);
        assert_eq!(provider.usage_rows.len(), 1);

        let signed_out = result(Err(ServiceError::Setup("Run it.".to_string())));
        assert!(
            matches!(signed_out, ProviderCollectionResult::Unavailable(text) if text == "Run it.")
        );
    }

    #[test]
    fn every_provider_gets_its_own_tray_bar() {
        let colors = ["Codex", "Claude", "Copilot", "Antigravity"]
            .map(|name| tray_provider_bar_color(name, false));
        assert_eq!(HashSet::from(colors).len(), 4);
        for count in 1..=MAX_TRAY_BARS {
            let metrics = colors[..count]
                .iter()
                .map(|color| TrayUsageMetric {
                    percent: 100.0,
                    color: *color,
                })
                .collect::<Vec<_>>();
            let icon = render_tray_usage_bar_icon(&metrics);
            let drawn = icon.rgba().chunks_exact(4).collect::<HashSet<_>>();
            for color in &colors[..count] {
                assert!(drawn.contains(color.as_slice()), "{count} bars: {color:?}");
            }
        }
    }

    #[test]
    fn opens_only_known_https_pages() {
        for provider in [
            PageOwner::Codex,
            PageOwner::Claude,
            PageOwner::Copilot,
            PageOwner::Antigravity,
        ] {
            for page in [ProviderPage::Usage, ProviderPage::Status] {
                assert!(provider.page_url(page).starts_with("https://"));
            }
        }
    }

    /// Asks both providers for the limits of the accounts signed in here. It
    /// respects the Keychain setting and stores nothing:
    /// `cargo test -- --ignored --nocapture reads_the_limits_of_this_account`
    #[test]
    #[ignore = "needs the network and signed-in accounts"]
    fn reads_the_limits_of_this_account() {
        let keychain_access = read_widget_settings().unwrap_or_default().keychain_access;
        let client = http_client().unwrap();
        let readings = tauri::async_runtime::block_on(async {
            [
                fetch_codex_provider(&client).await,
                fetch_claude_provider(&client, keychain_access).await,
            ]
        });
        for reading in readings {
            match reading {
                Ok(provider) => println!(
                    "{} {:?} {:#?} {:?}",
                    provider.name, provider.plan_text, provider.usage_rows, provider.saved_resets
                ),
                Err(error) => println!("{error}"),
            }
        }
    }
}
