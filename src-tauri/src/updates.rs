//! Finds newer releases of lilimit on GitHub and installs them when the user
//! asks for it. The updater plugin checks every download against the public
//! key in `tauri.conf.json`. Without a key there are no updates.

use std::{
    sync::{Mutex, PoisonError},
    thread,
    time::{Duration, SystemTime},
};

use serde::Serialize;
use tauri::{
    utils::{config::BundleType, platform::bundle_type},
    AppHandle, Emitter,
};
use tauri_plugin_updater::{Update, UpdaterExt};

pub const RELEASES_URL: &str = "https://github.com/sanhe/lilimit/releases/latest";
const CHECK_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);
/// How often to look whether a day has passed. Longer waits would stretch
/// while the computer sleeps.
const WAKE_INTERVAL: Duration = Duration::from_secs(10 * 60);
const START_DELAY: Duration = Duration::from_secs(30);
const CHECK_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
enum Phase {
    #[default]
    Idle,
    Checking,
    Installing,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateStatus {
    is_supported: bool,
    /// Whether lilimit can replace itself. Otherwise it opens the release page.
    can_install: bool,
    phase: Phase,
    /// The newer version, once one was found.
    version: Option<String>,
    /// Whether a check has succeeded since lilimit started.
    is_checked: bool,
    error: Option<String>,
}

impl UpdateStatus {
    pub fn has_failed(&self) -> bool {
        self.error.is_some()
    }
}

static STATUS: Mutex<Option<UpdateStatus>> = Mutex::new(None);

pub fn status(app: &AppHandle) -> UpdateStatus {
    let known = STATUS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    known.unwrap_or_else(|| UpdateStatus {
        is_supported: is_supported(app),
        can_install: can_install(),
        ..UpdateStatus::default()
    })
}

fn change_status(app: &AppHandle, change: impl FnOnce(&mut UpdateStatus)) -> UpdateStatus {
    let mut next = status(app);
    change(&mut next);
    *STATUS.lock().unwrap_or_else(PoisonError::into_inner) = Some(next.clone());
    let _ = app.emit("update-changed", &next);
    crate::refresh_tray_menu(app, None);
    next
}

/// The version that can be installed now.
pub fn available_version() -> Option<String> {
    let status = STATUS.lock().unwrap_or_else(PoisonError::into_inner);
    status.as_ref()?.version.clone()
}

fn is_supported(app: &AppHandle) -> bool {
    app.config()
        .plugins
        .0
        .get("updater")
        .is_some_and(has_public_key)
}

pub fn can_install() -> bool {
    can_replace(bundle_type())
}

/// A Debian package belongs to the system, and replacing it takes the password
/// of an administrator. That is left to the package manager.
fn can_replace(bundle: Option<BundleType>) -> bool {
    matches!(bundle, Some(BundleType::App | BundleType::AppImage))
}

fn has_public_key(config: &serde_json::Value) -> bool {
    config
        .get("pubkey")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|key| !key.trim().is_empty())
}

async fn find_update(app: &AppHandle) -> Result<Option<Update>, String> {
    app.updater_builder()
        .timeout(CHECK_TIMEOUT)
        .build()
        .map_err(|error| error.to_string())?
        .check()
        .await
        .map_err(|error| error.to_string())
}

pub async fn check(app: &AppHandle) -> UpdateStatus {
    let current = status(app);
    if !current.is_supported || current.phase != Phase::Idle {
        return current;
    }
    change_status(app, |status| {
        status.phase = Phase::Checking;
        status.error = None;
    });
    let found = find_update(app).await;
    change_status(app, |status| {
        status.phase = Phase::Idle;
        match found {
            Ok(update) => {
                status.version = update.map(|update| update.version);
                status.is_checked = true;
            }
            Err(error) => {
                eprintln!("lilimit could not look for updates: {error}");
                // A version that was found before can still be installed.
                if status.version.is_none() {
                    status.error =
                        Some("GitHub could not be asked for a newer version.".to_string());
                }
            }
        }
    })
}

/// Installs the newest version. Returns only if that failed or there is none.
pub async fn install(app: &AppHandle) -> UpdateStatus {
    let current = status(app);
    if !current.is_supported || !current.can_install || current.phase != Phase::Idle {
        return current;
    }
    change_status(app, |status| {
        status.phase = Phase::Installing;
        status.error = None;
    });
    let result = match find_update(app).await {
        // No time limit: the download may be slow.
        Ok(Some(mut update)) => {
            update.timeout = None;
            update
                .download_and_install(|_, _| {}, || {})
                .await
                .map_err(|error| error.to_string())
                .map(|()| true)
        }
        Ok(None) => Ok(false),
        Err(error) => Err(error),
    };
    match result {
        Ok(true) => {
            crate::save_pending_window_position(app);
            app.restart()
        }
        Ok(false) => change_status(app, |status| {
            status.phase = Phase::Idle;
            status.version = None;
            status.is_checked = true;
        }),
        Err(error) => {
            eprintln!("lilimit could not install an update: {error}");
            change_status(app, |status| {
                status.phase = Phase::Idle;
                status.error = Some("The update could not be installed.".to_string());
            })
        }
    }
}

/// Looks for a newer version once a day while `is_wanted` says so.
pub fn start(app: AppHandle, is_wanted: impl Fn() -> bool + Send + 'static) {
    if !is_supported(&app) {
        return;
    }
    thread::spawn(move || {
        let mut last_check = None;
        thread::sleep(START_DELAY);
        loop {
            if is_due(last_check, SystemTime::now()) && is_wanted() {
                last_check = Some(SystemTime::now());
                tauri::async_runtime::block_on(check(&app));
            }
            thread::sleep(WAKE_INTERVAL);
        }
    });
}

fn is_due(last_check: Option<SystemTime>, now: SystemTime) -> bool {
    let Some(last_check) = last_check else {
        return true;
    };
    // An error means that the clock was set back.
    now.duration_since(last_check)
        .map_or(true, |age| age >= CHECK_INTERVAL)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn needs_a_public_key() {
        assert!(!has_public_key(&json!({})));
        assert!(!has_public_key(&json!({ "pubkey": "" })));
        assert!(has_public_key(&json!({ "pubkey": "dW50cnVzdGVk" })));
    }

    #[test]
    fn the_configuration_checks_the_version_over_https() {
        let config: serde_json::Value =
            serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        let updater = &config["plugins"]["updater"];
        assert_eq!(updater["requireSignedVersion"], json!(true));
        assert_eq!(updater.get("dangerousInsecureTransportProtocol"), None);
        for endpoint in updater["endpoints"].as_array().unwrap() {
            assert!(endpoint
                .as_str()
                .unwrap()
                .starts_with("https://github.com/sanhe/lilimit/releases/"));
        }
    }

    #[test]
    fn leaves_system_packages_to_the_system() {
        assert!(can_replace(Some(BundleType::App)));
        assert!(can_replace(Some(BundleType::AppImage)));
        assert!(!can_replace(Some(BundleType::Deb)));
        assert!(!can_replace(None));
    }

    #[test]
    fn checks_once_a_day() {
        let now = SystemTime::now();
        assert!(is_due(None, now));
        assert!(!is_due(Some(now - Duration::from_secs(60 * 60)), now));
        assert!(is_due(Some(now - CHECK_INTERVAL), now));
        assert!(is_due(Some(now + Duration::from_secs(60)), now));
    }
}
