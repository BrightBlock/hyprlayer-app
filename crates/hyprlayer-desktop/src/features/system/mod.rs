//! The app's system surfaces (`features/system`, `lib/diagnostics.ts`, `lib/notifications.ts`):
//! quitting and its confirm, the Full Disk Access notice, diagnostics, the logs and notifications.
//! The menu's actions reach `System` through a global, since they arrive with no window focused.

mod diagnostics;
mod disk_access;
mod notices;
mod quit;

use gpui::{
    actions, App, AppContext as _, Context, Entity, FocusHandle, Global, IntoElement, Render,
    Subscription, WeakEntity, Window,
};
use hyprlayer_core::system::FullDiskAccess;
use serde_json::{json, Value};

use crate::connection::Connection;
use crate::effects::{self, Effect};
use crate::io::Io;
use crate::navigation::{Navigation, Toast};
use crate::settings_store::Settings;

actions!(hyprlayer, [Quit, RevealLogs, CopyDiagnostics]);

/// The live `System`, for the app-wide actions and the window's close button.
struct Installed(WeakEntity<System>);

impl Global for Installed {}

pub struct System {
    nav: WeakEntity<Navigation>,
    connection: Entity<Connection>,
    io: Io,
    settings: Entity<Settings>,
    quit: quit::Dialog,
    /// Probed once at launch, as Tauri's query never goes stale.
    disk_access: Option<FullDiskAccess>,
    notice_shown: bool,
    focus: FocusHandle,
    quit_signal: Entity<()>,
    _subscriptions: Vec<Subscription>,
    #[cfg(test)]
    focus_syncs: usize,
}

/// The quit chord and the menu's actions, on the app so they work wherever focus sits.
pub fn register(cx: &mut App) {
    quit::register(cx);
    cx.on_action(|_: &Quit, cx| request_quit(cx));
    cx.on_action(|_: &RevealLogs, cx| reveal_logs(cx));
    cx.on_action(|_: &CopyDiagnostics, cx| copy_diagnostics(cx));
    let chord = if cfg!(target_os = "macos") {
        "cmd-q"
    } else {
        "ctrl-q"
    };
    cx.bind_keys([gpui::KeyBinding::new(chord, Quit, None)]);
}

fn installed(cx: &App) -> Option<Entity<System>> {
    cx.try_global::<Installed>().and_then(|i| i.0.upgrade())
}

/// `request_quit`: the chord, the menu and the window's close button all land here.
pub fn request_quit(cx: &mut App) {
    match installed(cx) {
        Some(system) => system.update(cx, |s, cx| s.request_quit(cx)),
        None => effects::run(Effect::Quit, cx),
    }
}

pub fn reveal_logs(cx: &mut App) {
    if let Some(system) = installed(cx) {
        system.update(cx, |s, cx| s.reveal_logs(cx));
    }
}

pub fn copy_diagnostics(cx: &mut App) {
    if let Some(system) = installed(cx) {
        system.update(cx, |s, cx| s.copy_diagnostics(cx));
    }
}

impl System {
    pub fn new(
        nav: WeakEntity<Navigation>,
        connection: Entity<Connection>,
        io: Io,
        settings: Entity<Settings>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let this = cx.weak_entity();
        cx.set_global(Installed(this));
        let probe = connection.read(cx).config().disk_access;
        cx.spawn(async move |this, cx| {
            let status = cx
                .background_executor()
                .spawn(async move { probe.status() })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.disk_access = Some(status);
                this.follow_settings(cx);
            });
        })
        .detach();
        let quit_signal = cx.new(|_| ());
        let subscriptions = vec![
            cx.observe(&settings, |this, _, cx| this.follow_settings(cx)),
            cx.observe_in(&quit_signal, window, |this, _, window, cx| {
                this.sync_quit_focus(window, cx);
            }),
        ];
        Self {
            nav,
            connection,
            io,
            settings,
            quit: quit::Dialog::new(cx),
            disk_access: None,
            notice_shown: false,
            focus: cx.focus_handle(),
            quit_signal,
            _subscriptions: subscriptions,
            #[cfg(test)]
            focus_syncs: 0,
        }
    }

    fn toast(&self, toast: Toast, cx: &mut App) {
        if let Some(nav) = self.nav.upgrade() {
            nav.update(cx, |n, cx| n.show_toast(toast, cx));
        }
    }

    pub fn quitting(&self) -> bool {
        self.quit.open
    }

    pub fn dump(&self) -> Value {
        json!({
            "quit": self.quit.dump(),
            "fullDiskAccess": self.disk_access,
            "noticeShown": self.notice_shown,
        })
    }
}

impl Render for System {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.render_quit(window, cx)
    }
}
