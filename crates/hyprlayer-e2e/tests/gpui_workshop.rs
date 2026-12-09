//! The Workshop page's chrome against the real server: the four sections, the scope picker, the
//! rail's counts, the prompt palette on `prompts.palette`, and the page with the server gone.
//! The libraries inside it are their own scenarios. Needs `--features gpui`.

use std::time::Duration;

use gpui::AssetSource as _;
use hyprlayer_core::agents::AgentFile;
use hyprlayer_core::settings::{AppSettings, CustomPrompt};
use hyprlayer_desktop::features::agents::AgentTab;
use hyprlayer_desktop::features::workshop::{Section, WorkshopRequest};
use hyprlayer_desktop::io::Io;
use hyprlayer_e2e::desktop::{page, painted, Shell};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::{json, text, Journey, Request, Sandbox, Server, Value};
use hyprlayer_ui::icon::{Assets, Key};

const SETTLE: Duration = Duration::from_secs(30);

const AGENT: &str =
    "---\nname: e2e-reviewer\ndescription: Reviews the demo repo.\n---\nYou review code.\n";
const SKILL: &str =
    "---\nname: e2e-skill\ndescription: A skill the Workshop counts.\n---\nDo the thing.\n";

fn workshop(dump: &Value) -> &Value {
    &dump["shell"]["workshop"]
}

fn counts(dump: &Value) -> &Value {
    &workshop(dump)["counts"]
}

fn back(dump: &Value) -> u64 {
    dump["shell"]["back"].as_u64().unwrap_or_default()
}

fn overlay_kind(dump: &Value) -> Option<String> {
    dump["shell"]["overlay"]["kind"]
        .as_str()
        .map(str::to_string)
}

/// What `useWorkshopChrome` counts for a scope, read from the server's own lists.
fn expected(
    io: &Io,
    j: &mut Journey,
    client: &hyprlayer_server::client::RpcClient,
    project: Option<String>,
) -> Value {
    io.handle().block_on(async {
        let agents = j
            .call(
                client,
                Request::ListAgentFiles {
                    project_path: project.clone(),
                },
            )
            .await
            .expect("list_agent_files");
        let agents: Vec<AgentFile> =
            serde_json::from_value(agents).expect("decode the agent files");
        let skills = j
            .call(
                client,
                Request::ListSkillFiles {
                    project_path: project.clone(),
                },
            )
            .await
            .expect("list_skill_files");
        let system = |a: &AgentFile| a.source == "plugin" || a.managed;
        json!({
            "agents": agents
                .iter()
                .filter(|a| !system(a) && (project.is_none() || a.source == "project"))
                .count(),
            "system": agents.iter().filter(|a| system(a)).count(),
            "skills": skills.as_array().map(Vec::len),
        })
    })
}

/// The settings chord opens quick settings; this clicks one of its links once it has a count.
fn quick_link(shell: &mut Shell, to: &str) -> bool {
    let (_, handled) = shell.chord("nav.settings");
    let id = format!("quick-settings:link:{to}");
    let (shown, _) = shell.wait(SETTLE, |d| {
        painted(d, &id)
            && d["shell"]["quickSettings"]["links"]
                .as_array()
                .is_some_and(|l| l.iter().any(|l| l["to"] == to && l["enabled"] == true))
    });
    handled && shown && shell.click(&id)
}

fn same_lists(dump: &Value, want: &Value) -> bool {
    let c = counts(dump);
    c["agents"] == want["agents"] && c["system"] == want["system"] && c["skills"] == want["skills"]
}

#[test]
fn gpui_workshop() {
    let io = Io::start();
    let sandbox = Sandbox::new();
    let mut j = Journey::new("gpui_workshop", &sandbox);
    let repo = sandbox.fixture_repo(
        "demo",
        &[
            ("README.md", "# demo\n"),
            (".claude/agents/e2e-reviewer.md", AGENT),
            (".claude/skills/e2e-skill/SKILL.md", SKILL),
        ],
    );
    let mut server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    let project = io
        .handle()
        .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));
    let created = io
        .handle()
        .block_on(create_workstream(&mut j, &client, &project, "Workshop"));
    let ws = text(&created, "/item/id");
    io.handle().block_on(async {
        let current = j
            .call(&client, Request::GetAppSettings {})
            .await
            .expect("get_app_settings");
        let mut settings: AppSettings =
            serde_json::from_value(current).expect("decode the settings");
        settings.prompts.custom.push(CustomPrompt {
            id: "e2e-prompt".into(),
            name: "E2E prompt".into(),
            body: "Say hello.".into(),
            ..Default::default()
        });
        j.call(&client, Request::SetAppSettings { settings })
            .await
            .expect("set_app_settings");
    });
    let mut shell = Shell::open(&io, &sandbox);
    let project_row = format!("projects:{project}");
    let (listed, _) = shell.wait(SETTLE, |d| {
        d["connection"]["state"] == "connected" && painted(d, &project_row)
    });

    j.step("the Workshop opens on Your agents, Global, and each rail count matches the server");
    shell.nav(|n, _, cx| n.open_workshop(Section::Agents, None, cx));
    let (opened, d) = shell.wait(SETTLE, |d| {
        page(d) == "workshop"
            && ["agents", "system", "skills", "prompts"]
                .iter()
                .all(|k| counts(d)[k].is_u64())
    });
    let global = expected(&io, &mut j, &client, None);
    let rows = Section::ALL
        .iter()
        .all(|s| painted(&d, &format!("workshop-section:{}", s.key())));
    j.guard(
        "the route names the section and the scope, and the rail paints every section",
        listed
            && opened
            && rows
            && painted(&d, "workshop-scope")
            && painted(&d, "bundle-footer")
            && painted(&d, "agent-library:yours"),
        json!({
            "route": d["shell"]["route"],
            "view": workshop(&d)["view"],
            "scopeShown": workshop(&d)["scopeShown"],
        }),
    );
    j.guard(
        "each count is what the server lists for Global, and the prompts are the two built in plus one",
        same_lists(&d, &global) && counts(&d)["prompts"] == 3,
        json!({
            "agents": counts(&d)["agents"] == global["agents"],
            "system": counts(&d)["system"] == global["system"],
            "skills": counts(&d)["skills"] == global["skills"],
            "prompts": counts(&d)["prompts"],
        }),
    );
    let icons: Vec<(&str, bool)> = [
        ("layers", Key::Layers),
        ("plugin", Key::Plugin),
        ("skill", Key::Skill),
        ("prompt", Key::Prompt),
        ("import", Key::Import),
        ("export", Key::Export),
        ("pullRequest", Key::PullRequest),
        ("permissions", Key::Permissions),
        ("external", Key::External),
        ("braces", Key::Braces),
        ("commit", Key::Commit),
        ("download", Key::Download),
        ("ship", Key::Ship),
        ("tool", Key::Tool),
        ("chevronDown", Key::ChevronDown),
        ("workshop", Key::Workshop),
        ("trash", Key::Trash),
    ]
    .into_iter()
    .map(|(name, key)| {
        let loads = key
            .asset_path()
            .is_none_or(|path| matches!(Assets.load(&path), Ok(Some(_))));
        (name, loads)
    })
    .collect();
    j.guard(
        "every icon the libraries draw loads from the app's asset source",
        icons.iter().all(|(_, loaded)| *loaded),
        Value::Object(
            icons
                .iter()
                .map(|(n, l)| (n.to_string(), json!(l)))
                .collect(),
        ),
    );

    j.step("each section shows its own library, and switching never grows the back stack");
    let before = back(&d);
    // Every section is visited, so collect before reducing.
    let (oks, seen): (Vec<bool>, Vec<Value>) = [
        Section::System,
        Section::Skills,
        Section::Prompts,
        Section::Agents,
    ]
    .into_iter()
    .map(|section| {
        let key = section.key();
        let clicked = shell.click(&format!("workshop-section:{key}"));
        let (switched, d) = shell.wait(SETTLE, |d| d["shell"]["route"]["section"] == key);
        let visit = json!({
            "section": d["shell"]["route"]["section"],
            "view": workshop(&d)["view"],
            "scope": painted(&d, "workshop-scope"),
        });
        (clicked && switched && back(&d) == before, visit)
    })
    .unzip();
    let all = oks.into_iter().all(|ok| ok);
    let scope_only_off_prompts = seen
        .iter()
        .all(|s| s["scope"] == (s["section"] != "prompts"));
    j.guard(
        "System, Skills, Prompts and Your agents each show their view; Prompts hides the scope",
        all && scope_only_off_prompts,
        json!(seen),
    );

    j.step("a project scope reads that project's lists, and Global reads the global ones again");
    let scope_item = format!("workshop-scope:{project}");
    shell.click("workshop-scope");
    let (menu, _) = shell.wait(SETTLE, |d| {
        workshop(d)["scopeOpen"] == true
            && painted(d, "workshop-scope:global")
            && painted(d, &scope_item)
    });
    shell.key("escape");
    let (escaped, _) = shell.wait(SETTLE, |d| {
        workshop(d)["scopeOpen"] == false && !painted(d, &scope_item)
    });
    shell.click("workshop-scope");
    shell.wait(SETTLE, |d| painted(d, &scope_item));
    let picked = shell.click(&scope_item);
    let mine = expected(&io, &mut j, &client, Some(project.clone()));
    let (scoped, d) = shell.wait(SETTLE, |d| {
        d["shell"]["route"]["project"] == project.as_str() && same_lists(d, &mine)
    });
    j.guard(
        "the picker lists Global and the project, closes on Escape, and the project's counts are its own",
        menu && escaped
            && picked
            && scoped
            && workshop(&d)["scopeOpen"] == false
            && counts(&d)["agents"] == 1
            && back(&d) == before,
        json!({
            "yours": counts(&d)["agents"],
            "system": counts(&d)["system"] == mine["system"],
            "skills": counts(&d)["skills"] == mine["skills"],
            "prompts": counts(&d)["prompts"],
            "view": workshop(&d)["view"]["kind"],
        }),
    );
    shell.click("workshop-scope");
    shell.wait(SETTLE, |d| painted(d, "workshop-scope:global"));
    shell.click("workshop-scope:global");
    let (unscoped, d) = shell.wait(SETTLE, |d| {
        d["shell"]["route"]["project"].is_null() && same_lists(d, &global)
    });
    j.guard(
        "Global shows the global counts again",
        unscoped && back(&d) == before,
        json!({ "route": d["shell"]["route"] }),
    );

    j.step("a library's request opens an agent in its section, and leaving the section drops it");
    let seeded = io.handle().block_on(async {
        let agents = j
            .call(
                &client,
                Request::ListAgentFiles {
                    project_path: Some(project.clone()),
                },
            )
            .await
            .expect("list_agent_files");
        let agents: Vec<AgentFile> =
            serde_json::from_value(agents).expect("decode the agent files");
        agents
            .into_iter()
            .find(|a| a.source == "project")
            .map(|a| a.path)
    });
    let path = seeded.clone().unwrap_or_default();
    shell.click("workshop-section:skills");
    shell.wait(SETTLE, |d| d["shell"]["route"]["section"] == "skills");
    shell.nav(move |n, window, cx| {
        if let Some(page) = n.workshop.clone() {
            page.update(cx, |p, cx| {
                p.request(
                    WorkshopRequest::OpenAgent {
                        path,
                        tab: AgentTab::Yours,
                    },
                    window,
                    cx,
                )
            });
        }
    });
    let (opened, d) = shell.wait(SETTLE, |d| {
        d["shell"]["route"]["section"] == "agents"
            && workshop(d)["view"]["selected"].as_str() == seeded.as_deref()
    });
    let kept_back = back(&d) == before;
    shell.click("workshop-section:skills");
    shell.wait(SETTLE, |d| d["shell"]["route"]["section"] == "skills");
    shell.click("workshop-section:agents");
    let (dropped, d) = shell.wait(SETTLE, |d| {
        d["shell"]["route"]["section"] == "agents" && workshop(d)["view"]["selected"].is_null()
    });
    j.guard(
        "OpenAgent from Skills selects the agent under Your agents, and coming back there starts fresh",
        seeded.is_some() && opened && kept_back && dropped,
        json!({ "view": workshop(&d)["view"], "back": kept_back }),
    );

    j.step("prompts.palette toggles the palette, and Manage prompts opens the Prompts section");
    let (_, opened) = shell.chord("prompts.palette");
    let (shown, _) = shell.wait(SETTLE, |d| {
        overlay_kind(d).as_deref() == Some("prompts") && painted(d, "prompts-palette")
    });
    let (_, closed) = shell.chord("prompts.palette");
    let (hidden, _) = shell.wait(SETTLE, |d| d["shell"]["overlay"].is_null());
    shell.chord("prompts.palette");
    shell.wait(SETTLE, |d| painted(d, "prompts-palette"));
    shell.key("escape");
    let (escaped, _) = shell.wait(SETTLE, |d| d["shell"]["overlay"].is_null());
    j.guard(
        "the chord opens and closes it, and Escape closes it",
        opened && shown && closed && hidden && escaped,
        json!({ "opened": shown, "closed": hidden, "escaped": escaped }),
    );
    shell.chord("prompts.palette");
    shell.wait(SETTLE, |d| painted(d, "prompts-palette:manage"));
    let d = shell.dump();
    let no_workstream = d["shell"]["overlay"]["workstream"].is_null();
    let before = back(&d);
    shell.click("prompts-palette:manage");
    let (managed, d) = shell.wait(SETTLE, |d| {
        d["shell"]["overlay"].is_null() && d["shell"]["route"]["section"] == "prompts"
    });
    j.guard(
        "on the Workshop, Manage prompts closes the palette and shows Prompts in place",
        no_workstream && managed && back(&d) == before && painted(&d, "prompt-library"),
        json!({ "route": d["shell"]["route"], "back": back(&d) == before }),
    );
    shell.nav(|n, _, cx| n.open_workstream(&ws, cx));
    shell.wait(SETTLE, |d| {
        page(d) == "workstream"
            && d["shell"]["tabs"]["panes"]
                .as_array()
                .is_some_and(|p| !p.is_empty())
    });
    shell.chord("prompts.palette");
    let (carried, d) = shell.wait(SETTLE, |d| {
        d["shell"]["overlay"]["workstream"] == ws.as_str()
    });
    let tab = d["shell"]["overlay"]["tab"].clone();
    let before = back(&d);
    shell.click("prompts-palette:manage");
    let (managed, d) = shell.wait(SETTLE, |d| {
        page(d) == "workshop" && d["shell"]["overlay"].is_null()
    });
    let grew = back(&d) == before + 1;
    let (_, went_back) = shell.chord("nav.back");
    let (returned, d) = shell.wait(SETTLE, |d| {
        page(d) == "workstream" && d["shell"]["route"]["workstream"] == ws.as_str()
    });
    j.guard(
        "from a workstream the palette carries it and its focused tab, and Back returns there",
        carried && managed && grew && went_back && returned,
        json!({ "tab": tab, "route": d["shell"]["route"]["page"] }),
    );

    j.step(
        "Settings' Workshop link and the agent bundle's Manage open the Workshop on Your agents",
    );
    let size = shell.bounds().size;
    // The bundle card sits low on About; a tall window paints it without scrolling.
    shell.resize(1280.0, 2400.0);
    let linked = quick_link(&mut shell, "workshop");
    let (popover, d) = shell.wait(SETTLE, |d| {
        page(d) == "workshop" && d["shell"]["route"]["section"] == "agents"
    });
    j.guard(
        "quick settings' Workshop row opens Your agents",
        linked && popover,
        json!({ "route": d["shell"]["route"] }),
    );
    quick_link(&mut shell, "all-settings");
    let (settings, d) = shell.wait(SETTLE, |d| {
        page(d) == "settings" && painted(d, "settings-nav:workshop")
    });
    let before = back(&d);
    let linked = shell.click("settings-nav:workshop");
    let (opened, d) = shell.wait(SETTLE, |d| {
        page(d) == "workshop" && d["shell"]["route"]["section"] == "agents"
    });
    j.guard(
        "the nav's Workshop link leaves Settings for Your agents, one Back away",
        settings && linked && opened && back(&d) == before + 1,
        json!({ "route": d["shell"]["route"], "grew": back(&d) - before }),
    );
    shell.click("workshop-section:skills");
    shell.wait(SETTLE, |d| d["shell"]["route"]["section"] == "skills");
    quick_link(&mut shell, "all-settings");
    shell.wait(SETTLE, |d| {
        page(d) == "settings" && painted(d, "settings-nav:about")
    });
    shell.click("settings-nav:about");
    let (card, d) = shell.wait(SETTLE, |d| {
        page(d) == "settings" && painted(d, "settings:general:bundle-manage")
    });
    let before = back(&d);
    let managed = shell.click("settings:general:bundle-manage");
    let (opened, d) = shell.wait(SETTLE, |d| {
        page(d) == "workshop" && d["shell"]["route"]["section"] == "agents"
    });
    j.guard(
        "the bundle card's Manage opens the Workshop on Your agents, not the section last shown",
        card && managed && opened && back(&d) == before + 1,
        json!({ "route": d["shell"]["route"], "grew": back(&d) - before }),
    );
    shell.resize(size.width.into(), size.height.into());

    j.step("the sidebar chord folds the Workshop's nav away and back");
    shell.nav(|n, _, cx| n.open_workshop(Section::Agents, None, cx));
    shell.wait(SETTLE, |d| painted(d, "workshop-nav"));
    let sidebar = shell.dump()["shell"]["sidebarCollapsed"].clone();
    shell.chord("view.toggleProjectSidebar");
    let (folded, _) = shell.wait(SETTLE, |d| {
        workshop(d)["navCollapsed"] == true && !painted(d, "workshop-nav")
    });
    shell.chord("view.toggleProjectSidebar");
    let (unfolded, d) = shell.wait(SETTLE, |d| {
        workshop(d)["navCollapsed"] == false && painted(d, "workshop-nav")
    });
    j.guard(
        "the nav hides and returns, and the project sidebar's own setting is untouched",
        folded && unfolded && d["shell"]["sidebarCollapsed"] == sidebar,
        json!({ "navCollapsed": workshop(&d)["navCollapsed"] }),
    );
    let pressed = shell.click("titlebar-sidebar");
    let (folded, _) = shell.wait(SETTLE, |d| {
        workshop(d)["navCollapsed"] == true && !painted(d, "workshop-nav")
    });
    shell.click("titlebar-sidebar");
    let (unfolded, d) = shell.wait(SETTLE, |d| {
        workshop(d)["navCollapsed"] == false && painted(d, "workshop-nav")
    });
    j.guard(
        "the title bar's toggle folds the nav as the chord does",
        pressed && folded && unfolded && d["shell"]["sidebarCollapsed"] == sidebar,
        json!({ "navCollapsed": workshop(&d)["navCollapsed"] }),
    );

    j.step("another client's agent shows on a section switch, and its removal when the page opens again");
    let outside = io.handle().block_on(async {
        let path = j
            .call(
                &client,
                Request::NewAgentFilePath {
                    name: "e2e-outside".into(),
                    source: "user".into(),
                    project_path: None,
                },
            )
            .await
            .expect("new_agent_file_path");
        let path = text(&path, "");
        let agent = AgentFile {
            path: path.clone(),
            source: "user".into(),
            plugin: None,
            managed: false,
            name: "e2e-outside".into(),
            description: "Written by another client.".into(),
            tools: vec![],
            skills: vec![],
            model: None,
            color: None,
            memory: None,
            category: None,
            prompt: "You were written outside this window.".into(),
            updated_at: None,
            shipped_path: None,
            modified: false,
        };
        j.call(&client, Request::SaveAgentFile { agent })
            .await
            .expect("save_agent_file");
        path
    });
    let grown = expected(&io, &mut j, &client, None);
    shell.click("workshop-section:system");
    shell.click("workshop-section:agents");
    let (shown, _) = shell.wait(SETTLE, |d| same_lists(d, &grown));
    io.handle().block_on(async {
        j.call(&client, Request::DeleteAgentFile { path: outside })
            .await
            .expect("delete_agent_file")
    });
    shell.click("rail-home");
    shell.wait(SETTLE, |d| page(d) != "workshop");
    shell.nav(|n, _, cx| n.open_workshop(Section::Agents, None, cx));
    let (gone, d) = shell.wait(SETTLE, |d| page(d) == "workshop" && same_lists(d, &global));
    j.guard(
        "the rail counts the new agent after a switch, and not after it is deleted and the page reopens",
        shown && gone && grown["agents"] != global["agents"],
        json!({ "shownOnSwitch": shown, "goneOnReopen": gone, "agents": counts(&d)["agents"] == global["agents"] }),
    );

    j.step("with the server gone, the page keeps the counts it read and says the link is lost");
    let (ready, d) = shell.wait(SETTLE, |d| same_lists(d, &global));
    let kept = counts(&d).clone();
    let killed = io.handle().block_on(server.kill());
    let (lost, d) = shell.wait(SETTLE, |d| {
        d["connection"]["state"] == "lost" && painted(d, "recovery-title")
    });
    j.guard(
        "the Workshop stays, its counts unchanged, under the lost-link notice",
        ready && killed && lost && page(&d) == "workshop" && *counts(&d) == kept && painted(&d, "workshop-nav"),
        json!({ "page": page(&d), "kept": *counts(&d) == kept, "notice": painted(&d, "recovery-title") }),
    );
    shell.click("workshop-section:system");
    shell.click("workshop-scope");
    shell.wait(SETTLE, |d| painted(d, &scope_item));
    shell.click(&scope_item);
    let (unread, d) = shell.wait(SETTLE, |d| {
        d["shell"]["route"]["project"] == project.as_str()
    });
    j.guard(
        "a scope not read on this link shows no list counts rather than another scope's",
        unread
            && d["shell"]["route"]["section"] == "system"
            && counts(&d)["agents"].is_null()
            && counts(&d)["system"].is_null()
            && counts(&d)["skills"].is_null()
            && counts(&d)["prompts"] == 3,
        json!({ "counts": counts(&d), "view": workshop(&d)["view"]["kind"] }),
    );

    shell.quit();
    drop(server);
    j.finish();
}
