//! `lib/diagnostics.ts` over `collect_diagnostics` and `reveal_logs`: the report goes to the
//! clipboard and the logs to the file manager, each through the effects seam.

use gpui::{Context, Task};
use hyprlayer_client::diagnostics::{self, App, Connection, Report};

use super::System;
use crate::connection::Status;
use crate::effects::{self, Effect};
use crate::navigation::toast::{After, Toast, Tone};

impl System {
    pub(super) fn copy_diagnostics(&mut self, cx: &mut Context<Self>) -> Task<After> {
        let conn = self.connection.read(cx);
        let config = conn.config().clone();
        let client = conn.client();
        let (state, error) = match conn.status() {
            Status::Connected { .. } => ("Connected", None),
            Status::Lost { error } => ("Lost", error.clone()),
            Status::Connecting => ("Failed", None),
            Status::Blocked { error, .. } => ("Failed", Some(error.clone())),
        };
        let connection = Connection {
            target: config.target.clone(),
            state: state.to_string(),
            server_release: client
                .as_ref()
                .and_then(|c| c.server_semver().map(str::to_string)),
            server_protocol: client.as_ref().map(|c| c.server_version()),
            server_outdated: matches!(conn.status(), Status::Connected { outdated: true }),
            error: error.map(|e| (e.code, e.message)),
        };
        let built = self.io.spawn(async move {
            let report = Report {
                app: App {
                    name: "Hyprlayer",
                    version: env!("CARGO_PKG_VERSION"),
                    identifier: &config.identifier,
                },
                connection,
                client_log: crate::logging::file(&config.paths.log),
                app_log_dir: config.paths.log.clone(),
                app_data_dir: config.paths.data.clone(),
            };
            // A report never stops to ask for a password; it says sign-in is needed.
            diagnostics::build(report, &config.ssh.batch()).await
        });
        cx.spawn(async move |this, cx| {
            let report = built.await;
            let _ = this.update(cx, |this, cx| {
                let copied = report
                    .map_err(|_| "the report was cancelled".to_string())
                    .and_then(|text| effects::try_run(Effect::Copy { text }, cx));
                let toast = match copied {
                    Ok(()) => Toast::new("Diagnostics copied", Tone::Ok)
                        .body("Home paths are masked; review it before sharing."),
                    Err(e) => {
                        log::warn!("copying diagnostics failed: {e}");
                        let system = cx.entity().downgrade();
                        Toast::new("Couldn't copy diagnostics", Tone::Bad)
                            .body(e)
                            .awaited_action("Try again", move |_, cx| {
                                system
                                    .update(cx, |s, cx| s.copy_diagnostics(cx))
                                    .unwrap_or_else(|_| Task::ready(After::Keep))
                            })
                    }
                };
                this.toast(toast, cx);
            });
            After::Keep
        })
    }

    /// The client's log file, or its directory before the first line is written.
    pub(super) fn reveal_logs(&mut self, cx: &mut Context<Self>) -> bool {
        let dir = self.connection.read(cx).config().paths.log.clone();
        let file = crate::logging::file(&dir);
        let path = if file.exists() { file } else { dir };
        let revealed = effects::try_run(Effect::Reveal { path }, cx);
        let worked = revealed.is_ok();
        if let Err(e) = revealed {
            log::warn!("revealing the logs failed: {e}");
            let system = cx.entity().downgrade();
            let toast = Toast::new("Couldn't reveal the logs", Tone::Bad)
                .body(e)
                .retry(move |_, cx| {
                    system
                        .update(cx, |s, cx| s.reveal_logs(cx))
                        .unwrap_or(false)
                });
            self.toast(toast, cx);
        }
        worked
    }
}
