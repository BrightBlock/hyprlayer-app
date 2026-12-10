//! The workstream aside's GIT section at every width it can take: a docked aside fits the window
//! however wide it was dragged, and the Pull Request card, its heading and a long branch chip
//! stay inside the aside. Needs `--features gpui`.

use std::time::Duration;

use gpui::{Bounds, Pixels};
use hyprlayer_core::WorktreeMode;
use hyprlayer_desktop::state::AsideWidth;
use hyprlayer_e2e::desktop::{painted, Shell};
use hyprlayer_e2e::flows::onboard_and_import;
use hyprlayer_e2e::{fake_gh, json, text, Journey, Request, Sandbox, Server, Value};

const SETTLE: Duration = Duration::from_secs(30);
const BRANCH: &str =
    "e2e/a-very-long-branch-name-that-cannot-fit-beside-its-merge-target-in-the-aside";
/// The narrowest window that docks the aside (`NARROW`), and a roomy one.
const WIDTHS: [f32; 2] = [900.0, 1400.0];
/// The aside's default and its widest drag (`AsideWidth`).
const ASIDES: [f32; 2] = [420.0, 700.0];
/// `AsideWidth::MIN`; the probe measures inside the aside's 1px left border.
const ASIDE_MIN: f32 = 380.0;
const BORDER: f32 = 1.0;
const SLACK: f32 = 0.5;

fn edges(b: Option<Bounds<Pixels>>) -> Value {
    b.map_or(Value::Null, |b| {
        json!({
            "left": f32::from(b.left()).round(),
            "right": f32::from(b.right()).round(),
            "width": f32::from(b.size.width).round(),
        })
    })
}

fn inside(inner: Option<Bounds<Pixels>>, outer: Option<Bounds<Pixels>>) -> bool {
    inner.zip(outer).is_some_and(|(i, o)| {
        f32::from(i.left()) >= f32::from(o.left()) - SLACK
            && f32::from(i.right()) <= f32::from(o.right()) + SLACK
    })
}

#[test]
fn gpui_git_card() {
    let io = hyprlayer_desktop::io::Io::start();
    let sandbox = Sandbox::new();
    fake_gh::stage(&sandbox, env!("CARGO_BIN_EXE_fake_gh"));
    let mut j = Journey::new("gpui_git_card", &sandbox);
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    sandbox.git(&repo, &["remote", "add", "github", fake_gh::GITHUB_REMOTE]);
    sandbox.git(&repo, &["branch", BRANCH]);
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    let project = io
        .handle()
        .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));
    let created = io
        .handle()
        .block_on(j.call(
            &client,
            Request::CreateWorkstream {
                project_path: project.clone(),
                title: "Long branch".to_string(),
                base: None,
                mode: WorktreeMode::Isolated,
                branch: Some(BRANCH.to_string()),
                branch_prefix: None,
            },
        ))
        .expect("create_workstream");
    let ws = text(&created, "/item/id");
    j.alias(&ws, "$WS");

    let mut shell = Shell::open(&io, &sandbox);
    shell.resize(1400.0, 860.0);
    let project_row = format!("projects:{project}");
    shell.wait(SETTLE, |d| painted(d, &project_row));
    shell.click(&project_row);
    let row = format!("workstreams:{ws}");
    shell.wait(SETTLE, |d| painted(d, &row));
    shell.click(&row);
    j.step("the workstream page opens with the GIT section in its aside");
    let (card, _) = shell.wait(SETTLE, |d| {
        painted(d, "changes-pr-card") && painted(d, "changes-attach-pr")
    });
    j.guard(
        "the GIT section's Pull Request card paints",
        card,
        json!({}),
    );

    for window in WIDTHS {
        for aside in ASIDES {
            j.step(&format!(
                "a {window}px window with the aside dragged to {aside}px"
            ));
            shell.resize(window, 860.0);
            shell.nav(|n, _, cx| {
                n.state.aside_width = AsideWidth::new(aside);
                cx.notify();
            });
            shell.next_frames(1);
            let size = shell.bounds().size;
            let ids = [
                "changes",
                "changes-pr-card",
                "changes-pr-heading",
                "changes-branch",
                "changes-base",
                "changes-attach-pr",
            ];
            let found: Vec<_> = ids.iter().map(|id| shell.bounds_of(id)).collect();
            let [aside_b, card_b, heading_b, branch_b, base_b, attach_b] = found[..] else {
                unreachable!()
            };
            let fits = aside_b.is_some_and(|b| {
                f32::from(b.right()) <= f32::from(size.width) + SLACK
                    && f32::from(b.size.width) + BORDER >= ASIDE_MIN - SLACK
            });
            let in_card = [heading_b, branch_b, base_b, attach_b]
                .iter()
                .all(|b| inside(*b, card_b));
            j.guard(
                "the aside sits inside the window, the card inside the aside, and the heading, \
                 branch chip, merge target and attach link inside the card",
                fits && inside(card_b, aside_b) && in_card,
                json!({
                    "window": f32::from(size.width).round(),
                    "aside": edges(aside_b),
                    "card": edges(card_b),
                    "heading": edges(heading_b),
                    "branch": edges(branch_b),
                    "base": edges(base_b),
                    "attach": edges(attach_b),
                }),
            );
        }
    }

    shell.quit();
    drop(server);
    j.finish();
}
