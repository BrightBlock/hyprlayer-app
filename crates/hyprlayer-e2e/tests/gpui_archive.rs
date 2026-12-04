//! `archive_retention` and `archive_ends_sessions`' archive and restore through the GPUI
//! shell's archive panel: list, filter, restore, restore to a new path when the old one is
//! taken, and delete behind an in-app confirm. Another client's archive shows its row
//! archiving until it fails or the row leaves. Needs `--features gpui`.

use std::time::Duration;

use hyprlayer_desktop::io::Io;
use hyprlayer_desktop::navigation::Route;
use hyprlayer_e2e::desktop::{page, painted, Shell};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::{json, text, Journey, Sandbox, Server, Value};

const SETTLE: Duration = Duration::from_secs(30);

/// With `$HOME/archive-hold` present, holds an archive until `$HOME/archive-gate` names its exit code.
#[cfg(unix)]
const SETTINGS: &str = r#"[scripts]
archive = '[ -f "$HOME/archive-hold" ] || exit 0; while [ ! -f "$HOME/archive-gate" ]; do sleep 0.1; done; code=$(cat "$HOME/archive-gate"); rm -f "$HOME/archive-gate"; exit $code'
"#;

#[cfg(windows)]
const SETTINGS: &str = r#"[scripts]
archive = """
if (!(Test-Path "$env:USERPROFILE/archive-hold")) { exit 0 }
$gate = "$env:USERPROFILE/archive-gate"
while (!(Test-Path $gate)) { Start-Sleep -Milliseconds 100 }
$code = [int](Get-Content $gate)
Remove-Item $gate
exit $code
"""
"#;

fn rows(dump: &Value) -> Vec<String> {
    dump["shell"]["overlay"]["rows"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| r["id"].as_str().map(str::to_string))
        .collect()
}

fn listed(dump: &Value, id: &str) -> bool {
    dump["lists"]["workstreams"]
        .as_array()
        .is_some_and(|l| l.iter().any(|r| r["key"].as_str() == Some(id)))
}

#[test]
fn gpui_archive() {
    let io = Io::start();
    let sandbox = Sandbox::new();
    let mut j = Journey::new("gpui_archive", &sandbox);
    let repo = sandbox.fixture_repo(
        "demo",
        &[
            ("README.md", "# demo\n"),
            (".hyprlayer/settings.toml", SETTINGS),
        ],
    );
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    let project = io
        .handle()
        .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));
    let mut made = Vec::new();
    for (title, alias) in [
        ("Keep me", "$KEEP"),
        ("Drop me", "$DROP"),
        ("Elsewhere", "$MOVED"),
        ("Slow", "$SLOW"),
    ] {
        let view = io
            .handle()
            .block_on(create_workstream(&mut j, &client, &project, title));
        let id = text(&view, "/item/id");
        j.alias(&id, alias);
        made.push((id, text(&view, "/item/worktree_path")));
    }
    let [(keep, _), (drop_id, _), (moved, moved_path), (slow, _)] =
        <[(String, String); 4]>::try_from(made).expect("four");
    let mut shell = Shell::open(&io, &sandbox);

    j.step("archive two workstreams from the shell");
    let row = format!("projects:{project}");
    let (ready, _) = shell.wait(SETTLE, |d| {
        painted(d, &row) && [&keep, &drop_id, &moved].iter().all(|id| listed(d, id))
    });
    shell.click(&row);
    for id in [&keep, &drop_id] {
        shell.nav(|n, window, cx| n.archive_workstream(id, false, window, cx));
    }
    let (archived, d) = shell.wait(SETTLE, |d| !listed(d, &keep) && !listed(d, &drop_id));
    j.guard(
        "they leave the workstream list",
        ready && archived && listed(&d, &moved),
        json!({ "workstreams": d["lists"]["workstreams"] }),
    );

    j.step("the board's header has no Archived button, as Tauri's; quick settings lists them");
    let (board, d) = shell.wait(SETTLE, |d| page(d) == "board" && painted(d, "board-new"));
    j.guard(
        "with two archived, the header still carries no Archived button",
        board && !painted(&d, "board-archived"),
        json!({ "archived": painted(&d, "board-archived") }),
    );
    j.guard(
        "the branch line counts the two left, pluralized",
        d["shell"]["board"]["branches"] == json!("2 branches active"),
        json!({ "branches": d["shell"]["board"]["branches"] }),
    );
    open_archive(&mut shell);
    let (open, d) = shell.wait(SETTLE, |d| {
        let r = rows(d);
        d["shell"]["overlay"]["kind"] == json!("archive")
            && r.contains(&keep)
            && r.contains(&drop_id)
    });
    let counted = d["shell"]["overlay"]["meta"]
        .as_str()
        .is_some_and(|m| m.starts_with("2 · "));
    j.guard(
        "the panel shows both archives",
        open && painted(&d, &format!("archive:{keep}")) && counted,
        json!({ "rows": rows(&d), "metaCounted": counted }),
    );
    j.note("statuses", d["shell"]["overlay"]["rows"].clone());
    shell.click("archive-merged");
    let d = shell.dump();
    j.guard(
        "Merged narrows the list to merged archives, none here",
        d["shell"]["overlay"]["mergedOnly"] == json!(true) && rows(&d).is_empty(),
        json!({ "rows": rows(&d) }),
    );
    shell.click("archive-merged");

    j.step("Restore brings one back and opens it");
    let clicked = shell.click(&format!("archive-restore:{keep}"));
    let (restored, d) = shell.wait(SETTLE, |d| {
        page(d) == "workstream"
            && d["shell"]["route"]["workstream"] == json!(keep)
            && listed(d, &keep)
    });
    j.guard(
        "it opens on its workstream page and is listed again",
        clicked && restored && d["shell"]["overlay"].is_null(),
        json!({ "route": d["shell"]["route"] }),
    );
    let (gone, _) = shell.wait(SETTLE, |d| {
        d["shell"]["archived"]
            .as_array()
            .is_some_and(|a| !a.contains(&json!(keep)))
    });
    j.guard("it is no longer archived", gone, json!({}));

    j.step("Delete asks first, then removes the archive");
    shell.nav(|n, window, cx| n.open_archive(window, cx));
    let (shown, _) = shell.wait(SETTLE, |d| rows(d).contains(&drop_id));
    shell.click(&format!("archive-delete:{drop_id}"));
    let (asked, d) = shell.wait(SETTLE, |d| painted(d, "archive-delete-confirm"));
    j.guard(
        "an in-app confirm asks before deleting",
        shown && asked && rows(&d).contains(&drop_id),
        json!({}),
    );
    shell.click("archive-delete-confirm");
    let (deleted, d) = shell.wait(SETTLE, |d| !rows(d).contains(&drop_id));
    j.guard(
        "the archive is gone from the list",
        deleted && d["shell"]["overlay"]["meta"].is_null(),
        json!({ "rows": rows(&d), "metaHidden": d["shell"]["overlay"]["meta"].is_null() }),
    );

    j.step("a taken path asks where to restore");
    shell.nav(|n, window, cx| {
        n.close_overlay(window, cx);
        n.archive_workstream(&moved, false, window, cx)
    });
    let (archived, _) = shell.wait(SETTLE, |d| !listed(d, &moved));
    let moved_path = io
        .handle()
        .block_on(client.list_archived_workstreams())
        .ok()
        .and_then(|l| {
            l.into_iter()
                .find(|a| a.item.id == moved)
                .map(|a| a.item.worktree_path)
        })
        .unwrap_or(moved_path);
    // An empty or relative path would squat the test's working directory.
    assert!(
        std::path::Path::new(&moved_path).is_absolute(),
        "the archived worktree path is absolute: {moved_path:?}"
    );
    std::fs::create_dir_all(&moved_path).expect("squat the old worktree path");
    std::fs::write(
        std::path::Path::new(&moved_path).join("squatter.txt"),
        "mine\n",
    )
    .expect("write the squatter");
    shell.nav(|n, window, cx| n.restore_workstream(&moved, None, window, cx));
    let (asked, d) = shell.wait(SETTLE, |d| painted(d, "restore-target-submit"));
    j.guard(
        "restore_target_occupied opens the restore-to dialog",
        archived && asked,
        json!({ "archived": archived, "toast": d["shell"]["toast"] }),
    );
    shell.click("restore-target-submit");
    let (restored, d) = shell.wait(SETTLE, |d| {
        listed(d, &moved) && d["shell"]["route"]["workstream"] == json!(moved)
    });
    let path = io
        .handle()
        .block_on(client.list_all_workstreams())
        .ok()
        .and_then(|l| {
            l.into_iter()
                .find(|w| w.item.id == moved)
                .map(|w| w.item.worktree_path)
        });
    j.guard(
        "it restores to the prefilled -restored path",
        restored && path.as_deref() == Some(format!("{moved_path}-restored").as_str()),
        json!({ "route": d["shell"]["route"], "moved": path.is_some_and(|p| p.ends_with("-restored")) }),
    );

    j.step("another client's archive holds in its script, then fails");
    let hold = sandbox.home.join("archive-hold");
    let gate = sandbox.home.join("archive-gate");
    std::fs::write(&hold, "").expect("hold archives");
    shell.nav(|n, _, cx| n.go(Route::project(&project), cx));
    let elsewhere = |io: &Io| {
        let (c, id) = (client.clone(), slow.clone());
        io.handle()
            .spawn(async move { c.archive_workstream(id, false).await })
    };
    let failing = elsewhere(&io);
    let (dimmed, d) = shell.wait(SETTLE, |d| {
        archiving(d, &slow) && listed(d, &slow) && painted(d, &format!("archiving:{slow}"))
    });
    j.guard(
        "its row reads archiving, with a spinner, while still listed",
        dimmed,
        json!({ "archiving": d["shell"]["archiving"], "listed": listed(&d, &slow) }),
    );
    std::fs::write(&gate, "1").expect("fail the archive");
    let failed = io
        .handle()
        .block_on(failing)
        .expect("archive task")
        .is_err();
    let (cleared, d) = shell.wait(SETTLE, |d| !archiving(d, &slow) && listed(d, &slow));
    j.guard(
        "the failure clears it and the row stays",
        failed && cleared,
        json!({ "failed": failed, "archiving": d["shell"]["archiving"] }),
    );

    j.step("archived again, the row leaves and nothing reads archiving");
    let passing = elsewhere(&io);
    let (dimmed, _) = shell.wait(SETTLE, |d| archiving(d, &slow));
    std::fs::write(&gate, "0").expect("pass the archive");
    let done = io.handle().block_on(passing).expect("archive task").is_ok();
    let (gone, d) = shell.wait(SETTLE, |d| !listed(d, &slow) && !archiving(d, &slow));
    j.guard(
        "it reads archiving, then leaves the list",
        dimmed && done && gone,
        json!({ "archived": done, "archiving": d["shell"]["archiving"] }),
    );
    std::fs::remove_file(&hold).expect("release archives");

    j.step("one branch left reads singular");
    shell.nav(|n, window, cx| n.archive_workstream(&moved, false, window, cx));
    let (one, d) = shell.wait(SETTLE, |d| !listed(d, &moved) && listed(d, &keep));
    j.guard(
        "the branch line reads 1 branch active",
        one && d["shell"]["board"]["branches"] == json!("1 branch active"),
        json!({ "branches": d["shell"]["board"]["branches"] }),
    );

    shell.quit();
    drop(server);
    j.finish();
}

/// Quick settings' Archived worktrees row, the archive's way in from a populated board.
fn open_archive(shell: &mut Shell) {
    shell.click("quick-settings");
    shell.wait(SETTLE, |d| painted(d, "quick-settings:link:archived"));
    shell.click("quick-settings:link:archived");
}

fn archiving(dump: &Value, id: &str) -> bool {
    dump["shell"]["archiving"]
        .as_array()
        .is_some_and(|a| a.iter().any(|v| v.as_str() == Some(id)))
}
