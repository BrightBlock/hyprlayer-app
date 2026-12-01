//! `FullDiskAccessNotice`: denied access warns once per launch until dismissed; granted access
//! clears the dismissal, so a later revoke warns again.

use gpui::Context;
use hyprlayer_core::system::FullDiskAccess;

use super::System;
use crate::effects::{self, Effect};
use crate::navigation::{Toast, Tone};

const TITLE: &str = "Full Disk Access needed";
const BODY: &str = "Add Hyprlayer in Settings and restart to stop the repeated “access data from other apps” prompts. If it looks enabled, remove and re-add it.";
/// `open_full_disk_access_settings`.
const PANE: &str = "x-apple.systempreferences:com.apple.preference.security?Privacy_AllFiles";

impl System {
    pub(super) fn follow_settings(&mut self, cx: &mut Context<Self>) {
        let (Some(access), Some(settings)) = (self.disk_access, self.settings.read(cx).view())
        else {
            return;
        };
        let dismissed = settings.full_disk_access_notice_dismissed;
        if access == FullDiskAccess::Granted && dismissed {
            self.settings.update(cx, |s, cx| {
                s.save(|a| a.full_disk_access_notice_dismissed = false, cx)
            });
        }
        if self.notice_shown || access != FullDiskAccess::Denied || dismissed {
            return;
        }
        self.notice_shown = true;
        let store = self.settings.clone();
        let notice = Toast::new(TITLE, Tone::Warn)
            .body(BODY)
            .action("Open Settings…", |_, cx| {
                let url = PANE.to_string();
                if let Err(e) = effects::try_run(Effect::OpenUrl { url, browser: None }, cx) {
                    log::error!("open System Settings failed: {e}");
                }
            })
            .on_dismiss(move |cx| {
                store.update(cx, |s, cx| {
                    s.save(|a| a.full_disk_access_notice_dismissed = true, cx)
                })
            });
        self.toast(notice, cx);
    }
}
