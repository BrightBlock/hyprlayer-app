//! `lib/reauth.ts`: a sign-in card's "Open settings" remembers the agent it came from, so a
//! sign-in there goes back.

use gpui::{App, BorrowAppContext as _, Context, Global};

use super::{Ctx, HarnessTab, SettingsPage};
use crate::navigation::Route;

#[derive(Clone, Debug, PartialEq)]
pub struct Reauth {
    pub session: String,
    pub harness: HarnessTab,
    pub back: Route,
}

impl SettingsPage {
    pub fn begin_reauth(&mut self, reauth: Reauth, cx: &mut Context<Self>) {
        self.reauth = Some(reauth);
        cx.notify();
    }

    /// The card closed, so "Back to agent" stops pointing at it.
    pub fn forget_reauth(&mut self, session: &str, cx: &mut Context<Self>) {
        if self.reauth.take_if(|r| r.session == session).is_some() {
            cx.notify();
        }
    }

    /// "Back to agent": leaves without signing in; the card's Retry still works there.
    pub fn return_from_reauth(&mut self, cx: &mut Context<Self>) {
        let Some(reauth) = self.reauth.take() else {
            return;
        };
        let nav = self.ctx.nav.clone();
        // Leaving reads this page, so it waits for this update to end.
        cx.defer(move |cx| {
            let _ = nav.update(cx, |n, cx| n.go(reauth.back, cx));
        });
        cx.notify();
    }
}

/// The latest successful sign-in, which an open sign-in card retries on, as Tauri's count does:
/// a login that replaces an expired one gains nothing the auth poll could see.
#[derive(Default)]
pub struct SignIns {
    pub latest: Option<HarnessTab>,
}

impl Global for SignIns {}

/// A sign-in for `harness` landed: its agent retries, and settings goes back to it.
pub fn succeeded(ctx: &Ctx, harness: HarnessTab, cx: &mut App) {
    cx.update_default_global::<SignIns, _>(|s, _| s.latest = Some(harness));
    let _ = ctx.page.update(cx, |page, cx| {
        if page.reauth.as_ref().is_some_and(|r| r.harness == harness) {
            page.return_from_reauth(cx);
        }
    });
}
