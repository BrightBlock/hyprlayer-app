#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Target {
    pub workstream_id: String,
    pub about: About,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum About {
    Workstream,
    Session { session_id: String },
    Terminal { terminal_id: String },
    Goal { session_id: String },
    Review { message_id: String },
    MergeQueue { project_path: String },
}

impl From<hyprlayer_models::NoticeAbout> for About {
    fn from(about: hyprlayer_models::NoticeAbout) -> Self {
        use hyprlayer_models::NoticeAbout;
        match about {
            NoticeAbout::Session { session_id } => Self::Session { session_id },
            NoticeAbout::Terminal { terminal_id } => Self::Terminal { terminal_id },
            NoticeAbout::Review { message_id } => Self::Review { message_id },
            NoticeAbout::MergeQueue { project_path } => Self::MergeQueue { project_path },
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

static CLICKS: std::sync::LazyLock<tokio::sync::broadcast::Sender<Target>> =
    std::sync::LazyLock::new(|| tokio::sync::broadcast::channel(16).0);

fn click_tx() -> &'static tokio::sync::broadcast::Sender<Target> {
    &CLICKS
}

pub fn clicks() -> tokio::sync::broadcast::Receiver<Target> {
    click_tx().subscribe()
}

/// `ROUTE_WINDOW_MS`: Windows reports no toast click, so focus soon after a post stands in for one.
#[cfg(windows)]
const ROUTE_WINDOW: std::time::Duration = std::time::Duration::from_secs(15);

#[cfg(windows)]
static INTENT: std::sync::Mutex<Option<(Target, std::time::Instant)>> = std::sync::Mutex::new(None);

pub fn window_focused() {
    #[cfg(windows)]
    if let Some((target, at)) = INTENT.lock().ok().and_then(|mut intent| intent.take())
        && at.elapsed() <= ROUTE_WINDOW
    {
        click(target);
    }
}

pub fn click(target: Target) {
    if !target.workstream_id.is_empty() {
        let _ = click_tx().send(target);
    }
}

pub fn click_workstream(workstream_id: impl Into<String>) {
    click(Target {
        workstream_id: workstream_id.into(),
        about: About::Workstream,
    });
}

#[cfg(target_os = "macos")]
mod imp {
    use std::collections::VecDeque;
    use std::sync::{Mutex, Once, mpsc};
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
    const KEPT: usize = 256;

    // WHY: the center hands back only the request's identifier; the target stays here, typed.
    static POSTED: Mutex<VecDeque<(String, Target)>> = Mutex::new(VecDeque::new());

    fn keep(id: &str, target: Target) {
        if let Ok(mut posted) = POSTED.lock() {
            posted.truncate(KEPT - 1);
            posted.push_front((id.to_string(), target));
        }
    }

    fn posted(id: &str) -> Option<Target> {
        let posted = POSTED.lock().ok()?;
        (posted.iter().find(|(of, _)| of == id)).map(|(_, target)| target.clone())
    }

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
                    if let Some(target) = posted(&id) {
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

    pub fn send(
        _identifier: &str,
        title: &str,
        body: &str,
        target: Option<Target>,
    ) -> Result<(), Refused> {
        // An unbundled binary has no identity, and the center raises when one asks for it.
        if NSBundle::mainBundle().bundleIdentifier().is_none() {
            return Err(failed(
                "this process has no bundle identifier; run it inside an .app",
            ));
        }
        let center = UNUserNotificationCenter::currentNotificationCenter();
        static DELEGATE: Once = Once::new();
        DELEGATE.call_once(|| {
            let delegate = Delegate::new();
            center.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
            // The center holds its delegate weakly.
            std::mem::forget(delegate);
        });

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
        let id = format!("hyprlayer-{nanos}");
        if let Some(target) = target {
            keep(&id, target);
        }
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
    use windows::{
        Data::Xml::Dom::XmlDocument,
        UI::Notifications::{ToastNotification, ToastNotificationManager},
        core::HSTRING,
    };

    use super::{Refused, Target};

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
        if let (Some(target), Ok(mut intent)) = (target, super::INTENT.lock()) {
            *intent = Some((target, std::time::Instant::now()));
        }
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
        toast.appname("Hyprlayer").summary(title).body(&plain(body));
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
