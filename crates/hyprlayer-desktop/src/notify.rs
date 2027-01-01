#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Target {
    pub workstream_id: String,
    pub about: About,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ask: Option<Ask>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_path: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Ask {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum About {
    Workstream,
    Session {
        session_id: String,
    },
    Terminal {
        terminal_id: String,
    },
    Goal {
        session_id: String,
    },
    Review {
        message_id: String,
    },
    MergeQueue {
        project_path: String,
    },
    Queue {
        project_path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        queue_item_id: Option<String>,
    },
    Server,
}

impl From<hyprlayer_models::NoticeAbout> for About {
    fn from(about: hyprlayer_models::NoticeAbout) -> Self {
        use hyprlayer_models::NoticeAbout;
        match about {
            NoticeAbout::Session { session_id } => Self::Session { session_id },
            NoticeAbout::Terminal { terminal_id } => Self::Terminal { terminal_id },
            NoticeAbout::Review { message_id } => Self::Review { message_id },
            NoticeAbout::MergeQueue { project_path } => Self::MergeQueue { project_path },
            NoticeAbout::Unknown => Self::Workstream,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refused {
    Denied,
    Failed(String),
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Denied => f.write_str("notifications are not allowed for this app"),
            Self::Failed(e) => f.write_str(e),
        }
    }
}

/// `identifier` names the app on Windows (its AUMID); macOS uses the bundle's.
pub fn send(
    identifier: &str,
    title: &str,
    body: &str,
    target: Option<Target>,
) -> Result<(), Refused> {
    imp::send(identifier, title, body, target)
}

impl Target {
    // WHY: macOS hands back only this id, maybe to a later run or an older app, which reads what follows `:ws:`.
    pub fn to_id(&self, nanos: u128) -> String {
        let target = serde_json::to_string(self).unwrap_or_default();
        format!(
            "hyprlayer:{nanos}:target:{target}:ws:{}",
            self.workstream_id
        )
    }

    pub fn from_id(id: &str) -> Option<Self> {
        let (head, workstream_id) = id.rsplit_once(":ws:").filter(|(_, ws)| !ws.is_empty())?;
        let target =
            (head.split_once(":target:")).and_then(|(_, target)| serde_json::from_str(target).ok());
        Some(target.unwrap_or_else(|| Self::workstream(workstream_id)))
    }

    fn workstream(id: impl Into<String>) -> Self {
        Self {
            workstream_id: id.into(),
            about: About::Workstream,
            ask: None,
            server_id: None,
            project_path: None,
        }
    }

    pub fn is_deliverable(&self) -> bool {
        match &self.about {
            About::Server => self.server_id.as_deref().is_some_and(|s| !s.is_empty()),
            About::MergeQueue { project_path } | About::Queue { project_path, .. } => {
                !project_path.is_empty()
            }
            About::Session { session_id } => !session_id.is_empty(),
            About::Terminal { terminal_id } => !terminal_id.is_empty(),
            About::Workstream | About::Goal { .. } | About::Review { .. } => {
                !self.workstream_id.is_empty()
            }
        }
    }

    pub fn to_open_arg(&self) -> Option<String> {
        let server_id = self
            .server_id
            .clone()
            .unwrap_or_else(|| hyprlayer_client::hosts::LOCAL_PROFILE.to_string());
        let workstream_id = (!self.workstream_id.is_empty()).then(|| self.workstream_id.clone());
        let target = match &self.about {
            About::Session { session_id } | About::Goal { session_id } => {
                hyprlayer_models::WatchTargetKind::Session {
                    session_id: session_id.clone(),
                }
            }
            About::Terminal { terminal_id } => hyprlayer_models::WatchTargetKind::Terminal {
                terminal_id: terminal_id.clone(),
            },
            About::MergeQueue { project_path } => hyprlayer_models::WatchTargetKind::MergeQueue {
                project_path: project_path.clone(),
            },
            About::Queue {
                project_path,
                queue_item_id,
            } => hyprlayer_models::WatchTargetKind::Queue {
                project_path: project_path.clone(),
                queue_item_id: queue_item_id.clone(),
                workstream_id: workstream_id.clone(),
            },
            About::Workstream | About::Review { .. } => {
                hyprlayer_models::WatchTargetKind::Workstream {
                    workstream_id: workstream_id.clone()?,
                }
            }
            About::Server => hyprlayer_models::WatchTargetKind::Server,
        };
        let wire = hyprlayer_models::WatchClickTarget {
            server_id,
            project_path: self.project_path.clone(),
            workstream_id,
            target,
        };
        let encoded = serde_json::to_string(&wire).ok()?;
        (encoded.len() <= MAX_OPEN_TARGET_BYTES).then_some(encoded)
    }
}

pub const MAX_OPEN_TARGET_BYTES: usize = 4096;
const MAX_ID_BYTES: usize = 256;
const MAX_PATH_BYTES: usize = 2048;

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct WireClickTarget {
    server_id: String,
    #[serde(default)]
    project_path: Option<String>,
    #[serde(default)]
    workstream_id: Option<String>,
    target: WireTargetKind,
}

#[derive(serde::Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
enum WireTargetKind {
    Session {
        session_id: String,
    },
    Terminal {
        terminal_id: String,
    },
    MergeQueue {
        project_path: String,
    },
    Workstream {
        workstream_id: String,
    },
    Queue {
        project_path: String,
        #[serde(default)]
        queue_item_id: Option<String>,
        #[serde(default)]
        workstream_id: Option<String>,
    },
    Server,
}

fn check_field(label: &str, value: &str, max_len: usize) -> Result<(), String> {
    if value.is_empty() {
        return Err(format!("{label} is empty"));
    }
    if value.len() > max_len {
        return Err(format!("{label} exceeds {max_len} bytes"));
    }
    if value.chars().any(char::is_control) {
        return Err(format!("{label} contains control characters"));
    }
    Ok(())
}

fn check_server_id(server_id: &str) -> Result<(), String> {
    check_field("serverId", server_id, MAX_ID_BYTES)?;
    if server_id.starts_with('-') || server_id.chars().any(char::is_whitespace) {
        return Err("serverId must not start with '-' or contain whitespace".into());
    }
    Ok(())
}

pub fn parse_open_target(raw: &str) -> Result<Target, String> {
    if raw.is_empty() {
        return Err("target is empty".into());
    }
    if raw.len() > MAX_OPEN_TARGET_BYTES {
        return Err(format!(
            "target exceeds maximum length of {MAX_OPEN_TARGET_BYTES} bytes"
        ));
    }
    if raw.chars().any(char::is_control) {
        return Err("target contains control characters".into());
    }
    let wire: WireClickTarget =
        serde_json::from_str(raw).map_err(|e| format!("malformed target JSON: {e}"))?;
    check_server_id(&wire.server_id)?;
    if let Some(path) = &wire.project_path {
        check_field("projectPath", path, MAX_PATH_BYTES)?;
    }
    if let Some(ws) = &wire.workstream_id {
        check_field("workstreamId", ws, MAX_ID_BYTES)?;
    }
    let (workstream_id, project_path, about) = match wire.target {
        WireTargetKind::Session { session_id } => {
            check_field("sessionId", &session_id, MAX_ID_BYTES)?;
            (
                wire.workstream_id.unwrap_or_default(),
                wire.project_path,
                About::Session { session_id },
            )
        }
        WireTargetKind::Terminal { terminal_id } => {
            check_field("terminalId", &terminal_id, MAX_ID_BYTES)?;
            (
                wire.workstream_id.unwrap_or_default(),
                wire.project_path,
                About::Terminal { terminal_id },
            )
        }
        WireTargetKind::MergeQueue { project_path } => {
            check_field("projectPath", &project_path, MAX_PATH_BYTES)?;
            (
                wire.workstream_id.unwrap_or_default(),
                Some(project_path.clone()),
                About::MergeQueue { project_path },
            )
        }
        WireTargetKind::Workstream { workstream_id } => {
            check_field("workstreamId", &workstream_id, MAX_ID_BYTES)?;
            (workstream_id, wire.project_path, About::Workstream)
        }
        WireTargetKind::Queue {
            project_path,
            queue_item_id,
            workstream_id,
        } => {
            check_field("projectPath", &project_path, MAX_PATH_BYTES)?;
            if let Some(id) = &queue_item_id {
                check_field("queueItemId", id, MAX_ID_BYTES)?;
            }
            if let Some(ws) = &workstream_id {
                check_field("workstreamId", ws, MAX_ID_BYTES)?;
            }
            (
                workstream_id.or(wire.workstream_id).unwrap_or_default(),
                Some(project_path.clone()),
                About::Queue {
                    project_path,
                    queue_item_id,
                },
            )
        }
        WireTargetKind::Server => (String::new(), None, About::Server),
    };
    Ok(Target {
        workstream_id,
        about,
        ask: None,
        server_id: Some(wire.server_id),
        project_path,
    })
}

static CLICKS: std::sync::LazyLock<tokio::sync::broadcast::Sender<Target>> =
    std::sync::LazyLock::new(|| tokio::sync::broadcast::channel(16).0);

// WHY: the click that starts the app arrives before its window listens.
static EARLY: std::sync::Mutex<Option<Target>> = std::sync::Mutex::new(None);

pub fn clicks() -> tokio::sync::broadcast::Receiver<Target> {
    let clicks = CLICKS.subscribe();
    if let Some(early) = EARLY.lock().ok().and_then(|mut early| early.take()) {
        let _ = CLICKS.send(early);
    }
    clicks
}

pub fn click(target: Target) {
    if target.is_deliverable()
        && let Err(unheard) = CLICKS.send(target)
        && let Ok(mut early) = EARLY.lock()
    {
        *early = Some(unheard.0);
    }
}

pub fn listen() {
    #[cfg(target_os = "macos")]
    imp::listen();
}

pub fn click_workstream(workstream_id: impl Into<String>) {
    click(Target::workstream(workstream_id));
}

#[cfg(target_os = "macos")]
mod imp {
    use std::sync::{Once, mpsc};
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use block2::{DynBlock, RcBlock};
    use objc2::rc::Retained;
    use objc2::runtime::{Bool, NSObject, NSObjectProtocol, ProtocolObject};
    use objc2::{AllocAnyThread, define_class, msg_send};
    use objc2_foundation::{NSBundle, NSError, NSString};
    use objc2_user_notifications::{
        UNAuthorizationOptions, UNMutableNotificationContent, UNNotification,
        UNNotificationDismissActionIdentifier, UNNotificationPresentationOptions,
        UNNotificationRequest, UNNotificationResponse, UNUserNotificationCenter,
        UNUserNotificationCenterDelegate,
    };

    const REPLY: Duration = Duration::from_secs(10);
    define_class!(
        // SAFETY: NSObject has no subclassing requirements and `Delegate` has no `Drop`.
        #[unsafe(super(NSObject))]
        #[name = "HyprlayerNotificationDelegate"]
        struct Delegate;

        unsafe impl NSObjectProtocol for Delegate {}

        unsafe impl UNUserNotificationCenterDelegate for Delegate {
            // Without this the system silences a notification while the app is frontmost.
            #[unsafe(method(userNotificationCenter:willPresentNotification:withCompletionHandler:))]
            fn will_present(
                &self,
                _center: &UNUserNotificationCenter,
                _notification: &UNNotification,
                handler: &DynBlock<dyn Fn(UNNotificationPresentationOptions)>,
            ) {
                handler.call((UNNotificationPresentationOptions::Banner
                    | UNNotificationPresentationOptions::List
                    | UNNotificationPresentationOptions::Sound,));
            }

            #[unsafe(method(userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:))]
            fn did_receive_response(
                &self,
                _center: &UNUserNotificationCenter,
                response: &UNNotificationResponse,
                handler: &DynBlock<dyn Fn()>,
            ) {
                // SAFETY: Foundation constant string defined by UserNotifications.
                let dismissed = unsafe { UNNotificationDismissActionIdentifier }.to_string();
                if response.actionIdentifier().to_string() != dismissed {
                    let id = response.notification().request().identifier().to_string();
                    if let Some(target) = Target::from_id(&id) {
                        super::click(target);
                    }
                }
                handler.call(());
            }
        }
    );

    impl Delegate {
        fn new() -> Retained<Self> {
            let this = Self::alloc().set_ivars(());
            // SAFETY: NSObject's designated initializer.
            unsafe { msg_send![super(this), init] }
        }
    }

    use super::{Refused, Target};

    fn describe(error: *mut NSError) -> String {
        // SAFETY: the center passes null or a live NSError for the handler's duration.
        match unsafe { error.as_ref() } {
            Some(error) => error.localizedDescription().to_string(),
            None => "the notification center refused the request".to_string(),
        }
    }

    fn failed(e: impl Into<String>) -> Refused {
        Refused::Failed(e.into())
    }

    // WHY: an unbundled binary has no identity, and the center raises when one asks for it.
    fn bundled() -> bool {
        NSBundle::mainBundle().bundleIdentifier().is_some()
    }

    // WHY: macOS drops a click on an earlier run's notification unless this is set before launch ends.
    pub fn listen() {
        static DELEGATE: Once = Once::new();
        if !bundled() {
            return;
        }
        DELEGATE.call_once(|| {
            let delegate = Delegate::new();
            UNUserNotificationCenter::currentNotificationCenter()
                .setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
            // WHY: the center holds its delegate weakly.
            std::mem::forget(delegate);
        });
    }

    pub fn send(
        _identifier: &str,
        title: &str,
        body: &str,
        target: Option<Target>,
    ) -> Result<(), Refused> {
        if !bundled() {
            return Err(failed(
                "this process has no bundle identifier; run it inside an .app",
            ));
        }
        listen();
        let center = UNUserNotificationCenter::currentNotificationCenter();

        let (tx, rx) = mpsc::channel();
        let answered = RcBlock::new(move |granted: Bool, _: *mut NSError| {
            let _ = tx.send(if granted.as_bool() {
                Ok(())
            } else {
                Err(Refused::Denied)
            });
        });
        center.requestAuthorizationWithOptions_completionHandler(
            UNAuthorizationOptions::Alert | UNAuthorizationOptions::Sound,
            &answered,
        );
        rx.recv_timeout(REPLY)
            .map_err(|_| failed("no answer to the authorization request"))??;

        let content = UNMutableNotificationContent::new();
        content.setTitle(&NSString::from_str(title));
        content.setBody(&NSString::from_str(body));
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let id = target.map_or_else(|| format!("hyprlayer:{nanos}"), |t| t.to_id(nanos));
        let id = NSString::from_str(&id);
        let request =
            UNNotificationRequest::requestWithIdentifier_content_trigger(&id, &content, None);
        let (tx, rx) = mpsc::channel();
        let added = RcBlock::new(move |error: *mut NSError| {
            let _ = tx.send(if error.is_null() {
                Ok(())
            } else {
                Err(failed(describe(error)))
            });
        });
        center.addNotificationRequest_withCompletionHandler(&request, Some(&added));
        rx.recv_timeout(REPLY)
            .map_err(|_| failed("the notification center did not answer"))?
    }
}

#[cfg(windows)]
mod imp {
    use std::collections::VecDeque;
    use std::sync::Mutex;

    use windows::{
        Data::Xml::Dom::XmlDocument,
        Foundation::TypedEventHandler,
        UI::Notifications::{ToastNotification, ToastNotificationManager},
        core::HSTRING,
    };

    use super::{Refused, Target};

    const KEPT: usize = 64;

    // WHY: a toast dropped here may never report its click.
    static POSTED: Mutex<VecDeque<ToastNotification>> = Mutex::new(VecDeque::new());

    fn follow(toast: &ToastNotification, target: Target) {
        let handler = TypedEventHandler::new(move |_, _| {
            super::click(target.clone());
            Ok(())
        });
        if let Err(e) = toast.Activated(&handler) {
            log::warn!("this toast's click will not be heard: {e}");
        }
        if let Ok(mut posted) = POSTED.lock() {
            posted.truncate(KEPT - 1);
            posted.push_front(toast.clone());
        }
    }

    const POWERSHELL_AUMID: &str =
        r"{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\WindowsPowerShell\v1.0\powershell.exe";

    fn escape_xml(text: &str) -> String {
        text.chars()
            .fold(String::with_capacity(text.len()), |mut out, ch| {
                match ch {
                    '&' => out.push_str("&amp;"),
                    '<' => out.push_str("&lt;"),
                    '>' => out.push_str("&gt;"),
                    '"' => out.push_str("&quot;"),
                    '\'' => out.push_str("&apos;"),
                    _ => out.push(ch),
                }
                out
            })
    }

    pub fn send(
        identifier: &str,
        title: &str,
        body: &str,
        target: Option<Target>,
    ) -> Result<(), Refused> {
        // WHY: Windows drops a toast whose AUMID nothing registered; unregistered builds use PowerShell's.
        let aumid = if windows_registry::CLASSES_ROOT
            .open(format!(r"AppUserModelId\{identifier}"))
            .is_ok()
        {
            identifier
        } else {
            POWERSHELL_AUMID
        };
        let xml = format!(
            r#"<toast duration="short"><visual><binding template="ToastGeneric"><text id="1">{}</text><text id="2"></text><text id="3">{}</text></binding></visual><audio silent="true"/></toast>"#,
            escape_xml(title),
            escape_xml(body),
        );
        let doc = XmlDocument::new().map_err(|e| Refused::Failed(e.to_string()))?;
        doc.LoadXml(&HSTRING::from(xml))
            .map_err(|e| Refused::Failed(e.to_string()))?;
        let toast = ToastNotification::CreateToastNotification(&doc)
            .map_err(|e| Refused::Failed(e.to_string()))?;
        if let Some(target) = target {
            follow(&toast, target);
        }
        let notifier = ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(aumid))
            .map_err(|e| Refused::Failed(e.to_string()))?;
        notifier
            .Show(&toast)
            .map_err(|e| Refused::Failed(e.to_string()))?;
        // WHY: WinRT drops the toast if this task ends before it is handed off.
        std::thread::sleep(std::time::Duration::from_millis(10));
        Ok(())
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
mod imp {
    use std::borrow::Cow;

    use super::{Refused, Target};

    // WHY: a service with this capability reads the body as markup, and agents write what is in it.
    fn plain(body: &str) -> Cow<'_, str> {
        let marks_up =
            notify_rust::get_capabilities().is_ok_and(|can| can.iter().any(|c| c == "body-markup"));
        match marks_up {
            true => body
                .replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('>', "&gt;")
                .into(),
            false => body.into(),
        }
    }

    pub fn send(
        _identifier: &str,
        title: &str,
        body: &str,
        target: Option<Target>,
    ) -> Result<(), Refused> {
        let mut toast = notify_rust::Notification::new();
        // WHY: Hyprland only marks a window urgent; its notification service finds the window to focus by this pid.
        let pid = i32::try_from(std::process::id()).unwrap_or_default();
        toast
            .appname("Hyprlayer")
            .summary(title)
            .body(&plain(body))
            .hint(notify_rust::Hint::CustomInt("sender-pid".into(), pid));
        if target.is_some() {
            toast.action("default", "Open");
        }
        let handle = toast.show().map_err(|e| Refused::Failed(e.to_string()))?;
        if let Some(target) = target {
            std::thread::spawn(move || {
                handle.wait_for_action(|action| {
                    if action == "default" {
                        super::click(target);
                    }
                });
            });
        }
        Ok(())
    }
}
