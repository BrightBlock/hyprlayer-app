//! Desktop notifications behind one blocking `send`: `UNUserNotificationCenter` on macOS,
//! WinRT `ToastNotificationManager` on Windows, and `notify-rust` on Linux. Call it off the
//! foreground; the reply can take seconds.

/// Why a notification was not posted (`Denied` means OS permission was refused).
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
    workstream_id: Option<&str>,
) -> Result<(), Refused> {
    imp::send(identifier, title, body, workstream_id)
}

static CLICKS: std::sync::OnceLock<tokio::sync::broadcast::Sender<String>> =
    std::sync::OnceLock::new();

fn click_tx() -> &'static tokio::sync::broadcast::Sender<String> {
    CLICKS.get_or_init(|| tokio::sync::broadcast::channel(16).0)
}

/// Subscribes to clicked notifications carrying a workstream id.
pub fn clicks() -> tokio::sync::broadcast::Receiver<String> {
    click_tx().subscribe()
}

/// `ROUTE_WINDOW_MS`: Windows reports no toast click, so focus soon after a post stands in for one.
#[cfg(windows)]
const ROUTE_WINDOW: std::time::Duration = std::time::Duration::from_secs(15);

#[cfg(windows)]
static INTENT: std::sync::Mutex<Option<(String, std::time::Instant)>> = std::sync::Mutex::new(None);

/// `onFocusChanged`: on Windows, the window gaining focus opens the last post's workstream.
pub fn window_focused() {
    #[cfg(windows)]
    if let Some((ws, at)) = INTENT.lock().ok().and_then(|mut intent| intent.take()) {
        if at.elapsed() <= ROUTE_WINDOW {
            click_workstream(ws);
        }
    }
}

/// Delivers a notification click to open its workstream.
pub fn click_workstream(workstream_id: impl Into<String>) {
    let id = workstream_id.into();
    if !id.is_empty() {
        let _ = click_tx().send(id);
    }
}

#[cfg(target_os = "macos")]
fn request_id(nanos: u128, workstream_id: Option<&str>) -> String {
    match workstream_id {
        Some(ws) if !ws.is_empty() => format!("hyprlayer:{nanos}:ws:{ws}"),
        _ => format!("hyprlayer-{nanos}"),
    }
}

#[cfg(target_os = "macos")]
fn workstream_from_request_id(id: &str) -> Option<&str> {
    id.split_once(":ws:")
        .map(|(_, ws)| ws)
        .filter(|ws| !ws.is_empty())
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
                    if let Some(ws) = super::workstream_from_request_id(&id) {
                        super::click_workstream(ws);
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

    use super::Refused;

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
        workstream_id: Option<&str>,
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
        let id = NSString::from_str(&super::request_id(nanos, workstream_id));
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

    use super::Refused;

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
        workstream_id: Option<&str>,
    ) -> Result<(), Refused> {
        if let (Some(ws), Ok(mut intent)) = (workstream_id, super::INTENT.lock()) {
            *intent = Some((ws.to_string(), std::time::Instant::now()));
        }
        // Windows drops a toast whose AUMID nothing registered, so an unregistered build falls back
        // to PowerShell's AUMID.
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
        // Give WinRT a moment to hand the toast off before the calling task finishes.
        std::thread::sleep(std::time::Duration::from_millis(10));
        Ok(())
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
mod imp {
    use super::Refused;

    pub fn send(
        _identifier: &str,
        title: &str,
        body: &str,
        workstream_id: Option<&str>,
    ) -> Result<(), Refused> {
        let mut toast = notify_rust::Notification::new();
        toast.appname("Hyprlayer").summary(title).body(body);
        if workstream_id.is_some() {
            toast.action("default", "Open");
        }
        let handle = toast.show().map_err(|e| Refused::Failed(e.to_string()))?;
        if let Some(ws) = workstream_id.map(str::to_string) {
            std::thread::spawn(move || {
                handle.wait_for_action(|action| {
                    if action == "default" {
                        super::click_workstream(ws);
                    }
                });
            });
        }
        Ok(())
    }
}
