//! The Workshop's agent library against the real server: a new agent in Global and in a project,
//! an edit, a plugin's System agent saved as a copy and reset, a row menu's Duplicate, Set as
//! default and Move to folder, a delete behind its confirm, and Save with the server gone. Each write is checked on disk and in `list_agent_files`.
//! Needs `--features gpui`.

use std::path::{Path, PathBuf};
use std::time::Duration;

use gpui::AssetSource as _;
use hyprlayer_core::agents::AgentFile;
use hyprlayer_core::settings::AppSettings;
use hyprlayer_desktop::features::workshop::Section;
use hyprlayer_desktop::io::Io;
use hyprlayer_e2e::desktop::{mac, painted, Shell};
use hyprlayer_e2e::flows::onboard_and_import;
use hyprlayer_e2e::{json, Journey, Request, Sandbox, Server, Value};
use hyprlayer_server::client::RpcClient;
use hyprlayer_ui::icon::{Assets, Key};
use hyprlayer_ui::track::Tracker;

const SETTLE: Duration = Duration::from_secs(30);

const SHIPPED: &str = "---\nname: e2e-shipped\ndescription: Ships with the e2e kit, during the validate stage.\n---\nYou verify the shipped way.\n";

fn library(dump: &Value) -> &Value {
    &dump["shell"]["workshop"]["view"]
}

fn editor(dump: &Value) -> &Value {
    &library(dump)["editor"]
}

fn toast(dump: &Value) -> &Value {
    &dump["shell"]["workshop"]["toast"]
}

fn select_all() -> &'static str {
    if mac() {
        "cmd-a"
    } else {
        "ctrl-a"
    }
}

/// Clicks the field, then replaces whatever it holds with `text`.
fn fill(shell: &mut Shell, id: &str, text: &str) -> bool {
    let clicked = shell.click(id);
    shell.key(select_all());
    shell.key("backspace");
    shell.type_text(text);
    clicked
}

fn list(io: &Io, j: &mut Journey, client: &RpcClient, project: Option<String>) -> Vec<AgentFile> {
    io.handle().block_on(async {
        let agents = j
            .call(
                client,
                Request::ListAgentFiles {
                    project_path: project,
                },
            )
            .await
            .expect("list_agent_files");
        serde_json::from_value(agents).expect("decode the agent files")
    })
}

fn named<'a>(agents: &'a [AgentFile], name: &str) -> Option<&'a AgentFile> {
    agents.iter().find(|a| a.name == name)
}

fn settings(io: &Io, j: &mut Journey, client: &RpcClient) -> AppSettings {
    io.handle().block_on(async {
        let current = j
            .call(client, Request::GetAppSettings {})
            .await
            .expect("get_app_settings");
        serde_json::from_value(current).expect("decode the settings")
    })
}

fn read(path: &Path) -> Option<String> {
    std::fs::read_to_string(path).ok()
}

/// Which toast is up, so a wait never mistakes the last action's toast for this one's.
fn shown(dump: &Value) -> u64 {
    toast(dump)["shown"].as_u64().unwrap_or_default()
}

fn wait_toast(shell: &mut Shell, after: u64, title: &str, message: &str) -> (bool, Value) {
    shell.wait(SETTLE, |d| {
        shown(d) > after
            && toast(d)["title"] == title
            && toast(d)["message"].as_str() == Some(message)
    })
}

#[test]
fn gpui_agents() {
    let io = Io::start();
    let sandbox = Sandbox::new();
    let mut j = Journey::new("gpui_agents", &sandbox);
    let kit = sandbox.root.join("plugins").join("e2e-kit");
    std::fs::create_dir_all(kit.join("agents")).expect("create the plugin's agents dir");
    let shipped_path = kit.join("agents").join("e2e-shipped.md");
    std::fs::write(&shipped_path, SHIPPED).expect("write the shipped agent");
    let plugins = sandbox.home.join(".claude").join("plugins");
    std::fs::create_dir_all(&plugins).expect("create the plugins dir");
    std::fs::write(
        plugins.join("installed_plugins.json"),
        serde_json::to_vec_pretty(&json!({
            "plugins": { "e2e-kit@local": [{ "installPath": kit }] }
        }))
        .expect("encode installed_plugins.json"),
    )
    .expect("write installed_plugins.json");
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let mut server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    let project = io
        .handle()
        .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));
    let mut shell = Shell::open(&io, &sandbox);
    let project_row = format!("projects:{project}");
    let (connected, _) = shell.wait(SETTLE, |d| {
        d["connection"]["state"] == "connected" && painted(d, &project_row)
    });
    shell.nav(|n, _, cx| n.open_workshop(Section::Agents, None, cx));
    let (opened, _) = shell.wait(SETTLE, |d| {
        painted(d, "agent-library:yours") && painted(d, "agent-new")
    });

    j.step("a new agent in Global saves to the home library with what was typed and picked");
    let folder_open = Key::FolderOpen
        .asset_path()
        .is_none_or(|path| matches!(Assets.load(&path), Ok(Some(_))));
    shell.click("agent-new");
    let (blank, _) = shell.wait(SETTLE, |d| {
        library(d)["selected"] == "new" && painted(d, "agent-field:name")
    });
    shell.click("agent-field:name");
    shell.type_text("e2e-scoped");
    shell.click("agent-field:description");
    shell.type_text("Checks the e2e scope.");
    shell.click("agent-model:haiku");
    shell.click("agent-effort:low");
    shell.click("agent-editor-tab:prompt");
    shell.wait(SETTLE, |d| painted(d, "agent-field:prompt"));
    shell.click("agent-field:prompt");
    shell.type_text("You check scopes.");
    shell.click("agent-editor-tab:capabilities");
    shell.wait(SETTLE, |d| painted(d, "agent-tool:Bash"));
    shell.click("agent-tool:Bash");
    let (typed, d) = shell.wait(SETTLE, |d| {
        editor(d)["name"] == "e2e-scoped"
            && editor(d)["description"] == "Checks the e2e scope."
            && editor(d)["model"] == "haiku"
            && editor(d)["dirty"] == true
    });
    let before_save = editor(&d).clone();
    let after = shown(&d);
    let saved = shell.click("agent-save");
    let (toasted, d) = wait_toast(&mut shell, after, "Agents", "“e2e-scoped” saved");
    let global = list(&io, &mut j, &client, None);
    let mine = named(&global, "e2e-scoped").cloned();
    let home_path = mine.as_ref().map(|a| a.path.clone()).unwrap_or_default();
    j.alias(&home_path, "$HOME_AGENT");
    let file = read(Path::new(&home_path));
    let overlay = settings(&io, &mut j, &client)
        .agents
        .overlays
        .get(&home_path)
        .cloned();
    j.guard(
        "the editor opens blank, and typing and picking land in the draft before Save",
        connected && opened && blank && typed && folder_open,
        json!({ "editor": before_save, "folderOpenIcon": folder_open }),
    );
    j.guard(
        "Save writes ~/.claude/agents/e2e-scoped.md, named by its stem, with the description, model, tools and prompt",
        saved
            && toasted
            && library(&d)["selected"].is_null()
            && home_path.ends_with("e2e-scoped.md")
            && file.as_deref().is_some_and(|f| {
                f.contains("description: Checks the e2e scope.")
                    && f.contains("model: haiku")
                    && f.contains("tools: Read, Write, Edit, Glob, Grep")
                    && !f.contains("Bash")
                    && f.contains("You check scopes.")
            }),
        json!({ "file": file, "toast": toast(&d) }),
    );
    j.guard(
        "the server lists it as yours, in the home library, and its effort lives in the overlay",
        mine.as_ref()
            .is_some_and(|a| a.source == "user" && !a.managed && a.model.as_deref() == Some("haiku"))
            && overlay.as_ref().is_some_and(|o| o.effort == "low"),
        json!({
            "listed": mine.as_ref().map(|a| json!({ "path": a.path, "source": a.source, "managed": a.managed })),
            "effort": overlay.map(|o| o.effort),
        }),
    );

    j.step("the same name in a project is its own file, and each scope shows its own row");
    let scope_item = format!("workshop-scope:{project}");
    shell.click("workshop-scope");
    shell.wait(SETTLE, |d| painted(d, &scope_item));
    shell.click(&scope_item);
    shell.wait(SETTLE, |d| {
        library(d)["project"] == project.as_str() && painted(d, "agent-new")
    });
    shell.click("agent-new");
    shell.wait(SETTLE, |d| library(d)["selected"] == "new");
    shell.click("agent-field:name");
    shell.type_text("e2e-scoped");
    shell.click("agent-field:description");
    shell.type_text("Checks the project scope.");
    let (_, d) = shell.wait(SETTLE, |d| {
        editor(d)["description"] == "Checks the project scope."
    });
    let after = shown(&d);
    shell.click("agent-save");
    let (toasted, _) = wait_toast(&mut shell, after, "Agents", "“e2e-scoped” saved");
    let scoped = list(&io, &mut j, &client, Some(project.clone()));
    let theirs = named(&scoped, "e2e-scoped").cloned();
    let project_path = theirs.as_ref().map(|a| a.path.clone()).unwrap_or_default();
    j.alias(&project_path, "$PROJECT_AGENT");
    let project_row_id = format!("agent-row:{project_path}");
    let home_row_id = format!("agent-row:{home_path}");
    let (project_shown, d) = shell.wait(SETTLE, |d| painted(d, &project_row_id));
    let home_hidden = !painted(&d, &home_row_id);
    shell.click("workshop-scope");
    shell.wait(SETTLE, |d| painted(d, "workshop-scope:global"));
    shell.click("workshop-scope:global");
    let (home_shown, d) = shell.wait(SETTLE, |d| {
        library(d)["project"].is_null() && painted(d, &home_row_id)
    });
    let project_hidden = !painted(&d, &project_row_id);
    j.guard(
        "Save in the project writes <repo>/.claude/agents/e2e-scoped.md, and the home file stays",
        toasted
            && theirs.as_ref().is_some_and(|a| {
                a.source == "project" && a.description == "Checks the project scope."
            })
            && Path::new(&project_path).starts_with(&project)
            && read(Path::new(&home_path)) == file,
        json!({
            "listed": theirs.as_ref().map(|a| json!({ "path": a.path, "source": a.source })),
            "file": read(Path::new(&project_path)),
        }),
    );
    j.guard(
        "the two rows have distinct ids, and each scope paints only its own",
        project_row_id != home_row_id
            && project_shown
            && home_hidden
            && home_shown
            && project_hidden,
        json!({
            "project": [project_row_id, project_shown, home_hidden],
            "global": [home_row_id, home_shown, project_hidden],
        }),
    );

    j.step("editing a saved agent rewrites its file and keeps what it did not touch");
    shell.click(&home_row_id);
    let (selected, _) = shell.wait(SETTLE, |d| {
        editor(d)["path"] == home_path.as_str() && editor(d)["dirty"] == false
    });
    fill(
        &mut shell,
        "agent-field:description",
        "Checks scopes, edited.",
    );
    shell.click("agent-memory:project");
    let (edited, d) = shell.wait(SETTLE, |d| {
        editor(d)["description"] == "Checks scopes, edited."
            && editor(d)["memory"] == "project"
            && editor(d)["dirty"] == true
    });
    let draft = editor(&d).clone();
    let after = shown(&d);
    shell.click("agent-save");
    let (toasted, _) = wait_toast(&mut shell, after, "Agents", "“e2e-scoped” saved");
    let rewritten = read(Path::new(&home_path));
    let relisted = list(&io, &mut j, &client, None);
    j.guard(
        "the description and memory change on disk; the model, tools and prompt stay",
        selected
            && edited
            && toasted
            && rewritten.as_deref().is_some_and(|f| {
                f.contains("description: Checks scopes, edited.")
                    && f.contains("memory: project")
                    && f.contains("model: haiku")
                    && f.contains("tools: Read, Write, Edit, Glob, Grep")
                    && f.contains("You check scopes.")
            })
            && named(&relisted, "e2e-scoped")
                .is_some_and(|a| a.memory.as_deref() == Some("project")),
        json!({ "draft": draft, "file": rewritten }),
    );

    j.step("a plugin's agent is a System agent; Save writes a copy and Reset removes it");
    let shipped_before = read(&shipped_path);
    let shipped_listed = named(&list(&io, &mut j, &client, None), "e2e-shipped").cloned();
    let shipped_row = format!(
        "agent-row:{}",
        shipped_listed
            .as_ref()
            .map(|a| a.path.as_str())
            .unwrap_or_default()
    );
    shell.click("workshop-section:system");
    shell.wait(SETTLE, |d| painted(d, "agent-search"));
    // The bundle's own System agents can push the row below the fold; the filter brings it up.
    shell.click("agent-search");
    shell.type_text("e2e-shipped");
    let (listed, _) = shell.wait(SETTLE, |d| {
        painted(d, "agent-library:system") && painted(d, &shipped_row)
    });
    shell.click(&shipped_row);
    let (opened, d) = shell.wait(SETTLE, |d| {
        editor(d)["name"] == "e2e-shipped" && editor(d)["system"] == true
    });
    let read_only = editor(&d)["readOnly"].clone();
    fill(
        &mut shell,
        "agent-field:description",
        "My copy of the shipped agent.",
    );
    let (_, d) = shell.wait(SETTLE, |d| editor(d)["dirty"] == true);
    let after = shown(&d);
    shell.click("agent-save");
    let (toasted, _) = wait_toast(&mut shell, after, "Agents", "“e2e-shipped” saved");
    let copied = named(&list(&io, &mut j, &client, None), "e2e-shipped").cloned();
    let copy_path: PathBuf = copied
        .as_ref()
        .map(|a| PathBuf::from(&a.path))
        .unwrap_or_default();
    j.guard(
        "the shipped agent lists under System from the plugin, editable, with its file untouched by Save",
        shipped_listed
            .as_ref()
            .is_some_and(|a| a.source == "plugin" && a.plugin.as_deref() == Some("e2e-kit"))
            && listed
            && opened
            && read_only == false
            && toasted
            && read(&shipped_path) == shipped_before,
        json!({
            "shipped": shipped_listed.as_ref().map(|a| json!({ "path": a.path, "source": a.source, "plugin": a.plugin })),
            "readOnly": read_only,
        }),
    );
    j.guard(
        "Save wrote the copy into ~/.claude/agents, which the server lists as the modified shipped agent",
        copied.as_ref().is_some_and(|a| {
            a.modified
                && a.shipped_path.as_deref() == Some(shipped_path.to_string_lossy().as_ref())
                && a.description == "My copy of the shipped agent."
        }) && copy_path.starts_with(&sandbox.home)
            && read(&copy_path).is_some_and(|f| f.contains("My copy of the shipped agent.")),
        json!({
            "copy": copied.as_ref().map(|a| json!({ "path": a.path, "modified": a.modified, "shipped": a.shipped_path })),
        }),
    );
    let copy_row = format!("agent-row:{}", copy_path.display());
    shell.wait(SETTLE, |d| painted(d, &copy_row));
    shell.click(&copy_row);
    shell.wait(SETTLE, |d| {
        editor(d)["path"] == copy_path.to_string_lossy().as_ref()
    });
    shell.click("agent-more");
    let (menu, d) = shell.wait(SETTLE, |d| painted(d, "agent-editor-menu:reset"));
    let after = shown(&d);
    shell.click("agent-editor-menu:reset");
    let (reset, d) = wait_toast(&mut shell, after, "Agents", "Deleted 1 agent");
    let after_reset = named(&list(&io, &mut j, &client, None), "e2e-shipped").cloned();
    j.guard(
        "Reset to default deletes the copy, and the shipped agent lists again from the plugin",
        menu && reset
            && !copy_path.exists()
            && read(&shipped_path) == shipped_before
            && after_reset
                .as_ref()
                .is_some_and(|a| !a.modified && Path::new(&a.path) == shipped_path),
        json!({ "toast": toast(&d), "copyExists": copy_path.exists() }),
    );

    j.step(
        "a row's menu duplicates an agent, makes the copy the default, and moves it to a folder",
    );
    shell.click("workshop-section:agents");
    shell.wait(SETTLE, |d| painted(d, &home_row_id));
    let paths: Vec<String> = list(&io, &mut j, &client, None)
        .into_iter()
        .map(|a| a.path)
        .collect();
    let after = shown(&shell.dump());
    shell.right_click(&home_row_id);
    shell.wait(SETTLE, |d| painted(d, "agent-menu:duplicate"));
    shell.click("agent-menu:duplicate");
    let (duplicated, _) = wait_toast(&mut shell, after, "Agents", "Duplicated 1 agent");
    let copy = list(&io, &mut j, &client, None)
        .into_iter()
        .find(|a| !paths.contains(&a.path));
    let copy_path = copy.as_ref().map(|a| a.path.clone()).unwrap_or_default();
    j.alias(&copy_path, "$COPY_AGENT");
    let copy_file = read(Path::new(&copy_path));
    j.guard(
        "Duplicate writes a second file in ~/.claude/agents with the original's settings, and the original stays",
        duplicated
            && copy.as_ref().is_some_and(|a| {
                a.source == "user" && a.description == "Checks scopes, edited."
            })
            && Path::new(&copy_path).parent() == Path::new(&home_path).parent()
            && copy_file.as_deref().is_some_and(|f| {
                f.contains("model: haiku")
                    && f.contains("memory: project")
                    && f.contains("You check scopes.")
            })
            && read(Path::new(&home_path)) == rewritten,
        json!({ "copy": copy.as_ref().map(|a| json!({ "path": a.path, "name": a.name })) }),
    );
    let copy_row = format!("agent-row:{copy_path}");
    shell.wait(SETTLE, |d| painted(d, &copy_row));
    let after = shown(&shell.dump());
    shell.right_click(&copy_row);
    shell.wait(SETTLE, |d| painted(d, "agent-menu:default"));
    shell.click("agent-menu:default");
    let (defaulted, _) = wait_toast(&mut shell, after, "Agents", "Default agent updated");
    let mut default = None;
    for _ in 0..100 {
        default = settings(&io, &mut j, &client).agents.default_agent;
        if default.as_deref() == Some(copy_path.as_str()) {
            break;
        }
        shell.wait(Duration::from_millis(100), |_| false);
    }
    j.guard(
        "Set as default stores the copy's path as the default agent",
        defaulted && default.as_deref() == Some(copy_path.as_str()),
        json!({ "default": default }),
    );
    let after = shown(&shell.dump());
    shell.right_click(&copy_row);
    shell.wait(SETTLE, |d| painted(d, "agent-menu:move"));
    shell.click("agent-menu:move");
    let (asked, _) = shell.wait(SETTLE, |d| painted(d, "agent-move-submit"));
    shell.click("agent-move-target");
    shell.type_text("Review");
    shell.click("agent-move-submit");
    let (moved, _) = wait_toast(&mut shell, after, "Agents", "Moved to Review");
    let moved_file = read(Path::new(&copy_path));
    let filed = list(&io, &mut j, &client, None)
        .into_iter()
        .find(|a| a.path == copy_path);
    j.guard(
        "Move to folder writes the folder into the copy's file, and the server lists it there",
        asked
            && moved
            && moved_file
                .as_deref()
                .is_some_and(|f| f.contains("category: Review"))
            && filed
                .as_ref()
                .is_some_and(|a| a.category.as_deref() == Some("Review")),
        json!({ "category": filed.as_ref().map(|a| &a.category) }),
    );

    j.step("deleting an agent asks first, then removes its file");
    let menu_opened = shell.right_click(&home_row_id);
    let (menu, d) = shell.wait(SETTLE, |d| {
        library(d)["menu"] == "agent" && painted(d, "agent-menu:delete")
    });
    let items: Vec<&str> = ["open", "duplicate", "default", "move", "export", "delete"]
        .into_iter()
        .filter(|k| painted(&d, &format!("agent-menu:{k}")))
        .collect();
    shell.click("agent-menu:delete");
    let (asked, d) = shell.wait(SETTLE, |d| painted(d, "agent-delete-confirm"));
    let still_there = Path::new(&home_path).exists();
    let after = shown(&d);
    shell.click("agent-delete-confirm");
    let (deleted, d) = shell.wait(SETTLE, |d| {
        shown(d) > after && toast(d)["message"] == "Deleted 1 agent" && !painted(d, &home_row_id)
    });
    let after = list(&io, &mut j, &client, None);
    j.guard(
        "the row's menu offers Delete agent, which confirms before the file goes",
        menu_opened && menu && asked && still_there,
        json!({ "items": items }),
    );
    j.guard(
        "confirming deletes ~/.claude/agents/e2e-scoped.md, and the list no longer has it",
        deleted
            && !Path::new(&home_path).exists()
            && named(&after, "e2e-scoped").is_none()
            && !painted(&d, &home_row_id),
        json!({ "toast": toast(&d), "exists": Path::new(&home_path).exists() }),
    );

    j.step("with the server gone, Save shows its error and the file is unchanged");
    shell.click("workshop-scope");
    shell.wait(SETTLE, |d| painted(d, &scope_item));
    shell.click(&scope_item);
    shell.wait(SETTLE, |d| painted(d, &project_row_id));
    shell.click(&project_row_id);
    shell.wait(SETTLE, |d| editor(d)["path"] == project_path.as_str());
    fill(&mut shell, "agent-field:description", "Never written.");
    let (dirty, _) = shell.wait(SETTLE, |d| editor(d)["dirty"] == true);
    let before = read(Path::new(&project_path));
    let killed = io.handle().block_on(server.kill());
    let (lost, _) = shell.wait(SETTLE, |d| d["connection"]["state"] == "lost");
    let after = shown(&shell.dump());
    let clicked = shell.click("agent-save");
    let (failed, d) = shell.wait(SETTLE, |d| {
        shown(d) > after && toast(d)["title"] == "Save failed" && toast(d)["bad"] == true
    });
    let bounds = |id: &str| shell.cx.read(|cx| Tracker::find(cx, id));
    let (card, notice) = (bounds("workshop-toast"), bounds("recovery"));
    let beside = card.zip(notice).is_some_and(|(c, n)| !c.intersects(&n));
    j.guard(
        "Save says it failed and why, the draft stays, and the file's bytes are the same",
        dirty
            && killed
            && lost
            && clicked
            && failed
            && beside
            && editor(&d)["dirty"] == true
            && editor(&d)["saving"] == false
            && editor(&d)["description"] == "Never written."
            && read(Path::new(&project_path)) == before
            && before.is_some(),
        json!({ "toast": toast(&d), "editor": editor(&d), "besideLostNotice": beside }),
    );

    shell.quit();
    drop(server);
    j.finish();
}
