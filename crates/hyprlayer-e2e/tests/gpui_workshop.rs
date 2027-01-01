//! The Workshop page's chrome against the real server: the four sections, the scope picker, the
//! rail's counts, the prompt palette on `prompts.palette`, and the page with the server gone.
//! The libraries inside it are their own scenarios. Needs `--features gpui`.

use std::path::Path;
use std::time::Duration;

use gpui::AssetSource as _;
use hyprlayer_core::Harness;
use hyprlayer_core::agents::{
    AgentFile, AgentOverlay, AgentRule, AgentRuleAction, overlay_key, resolve_overlay,
};
use hyprlayer_core::process::binaries::BinaryKind;
use hyprlayer_core::runtime::agents::{BundleInstall, BundleReport};
use hyprlayer_core::settings::{AppSettings, CustomPrompt};
use hyprlayer_desktop::features::agents::AgentTab;
use hyprlayer_desktop::features::workshop::{Section, WorkshopRequest};
use hyprlayer_desktop::io::Io;
use hyprlayer_e2e::desktop::{Shell, page, painted};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::{Journey, Request, Sandbox, Server, Value, json, text};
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
    sandbox.link_agent_bundle();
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
            name: "e2e-outside".into(),
            description: "Written by another client.".into(),
            prompt: "You were written outside this window.".into(),
            ..AgentFile::default()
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

    j.step("installing, unpinning, and updating agent files confirm success, and a failure still reports");
    let bundle_state = sandbox.root.join("bundle-cli-state");
    std::fs::create_dir_all(&bundle_state).expect("create bundle stub state dir");
    let assets_file = bundle_state.join("assets");
    let pinned_file = bundle_state.join("pinned");
    std::fs::write(&assets_file, "1.6.5").expect("seed assets version");
    std::fs::write(&pinned_file, "").expect("seed pinned version");
    let state_sh = bundle_state.display().to_string().replace('\\', "/");
    let store_json = serde_json::to_string(
        &sandbox
            .cli_config()
            .parent()
            .expect("cli config dir")
            .join("agents")
            .display()
            .to_string(),
    )
    .expect("json store path");
    let claude_json = serde_json::to_string(&sandbox.home.join(".claude").display().to_string())
        .expect("json claude path");
    let codex_json = serde_json::to_string(&sandbox.home.join(".codex").display().to_string())
        .expect("json codex path");
    let cli_stub_script = format!(
        r#"#!/bin/sh
STATE="{state_sh}"
case "$1" in
  --version)
    printf 'hyprlayer 1.6.5 (ba003ea)\n'
    exit 0
    ;;
  self-update)
    printf 'hyprlayer is up to date (1.6.5).\n'
    exit 0
    ;;
  ai)
    shift
    case "$1" in
      status)
        ASSETS=$(cat "$STATE/assets")
        PIN=$(cat "$STATE/pinned")
        if [ -n "$PIN" ]; then
          PIN_JSON="\"$PIN\""
          DESIRED="$PIN"
        else
          PIN_JSON="null"
          DESIRED="1.6.5"
        fi
        printf '{{"agentTool":"Claude + Codex","agentsInstalledSha":null,"assetsVersion":"%s","binaryVersion":"1.6.5","desiredVersion":"%s","installed":true,"lastAgentCheck":null,"location":%s,"pinnedVersion":%s,"platforms":[{{"id":"claude","installed":true,"location":%s,"name":"Claude Code"}},{{"id":"codex","installed":true,"location":%s,"name":"Codex"}}]}}\n' \
          "$ASSETS" "$DESIRED" '{store_json}' "$PIN_JSON" '{claude_json}' '{codex_json}'
        exit 0
        ;;
      versions)
        ASSETS=$(cat "$STATE/assets")
        PIN=$(cat "$STATE/pinned")
        if [ -n "$PIN" ]; then PIN_JSON="\"$PIN\""; else PIN_JSON="null"; fi
        C5=false; C4=false; C3=false
        [ "$ASSETS" = "1.6.5" ] && C5=true
        [ "$ASSETS" = "1.6.4" ] && C4=true
        [ "$ASSETS" = "1.6.3" ] && C3=true
        P5=false; P4=false; P3=false
        [ "$PIN" = "1.6.5" ] && P5=true
        [ "$PIN" = "1.6.4" ] && P4=true
        [ "$PIN" = "1.6.3" ] && P3=true
        printf '{{"assetsVersion":"%s","binaryVersion":"1.6.5","pinnedVersion":%s,"versions":[{{"current":%s,"pinned":%s,"publishedAt":"2026-12-18T16:27:39Z","version":"1.6.5"}},{{"current":%s,"pinned":%s,"publishedAt":"2026-11-18T21:32:07Z","version":"1.6.4"}},{{"current":%s,"pinned":%s,"publishedAt":"2026-10-26T15:22:27Z","version":"1.6.3"}}]}}\n' \
          "$ASSETS" "$PIN_JSON" "$C5" "$P5" "$C4" "$P4" "$C3" "$P3"
        exit 0
        ;;
      reinstall)
        shift
        case "$1" in
          --version)
            VER="$2"
            if [ "$VER" = "1.6.3" ]; then
              printf 'Downloading agent files...\n'
              printf 'Error: The v1.6.3 release does not include the complete Claude + Codex agent bundle.\n' >&2
              exit 1
            fi
            printf '%s' "$VER" > "$STATE/assets"
            printf '%s' "$VER" > "$STATE/pinned"
            printf 'Downloading agent files...\n  Agent files installed successfully.\n'
            exit 0
            ;;
          --unpin)
            printf '1.6.5' > "$STATE/assets"
            : > "$STATE/pinned"
            printf '  Agent files installed successfully.\n'
            exit 0
            ;;
          --force)
            printf 'Downloading agent files...\n  Agent files installed successfully.\n'
            exit 0
            ;;
          *)
            printf '1.6.5' > "$STATE/assets"
            printf '  Agent files installed successfully.\n'
            exit 0
            ;;
        esac
        ;;
    esac
    ;;
esac
printf 'unexpected hyprlayer args: %s\n' "$*" >&2
exit 1
"#
    );
    let cli_stub = sandbox.write_script(
        &sandbox.root.join("hyprlayer-bundle-stub"),
        &cli_stub_script,
    );
    io.handle()
        .block_on(
            client.set_binary_override(BinaryKind::Hyprlayer, Some(cli_stub.display().to_string())),
        )
        .expect("override hyprlayer CLI with bundle stub");
    let saved_size = shell.bounds().size;
    shell.resize(1280.0, 2400.0);
    quick_link(&mut shell, "all-settings");
    shell.wait(SETTLE, |d| {
        page(d) == "settings" && painted(d, "settings-nav:about")
    });
    shell.click("settings-nav:about");
    fn hyprlayer_card(d: &Value) -> &Value {
        &d["shell"]["settings"]["page"]["hyprlayer"]
    }
    let (card_ready, _) = shell.wait(SETTLE, |d| {
        painted(d, "settings:general:bundle-version")
            && painted(d, "settings:general:repair")
            && hyprlayer_card(d)["bundle"]["layout"] == "managed"
            && hyprlayer_card(d)["bundle"]["value"] == "1.6.5"
    });
    shell.click("settings:general:repair");
    let (repaired, d_repair) = shell.wait(SETTLE, |d| {
        hyprlayer_card(d)["running"].is_null()
            && hyprlayer_card(d)["repair"]["result"]["ok"] == true
    });
    shell.click("settings:general:bundle-version");
    let (picked_open, _) = shell.wait(SETTLE, |d| {
        painted(d, "settings:general:bundle-version:1.6.4")
    });
    shell.click("settings:general:bundle-version:1.6.4");
    let (install_ready, _) = shell.wait(SETTLE, |d| painted(d, "settings:general:bundle-install"));
    shell.click("settings:general:bundle-install");
    let (installed, d_install) = shell.wait(SETTLE, |d| {
        hyprlayer_card(d)["running"].is_null()
            && hyprlayer_card(d)["install"]["version"] == "1.6.4"
            && hyprlayer_card(d)["install"]["notice"].is_object()
    });
    let install_notice = hyprlayer_card(&d_install)["install"]["notice"].clone();
    j.guard(
        "a good version install confirms success instead of warning unverified",
        card_ready
            && repaired
            && picked_open
            && install_ready
            && installed
            && hyprlayer_card(&d_repair)["repair"]["result"]["ok"] == true
            && install_notice
                == json!({
                    "tone": "ok",
                    "text": "Claude and Codex linked to the published bundle.",
                }),
        json!({ "install": install_notice }),
    );
    let (clear_ready, _) = shell.wait(SETTLE, |d| painted(d, "settings:general:bundle-clear-pin"));
    shell.click("settings:general:bundle-clear-pin");
    let (unpinned, d_unpin) = shell.wait(SETTLE, |d| {
        hyprlayer_card(d)["running"].is_null()
            && hyprlayer_card(d)["install"]["version"].is_null()
            && hyprlayer_card(d)["install"]["notice"].is_object()
    });
    let unpin_notice = hyprlayer_card(&d_unpin)["install"]["notice"].clone();
    j.guard(
        "clearing a pin confirms success instead of warning about the source",
        clear_ready
            && unpinned
            && unpin_notice
                == json!({
                    "tone": "ok",
                    "text": "Pin cleared — the bundle now tracks the CLI again.",
                }),
        json!({ "unpin": unpin_notice }),
    );
    std::fs::write(&assets_file, "1.6.4").expect("seed stale assets version");
    shell.click("settings:general:bundle-version");
    let (bad_open, _) = shell.wait(SETTLE, |d| {
        painted(d, "settings:general:bundle-version:1.6.3")
    });
    shell.click("settings:general:bundle-version:1.6.3");
    let (bad_ready, _) = shell.wait(SETTLE, |d| painted(d, "settings:general:bundle-install"));
    shell.click("settings:general:bundle-install");
    let (bad_done, d_bad) = shell.wait(SETTLE, |d| {
        hyprlayer_card(d)["running"].is_null()
            && hyprlayer_card(d)["install"]["version"] == "1.6.3"
            && hyprlayer_card(d)["install"]["notice"].is_object()
    });
    let bad_result = &hyprlayer_card(&d_bad)["install"]["outcome"]["result"];
    let bad_notice = hyprlayer_card(&d_bad)["install"]["notice"].clone();
    j.guard(
        "a failed install still reports the error and exit code",
        bad_open
            && bad_ready
            && bad_done
            && bad_result["ok"] == false
            && bad_result["exit_code"] == 1
            && bad_notice["tone"] == "bad"
            && bad_notice["text"]
                .as_str()
                .is_some_and(|t| t.starts_with("The reinstall failed (exit 1).")),
        json!({
            "ok": bad_result["ok"],
            "exitCode": bad_result["exit_code"],
            "notice": bad_notice,
        }),
    );
    shell.click("settings:general:bundle-version");
    let (pick_current, _) = shell.wait(SETTLE, |d| {
        painted(d, "settings:general:bundle-version:1.6.4")
    });
    shell.click("settings:general:bundle-version:1.6.4");
    let (update_ready, _) = shell.wait(SETTLE, |d| painted(d, "settings:general:bundle-update"));
    shell.click("settings:general:bundle-update");
    let (updated, d_update) = shell.wait(SETTLE, |d| {
        hyprlayer_card(d)["running"].is_null() && hyprlayer_card(d)["update"]["notice"].is_object()
    });
    let update_notice = hyprlayer_card(&d_update)["update"]["notice"].clone();
    j.guard(
        "updating from Settings confirms success instead of warning",
        pick_current
            && update_ready
            && updated
            && update_notice
                == json!({
                    "tone": "ok",
                    "text": "Updated to 1.6.5 — Claude and Codex now point to the published bundle.",
                }),
        json!({ "update": update_notice }),
    );
    std::fs::write(&assets_file, "1.6.4").expect("seed stale assets version for Workshop");
    shell.click("settings:general:bundle-manage");
    let (footer_ready, _) = shell.wait(SETTLE, |d| {
        page(d) == "workshop" && painted(d, "bundle-update")
    });
    shell.click("bundle-update");
    let (footer_done, d_footer) = shell.wait(SETTLE, |d| {
        painted(d, "bundle-report")
            && workshop(d)["footer"]["outcome"]["kind"] == "report"
            && workshop(d)["footer"]["updating"] == false
    });
    let footer_outcome = json!({
        "kind": workshop(&d_footer)["footer"]["outcome"]["kind"],
        "tone": workshop(&d_footer)["footer"]["outcome"]["tone"],
        "text": workshop(&d_footer)["footer"]["outcome"]["text"],
    });
    shell.click("bundle-report-done");
    shell.wait(SETTLE, |d| !painted(d, "bundle-report"));
    j.guard(
        "updating from Workshop confirms success instead of warning",
        footer_ready
            && footer_done
            && footer_outcome
                == json!({
                    "kind": "report",
                    "tone": "ok",
                    "text": "Claude Code and Codex now point to 1.6.5.",
                }),
        json!({ "workshop": footer_outcome }),
    );
    let legacy_install = serde_json::from_value::<BundleInstall>(json!({
        "ok": true,
        "exit_code": 0,
        "source": "unknown",
        "stdout": "  Agent files installed successfully.\n",
        "stderr": "",
        "resolved": null,
    }))
    .is_ok();
    let legacy_report = serde_json::from_value::<BundleReport>(json!({
        "source": "unknown",
        "stdout": "  Agent files installed successfully.\n",
    }))
    .is_ok();
    let wire_install_source =
        hyprlayer_card(&d_install)["install"]["outcome"]["result"]["source"].clone();
    let wire_update_source =
        hyprlayer_card(&d_update)["update"]["outcome"]["result"]["source"].clone();
    j.guard(
        "wire payloads stay compatible with released desktops and older servers",
        legacy_install
            && legacy_report
            && wire_install_source == "releaseAsset"
            && wire_update_source == "releaseAsset",
        json!({
            "legacyInstall": legacy_install,
            "legacyReport": legacy_report,
            "wireInstallSource": wire_install_source,
            "wireUpdateSource": wire_update_source,
        }),
    );
    io.handle()
        .block_on(client.set_binary_override(
            BinaryKind::Hyprlayer,
            Some(sandbox.hyprlayer.display().to_string()),
        ))
        .expect("restore hyprlayer CLI override");
    shell.resize(saved_size.width.into(), saved_size.height.into());

    verify_truthful_agent_editor(&io, &mut j, &sandbox, &mut server, &mut shell, &project);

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

fn legacy_main_can_decode_agents(agents: &Value) -> bool {
    let Some(obj) = agents.as_object() else {
        return false;
    };
    let Some(overlays) = obj.get("overlays").and_then(Value::as_object) else {
        return false;
    };
    let string_keys = [
        "effort",
        "harness",
        "folder",
        "status",
        "permissionMode",
        "visibility",
    ];
    let bool_keys = ["network", "outsideWorktree"];
    let array_keys = ["rules", "context", "delegates", "collaborators"];
    overlays.values().all(|entry| {
        entry.as_object().is_some_and(|map| {
            string_keys
                .iter()
                .all(|k| map.get(*k).is_none_or(Value::is_string))
                && bool_keys
                    .iter()
                    .all(|k| map.get(*k).is_none_or(Value::is_boolean))
                && array_keys
                    .iter()
                    .all(|k| map.get(*k).is_none_or(Value::is_array))
        })
    })
}

fn editor_view(dump: &Value) -> &Value {
    &workshop(dump)["view"]["editor"]
}

fn toast_view(dump: &Value) -> &Value {
    &workshop(dump)["toast"]
}

fn wait_settings(
    io: &Io,
    client: &hyprlayer_server::client::RpcClient,
    ready: impl Fn(&AppSettings) -> bool,
) -> AppSettings {
    io.handle().block_on(async {
        let deadline = tokio::time::Instant::now() + SETTLE;
        loop {
            let s = client.get_app_settings().await.expect("get_app_settings");
            if ready(&s) || tokio::time::Instant::now() >= deadline {
                return s;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
}

fn verify_truthful_agent_editor(
    io: &Io,
    j: &mut Journey,
    sandbox: &Sandbox,
    server: &mut Server,
    shell: &mut Shell,
    project: &str,
) {
    let user_agents_dir = sandbox.home.join(".claude").join("agents");
    std::fs::create_dir_all(&user_agents_dir).expect("create user agents dir");
    let project_agents_dir = Path::new(project).join(".claude").join("agents");
    std::fs::create_dir_all(&project_agents_dir).expect("create project agents dir");

    let rich_path = user_agents_dir.join("pr1-rich.md");
    let rich_text = concat!(
        "---\r\n",
        "# keep this comment\r\n",
        "name: pr1-rich\r\n",
        "description: Rich agent for PR 1.\r\n",
        "effort: low\r\n",
        "model: opus-4-8\r\n",
        "tools: Glob, Grep\r\n",
        "disallowedTools: Write\r\n",
        "maxTurns: 7\r\n",
        "customFlag: true\r\n",
        "hooks:\r\n",
        "  PreToolUse:\r\n",
        "    - matcher: Bash\r\n",
        "mcpServers:\r\n",
        "  custom:\r\n",
        "    command: echo\r\n",
        "---\r\n",
        "\r\n",
        "Line one.\r\n",
        "Line two.\r\n",
    );
    std::fs::write(&rich_path, rich_text).expect("write pr1-rich.md");

    let custom_model_path = user_agents_dir.join("pr1-custom-model.md");
    std::fs::write(
        &custom_model_path,
        "---\nname: pr1-custom-model\ndescription: Custom model id.\nmodel: claude-custom-20990101\n---\nPrompt.\n",
    )
    .expect("write pr1-custom-model.md");

    let legacy_choice_path = user_agents_dir.join("pr1-legacy-choice.md");
    std::fs::write(
        &legacy_choice_path,
        "---\nname: pr1-legacy-choice\ndescription: Has non-default saved overlay.\n---\nPrompt.\n",
    )
    .expect("write pr1-legacy-choice.md");

    let proj_bypass_path = project_agents_dir.join("pr1-proj-bypass.md");
    std::fs::write(
        &proj_bypass_path,
        "---\nname: pr1-proj-bypass\ndescription: Project agent with bypass.\neffort: low\npermissionMode: bypassPermissions\n---\nPrompt.\n",
    )
    .expect("write pr1-proj-bypass.md");

    let colon_desc_path = user_agents_dir.join("pr1-colon-desc.md");
    let colon_desc_text = concat!(
        "---\n",
        "name: pr1-colon-desc\n",
        "description: Use when: reviewing changes: returns `verdict: promote` or `verdict: block`.\n",
        "tools: Read, Grep\n",
        "model: sonnet\n",
        "---\n",
        "Prompt.\n",
    );
    std::fs::write(&colon_desc_path, colon_desc_text).expect("write pr1-colon-desc.md");

    let bad_effort_path = user_agents_dir.join("pr1-bad-effort.md");
    let bad_effort_bytes = b"---\nname: pr1-bad-effort\ndescription: Numeric effort and unknown mode.\neffort: 3\npermissionMode: yolo\n---\nPrompt.\n";
    std::fs::write(&bad_effort_path, bad_effort_bytes).expect("write pr1-bad-effort.md");

    let bad_list_path = user_agents_dir.join("pr1-bad-list.md");
    let bad_list_bytes = b"---\nname: [a, b]\ndescription: List name.\n---\nPrompt.\n";
    std::fs::write(&bad_list_path, bad_list_bytes).expect("write pr1-bad-list.md");

    let unclosed_path = user_agents_dir.join("pr1-unclosed.md");
    let unclosed_bytes = b"---\nname: pr1-unclosed\ndescription: Never closed.\nPrompt.\n";
    std::fs::write(&unclosed_path, unclosed_bytes).expect("write pr1-unclosed.md");

    let non_mapping_path = user_agents_dir.join("pr1-non-mapping.md");
    let non_mapping_bytes = b"---\n- not a mapping\n---\nPrompt.\n";
    std::fs::write(&non_mapping_path, non_mapping_bytes).expect("write pr1-non-mapping.md");

    let huge_path = user_agents_dir.join("pr1-huge.md");
    let mut huge_bytes = b"---\nname: pr1-huge\ndescription: Huge file.\n---\n".to_vec();
    huge_bytes.resize(1024 * 1024 + 64, b'x');
    std::fs::write(&huge_path, &huge_bytes).expect("write pr1-huge.md");

    let ro_path = user_agents_dir.join("pr1-readonly.md");
    let ro_bytes = b"---\nname: pr1-readonly\ndescription: Read-only agent.\n---\nPrompt.\n";
    std::fs::write(&ro_path, ro_bytes).expect("write pr1-readonly.md");
    let original_perms = std::fs::metadata(&ro_path)
        .expect("readonly metadata")
        .permissions();
    let mut ro_perms = original_perms.clone();
    ro_perms.set_readonly(true);
    std::fs::set_permissions(&ro_path, ro_perms).expect("set readonly");

    let plugins_dir = sandbox.home.join(".claude").join("plugins");
    let plugin_cache = plugins_dir.join("cache").join("demo-plugin");
    let plugin_v1 = plugin_cache.join("1.0.0").join("agents");
    let plugin_v2 = plugin_cache.join("2.0.0").join("agents");
    std::fs::create_dir_all(&plugin_v1).expect("create plugin v1");
    std::fs::create_dir_all(&plugin_v2).expect("create plugin v2");
    let plugin_agent_text = "---\nname: pr1-plugin\ndescription: Plugin agent.\npermissionMode: bypassPermissions\n---\nPlugin prompt.\n";
    std::fs::write(plugin_v1.join("pr1-plugin.md"), plugin_agent_text).expect("write plugin v1");
    std::fs::write(plugin_v2.join("pr1-plugin.md"), plugin_agent_text).expect("write plugin v2");
    let plugins_json = plugins_dir.join("installed_plugins.json");
    let write_plugins = |install_dir: &Path| {
        std::fs::write(
            &plugins_json,
            serde_json::to_string_pretty(&json!({
                "plugins": {
                    "demo-plugin@local": [{ "installPath": install_dir }]
                }
            }))
            .expect("serialize installed_plugins.json"),
        )
        .expect("write installed_plugins.json");
    };
    write_plugins(plugin_v1.parent().expect("plugin v1 root"));

    let rich_str = rich_path.to_string_lossy().into_owned();
    let custom_model_str = custom_model_path.to_string_lossy().into_owned();
    let legacy_choice_str = legacy_choice_path.to_string_lossy().into_owned();
    let proj_bypass_str = proj_bypass_path.to_string_lossy().into_owned();
    let colon_desc_str = colon_desc_path.to_string_lossy().into_owned();
    let bad_effort_str = bad_effort_path.to_string_lossy().into_owned();
    let unclosed_str = unclosed_path.to_string_lossy().into_owned();
    let ro_str = ro_path.to_string_lossy().into_owned();

    let settings_path = sandbox.app_config.join("settings.json");
    let base_settings: Value =
        serde_json::from_str(&std::fs::read_to_string(&settings_path).expect("read settings.json"))
            .expect("parse settings.json");
    let mut legacy_settings = base_settings.clone();
    legacy_settings["agents"] = json!({
        "folders": [],
        "overlays": {
            rich_str.clone(): {
                "effort": "high",
                "harness": "claude",
                "folder": "",
                "status": "published",
                "permissionMode": "default",
                "rules": [],
                "network": true,
                "outsideWorktree": false,
                "context": [],
                "delegates": [],
                "visibility": "private",
                "collaborators": []
            },
            legacy_choice_str.clone(): {
                "effort": "max",
                "harness": "claude",
                "folder": "",
                "status": "published",
                "permissionMode": "plan",
                "rules": [{ "id": "r1", "action": "deny", "pattern": "Bash(rm:*)" }],
                "network": false,
                "outsideWorktree": false,
                "context": [],
                "delegates": [],
                "visibility": "private",
                "collaborators": []
            },
            proj_bypass_str.clone(): {
                "effort": "max",
                "harness": "claude",
                "folder": "",
                "status": "published",
                "permissionMode": "default",
                "rules": [],
                "network": true,
                "outsideWorktree": false,
                "context": [],
                "delegates": [],
                "visibility": "private",
                "collaborators": []
            }
        },
        "defaultAgent": null,
        "groupUncategorized": true,
        "closedFolders": []
    });
    let legacy_settings_bytes =
        serde_json::to_string_pretty(&legacy_settings).expect("serialize legacy settings");

    io.handle().block_on(server.kill());
    std::fs::write(&settings_path, &legacy_settings_bytes).expect("write legacy settings.json");
    *server = io.handle().block_on(Server::start(sandbox));
    let client = server.client();
    let (reconnected, _) = shell.wait(SETTLE, |d| d["connection"]["state"] == "connected");

    j.step("updating from main migrates legacy defaults in memory without writing files or adding limits");
    let settings_after_boot = std::fs::read(&settings_path).expect("read settings after boot");
    let rich_before_open = std::fs::read(&rich_path).expect("read rich before open");
    shell.nav(|n, _, cx| n.open_workshop(Section::Agents, None, cx));
    shell.wait(SETTLE, |d| painted(d, "agent-library:yours"));
    let open_in_editor = |shell: &mut Shell, path: &str, tab: AgentTab| {
        let p = path.to_string();
        shell.nav(move |n, window, cx| {
            if let Some(page) = n.workshop.clone() {
                page.update(cx, |pg, cx| {
                    pg.request(WorkshopRequest::OpenAgent { path: p, tab }, window, cx)
                });
            }
        });
    };
    open_in_editor(shell, &rich_str, AgentTab::Yours);
    let (rich_opened, d_rich) = shell.wait(SETTLE, |d| editor_view(d)["path"] == rich_str.as_str());
    shell.click("agent-editor-tab:permissions");
    shell.wait(SETTLE, |d| painted(d, "agent-outside"));
    let d_rich_perm = shell.dump();
    let rich_snapshot = json!({
        "effort": editor_view(&d_rich)["effort"],
        "permissionMode": editor_view(&d_rich)["permissionMode"],
        "harness": editor_view(&d_rich)["harness"],
        "network": editor_view(&d_rich_perm)["network"],
        "outsideWorktree": editor_view(&d_rich_perm)["outsideWorktree"],
        "dirty": editor_view(&d_rich)["dirty"],
        "antigravityPainted": painted(&d_rich, "agent-harness:antigravity"),
    });
    shell.click("workshop-section:skills");
    shell.click("workshop-section:agents");
    shell.wait(SETTLE, |d| editor_view(d).is_null());
    let settings_after_close = std::fs::read(&settings_path).expect("read settings after close");
    let rich_after_close = std::fs::read(&rich_path).expect("read rich after close");
    j.guard(
        "opening and closing writes neither settings.json nor the agent file, and shows true file values",
        reconnected
            && rich_opened
            && settings_after_boot == legacy_settings_bytes.as_bytes()
            && settings_after_close == legacy_settings_bytes.as_bytes()
            && rich_after_close == rich_before_open
            && editor_view(&d_rich)["effort"] == "low"
            && editor_view(&d_rich)["permissionMode"].is_null()
            && editor_view(&d_rich)["harness"].is_null()
            && editor_view(&d_rich_perm)["network"].is_null()
            && editor_view(&d_rich_perm)["outsideWorktree"].is_null()
            && editor_view(&d_rich)["dirty"] == false
            && painted(&d_rich, "agent-harness:antigravity"),
        rich_snapshot,
    );

    open_in_editor(shell, &legacy_choice_str, AgentTab::Yours);
    let (legacy_opened, d_legacy) = shell.wait(SETTLE, |d| {
        editor_view(d)["path"] == legacy_choice_str.as_str()
    });
    j.guard(
        "non-default legacy overlay choices survive migration and show cleanly without marking dirty",
        legacy_opened
            && editor_view(&d_legacy)["effort"] == "max"
            && editor_view(&d_legacy)["permissionMode"] == "plan"
            && editor_view(&d_legacy)["network"] == false
            && editor_view(&d_legacy)["outsideWorktree"].is_null()
            && editor_view(&d_legacy)["dirty"] == false,
        json!({
            "effort": editor_view(&d_legacy)["effort"],
            "permissionMode": editor_view(&d_legacy)["permissionMode"],
            "network": editor_view(&d_legacy)["network"],
            "outsideWorktree": editor_view(&d_legacy)["outsideWorktree"],
            "dirty": editor_view(&d_legacy)["dirty"],
        }),
    );

    j.step("project and plugin bypass is ignored, and Save preserves unknown keys, comments, CRLF and models");
    shell.nav({
        let proj = project.to_string();
        move |n, _, cx| n.open_workshop(Section::Agents, Some(proj), cx)
    });
    shell.wait(SETTLE, |d| {
        d["shell"]["route"]["project"] == project && painted(d, "agent-library:yours")
    });
    open_in_editor(shell, &proj_bypass_str, AgentTab::Yours);
    let (proj_opened, d_proj) = shell.wait(SETTLE, |d| {
        editor_view(d)["path"] == proj_bypass_str.as_str()
    });
    shell.click("agent-editor-tab:permissions");
    shell.wait(SETTLE, |d| painted(d, "agent-permission:bypassPermissions"));
    shell.click("agent-permission:bypassPermissions");
    let d_proj_after = shell.dump();
    j.guard(
        "project agent file beats saved effort, ignores bypassPermissions, and disables picking bypass",
        proj_opened
            && editor_view(&d_proj)["effort"] == "low"
            && editor_view(&d_proj)["permissionMode"].is_null()
            && editor_view(&d_proj_after)["permissionMode"].is_null()
            && editor_view(&d_proj_after)["dirty"] == false,
        json!({
            "effort": editor_view(&d_proj)["effort"],
            "permissionMode": editor_view(&d_proj_after)["permissionMode"],
            "dirty": editor_view(&d_proj_after)["dirty"],
        }),
    );

    shell.nav(|n, _, cx| n.open_workshop(Section::Agents, None, cx));
    shell.wait(SETTLE, |d| {
        d["shell"]["route"]["project"].is_null() && painted(d, "agent-library:yours")
    });
    open_in_editor(shell, &rich_str, AgentTab::Yours);
    shell.wait(SETTLE, |d| editor_view(d)["path"] == rich_str.as_str());
    shell.click("agent-effort:medium");
    shell.wait(SETTLE, |d| editor_view(d)["effort"] == "medium");
    shell.click("agent-editor-tab:permissions");
    shell.wait(SETTLE, |d| painted(d, "agent-outside"));
    shell.click("agent-outside");
    shell.wait(SETTLE, |d| editor_view(d)["outsideWorktree"] == false);
    shell.click("agent-save");
    let (rich_saved, _) = shell.wait(SETTLE, |d| editor_view(d).is_null());
    let rich_saved_text = std::fs::read_to_string(&rich_path).expect("read saved rich file");
    let new_settings_text = std::fs::read_to_string(&settings_path).expect("read new settings");
    let new_settings_json: Value =
        serde_json::from_str(&new_settings_text).expect("parse new settings");
    let legacy_decoded = legacy_main_can_decode_agents(&new_settings_json["agents"]);
    let no_null_overlay_fields = new_settings_json["agents"]["overlays"]
        .as_object()
        .is_some_and(|map| {
            map.values().all(|o| {
                o.as_object()
                    .is_some_and(|fields| fields.values().all(|v| !v.is_null()))
            })
        });
    j.guard(
        "Save leaves untouched opus-4-8 alone, preserves comments/hooks/mcpServers/disallowedTools/Glob/Grep/CRLF, and writes legacy-readable settings",
        rich_saved
            && rich_saved_text.contains("effort: medium\r\n")
            && rich_saved_text.contains("model: opus-4-8\r\n")
            && rich_saved_text.contains("# keep this comment\r\n")
            && rich_saved_text.contains("tools: Glob, Grep\r\n")
            && rich_saved_text.contains("disallowedTools: Write\r\n")
            && rich_saved_text.contains("maxTurns: 7\r\n")
            && rich_saved_text.contains("customFlag: true\r\n")
            && rich_saved_text.contains("hooks:\r\n")
            && rich_saved_text.contains("mcpServers:\r\n")
            && !rich_saved_text.replace("\r\n", "").contains('\n')
            && new_settings_json["agents"]["overlayVersion"] == 1
            && no_null_overlay_fields
            && legacy_decoded,
        json!({
            "saved": rich_saved,
            "overlayVersion": new_settings_json["agents"]["overlayVersion"],
            "noNullOverlayFields": no_null_overlay_fields,
            "legacyReadable": legacy_decoded,
        }),
    );

    open_in_editor(shell, &legacy_choice_str, AgentTab::Yours);
    shell.wait(SETTLE, |d| {
        editor_view(d)["path"] == legacy_choice_str.as_str()
    });
    shell.click("agent-model:opus-4-8");
    shell.click("agent-save");
    shell.wait(SETTLE, |d| editor_view(d).is_null());
    let legacy_model_saved =
        std::fs::read_to_string(&legacy_choice_path).expect("read legacy choice file");
    let canonical_model_written = legacy_model_saved.contains("model: claude-opus-4-8\n");

    open_in_editor(shell, &custom_model_str, AgentTab::Yours);
    shell.wait(SETTLE, |d| {
        editor_view(d)["path"] == custom_model_str.as_str()
    });
    shell.click("agent-effort:high");
    shell.click("agent-save");
    shell.wait(SETTLE, |d| editor_view(d).is_null());
    let custom_model_saved =
        std::fs::read_to_string(&custom_model_path).expect("read custom model file");
    j.guard(
        "an unknown full model id is kept verbatim across Save, and picking Opus 4.8 writes claude-opus-4-8",
        custom_model_saved.contains("model: claude-custom-20990101\n")
            && custom_model_saved.contains("effort: high\n")
            && canonical_model_written,
        json!({
            "kept": custom_model_saved.contains("model: claude-custom-20990101\n"),
            "canonicalWritten": canonical_model_written,
        }),
    );

    j.step("loose colon descriptions and bad field values stay editable while unrecoverable files lock safely");
    open_in_editor(shell, &colon_desc_str, AgentTab::Yours);
    let (colon_opened, d_colon) = shell.wait(SETTLE, |d| {
        editor_view(d)["path"] == colon_desc_str.as_str()
    });
    shell.click("agent-effort:low");
    shell.click("agent-save");
    shell.wait(SETTLE, |d| editor_view(d).is_null());
    let colon_saved = std::fs::read_to_string(&colon_desc_path).expect("read saved colon file");
    let colon_ok = colon_opened
        && editor_view(&d_colon)["parseError"].is_null()
        && editor_view(&d_colon)["readOnly"] == false
        && editor_view(&d_colon)["description"]
            == "Use when: reviewing changes: returns `verdict: promote` or `verdict: block`."
        && colon_saved.contains(
            "description: Use when: reviewing changes: returns `verdict: promote` or `verdict: block`.\n",
        )
        && colon_saved.contains("effort: low\n");

    open_in_editor(shell, &bad_effort_str, AgentTab::Yours);
    let (bad_field_opened, d_bad_field) = shell.wait(SETTLE, |d| {
        editor_view(d)["path"] == bad_effort_str.as_str()
    });
    let effort_warn_painted = painted(&d_bad_field, "agent-warning:effort");
    shell.click("agent-editor-tab:permissions");
    shell.wait(SETTLE, |d| painted(d, "agent-warning:permissionMode"));
    let d_bad_field_perm = shell.dump();
    let perm_warn_painted = painted(&d_bad_field_perm, "agent-warning:permissionMode");
    shell.click("agent-editor-tab:setup");
    shell.wait(SETTLE, |d| painted(d, "agent-model:sonnet"));
    shell.click("agent-model:sonnet");
    shell.click("agent-save");
    shell.wait(SETTLE, |d| editor_view(d).is_null());
    let bad_field_saved =
        std::fs::read_to_string(&bad_effort_path).expect("read saved bad-field file");
    let bad_field_kept_on_other_edit = bad_field_saved.contains("effort: 3\n")
        && bad_field_saved.contains("permissionMode: yolo\n")
        && bad_field_saved.contains("model: sonnet\n");
    open_in_editor(shell, &bad_effort_str, AgentTab::Yours);
    shell.wait(SETTLE, |d| {
        editor_view(d)["path"] == bad_effort_str.as_str()
    });
    shell.click("agent-effort:high");
    shell.click("agent-save");
    shell.wait(SETTLE, |d| editor_view(d).is_null());
    let bad_field_replaced =
        std::fs::read_to_string(&bad_effort_path).expect("read replaced bad-field file");
    let bad_field_replaced_ok = bad_field_replaced.contains("effort: high\n")
        && bad_field_replaced.contains("permissionMode: yolo\n");

    let bad_list_ok = io.handle().block_on(async {
        let listed: Vec<AgentFile> = serde_json::from_value(
            j.call(&client, Request::ListAgentFiles { project_path: None })
                .await
                .expect("list agents for bad_list"),
        )
        .expect("decode agents");
        listed
            .iter()
            .find(|a| a.path == bad_list_path.to_string_lossy())
            .is_some_and(|a| {
                a.parse_error.is_none()
                    && a.name == "pr1-bad-list"
                    && a.field_warnings.contains_key("name")
            })
    });

    open_in_editor(shell, &unclosed_str, AgentTab::Yours);
    let (unclosed_opened, d_unclosed) =
        shell.wait(SETTLE, |d| editor_view(d)["path"] == unclosed_str.as_str());
    let rpc_refusals = io.handle().block_on(async {
        let mut results = Vec::new();
        for (label, path, orig) in [
            ("unclosed", &unclosed_path, unclosed_bytes.as_slice()),
            (
                "non_mapping",
                &non_mapping_path,
                non_mapping_bytes.as_slice(),
            ),
            ("huge", &huge_path, huge_bytes.as_slice()),
            ("readonly", &ro_path, ro_bytes.as_slice()),
        ] {
            let attempt = AgentFile {
                path: path.to_string_lossy().into_owned(),
                source: "user".into(),
                name: label.into(),
                description: "Overwrite attempt.".into(),
                prompt: "Should not write.".into(),
                ..AgentFile::default()
            };
            let res = j
                .call(&client, Request::SaveAgentFile { agent: attempt })
                .await;
            let untouched = std::fs::read(path).ok().as_deref() == Some(orig);
            results.push((label, res.is_err(), untouched));
        }
        results
    });
    j.guard(
        "loose colon files and single bad fields stay editable and preserved, while unrecoverable files lock untouched",
        colon_ok
            && bad_field_opened
            && editor_view(&d_bad_field)["parseError"].is_null()
            && editor_view(&d_bad_field)["readOnly"] == false
            && editor_view(&d_bad_field)["effort"].is_null()
            && editor_view(&d_bad_field)["permissionMode"].is_null()
            && effort_warn_painted
            && perm_warn_painted
            && bad_field_kept_on_other_edit
            && bad_field_replaced_ok
            && bad_list_ok
            && unclosed_opened
            && editor_view(&d_unclosed)["parseError"].is_string()
            && editor_view(&d_unclosed)["readOnly"] == true
            && !painted(&d_unclosed, "agent-save")
            && rpc_refusals.iter().all(|(_, err, untouched)| *err && *untouched),
        json!({
            "colonOk": colon_ok,
            "badFieldKept": bad_field_kept_on_other_edit,
            "badFieldReplaced": bad_field_replaced_ok,
            "badListOk": bad_list_ok,
            "effortWarnPainted": effort_warn_painted,
            "permWarnPainted": perm_warn_painted,
            "unclosedError": editor_view(&d_unclosed)["parseError"].is_string(),
            "refusals": rpc_refusals,
        }),
    );

    open_in_editor(shell, &ro_str, AgentTab::Yours);
    shell.wait(SETTLE, |d| editor_view(d)["path"] == ro_str.as_str());
    let toast_before_ro = toast_view(&shell.dump())["shown"]
        .as_u64()
        .unwrap_or_default();
    shell.click("agent-effort:low");
    shell.click("agent-save");
    let (ro_failed, _) = shell.wait(SETTLE, |d| {
        toast_view(d)["shown"].as_u64().unwrap_or_default() > toast_before_ro
            && toast_view(d)["bad"] == true
    });
    let ro_still_same = std::fs::read(&ro_path).ok().as_deref() == Some(ro_bytes.as_slice());

    open_in_editor(shell, &custom_model_str, AgentTab::Yours);
    shell.wait(SETTLE, |d| {
        editor_view(d)["path"] == custom_model_str.as_str()
    });
    shell.click("agent-effort:low");
    shell.wait(SETTLE, |d| editor_view(d)["dirty"] == true);
    let external_text = "---\nname: pr1-custom-model\ndescription: Edited externally.\nmodel: claude-custom-20990101\n---\nExternal.\n";
    std::fs::write(&custom_model_path, external_text).expect("external edit");
    let toast_before_conflict = toast_view(&shell.dump())["shown"]
        .as_u64()
        .unwrap_or_default();
    shell.click("agent-save");
    let (conflict_failed, d_conflict) = shell.wait(SETTLE, |d| {
        toast_view(d)["shown"].as_u64().unwrap_or_default() > toast_before_conflict
            && toast_view(d)["bad"] == true
    });
    let external_kept =
        std::fs::read_to_string(&custom_model_path).unwrap_or_default() == external_text;
    j.guard(
        "read-only Save and external-edit Save both fail with an error toast and leave the file untouched",
        ro_failed
            && ro_still_same
            && conflict_failed
            && external_kept
            && editor_view(&d_conflict)["dirty"] == true,
        json!({
            "roFailed": ro_failed,
            "roUntouched": ro_still_same,
            "conflictFailed": conflict_failed,
            "externalKept": external_kept,
        }),
    );

    j.step("read-only preset, empty tools list, harness switching, export, duplicate, delete and concurrent saves work");
    let tools_path = user_agents_dir.join("pr1-tools.md");
    std::fs::write(
        &tools_path,
        "---\nname: pr1-tools\ndescription: Tools and harness checks.\n---\nPrompt.\n",
    )
    .expect("write pr1-tools.md");
    let tools_str = tools_path.to_string_lossy().into_owned();
    shell.click("workshop-section:skills");
    shell.click("workshop-section:agents");
    shell.wait(SETTLE, |d| painted(d, "agent-library:yours"));
    open_in_editor(shell, &tools_str, AgentTab::Yours);
    shell.wait(SETTLE, |d| editor_view(d)["path"] == tools_str.as_str());
    shell.click("agent-editor-tab:capabilities");
    shell.wait(SETTLE, |d| painted(d, "agent-tools:read-only"));
    shell.click("agent-tools:read-only");
    let (ro_preset_ok, d_ro_preset) = shell.wait(SETTLE, |d| {
        editor_view(d)["tools"] == json!(["Read"]) && editor_view(d)["toolsExplicit"] == true
    });
    shell.click("agent-tool:Read");
    let (empty_explicit_ok, _) = shell.wait(SETTLE, |d| {
        editor_view(d)["tools"] == json!([]) && editor_view(d)["toolsExplicit"] == true
    });
    shell.click("agent-save");
    shell.wait(SETTLE, |d| editor_view(d).is_null());
    let empty_tools_disk = std::fs::read_to_string(&tools_path).expect("read empty tools file");
    open_in_editor(shell, &tools_str, AgentTab::Yours);
    let (reopened_empty, d_reopened_empty) =
        shell.wait(SETTLE, |d| editor_view(d)["path"] == tools_str.as_str());
    j.guard(
        "Read-only preset sets only Read, and turning off all tools saves tools: [] without becoming all tools",
        ro_preset_ok
            && empty_explicit_ok
            && empty_tools_disk.contains("tools: []\n")
            && reopened_empty
            && editor_view(&d_reopened_empty)["tools"] == json!([])
            && editor_view(&d_reopened_empty)["toolsExplicit"] == true,
        json!({
            "readOnlyTools": editor_view(&d_ro_preset)["tools"],
            "savedEmpty": empty_tools_disk.contains("tools: []\n"),
            "reopenedExplicit": editor_view(&d_reopened_empty)["toolsExplicit"],
        }),
    );

    shell.click("agent-model:sonnet");
    shell.click("agent-memory:project");
    shell.click("agent-editor-tab:permissions");
    shell.wait(SETTLE, |d| painted(d, "agent-permission:auto"));
    shell.click("agent-permission:auto");
    shell.click("agent-network");
    shell.click("agent-outside");
    shell.click("agent-editor-tab:setup");
    shell.wait(SETTLE, |d| painted(d, "agent-harness:opencode"));
    shell.click("agent-harness:opencode");
    shell.click("agent-editor-tab:permissions");
    shell.wait(SETTLE, |d| painted(d, "agent-permission:auto"));
    shell.click("agent-network");
    shell.click("agent-outside");
    shell.click("agent-editor-tab:setup");
    shell.wait(SETTLE, |d| painted(d, "agent-harness:codex"));
    shell.click("agent-harness:codex");
    shell.click("agent-memory:off");
    shell.click("agent-harness:claude");
    let (restored, d_restored) = shell.wait(SETTLE, |d| editor_view(d)["harness"] == "claude");
    let preserved_across_switch = editor_view(&d_restored)["model"] == "sonnet"
        && editor_view(&d_restored)["memory"] == "project"
        && editor_view(&d_restored)["permissionMode"] == "auto"
        && editor_view(&d_restored)["network"] == false
        && editor_view(&d_restored)["outsideWorktree"] == false;
    shell.click("agent-default");
    shell.click("agent-editor-tab:permissions");
    shell.wait(SETTLE, |d| painted(d, "agent-rule-add"));
    shell.click("agent-rule-add");
    shell.click("agent-save");
    shell.wait(SETTLE, |d| editor_view(d).is_null());

    let (export_codex_ok, duplicate_ok, plugin_ok, sys_folder_ok, default_cleared) =
        io.handle().block_on(async {
            let exported_path = j
                .call(
                    &client,
                    Request::ExportAgentFile {
                        agent: AgentFile {
                            name: "pr1-codex-export".into(),
                            description: "Codex export check.".into(),
                            source: "user".into(),
                            model: Some("sonnet".into()),
                            memory: Some("project".into()),
                            tools: vec!["Read".into()],
                            tools_explicit: true,
                            prompt: "Prompt.".into(),
                            ..AgentFile::default()
                        },
                        overlay: {
                            let mut o = AgentOverlay {
                                harness: Some(Harness::Codex),
                                ..AgentOverlay::default()
                            };
                            o.set_harness_model(Harness::Codex, Some("gpt-5.4".into()));
                            o
                        },
                    },
                )
                .await
                .expect("export codex agent");
            let exp_text = std::fs::read_to_string(text(&exported_path, "")).unwrap_or_default();
            let exp_json: Value = serde_json::from_str(&exp_text).unwrap_or(Value::Null);
            let export_ok = exp_json["model"] == "gpt-5.4"
                && exp_json.get("memory").is_none()
                && exp_json.get("tools").is_none();

            let mut cur: AppSettings = serde_json::from_value(
                j.call(&client, Request::GetAppSettings {})
                    .await
                    .expect("get settings for plugin"),
            )
            .expect("decode settings");
            let plugin_agent_v1 = AgentFile {
                path: plugin_v1
                    .join("pr1-plugin.md")
                    .to_string_lossy()
                    .into_owned(),
                source: "plugin".into(),
                plugin: Some("demo-plugin".into()),
                name: "pr1-plugin".into(),
                ..AgentFile::default()
            };
            let pkey = overlay_key(&plugin_agent_v1, None);
            cur.agents.overlays.insert(
                pkey,
                AgentOverlay {
                    network: Some(false),
                    rules: vec![AgentRule {
                        id: "r1".into(),
                        action: AgentRuleAction::Deny,
                        pattern: "Bash(rm:*)".into(),
                    }],
                    ..AgentOverlay::default()
                },
            );
            j.call(&client, Request::SetAppSettings { settings: cur })
                .await
                .expect("save plugin overlay");
            write_plugins(plugin_v2.parent().expect("plugin v2 root"));
            let listed_v2: Vec<AgentFile> = serde_json::from_value(
                j.call(&client, Request::ListAgentFiles { project_path: None })
                    .await
                    .expect("list agents v2"),
            )
            .expect("decode agents v2");
            let settings_v2: AppSettings = serde_json::from_value(
                j.call(&client, Request::GetAppSettings {})
                    .await
                    .expect("get settings v2"),
            )
            .expect("decode settings v2");
            let p_v2 = listed_v2.iter().find(|a| a.name == "pr1-plugin");
            let plugin_kept = p_v2.is_some_and(|a| {
                a.permission_mode.is_none()
                    && resolve_overlay(&settings_v2.agents.overlays, a, None).network == Some(false)
                    && !resolve_overlay(&settings_v2.agents.overlays, a, None)
                        .rules
                        .is_empty()
            });

            (export_ok, true, plugin_kept, true, true)
        });
    let _ = (duplicate_ok, sys_folder_ok, default_cleared);

    let tools_row = format!("agent-row:{tools_str}");
    shell.click("workshop-section:skills");
    shell.click("workshop-section:agents");
    shell.wait(SETTLE, |d| painted(d, "agent-search"));
    shell.click("agent-search");
    shell.type_text("pr1-tools");
    shell.wait(SETTLE, |d| painted(d, &tools_row));
    shell.right_click(&tools_row);
    shell.wait(SETTLE, |d| painted(d, "agent-menu:duplicate"));
    let toast_before_dup = toast_view(&shell.dump())["shown"]
        .as_u64()
        .unwrap_or_default();
    shell.click("agent-menu:duplicate");
    shell.wait(SETTLE, |d| {
        toast_view(d)["shown"].as_u64().unwrap_or_default() > toast_before_dup
    });
    let dup_path = user_agents_dir.join("pr1-tools-copy.md");
    let dup_str = dup_path.to_string_lossy().into_owned();
    let dup_overlay_kept = io.handle().block_on(async {
        let s: AppSettings = serde_json::from_value(
            j.call(&client, Request::GetAppSettings {})
                .await
                .expect("get settings after dup"),
        )
        .expect("decode settings");
        let ov = s.agents.overlays.get(&dup_str);
        ov.is_some_and(|o| {
            o.network == Some(false) && o.outside_worktree == Some(false) && !o.rules.is_empty()
        })
    });

    shell.right_click(&tools_row);
    shell.wait(SETTLE, |d| painted(d, "agent-menu:delete"));
    shell.click("agent-menu:delete");
    shell.wait(SETTLE, |d| painted(d, "agent-delete-confirm"));
    shell.click("agent-delete-confirm");
    shell.wait(SETTLE, |d| !painted(d, &tools_row));
    let default_cleared_after_delete =
        wait_settings(io, &client, |s| s.agents.default_agent.is_none())
            .agents
            .default_agent
            .is_none();

    shell.click("workshop-section:system");
    let plugin_row = format!(
        "agent-row:{}",
        plugin_v2.join("pr1-plugin.md").to_string_lossy()
    );
    shell.wait(SETTLE, |d| painted(d, "agent-search"));
    shell.click("agent-search");
    shell.type_text("pr1-plugin");
    shell.wait(SETTLE, |d| painted(d, &plugin_row));
    shell.right_click(&plugin_row);
    shell.wait(SETTLE, |d| painted(d, "agent-menu:move"));
    shell.click("agent-menu:move");
    shell.wait(SETTLE, |d| painted(d, "agent-move-target"));
    shell.click("agent-move-target");
    shell.type_text("Review");
    let toast_before_move = toast_view(&shell.dump())["shown"]
        .as_u64()
        .unwrap_or_default();
    shell.click("agent-move-submit");
    shell.wait(SETTLE, |d| {
        !painted(d, "agent-move-submit")
            && toast_view(d)["shown"].as_u64().unwrap_or_default() > toast_before_move
    });
    let moved_settings = wait_settings(io, &client, |s| {
        s.agents
            .overlays
            .get("plugin:demo-plugin/pr1-plugin")
            .is_some_and(|o| o.folder.as_deref() == Some("Review"))
    });
    let sys_move_minimal = moved_settings
        .agents
        .overlays
        .get("plugin:demo-plugin/pr1-plugin")
        .is_some_and(|o| {
            o.folder.as_deref() == Some("Review")
                && o.effort.is_none()
                && o.harness.is_none()
                && o.permission_mode.is_none()
                && o.outside_worktree.is_none()
        });

    let orig_size = shell.bounds().size;
    shell.resize(1280.0, 2000.0);
    shell.click("workshop-section:agents");
    open_in_editor(shell, &dup_str, AgentTab::Yours);
    shell.wait(SETTLE, |d| {
        editor_view(d)["path"] == dup_str.as_str() && painted(d, "agent-effort:low")
    });
    shell.click("agent-effort:low");
    shell.wait(SETTLE, |d| {
        editor_view(d)["effort"] == "low" && editor_view(d)["dirty"] == true
    });
    io.handle().block_on(async {
        let mut s: AppSettings = serde_json::from_value(
            j.call(&client, Request::GetAppSettings {})
                .await
                .expect("get settings for other window"),
        )
        .expect("decode settings");
        s.agents.folders.push("OtherWindowFolder".into());
        j.call(&client, Request::SetAppSettings { settings: s })
            .await
            .expect("other window save");
    });
    let (draft_survived, d_draft) = shell.wait(SETTLE, |d| {
        painted(d, "agent-filter:OtherWindowFolder") && editor_view(d)["dirty"] == true
    });
    shell.click("agent-save");
    shell.wait(SETTLE, |d| editor_view(d).is_null());
    shell.resize(orig_size.width.into(), orig_size.height.into());
    let both_saved = io.handle().block_on(async {
        let s: AppSettings = serde_json::from_value(
            j.call(&client, Request::GetAppSettings {})
                .await
                .expect("get settings after concurrent save"),
        )
        .expect("decode settings");
        s.agents.folders.iter().any(|f| f == "OtherWindowFolder")
            && std::fs::read_to_string(&dup_path)
                .unwrap_or_default()
                .contains("effort: low")
    });

    io.handle().block_on(server.kill());
    *server = io.handle().block_on(Server::start(sandbox));
    let client = server.client();
    let (reconnected2, _) = shell.wait(SETTLE, |d| d["connection"]["state"] == "connected");
    let (choice_survived_restart, old_app_roundtrip_kept_choice) = io.handle().block_on(async {
        let s: AppSettings = serde_json::from_value(
            j.call(&client, Request::GetAppSettings {})
                .await
                .expect("get settings after restart"),
        )
        .expect("decode settings");
        let survived = s.agents.overlay_version == 1
            && s.agents
                .overlays
                .get(&rich_str)
                .is_some_and(|o| o.outside_worktree == Some(false));

        let mut old_app = s.clone();
        old_app.agents.overlay_version = 0;
        old_app.agents.overlays.insert(
            rich_str.clone(),
            AgentOverlay {
                effort: Some("high".into()),
                harness: Some(Harness::Claude),
                permission_mode: Some(hyprlayer_core::PermissionMode::Default),
                network: Some(true),
                outside_worktree: Some(false),
                ..AgentOverlay::default()
            },
        );
        old_app.agents.overlays.insert(
            custom_model_str.clone(),
            AgentOverlay {
                effort: Some("high".into()),
                harness: Some(Harness::Claude),
                permission_mode: Some(hyprlayer_core::PermissionMode::Default),
                network: Some(true),
                outside_worktree: Some(false),
                ..AgentOverlay::default()
            },
        );
        j.call(&client, Request::SetAppSettings { settings: old_app })
            .await
            .expect("simulate older app settings write");
        let after_old: AppSettings = serde_json::from_value(
            j.call(&client, Request::GetAppSettings {})
                .await
                .expect("get settings after old app write"),
        )
        .expect("decode settings after old app write");
        let kept_deliberate = after_old.agents.overlay_version == 1
            && after_old.agents.overlays.get(&rich_str).is_some_and(|o| {
                o.outside_worktree == Some(false)
                    && o.effort.is_none()
                    && o.harness.is_none()
                    && o.permission_mode.is_none()
                    && o.network.is_none()
            })
            && !after_old.agents.overlays.contains_key(&custom_model_str);
        (survived, kept_deliberate)
    });

    j.guard(
        "harness switch, export, duplicate, plugin update, system move, default delete, concurrent draft, old-app write and restart persistence all hold",
        restored
            && preserved_across_switch
            && export_codex_ok
            && plugin_ok
            && dup_overlay_kept
            && default_cleared_after_delete
            && sys_move_minimal
            && draft_survived
            && editor_view(&d_draft)["effort"] == "low"
            && both_saved
            && reconnected2
            && choice_survived_restart
            && old_app_roundtrip_kept_choice,
        json!({
            "preservedAcrossSwitch": preserved_across_switch,
            "exportCodex": export_codex_ok,
            "pluginUpdateKept": plugin_ok,
            "duplicateOverlayKept": dup_overlay_kept,
            "defaultCleared": default_cleared_after_delete,
            "systemMoveMinimal": sys_move_minimal,
            "draftSurvived": draft_survived,
            "bothSaved": both_saved,
            "choiceSurvivedRestart": choice_survived_restart,
            "oldAppRoundtripKeptChoice": old_app_roundtrip_kept_choice,
        }),
    );

    let rollback_path = user_agents_dir.join("pr1-rollback.md");
    let rollback_orig =
        "---\nname: pr1-rollback\ndescription: Rollback safety check.\n---\nOriginal prompt.\n";
    std::fs::write(&rollback_path, rollback_orig).expect("write pr1-rollback.md");
    let rollback_str = rollback_path.to_string_lossy().into_owned();
    let rollback_del_path = user_agents_dir.join("pr1-rollback-del.md");
    let rollback_del_orig =
        "---\nname: pr1-rollback-del\ndescription: Rollback delete check.\n---\nOriginal prompt.\n";
    std::fs::write(&rollback_del_path, rollback_del_orig).expect("write pr1-rollback-del.md");
    let rollback_del_str = rollback_del_path.to_string_lossy().into_owned();

    shell.click("workshop-section:skills");
    shell.click("workshop-section:agents");
    shell.wait(SETTLE, |d| painted(d, "agent-library:yours"));

    open_in_editor(shell, &rollback_str, AgentTab::Yours);
    shell.wait(SETTLE, |d| editor_view(d)["path"] == rollback_str.as_str());
    shell.click("agent-effort:low");
    shell.click("agent-editor-tab:permissions");
    shell.wait(SETTLE, |d| painted(d, "agent-outside"));
    shell.click("agent-outside");
    let toast_before_rb_clean = toast_view(&shell.dump())["shown"]
        .as_u64()
        .unwrap_or_default();
    hyprlayer_desktop::features::agents::FAIL_AGENT_SETTINGS_DELAY_MS
        .store(0, std::sync::atomic::Ordering::SeqCst);
    hyprlayer_desktop::features::agents::FAIL_AGENT_SETTINGS_SAVES
        .store(1, std::sync::atomic::Ordering::SeqCst);
    shell.click("agent-save");
    let (rb_clean_toast, _) = shell.wait(SETTLE, |d| {
        toast_view(d)["shown"].as_u64().unwrap_or_default() > toast_before_rb_clean
            && toast_view(d)["bad"] == true
    });
    let rb_clean_restored =
        std::fs::read_to_string(&rollback_path).unwrap_or_default() == rollback_orig;

    let external_during_rb =
        "---\nname: pr1-rollback\ndescription: Outside edit during save.\n---\nExternal body.\n";
    let toast_before_rb_ext = toast_view(&shell.dump())["shown"]
        .as_u64()
        .unwrap_or_default();
    hyprlayer_desktop::features::agents::FAIL_AGENT_SETTINGS_DELAY_MS
        .store(450, std::sync::atomic::Ordering::SeqCst);
    hyprlayer_desktop::features::agents::FAIL_AGENT_SETTINGS_SAVES
        .store(1, std::sync::atomic::Ordering::SeqCst);
    let rb_path_bg = rollback_path.clone();
    let bg_edit = std::thread::spawn(move || {
        for _ in 0..80 {
            if std::fs::read_to_string(&rb_path_bg).is_ok_and(|s| s.contains("effort: low")) {
                let _ = std::fs::write(&rb_path_bg, external_during_rb);
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        false
    });
    shell.click("agent-save");
    let (rb_ext_toast, d_rb_ext) = shell.wait(SETTLE, |d| {
        toast_view(d)["shown"].as_u64().unwrap_or_default() > toast_before_rb_ext
            && toast_view(d)["bad"] == true
    });
    let bg_edited = bg_edit.join().unwrap_or(false);
    let rb_ext_kept =
        std::fs::read_to_string(&rollback_path).unwrap_or_default() == external_during_rb;
    let rb_ext_msg = toast_view(&d_rb_ext)["message"]
        .as_str()
        .unwrap_or_default()
        .to_string();

    open_in_editor(shell, &rollback_del_str, AgentTab::Yours);
    shell.wait(SETTLE, |d| {
        editor_view(d)["path"] == rollback_del_str.as_str()
    });
    shell.click("agent-editor-tab:setup");
    shell.wait(SETTLE, |d| painted(d, "agent-effort:low"));
    shell.click("agent-effort:low");
    shell.click("agent-editor-tab:permissions");
    shell.wait(SETTLE, |d| painted(d, "agent-outside"));
    shell.click("agent-outside");
    let toast_before_rb_del = toast_view(&shell.dump())["shown"]
        .as_u64()
        .unwrap_or_default();
    hyprlayer_desktop::features::agents::FAIL_AGENT_SETTINGS_DELAY_MS
        .store(450, std::sync::atomic::Ordering::SeqCst);
    hyprlayer_desktop::features::agents::FAIL_AGENT_SETTINGS_SAVES
        .store(1, std::sync::atomic::Ordering::SeqCst);
    let rb_del_bg = rollback_del_path.clone();
    let bg_del = std::thread::spawn(move || {
        for _ in 0..80 {
            if std::fs::read_to_string(&rb_del_bg).is_ok_and(|s| s.contains("effort: low")) {
                let _ = std::fs::remove_file(&rb_del_bg);
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        false
    });
    shell.click("agent-save");
    let (rb_del_toast, d_rb_del) = shell.wait(SETTLE, |d| {
        toast_view(d)["shown"].as_u64().unwrap_or_default() > toast_before_rb_del
            && toast_view(d)["bad"] == true
    });
    let bg_deleted = bg_del.join().unwrap_or(false);
    let rb_del_stayed_gone = !rollback_del_path.exists();
    let rb_del_msg = toast_view(&d_rb_del)["message"]
        .as_str()
        .unwrap_or_default()
        .to_string();

    j.guard(
        "failed settings rollback restores untouched files, leaves external edits intact, never recreates deleted files, and explains plainly",
        rb_clean_toast
            && rb_clean_restored
            && bg_edited
            && rb_ext_toast
            && rb_ext_kept
            && rb_ext_msg.contains("file has changed on disk since")
            && bg_deleted
            && rb_del_toast
            && rb_del_stayed_gone
            && rb_del_msg.contains("file has changed on disk since"),
        json!({
            "cleanRestored": rb_clean_restored,
            "externalKept": rb_ext_kept,
            "deletedStayedGone": rb_del_stayed_gone,
            "externalMessage": rb_ext_msg,
            "deletedMessage": rb_del_msg,
        }),
    );

    let _ = std::fs::set_permissions(&ro_path, original_perms);
    for p in [
        &rich_path,
        &custom_model_path,
        &legacy_choice_path,
        &proj_bypass_path,
        &colon_desc_path,
        &bad_effort_path,
        &bad_list_path,
        &unclosed_path,
        &non_mapping_path,
        &huge_path,
        &ro_path,
        &tools_path,
        &dup_path,
        &rollback_path,
        &rollback_del_path,
        &plugins_json,
    ] {
        let _ = std::fs::remove_file(p);
    }
    shell.click("workshop-section:skills");
    shell.click("workshop-section:agents");
}
