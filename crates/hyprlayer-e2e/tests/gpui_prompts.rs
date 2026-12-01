//! The Workshop's prompt library against the real server: create, edit, pin, shortcut, a project
//! override, export and import through the client's own file IO, delete, the palette's list, and
//! saves with the server gone. Runs needing an agent are `gpui_prompt_run`. Needs `--features gpui`.

use std::path::Path;
use std::time::{Duration, Instant};

use hyprlayer_core::pipeline::COMMIT_PROMPT_DEFAULT;
use hyprlayer_core::runtime::prompts::PromptExportResult;
use hyprlayer_core::settings::{AppSettings, CustomPrompt};
use hyprlayer_desktop::features::prompts::answer_next_pick;
use hyprlayer_desktop::features::prompts::model::{export_request, ExportEntry, ExportOptions};
use hyprlayer_desktop::features::workshop::Section;
use hyprlayer_desktop::io::Io;
use hyprlayer_desktop::keymap;
use hyprlayer_e2e::desktop::{mac, page, painted, Shell};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::{json, text, Journey, Request, Sandbox, Server, Value};
use hyprlayer_server::client::RpcClient;

const SETTLE: Duration = Duration::from_secs(30);
const BODY: &str = "Review {{input:which module}} on {{branch}}";
const OVERRIDE: &str = "Review {{input:which module}} carefully";

fn library(dump: &Value) -> &Value {
    &dump["shell"]["workshop"]["view"]
}

fn select_all() -> &'static str {
    if mac() {
        "cmd-a"
    } else {
        "ctrl-a"
    }
}

fn settings(io: &Io, j: &mut Journey, client: &RpcClient) -> AppSettings {
    let value = io
        .handle()
        .block_on(j.call(client, Request::GetAppSettings {}))
        .expect("get_app_settings");
    serde_json::from_value(value).expect("decode the settings")
}

fn custom(s: &AppSettings) -> Vec<CustomPrompt> {
    s.prompts.custom.clone()
}

/// What the server renders for `entries`; the file on disk must be these bytes.
fn rendered(
    io: &Io,
    j: &mut Journey,
    client: &RpcClient,
    entries: &[ExportEntry],
    opts: ExportOptions,
) -> String {
    let value = io
        .handle()
        .block_on(j.call(
            client,
            Request::ExportPrompts {
                request: export_request(entries, opts),
            },
        ))
        .expect("export_prompts");
    serde_json::from_value::<PromptExportResult>(value)
        .expect("decode the export")
        .content
}

fn entry(p: &CustomPrompt) -> ExportEntry {
    ExportEntry {
        id: p.id.clone(),
        name: p.name.clone(),
        builtin: None,
        body: p.body.clone(),
        chord: p.chord.clone(),
        overrides: p
            .overrides
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect(),
    }
}

fn pick(shell: &mut Shell, path: &Path) {
    let path = path.to_path_buf();
    shell.nav(move |_, _, cx| answer_next_pick(path, cx));
}

/// No edit waits on the debounce and every queued write has landed.
fn saved_all(dump: &Value) -> bool {
    library(dump)["pending"] == false && library(dump)["saving"] == 0
}

fn toast(dump: &Value) -> &Value {
    &dump["shell"]["workshop"]["toast"]
}

#[test]
fn gpui_prompts() {
    let io = Io::start();
    let sandbox = Sandbox::new();
    let mut j = Journey::new("gpui_prompts", &sandbox);
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let mut server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    let project = io
        .handle()
        .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));
    let created = io
        .handle()
        .block_on(create_workstream(&mut j, &client, &project, "Prompts"));
    let ws = text(&created, "/item/id");
    let branch = text(&created, "/item/branch");
    j.alias(&branch, "$BRANCH");
    let out = sandbox.root.join("prompt-files");
    std::fs::create_dir_all(&out).expect("create the export dir");
    let mut shell = Shell::open(&io, &sandbox);
    let project_row = format!("projects:{project}");
    let (listed, _) = shell.wait(SETTLE, |d| {
        d["connection"]["state"] == "connected" && painted(d, &project_row)
    });

    j.step("the Prompts section lists the built-ins, and New prompt saves an untitled one");
    shell.nav(|n, _, cx| n.open_workshop(Section::Prompts, None, cx));
    let (opened, d) = shell.wait(SETTLE, |d| {
        page(d) == "workshop" && library(d)["loaded"] == true && painted(d, "prompt-library:new")
    });
    let lib = library(&d).clone();
    j.guard(
        "it opens on Commit with the stock text and both built-ins listed",
        listed
            && opened
            && lib["rows"] == json!(["builtin:commit", "builtin:ship"])
            && lib["selected"] == "builtin:commit"
            && lib["editor"]["body"] == COMMIT_PROMPT_DEFAULT
            && lib["editor"]["modified"] == false,
        json!({ "rows": lib["rows"], "selected": lib["selected"], "filter": lib["filter"] }),
    );
    let added = shell.click("prompt-library:new");
    let (saved, d) = shell.wait(SETTLE, |d| {
        library(d)["selected"]
            .as_str()
            .is_some_and(|s| s.starts_with("custom:"))
            && saved_all(d)
            && d["shell"]["workshop"]["counts"]["prompts"] == 3
    });
    let on_server = custom(&settings(&io, &mut j, &client));
    let id = on_server.first().map(|p| p.id.clone()).unwrap_or_default();
    j.alias(&id, "$PROMPT");
    j.guard(
        "the server holds one Untitled prompt, selected in the editor",
        added
            && saved
            && on_server.len() == 1
            && on_server[0].name == "Untitled prompt"
            && on_server[0].body.is_empty()
            && library(&d)["selected"] == format!("custom:{id}")
            && library(&d)["editor"]["name"] == "Untitled prompt",
        json!({ "names": on_server.iter().map(|p| &p.name).collect::<Vec<_>>() }),
    );

    j.step("typing a name and text saves them after the pause, and pin saves at once");
    shell.click("prompt-editor:name");
    shell.key(select_all());
    shell.type_text("Review module");
    shell.click("prompt-editor:body");
    shell.type_text(BODY);
    let (typed, _) = shell.wait(SETTLE, |d| library(d)["editor"]["body"] == BODY);
    let preview = format!("Review ‹which module› on {branch}");
    let (settled, d) = shell.wait(SETTLE, |d| {
        saved_all(d) && library(d)["preview"]["text"] == preview.as_str()
    });
    let s = custom(&settings(&io, &mut j, &client));
    j.guard(
        "the server has the name and the text the fields hold, and the preview fills the branch",
        typed && settled && s.len() == 1 && s[0].name == "Review module" && s[0].body == BODY,
        json!({
            "name": s.first().map(|p| &p.name),
            "body": s.first().map(|p| &p.body),
            "preview": library(&d)["preview"]["text"],
        }),
    );
    let pinned = shell.click("prompt-editor:pin");
    let (shown, d) = shell.wait(SETTLE, |d| {
        library(d)["editor"]["pinned"] == true && saved_all(d)
    });
    let s = custom(&settings(&io, &mut j, &client));
    j.guard(
        "Pin to composer is on, here and on the server",
        pinned && shown && s[0].pinned && painted(&d, &format!("prompt-row:custom:{id}")),
        json!({ "pinned": s[0].pinned }),
    );

    j.step(
        "the shortcut recorder takes a chord, records a bound one without running it, and saves",
    );
    let bound = keymap::keystroke("mod+k", mac());
    let ours = keymap::keystroke("mod+alt+j", mac());
    shell.click("prompt-chord:edit");
    shell.wait(SETTLE, |d| library(d)["editor"]["recording"].is_object());
    shell.key(&bound);
    let (captured, d) = shell.wait(SETTLE, |d| {
        library(d)["editor"]["recording"]["candidate"] == "mod+k"
    });
    let rec = library(&d)["editor"]["recording"].clone();
    j.guard(
        "mod+k is recorded with its conflict named, and the palette stays shut",
        captured
            && rec["conflicts"] == json!(["Prompt Library"])
            && d["shell"]["overlay"].is_null(),
        json!({ "recording": rec, "overlay": d["shell"]["overlay"] }),
    );
    shell.key(&ours);
    shell.wait(SETTLE, |d| {
        library(d)["editor"]["recording"]["candidate"] == "mod+alt+j"
    });
    shell.click("prompt-chord:save");
    let (recorded, _) = shell.wait(SETTLE, |d| {
        library(d)["editor"]["recording"].is_null()
            && library(d)["editor"]["chord"] == "mod+alt+j"
            && saved_all(d)
    });
    let s = custom(&settings(&io, &mut j, &client));
    j.guard(
        "the server stores mod+alt+j",
        recorded && s[0].chord.as_deref() == Some("mod+alt+j"),
        json!({ "chord": s[0].chord }),
    );
    shell.click("prompt-chord:edit");
    shell.wait(SETTLE, |d| library(d)["editor"]["recording"].is_object());
    shell.key("escape");
    let (cancelled, _) = shell.wait(SETTLE, |d| library(d)["editor"]["recording"].is_null());
    let s = custom(&settings(&io, &mut j, &client));
    j.guard(
        "Escape leaves the recorder and keeps the shortcut",
        cancelled && s[0].chord.as_deref() == Some("mod+alt+j"),
        json!({ "chord": s[0].chord }),
    );

    j.step("a project override edits only that project's text, and the filters find it");
    shell.click("prompt-scope:add");
    let item = format!("prompt-override:{project}");
    let (menu, _) = shell.wait(SETTLE, |d| painted(d, &item));
    shell.click(&item);
    let (scoped, _) = shell.wait(SETTLE, |d| {
        library(d)["scope"] == project.as_str()
            && library(d)["editor"]["body"] == BODY
            && saved_all(d)
    });
    shell.click("prompt-editor:body");
    shell.key(select_all());
    shell.type_text(OVERRIDE);
    let (edited, _) = shell.wait(SETTLE, |d| {
        library(d)["editor"]["body"] == OVERRIDE && saved_all(d)
    });
    let s = custom(&settings(&io, &mut j, &client));
    j.guard(
        "the override holds the new text and the global text is untouched",
        menu && scoped
            && edited
            && s[0].body == BODY
            && s[0].overrides.get(&project).map(String::as_str) == Some(OVERRIDE),
        json!({ "global": s[0].body, "override": s[0].overrides.get(&project) }),
    );
    let seen: Vec<Value> = ["overrides", "pinned", "all"]
        .into_iter()
        .map(|filter| {
            shell.click(&format!("prompt-filter:{filter}"));
            let (_, d) = shell.wait(SETTLE, |d| library(d)["filter"] == filter);
            json!({ "filter": filter, "rows": library(&d)["rows"] })
        })
        .collect();
    let mine = format!("custom:{id}");
    j.guard(
        "Project overrides and Pinned list only this prompt; All adds the built-ins",
        seen[0]["rows"] == json!([mine])
            && seen[1]["rows"] == json!([mine])
            && seen[2]["rows"] == json!(["builtin:commit", "builtin:ship", mine]),
        json!(seen),
    );

    j.step("Export writes the prompt where the picker says, as the server renders it");
    let one = out.join("review");
    pick(&mut shell, &one);
    shell.click("prompt-editor:export");
    let (exported, d) = shell.wait(SETTLE, |d| toast(d)["title"] == "Prompt exported");
    let file = out.join("review.hlprompts");
    let s = custom(&settings(&io, &mut j, &client));
    let want = rendered(
        &io,
        &mut j,
        &client,
        &[entry(&s[0])],
        ExportOptions {
            include_chords: true,
            include_overrides: true,
        },
    );
    let wrote = std::fs::read_to_string(&file).unwrap_or_default();
    j.guard(
        "a path with no extension gets .hlprompts, and the bytes are the server's rendering",
        exported && wrote == want && !one.exists() && library(&d)["exporting"] == false,
        json!({ "toast": toast(&d), "file": file.exists() }),
    );
    shell.click("prompt-library:export");
    let (dialog, d) = shell.wait(SETTLE, |d| library(d)["share"]["export"].is_object());
    let listed = library(&d)["share"]["export"]["entries"].clone();
    shell.click("prompt-export:chords");
    shell.wait(SETTLE, |d| {
        library(d)["share"]["export"]["includeChords"] == false
    });
    pick(&mut shell, &out.join("all.json"));
    shell.click("prompt-export:run");
    let (refused, d) = shell.wait(SETTLE, |d| {
        toast(d)["title"] == "Export failed" && library(d)["exporting"] == false
    });
    let refusal = toast(&d).clone();
    let kept_open = library(&d)["share"]["export"].is_object();
    j.guard(
        "the dialog lists the custom prompt only, and refuses another extension without writing",
        dialog
            && listed == json!([{ "name": "Review module", "checked": true }])
            && refused
            && kept_open
            && !out.join("all.json").exists(),
        json!({ "entries": listed, "toast": refusal, "open": kept_open }),
    );
    pick(&mut shell, &out.join("all.hlprompts"));
    shell.click("prompt-export:run");
    let (written, d) = shell.wait(SETTLE, |d| {
        library(d)["share"]["export"].is_null() && toast(d)["title"] == "Prompts exported"
    });
    let want = rendered(
        &io,
        &mut j,
        &client,
        &[entry(&s[0])],
        ExportOptions {
            include_chords: false,
            include_overrides: false,
        },
    );
    let wrote = std::fs::read_to_string(out.join("all.hlprompts")).unwrap_or_default();
    j.guard(
        "the ticked prompt is written without its shortcut or override, and the dialog closes",
        written && wrote == want && !wrote.contains("mod+alt+j"),
        json!({ "toast": toast(&d) }),
    );

    j.step("Import previews the file, and merges only what stays ticked");
    let fixture = out.join("shared.hlprompts");
    std::fs::write(
        &fixture,
        json!({
            "hlprompts": 1,
            "source": "a teammate",
            "prompts": [
                { "name": "Review module", "body": "Someone else's review" },
                { "name": "Summarize", "body": "Summarize {{changed_files}}", "chord": "mod+alt+j" },
            ],
        })
        .to_string(),
    )
    .expect("write the import fixture");
    pick(&mut shell, &fixture);
    shell.click("prompt-library:import");
    let (previewed, d) = shell.wait(SETTLE, |d| library(d)["share"]["import"].is_object());
    let preview = library(&d)["share"]["import"].clone();
    shell.click("prompt-import:skip:0");
    let (skipped, _) = shell.wait(SETTLE, |d| library(d)["share"]["import"]["willImport"] == 1);
    j.guard(
        "the preview names the file's source, flags the clash, and counts what Skip leaves",
        previewed
            && skipped
            && preview["file"] == "shared.hlprompts"
            && preview["source"] == "a teammate"
            && preview["rows"][0]["conflict"] == "Custom"
            && preview["rows"][1]["conflict"].is_null(),
        json!(preview),
    );
    shell.click("prompt-import:run");
    let (imported, d) = shell.wait(SETTLE, |d| {
        toast(d)["title"] == "Prompts imported"
            && library(d)["editor"]["name"] == "Summarize"
            && saved_all(d)
    });
    let s = custom(&settings(&io, &mut j, &client));
    let summarize = s.iter().find(|p| p.name == "Summarize").cloned();
    if let Some(p) = &summarize {
        j.alias(&p.id, "$IMPORTED");
    }
    j.guard(
        "Summarize lands without the taken shortcut, the clash is skipped, and it is selected",
        imported
            && s.len() == 2
            && s[0].body == BODY
            && summarize
                .as_ref()
                .is_some_and(|p| p.chord.is_none() && p.body == "Summarize {{changed_files}}")
            && library(&d)["share"]["import"].is_null(),
        json!({
            "toast": toast(&d),
            "names": s.iter().map(|p| &p.name).collect::<Vec<_>>(),
            "selected": library(&d)["selected"],
            "editing": library(&d)["editor"]["name"],
            "dialog": library(&d)["share"]["import"],
        }),
    );

    j.step("Delete asks first, then removes the prompt and returns to Commit");
    shell.click("prompt-editor:delete");
    let (asked, _) = shell.wait(SETTLE, |d| painted(d, "prompt-delete-confirm"));
    let s_before = custom(&settings(&io, &mut j, &client)).len();
    shell.click("prompt-delete-confirm");
    let (deleted, _) = shell.wait(SETTLE, |d| {
        library(d)["selected"] == "builtin:commit" && saved_all(d)
    });
    let s = custom(&settings(&io, &mut j, &client));
    j.guard(
        "the confirm comes first, and only Review module is left",
        asked && s_before == 2 && deleted && s.len() == 1 && s[0].name == "Review module",
        json!({ "names": s.iter().map(|p| &p.name).collect::<Vec<_>>() }),
    );

    j.step("the palette lists every prompt in a workstream and filters by name or text");
    shell.nav(|n, _, cx| n.open_workstream(&ws, cx));
    shell.wait(SETTLE, |d| {
        page(d) == "workstream"
            && d["shell"]["tabs"]["panes"]
                .as_array()
                .is_some_and(|p| !p.is_empty())
    });
    shell.chord("prompts.palette");
    let (open, d) = shell.wait(SETTLE, |d| {
        d["shell"]["overlay"]["kind"] == "prompts" && painted(d, "prompts-palette:input")
    });
    let rows = d["shell"]["overlay"]["rows"].clone();
    let keys: Vec<Value> = rows
        .as_array()
        .into_iter()
        .flatten()
        .map(|r| r["key"].clone())
        .collect();
    j.guard(
        "Commit, Ship, the custom prompt and Manage; on a clean worktree Commit and Ship say why they're off",
        open && keys == vec![json!("builtin:commit"), json!("builtin:ship"), json!(mine), json!("manage")]
            && rows[0]["disabled"] == "Nothing to commit right now"
            && rows[1]["disabled"] == "Nothing to ship right now"
            && rows[2]["disabled"].is_null()
            && rows[2]["chord"] == "mod+alt+j",
        json!({ "rows": rows }),
    );
    shell.type_text("carefully");
    let (by_text, d) = shell.wait(SETTLE, |d| d["shell"]["overlay"]["query"] == "carefully");
    let by_override = d["shell"]["overlay"]["rows"].clone();
    shell.key(select_all());
    shell.type_text("manage");
    let (by_name, d) = shell.wait(SETTLE, |d| d["shell"]["overlay"]["query"] == "manage");
    let managed = d["shell"]["overlay"]["rows"].clone();
    shell.key("escape");
    let (closed, _) = shell.wait(SETTLE, |d| d["shell"]["overlay"].is_null());
    shell.chord("prompts.palette");
    shell.wait(SETTLE, |d| painted(d, "prompts-palette:input"));
    shell.chord("nav.dashboard");
    let (left, _) = shell.wait(SETTLE, |d| {
        page(d) == "home" && d["shell"]["overlay"].is_null()
    });
    shell.chord("prompts.palette");
    let (reopened, _) = shell.wait(SETTLE, |d| d["shell"]["overlay"]["kind"] == "prompts");
    shell.key("escape");
    shell.wait(SETTLE, |d| d["shell"]["overlay"].is_null());
    j.guard(
        "a route change that drops the open palette leaves the shell's chords working",
        left && reopened,
        json!({ "left": left, "reopened": reopened }),
    );
    j.guard(
        "text matches the workstream's project override, a name matches Manage, and Escape closes it",
        by_text
            && by_override.as_array().map(Vec::len) == Some(1)
            && by_override[0]["key"] == json!(mine)
            && by_name
            && managed.as_array().map(Vec::len) == Some(1)
            && managed[0]["key"] == "manage"
            && closed,
        json!({ "carefully": by_override, "manage": managed }),
    );

    j.step(
        "a field focused in the Workshop lets the shell's chords through once the route hides it",
    );
    shell.nav(|n, _, cx| n.open_workshop(Section::Prompts, None, cx));
    shell.wait(SETTLE, |d| painted(d, &format!("prompt-row:{mine}")));
    shell.click(&format!("prompt-row:{mine}"));
    shell.wait(SETTLE, |d| library(d)["selected"] == json!(mine));
    let focused = shell.click("prompt-editor:body");
    shell.chord("nav.dashboard");
    let (home, _) = shell.wait(SETTLE, |d| page(d) == "home");
    shell.chord("prompts.palette");
    let (palette, _) = shell.wait(SETTLE, |d| d["shell"]["overlay"]["kind"] == "prompts");
    shell.key("escape");
    shell.wait(SETTLE, |d| d["shell"]["overlay"].is_null());
    j.guard(
        "with the prompt's text focused, Dashboard leaves the Workshop and mod+k opens the palette",
        focused && home && palette,
        json!({ "home": home, "palette": palette }),
    );

    j.step("leaving the section mid-pause still saves the text");
    shell.nav(|n, _, cx| n.open_workshop(Section::Prompts, None, cx));
    shell.wait(SETTLE, |d| painted(d, &format!("prompt-row:{mine}")));
    shell.click(&format!("prompt-row:{mine}"));
    shell.wait(SETTLE, |d| library(d)["selected"] == json!(mine));
    shell.click("prompt-editor:name");
    shell.key(select_all());
    shell.type_text("Review module v2");
    let typing = library(&shell.dump())["pending"] == true;
    shell.click("workshop-section:skills");
    // From here GPUI's clock stands still, so the 600 ms debounce never fires: only leaving saves.
    let left = shell.dump()["shell"]["route"]["section"] == "skills";
    let deadline = Instant::now() + Duration::from_secs(10);
    let kept = loop {
        let kept = custom(&settings(&io, &mut j, &client))
            .first()
            .is_some_and(|p| p.name == "Review module v2");
        if kept || Instant::now() >= deadline {
            break kept;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    j.guard(
        "the name typed just before leaving reaches the server before its pause could end",
        typing && left && kept,
        json!({ "typing": typing, "kept": kept }),
    );

    j.step("with the server gone a save fails; a typed name saves once it's back, a pin doesn't");
    shell.nav(|n, _, cx| n.open_workshop(Section::Prompts, None, cx));
    shell.wait(SETTLE, |d| painted(d, &format!("prompt-row:{mine}")));
    shell.click(&format!("prompt-row:{mine}"));
    shell.wait(SETTLE, |d| library(d)["selected"] == json!(mine));
    let before = custom(&settings(&io, &mut j, &client));
    let killed = io.handle().block_on(server.kill());
    let (lost, _) = shell.wait(SETTLE, |d| d["connection"]["state"] == "lost");
    shell.click("prompt-editor:name");
    shell.key(select_all());
    shell.type_text("Review module offline");
    let (failed, d) = shell.wait(SETTLE, |d| {
        library(d)["error"].is_string() && painted(d, "prompt-save-error")
    });
    let error = library(&d)["error"].clone();
    let kept =
        library(&d)["pending"] == true && library(&d)["editor"]["name"] == "Review module offline";
    shell.click("prompt-editor:pin");
    let (_, d) = shell.wait(SETTLE, |d| library(d)["saving"] == 0);
    let unpinned = library(&d)["editor"]["pinned"] == json!(before[0].pinned);
    j.guard(
        "the name's save fails with its error, and the field keeps the name as unsaved",
        killed && lost && failed && kept && unpinned,
        json!({ "error": error, "editor": library(&d)["editor"]["name"] }),
    );
    drop(server);
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    shell.click("recovery-retry");
    let (back, _) = shell.wait(Duration::from_secs(60), |d| {
        d["connection"]["state"] == "connected"
    });
    let (saved, _) = shell.wait(SETTLE, saved_all);
    let after = custom(&settings(&io, &mut j, &client));
    j.guard(
        "after a restart the name typed while down is on the server, and the pin is as it was",
        back && saved
            && after.len() == 1
            && after[0].name == "Review module offline"
            && after[0].pinned == before[0].pinned
            && after[0].pinned
            && after[0].body == before[0].body,
        json!({ "name": after.first().map(|p| &p.name), "pinned": after.first().map(|p| p.pinned) }),
    );

    shell.quit();
    drop(server);
    j.finish();
}
