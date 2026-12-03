//! A settings write by one client reaches every announced client as `SettingsChanged`; a write
//! that changes nothing sends none, and a client that never announced it hears none.

use std::time::Duration;

use hyprlayer_e2e::{events_until, json, Journey, Request, RuntimeEvent, Sandbox, Server};
use hyprlayer_server::events::TARGETED_EVENTS;
use tokio::sync::mpsc::Receiver;

const IO: Duration = Duration::from_secs(10);
const QUIET: Duration = Duration::from_secs(2);

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn settings_changed() {
    let sandbox = Sandbox::new();
    let mut j = Journey::new("settings_changed", &sandbox);
    let server = Server::start(&sandbox).await;
    let a = server.client();
    let b = server.connect().await;
    let released = server.connect().await;
    let mut heard = b.take_events().expect("B's runtime events");
    let mut unannounced = released
        .take_events()
        .expect("the released client's events");
    for (c, id) in [(&a, "desktop-a"), (&b, "desktop-b")] {
        j.call(
            c,
            Request::AnnounceClient {
                client_id: id.into(),
                device: format!("device-{id}"),
                capabilities: TARGETED_EVENTS.iter().map(|k| k.to_string()).collect(),
            },
        )
        .await
        .expect("announce_client");
    }

    j.step("A flips a setting through set_app_settings");
    let mut settings = a.get_app_settings().await.expect("get_app_settings");
    settings.notifications.enabled = !settings.notifications.enabled;
    a.set_app_settings(settings.clone())
        .await
        .expect("set_app_settings");
    let on_set = changed(&mut heard, IO).await;
    j.guard(
        "B hears SettingsChanged",
        on_set,
        json!({ "heard": on_set }),
    );

    j.step("A writes the same settings again");
    a.set_app_settings(settings)
        .await
        .expect("set_app_settings");
    let on_same = changed(&mut heard, QUIET).await;
    j.guard(
        "a write that changes nothing sends nothing",
        !on_same,
        json!({ "heard": on_same }),
    );

    j.step("A flips quit confirm through its own RPC");
    let confirm = !a
        .get_app_settings()
        .await
        .expect("get_app_settings")
        .quit
        .confirm;
    j.call(&a, Request::SetQuitConfirm { confirm })
        .await
        .expect("set_quit_confirm");
    let on_quit = changed(&mut heard, IO).await;
    let released_heard = changed(&mut unannounced, QUIET).await;
    j.guard(
        "B hears it, and a client that never announced the kind hears nothing",
        on_quit && !released_heard,
        json!({ "heard": on_quit, "unannounced": released_heard }),
    );
    j.finish();
}

async fn changed(rx: &mut Receiver<RuntimeEvent>, within: Duration) -> bool {
    let hit = |e: &RuntimeEvent| matches!(e, RuntimeEvent::SettingsChanged);
    events_until(rx, within, hit).await.iter().any(hit)
}
