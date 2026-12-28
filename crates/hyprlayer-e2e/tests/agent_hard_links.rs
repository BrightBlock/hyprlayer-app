use std::path::{Path, PathBuf};

use hyprlayer_core::agents::AgentFile;
use hyprlayer_e2e::{Journey, Request, Sandbox, Server, json, text};
use hyprlayer_server::client::RpcClient;

const OLD: &str = "9.9.1";
const NEW: &str = "9.9.2";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn agent_hard_links() {
    let sandbox = Sandbox::new();
    let store = sandbox.cli_config().with_file_name("agents");
    let shipped = store.join(OLD).join("claude").join("agents");
    let agents = sandbox.home.join(".claude").join("agents");
    let dotfiles = sandbox.home.join("dotfiles");
    for dir in [&shipped, &agents, &dotfiles] {
        std::fs::create_dir_all(dir).expect("create an agents dir");
    }
    for name in ["linked", "second", "third"] {
        write_agent(&shipped.join(format!("{name}.md")), name);
    }
    write_agent(&dotfiles.join("dotfile.md"), "dotfile");
    link(&shipped.join("linked.md"), &agents.join("linked.md"));
    link(&shipped.join("second.md"), &agents.join("renamed.md"));
    link(&dotfiles.join("dotfile.md"), &agents.join("dotfile.md"));
    std::fs::copy(shipped.join("third.md"), agents.join("third.md")).expect("copy a store file");
    stage_cli(&sandbox, &store);

    let mut j = Journey::new("agent_hard_links", &sandbox);
    let server = Server::start(&sandbox).await;
    let client = server.client();

    j.step("list a home with hard links and the person's own files");
    let listed = list(&mut j, &client).await;
    let managed = |name: &str| listed.iter().find(|a| a.name == name).map(|a| a.managed);
    j.guard(
        "a hard link into any version of the store is Hyprlayer's, whatever it is called",
        managed("linked") == Some(true) && managed("second") == Some(true),
        json!({ "linked": managed("linked"), "renamed": managed("second") }),
    );
    j.guard(
        "a copy of a store file and a link to the person's dotfiles are the person's",
        managed("third") == Some(false) && managed("dotfile") == Some(false),
        json!({ "copy": managed("third"), "dotfile": managed("dotfile") }),
    );

    j.step("edit and delete a hard-linked agent");
    for file in ["linked", "second"] {
        let agent = edited(&listed, file);
        let path = PathBuf::from(&agent.path);
        let saved = j
            .call(&client, Request::SaveAgentFile { agent })
            .await
            .err()
            .map(|e| e.code);
        let deleted = j
            .call(
                &client,
                Request::DeleteAgentFile {
                    path: path.display().to_string(),
                },
            )
            .await
            .err()
            .map(|e| e.code);
        let kept = read(&shipped.join(format!("{file}.md"))) == agent_text(file);
        j.guard(
            &format!("{file} is refused both, and the store keeps its text"),
            saved.is_some() && deleted.is_some() && kept && path.is_file(),
            json!({ "save": saved, "delete": deleted, "store_unchanged": kept, "still_there": path.is_file() }),
        );
    }

    j.step("edit the person's own files");
    for file in ["third", "dotfile"] {
        let agent = edited(&listed, file);
        let path = PathBuf::from(&agent.path);
        let saved = j.call(&client, Request::SaveAgentFile { agent }).await;
        let on_disk = read(&path).contains("Edited in the app.");
        j.guard(
            &format!("{file} is saved"),
            saved.is_ok() && on_disk,
            json!({ "saved": saved.is_ok(), "on_disk": on_disk }),
        );
    }
    let kept = read(&shipped.join("third.md")) == agent_text("third");
    j.guard(
        "editing a copy leaves the store's file alone",
        kept,
        json!({ "store_unchanged": kept }),
    );

    j.step("repair the agent files with the hard link in the way");
    let repaired = j
        .call(&client, Request::RepairAgentBundle {})
        .await
        .expect("repair_agent_bundle");
    let entries = sandbox.listing(&agents);
    let names: Vec<&String> = entries
        .as_object()
        .map(|o| o.keys().collect())
        .unwrap_or_default();
    j.guard(
        "the hard link stays where it is, with nothing moved aside",
        same_file(&shipped.join("linked.md"), &agents.join("linked.md"))
            && !names.iter().any(|n| n.contains(".bak-")),
        json!({ "agents": names, "cli_ran": text(&repaired, "/stderr").contains("in the way") }),
    );

    j.finish();
}

async fn list(j: &mut Journey, client: &RpcClient) -> Vec<AgentFile> {
    let listed = j
        .call(client, Request::ListAgentFiles { project_path: None })
        .await
        .expect("list_agent_files");
    serde_json::from_value(listed).expect("agent files")
}

fn edited(listed: &[AgentFile], name: &str) -> AgentFile {
    let agent = listed
        .iter()
        .find(|a| a.name == name)
        .unwrap_or_else(|| panic!("{name} is listed"));
    AgentFile {
        description: "Edited in the app.".into(),
        ..agent.clone()
    }
}

fn agent_text(name: &str) -> String {
    format!("---\nname: {name}\ndescription: The {name} agent.\n---\n\nYou are {name}.\n")
}

fn write_agent(path: &Path, name: &str) {
    std::fs::write(path, agent_text(name)).expect("write an agent file");
}

fn link(from: &Path, to: &Path) {
    std::fs::hard_link(from, to).expect("hard-link an agent file");
}

fn same_file(a: &Path, b: &Path) -> bool {
    std::fs::write(a, "written through one name").is_ok() && read(b) == "written through one name"
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}

fn stage_cli(sandbox: &Sandbox, store: &Path) {
    let manifest = json!({ "files": [{ "path": "agents/linked.md", "sha256": "0" }] });
    let bundle = store.join(NEW).join("claude");
    std::fs::create_dir_all(&bundle).expect("create the new version's dir");
    std::fs::write(bundle.join("manifest.json"), manifest.to_string()).expect("write its manifest");
    let platform = |id: &str| json!({ "id": id, "name": id, "installed": false, "location": sandbox.home.join(format!(".{id}")) });
    let status = json!({
        "agentTool": "Claude + Codex",
        "installed": false,
        "location": store,
        "binaryVersion": NEW,
        "platforms": [platform("claude"), platform("codex")],
        "edited": [],
    });
    let cli_dir = sandbox.root.join("cli");
    std::fs::create_dir_all(&cli_dir).expect("create the CLI's dir");
    let cli = sandbox.write_script(
        &cli_dir.join("hyprlayer"),
        "#!/bin/sh\ncase \"$1 $2\" in\n\"--version \") echo 'hyprlayer 9.9.2' ;;\n\
         \"ai status\") cat \"$0.status.json\" ;;\n\
         *) echo 'a file is in the way' >&2; exit 1 ;;\nesac\n",
    );
    std::fs::write(cli_dir.join("hyprlayer.status.json"), status.to_string())
        .expect("write the CLI's status");
    sandbox.pin_cli(&cli);
}
