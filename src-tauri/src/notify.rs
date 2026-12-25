//! System notifications: Notification Center on macOS, the desktop's
//! notification service on Linux.

use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum AlertPermission {
    Granted,
    /// Turned off for lilimit in the system settings.
    /// Only macOS asks the user.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    Denied,
    /// This system or build cannot show notifications.
    Unavailable,
}

#[cfg(target_os = "macos")]
pub use macos::{prepare, request_permission, send};

#[cfg(not(target_os = "macos"))]
pub use desktop::{prepare, request_permission, send};

#[cfg(target_os = "macos")]
mod macos {
    use std::{
        sync::{
            atomic::{AtomicU64, Ordering},
            mpsc,
        },
        time::Duration,
    };

    use block2::{DynBlock, RcBlock};
    use objc2::{
        define_class, msg_send,
        rc::Retained,
        runtime::{Bool, NSObject, NSObjectProtocol, ProtocolObject},
        AnyThread,
    };
    use objc2_foundation::{NSBundle, NSError, NSString};
    use objc2_user_notifications::{
        UNAuthorizationOptions, UNMutableNotificationContent, UNNotification,
        UNNotificationPresentationOptions, UNNotificationRequest, UNUserNotificationCenter,
        UNUserNotificationCenterDelegate,
    };

    use super::AlertPermission;

    /// The system question stays open until the user answers it.
    const ANSWER_TIMEOUT: Duration = Duration::from_secs(5 * 60);

    define_class!(
        // SAFETY: NSObject has no subclassing requirements, and the class has
        // no state and no Drop.
        #[unsafe(super(NSObject))]
        #[name = "LilimitNotificationDelegate"]
        struct Delegate;

        unsafe impl NSObjectProtocol for Delegate {}

        unsafe impl UNUserNotificationCenterDelegate for Delegate {
            /// Without this, macOS hides notifications of the active app, and
            /// clicking the widget makes lilimit the active app.
            #[unsafe(method(userNotificationCenter:willPresentNotification:withCompletionHandler:))]
            fn will_present(
                &self,
                _center: &UNUserNotificationCenter,
                _notification: &UNNotification,
                completion: &DynBlock<dyn Fn(UNNotificationPresentationOptions)>,
            ) {
                completion.call((UNNotificationPresentationOptions::Banner
                    | UNNotificationPresentationOptions::List,));
            }
        }
    );

    /// Notification Center only serves apps started from a bundle, and raises
    /// an exception for a bare binary such as the one `cargo run` starts.
    fn center() -> Option<Retained<UNUserNotificationCenter>> {
        let bundle = NSBundle::mainBundle();
        bundle.bundleIdentifier()?;
        bundle
            .bundlePath()
            .to_string()
            .ends_with(".app")
            .then(UNUserNotificationCenter::currentNotificationCenter)
    }

    pub fn prepare() {
        let Some(center) = center() else {
            return;
        };
        let delegate: Retained<Delegate> = unsafe { msg_send![Delegate::alloc(), init] };
        center.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
        // The center does not keep its delegate alive, and this one is needed
        // for as long as the app runs.
        std::mem::forget(delegate);
    }

    pub fn request_permission() -> AlertPermission {
        let Some(center) = center() else {
            return AlertPermission::Unavailable;
        };
        let (sender, answer) = mpsc::channel();
        let completion = RcBlock::new(move |granted: Bool, _error: *mut NSError| {
            let _ = sender.send(granted.as_bool());
        });
        center.requestAuthorizationWithOptions_completionHandler(
            UNAuthorizationOptions::Alert,
            &completion,
        );
        match answer.recv_timeout(ANSWER_TIMEOUT) {
            Ok(true) => AlertPermission::Granted,
            Ok(false) | Err(_) => AlertPermission::Denied,
        }
    }

    pub fn send(title: &str, body: &str) {
        static SENT: AtomicU64 = AtomicU64::new(0);
        let Some(center) = center() else {
            eprintln!("lilimit alert: {title}: {body}");
            return;
        };
        let content = UNMutableNotificationContent::new();
        content.setTitle(&NSString::from_str(title));
        content.setBody(&NSString::from_str(body));
        let identifier = format!(
            "lilimit-{}-{}",
            std::process::id(),
            SENT.fetch_add(1, Ordering::Relaxed)
        );
        let request = UNNotificationRequest::requestWithIdentifier_content_trigger(
            &NSString::from_str(&identifier),
            &content,
            None,
        );
        let completion = RcBlock::new(|error: *mut NSError| {
            // SAFETY: the system passes either null or a valid error.
            if let Some(error) = unsafe { error.as_ref() } {
                eprintln!("lilimit could not show an alert: {error}");
            }
        });
        center.addNotificationRequest_withCompletionHandler(&request, Some(&completion));
    }
}

#[cfg(not(target_os = "macos"))]
mod desktop {
    use std::{
        env,
        process::{Command, Stdio},
        thread,
    };

    use super::AlertPermission;

    const NOTIFY_SEND: &str = "notify-send";

    pub fn prepare() {}

    pub fn request_permission() -> AlertPermission {
        let is_installed = env::var_os("PATH").is_some_and(|path| {
            env::split_paths(&path).any(|directory| directory.join(NOTIFY_SEND).is_file())
        });
        if is_installed {
            AlertPermission::Granted
        } else {
            AlertPermission::Unavailable
        }
    }

    pub fn send(title: &str, body: &str) {
        let child = Command::new(NOTIFY_SEND)
            .args(["--app-name=lilimit", "--icon=lilimit", "--", title, body])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        match child {
            Ok(mut child) => {
                thread::spawn(move || {
                    let _ = child.wait();
                });
            }
            Err(error) => eprintln!("lilimit could not show an alert: {error}"),
        }
    }
}
