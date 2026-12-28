use std::path::PathBuf;
use std::time::Duration;

use hyprlayer_core::process::binaries::BinaryKind;
use hyprlayer_core::runtime::settings_service::CliInstallMethodId;
use hyprlayer_e2e::{
    Journey, Request, RuntimeEvent, Sandbox, Server, events_until, json, sorted_keys, text,
};

const HEARD: Duration = Duration::from_secs(30);
const HELD: Duration = Duration::from_secs(2);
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
             *codex*|*Codex*) {} ;;\n*opencode*|*OpenCode*) {}; exit 1 ;;\n*claude*|*Claude*) [ -f '{}' ] && exit 1 ;;\nesac\nexit 0\n",
            log.display(),
            copy("codex"),
            copy("opencode"),
            sandbox.root.join("claude-fails").display(),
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

    j.step("the CLI's automatic update has the install lock");
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(sandbox.app_data.join("install.lock"))
        .expect("open the install lock");
    lock.lock().expect("hold it as the update does");
    let before = manager.ran().len();
    let install = tokio::spawn({
        let client = client.clone();
        async move {
            let method = MANAGER.0;
            let install = Request::InstallHyprlayerCli { method };
            client.call(install).await.is_ok()
        }
    });
    tokio::time::sleep(HELD).await;
    let waited = manager.ran().len() == before && !install.is_finished();
    lock.unlock().expect("let it go");
    let installed = install.await.expect("the install's call");
    let ran = manager.ran().len() - before;
    j.guard(
        "installing the CLI waits for it to end",
        waited && installed && ran == 1,
        json!({ "waited": waited, "then_ran": ran }),
    );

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
    sandbox.install_absent("claude", "#!/bin/sh\necho '1.0.0 (Claude Code)'\n");
    std::fs::write(sandbox.root.join("claude-fails"), "").expect("make the installer fail");
    let update = Request::InstallTool {
        kind: BinaryKind::Claude,
        method: MANAGER.0,
    };
    let claude = j.call(&client, update).await.err().map(|e| e.code);
    j.guard(
        "one that fails over a copy that is too old is an error",
        claude.as_deref() == Some("exec_failed"),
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

// windows: runs only there, because winget is what leaves Codex without its command
#[cfg(windows)]
pub mod codex_command {
    use std::ffi::OsString;
    use std::os::windows::process::CommandExt;
    use std::path::Path;
    use std::process::Command;
    use std::sync::Arc;

    use hyprlayer_e2e::Value;
    use hyprlayer_server::client::RpcClient;

    use super::*;

    const RELEASED: &str = "codex-x86_64-pc-windows-msvc";
    const PROMPT: &str = "say \"hi there\" & 100% done!";

    pub struct Machine {
        pub sandbox: Sandbox,
        pub package: PathBuf,
        pub ran: PathBuf,
        log: PathBuf,
    }

    impl Machine {
        pub fn new() -> Self {
            let mut sandbox = Sandbox::new();
            sandbox.leave_out(&["codex"]);
            let packages = sandbox.home.join("AppData/Local/Microsoft/WinGet/Packages");
            let package = packages.join("OpenAI.Codex_Microsoft.Winget.Source_8wekyb3d8bbwe");
            let (shelf, manager) = (sandbox.root.join("shelf"), sandbox.root.join("manager"));
            let (ran, log) = (sandbox.root.join("ran"), sandbox.root.join("manager.log"));
            for dir in [&package, &shelf, &manager] {
                std::fs::create_dir_all(dir).expect("create a dir");
            }
            let codex = format!(
                "#!/bin/sh\n[ \"$1\" = --version ] && {{ echo 'codex-cli 0.180.0'; exit 0; }}\nprintf '%s\\n' \"$@\" > '{}'\nexit 3\n",
                ran.display()
            );
            sandbox.write_script(&shelf.join(RELEASED), &codex);
            let winget = format!(
                "#!/bin/sh\necho \"$*\" >> '{}'\n[ \"$1\" = --version ] && {{ echo v1.30.320; exit 0; }}\n\"{}\" '{}'/* '{}'\n",
                log.display(),
                sandbox.sh().with_file_name("cp").display(),
                shelf.display(),
                package.display(),
            );
            sandbox.write_script(&manager.join("winget"), &winget);
            let mut env = sandbox.server_env();
            env.reverse();
            let path = env.into_iter().find(|(key, _)| *key == "PATH");
            let path = path.expect("the sandbox's PATH").1;
            let with_manager = std::iter::once(manager).chain(std::env::split_paths(&path));
            let with_manager = std::env::join_paths(with_manager).expect("join PATH");
            sandbox.set_env("PATH", with_manager);
            std::fs::write(&sandbox.user_path, package.display().to_string())
                .expect("put the package folder on the account's PATH");
            Self {
                sandbox,
                package,
                ran,
                log,
            }
        }

        fn installs(&self) -> usize {
            let log = std::fs::read_to_string(&self.log).unwrap_or_default();
            log.lines()
                .filter(|line| line.starts_with("install"))
                .count()
        }

        pub fn uninstall(&self) {
            for file in [
                RELEASED.to_string(),
                format!("{RELEASED}.exe"),
                format!("{RELEASED}.shell"),
            ] {
                std::fs::remove_file(self.package.join(file)).expect("remove the package's file");
            }
        }

        pub fn commands(&self) -> [Option<String>; 2] {
            ["codex.cmd", "codex"].map(|name| std::fs::read_to_string(self.package.join(name)).ok())
        }

        pub fn new_terminal(&self, shell: &Path, args: &[&str]) -> (Option<i32>, String) {
            let system = std::env::var_os("SystemRoot").expect("SystemRoot");
            let system32 = Path::new(&system).join("System32");
            let path = std::env::join_paths([self.package.clone(), system32]).expect("join PATH");
            let _ = std::fs::remove_file(&self.ran);
            let mut command = Command::new(shell);
            args.iter().for_each(|arg| {
                command.raw_arg(arg);
            });
            let env: Vec<(&str, OsString)> = vec![
                ("SystemRoot", system),
                ("PATH", path),
                ("PATHEXT", ".COM;.EXE;.BAT;.CMD".into()),
                ("USERPROFILE", self.sandbox.home.clone().into()),
                ("TEMP", self.sandbox.root.clone().into()),
            ];
            let ended = command
                .env_clear()
                .envs(env)
                .current_dir(&self.sandbox.home)
                .output()
                .expect("run a shell");
            let got = std::fs::read_to_string(&self.ran).unwrap_or_default();
            (ended.status.code(), got)
        }

        pub fn shells(&self) -> [PathBuf; 3] {
            let system = PathBuf::from(std::env::var_os("SystemRoot").expect("SystemRoot"));
            // WHY: cmd looks for switches in its whole command line, and `System32/cmd.exe` holds a `/c`.
            [
                system.join(r"System32\cmd.exe"),
                system.join(r"System32\WindowsPowerShell\v1.0\powershell.exe"),
                self.sandbox.sh(),
            ]
        }
    }

    async fn codex(j: &mut Journey, client: &Arc<RpcClient>) -> (String, bool) {
        let status = j
            .call(client, Request::GetSetupStatus {})
            .await
            .expect("get_setup_status");
        let agents = status["agents"].as_array().cloned().unwrap_or_default();
        let codex = agents
            .into_iter()
            .find(|agent| text(agent, "/harness") == "codex")
            .unwrap_or_default();
        (
            text(&codex, "/binary/state/state"),
            codex["needsCommand"] == true,
        )
    }

    async fn install(j: &mut Journey, client: &Arc<RpcClient>) -> Result<Value, String> {
        let request = Request::InstallTool {
            kind: BinaryKind::Codex,
            method: CliInstallMethodId::Winget,
        };
        j.call(client, request).await.map_err(|e| e.code)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn codex_gets_its_command() {
        let machine = Machine::new();
        let mut j = Journey::new("codex_gets_its_command", &machine.sandbox);
        let server = Server::start(&machine.sandbox).await;
        let client = server.client();
        j.call(&client, Request::DetectToolInstallMethods {})
            .await
            .expect("detect_tool_install_methods");
        assert!(
            machine.log.is_file(),
            "the stand-in winget is the one that answers"
        );

        j.step("install codex with winget");
        let installed = install(&mut j, &client).await.expect("install_tool");
        let ours = machine.commands();
        let released = format!("{RELEASED}.exe");
        let named = codex(&mut j, &client).await == ("ok".into(), false);
        j.guard(
            "both command files are written, and Hyprlayer still starts the real program",
            ours.iter()
                .all(|file| file.as_ref().is_some_and(|text| text.contains(&released)))
                && text(&installed, "/path").ends_with(&released)
                && named,
            json!({ "files": ours, "version": installed["version"] }),
        );
        let [cmd, powershell, bash] = machine.shells();
        let typed = [
            (
                &cmd,
                vec!["/d /s /c", r#""codex "say \"hi there\" & 100% done!"""#],
            ),
            (
                &powershell,
                vec![
                    "-NoProfile -Command",
                    r#""codex 'say \\\"hi there\\\" & 100% done!'; exit $LASTEXITCODE""#,
                ],
            ),
            (
                &bash,
                vec!["-c", r#""codex 'say \"hi there\" & 100% done!'""#],
            ),
        ];
        let got: Vec<(Option<i32>, String)> = typed
            .iter()
            .map(|(shell, args)| machine.new_terminal(shell, args))
            .collect();
        j.guard(
            "cmd, PowerShell and Git Bash each run it, with the prompt and exit code intact",
            got.iter()
                .all(|(code, prompt)| *code == Some(3) && prompt.trim_end() == PROMPT),
            json!({ "got": got }),
        );

        j.step("someone installed codex with winget by themselves");
        for file in ["codex.cmd", "codex"] {
            std::fs::remove_file(machine.package.join(file)).expect("take our file away");
        }
        let before = codex(&mut j, &client).await;
        j.guard(
            "the status says it has no command, and nothing is written until they ask",
            before == ("ok".into(), true) && machine.commands() == [None, None],
            json!({ "codex": before, "files": machine.commands() }),
        );
        let installs = machine.installs();
        let fixed = install(&mut j, &client).await.is_ok();
        let after = codex(&mut j, &client).await;
        j.guard(
            "pressing Install adds it without running winget again",
            fixed && machine.commands() == ours && machine.installs() == installs && !after.1,
            json!({ "fixed": fixed, "ran_winget": machine.installs() - installs, "codex": after }),
        );

        j.step("the account's PATH can't be read");
        for file in ["codex.cmd", "codex"] {
            std::fs::remove_file(machine.package.join(file)).expect("take our file away");
        }
        let on_path = std::fs::read_to_string(&machine.sandbox.user_path).expect("read PATH");
        std::fs::remove_file(&machine.sandbox.user_path).expect("make PATH unreadable");
        let unknown = codex(&mut j, &client).await;
        let installed = install(&mut j, &client).await.is_ok();
        j.guard(
            "nothing is claimed about the command, and nothing is written",
            unknown == ("ok".into(), false) && installed && machine.commands() == [None, None],
            json!({ "codex": unknown, "files": machine.commands() }),
        );
        std::fs::write(&machine.sandbox.user_path, on_path).expect("put PATH back");
        install(&mut j, &client)
            .await
            .expect("write both files again");

        j.step("a file of theirs is already called codex");
        std::fs::remove_file(machine.package.join("codex.cmd")).expect("take our file away");
        std::fs::write(machine.package.join("codex"), "theirs\n").expect("write their file");
        let added = install(&mut j, &client).await.is_ok();
        let [cmd_file, script] = machine.commands();
        j.guard(
            "it is left alone, and the other one is still added",
            added && cmd_file == ours[0] && script.as_deref() == Some("theirs\n"),
            json!({ "added": added, "theirs": script }),
        );

        j.step("codex is uninstalled, and our two files stay behind");
        std::fs::write(
            machine.package.join("codex"),
            ours[1].as_deref().unwrap_or_default(),
        )
        .expect("put our file back");
        machine.uninstall();
        j.call(&client, Request::RedetectBinaries {})
            .await
            .expect("redetect_binaries");
        let gone = codex(&mut j, &client).await;
        let (code, _) = machine.new_terminal(&cmd, &["/d /s /c", "\"codex --version\""]);
        j.guard(
            "they don't count as an installed codex",
            gone == ("missing".into(), false) && code == Some(1),
            json!({ "codex": gone, "exit": code }),
        );

        j.finish();
    }
}
