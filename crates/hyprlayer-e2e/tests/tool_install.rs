use std::path::PathBuf;
use std::time::Duration;

use hyprlayer_core::process::binaries::BinaryKind;
use hyprlayer_core::runtime::settings_service::CliInstallMethodId;
use hyprlayer_e2e::{
    Journey, Request, RuntimeEvent, Sandbox, Server, events_until, json, sorted_keys, text,
};

const HEARD: Duration = Duration::from_secs(30);
const REFUSED: &str = "cli_install_unsupported";

#[cfg(unix)]
const MANAGER: (CliInstallMethodId, &str) = (CliInstallMethodId::Homebrew, "brew");
#[cfg(windows)]
const MANAGER: (CliInstallMethodId, &str) = (CliInstallMethodId::Winget, "winget");
#[cfg(unix)]
const ANOTHER_SYSTEMS: CliInstallMethodId = CliInstallMethodId::Winget;
#[cfg(windows)]
const ANOTHER_SYSTEMS: CliInstallMethodId = CliInstallMethodId::Homebrew;
#[cfg(unix)]
const CODEX_COMMAND: &str = "install --cask codex";
#[cfg(windows)]
const CODEX_COMMAND: &str = "install --id OpenAI.Codex -e --source winget --silent --accept-package-agreements --accept-source-agreements --disable-interactivity";

struct StandIn {
    log: PathBuf,
}

impl StandIn {
    fn stage(sandbox: &mut Sandbox) -> Self {
        let bin = sandbox.root.join("bin");
        let log = sandbox.root.join("manager.log");
        let shelf = sandbox.root.join("shelf");
        let absent = sandbox.root.join("absent");
        for (tool, version) in [("codex", "codex-cli 0.180.0"), ("opencode", "2.4.0")] {
            let dir = shelf.join(tool);
            std::fs::create_dir_all(&dir).expect("create a shelf");
            sandbox.write_script(&dir.join(tool), &format!("#!/bin/sh\necho '{version}'\n"));
        }
        std::fs::create_dir_all(&absent).expect("create the absent dir");
        let copy = |tool: &str| {
            format!(
                "'{}' '{}'/* '{}'",
                sandbox.sh().with_file_name("cp").display(),
                shelf.join(tool).display(),
                absent.display(),
            )
        };
        let script = format!(
            "#!/bin/sh\necho \"$*\" >> '{}'\ncase \"$*\" in\n--version) echo 1.0.0 ;;\n\
             *codex*|*Codex*) {} ;;\n*opencode*|*OpenCode*) {}; exit 1 ;;\nesac\nexit 0\n",
            log.display(),
            copy("codex"),
            copy("opencode"),
        );
        sandbox.write_script(&bin.join(MANAGER.1), &script);
        // WHY: a login shell puts the machine's own folders first, where a real package manager would be.
        #[cfg(unix)]
        {
            let shell = sandbox.root.join("login-shell").join("sh");
            std::fs::create_dir_all(shell.parent().expect("its dir")).expect("create its dir");
            let only_ours = format!(
                "#!/bin/sh\n[ \"$1\" = -lic ] && exit 1\nPATH='{}'\nexport PATH\nexec /bin/sh -c \"$2\"\n",
                bin.display()
            );
            hyprlayer_core::process::write_executable(&shell, &only_ours).expect("write the shell");
            sandbox.set_env("SHELL", shell);
        }
        Self { log }
    }

    fn ran(&self) -> Vec<String> {
        let log = std::fs::read_to_string(&self.log).unwrap_or_default();
        log.lines().map(str::to_string).collect()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tool_install() {
    let mut sandbox = Sandbox::new();
    let manager = StandIn::stage(&mut sandbox);
    let mut j = Journey::new("tool_install", &sandbox);
    let server = Server::start(&sandbox).await;
    let client = server.client();
    let mut events = client.take_events().expect("the client's runtime events");

    j.step("ask how each tool can be installed");
    let ways = j
        .call(&client, Request::DetectToolInstallMethods {})
        .await
        .expect("detect_tool_install_methods");
    let ways = ways.as_array().cloned().unwrap_or_default();
    let probes = manager.ran();
    assert_eq!(
        probes,
        ["--version"],
        "the stand-in package manager is the one that answers"
    );
    let kinds: Vec<String> = ways.iter().map(|way| text(way, "/kind")).collect();
    let shapes: Vec<Vec<String>> = ways
        .iter()
        .map(|way| sorted_keys(&way["methods"][0]))
        .collect();
    j.guard(
        "one answer covers all five, and asks the package manager once",
        kinds == ["git", "claude", "codex", "antigravity", "opencode"]
            && shapes.iter().all(|shape| !shape.is_empty())
            && client.server_features().tool_install,
        json!({ "kinds": kinds, "probes": probes.len(), "announced": client.server_features().tool_install }),
    );

    j.step("ask for what the table doesn't hold");
    let refusals = [
        ("the Hyprlayer CLI", BinaryKind::Hyprlayer, MANAGER.0),
        ("gh", BinaryKind::Gh, MANAGER.0),
        ("ollama", BinaryKind::Ollama, MANAGER.0),
        (
            "another system's manager",
            BinaryKind::Codex,
            ANOTHER_SYSTEMS,
        ),
        (
            "a way that needs a terminal",
            BinaryKind::Git,
            CliInstallMethodId::Apt,
        ),
        (
            "codex from Apple",
            BinaryKind::Codex,
            CliInstallMethodId::AppleTools,
        ),
    ];
    for (what, kind, method) in refusals {
        let code = j
            .call(&client, Request::InstallTool { kind, method })
            .await
            .err()
            .map(|e| e.code);
        let ran = manager.ran().len() - probes.len();
        j.guard(
            &format!("{what} is refused, and nothing runs"),
            code.as_deref() == Some(REFUSED) && ran == 0,
            json!({ "error": code, "ran": ran }),
        );
    }

    j.step("install codex");
    let installed = j
        .call(
            &client,
            Request::InstallTool {
                kind: BinaryKind::Codex,
                method: MANAGER.0,
            },
        )
        .await
        .expect("install_tool");
    let ran = manager.ran().last().cloned().unwrap_or_default();
    j.guard(
        "it runs the table's command and returns the codex it then found",
        ran == CODEX_COMMAND && text(&installed, "/version") == "0.180.0",
        json!({ "table_command": ran == CODEX_COMMAND, "state": installed["state"], "version": installed["version"] }),
    );
    let changed = |event: &RuntimeEvent| matches!(event, RuntimeEvent::BinariesChanged);
    let heard = events_until(&mut events, HEARD, changed)
        .await
        .iter()
        .any(changed);
    j.guard("every client hears of it", heard, json!({ "heard": heard }));

    j.step("the installer's own word doesn't count");
    let claude = j
        .call(
            &client,
            Request::InstallTool {
                kind: BinaryKind::Claude,
                method: MANAGER.0,
            },
        )
        .await
        .err()
        .map(|e| e.code);
    j.guard(
        "one that reports success and installs nothing is an error",
        claude.as_deref() == Some("binary_missing"),
        json!({ "error": claude }),
    );
    let opencode = j
        .call(
            &client,
            Request::InstallTool {
                kind: BinaryKind::OpenCode,
                method: MANAGER.0,
            },
        )
        .await
        .map(|status| text(&status, "/version"));
    j.guard(
        "one that reports failure and leaves a working tool is not",
        opencode.as_deref().ok() == Some("2.4.0"),
        json!({ "version": opencode.ok() }),
    );

    j.finish();
}
