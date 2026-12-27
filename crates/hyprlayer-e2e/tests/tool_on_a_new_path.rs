use std::path::{Path, PathBuf};
use std::time::Duration;

use hyprlayer_e2e::{
    Journey, Request, RuntimeEvent, Sandbox, Server, events_until, eventually, json, text,
};
use hyprlayer_server::client::RpcClient;
use tokio::sync::mpsc::Receiver;

const FOUND: Duration = Duration::from_secs(30);
const RAN: Duration = Duration::from_secs(30);

// WHY: winget unpacks Codex under its release name, and the `codex` link it adds needs Developer Mode.
const CODEX: &str = match cfg!(windows) {
    true => match cfg!(target_arch = "aarch64") {
        true => "codex-aarch64-pc-windows-msvc",
        false => "codex-x86_64-pc-windows-msvc",
    },
    false => "codex",
};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tool_on_a_new_path() {
    let mut sandbox = Sandbox::new();
    sandbox.leave_out(&["hyprlayer", "codex"]);
    let local = sandbox.home.join("AppData").join("Local");
    sandbox.set_env("LOCALAPPDATA", &local);
    let shell = quiet_login_shell(&sandbox);
    sandbox.set_env("SHELL", shell);
    let mut j = Journey::new("tool_on_a_new_path", &sandbox);

    j.step("start with neither the CLI nor codex on this machine");
    let server = Server::start(&sandbox).await;
    let client = server.client();
    let mut events = client.take_events().expect("the client's runtime events");
    let (cli, codex) = states(&mut j, &client).await;
    j.guard(
        "both are missing",
        cli == "missing" && codex == "missing",
        json!({ "hyprlayer": cli, "codex": codex }),
    );

    j.step("an installer adds the CLI's folder to the account's PATH");
    let installed = sandbox.root.join("installed");
    stage(&sandbox, &installed, "hyprlayer", "hyprlayer 9.9.9");
    std::fs::write(&sandbox.user_path, installed.display().to_string()).expect("write PATH");
    let heard = binaries_changed(&mut events).await;
    let (cli, _) = states(&mut j, &client).await;
    j.guard(
        "the server hears of it and finds the CLI, with no restart",
        heard && cli == "ok",
        json!({ "heard": heard, "hyprlayer": cli }),
    );

    j.step("winget unpacks codex into a package folder that PATH doesn't name");
    let package = local.join("Microsoft/WinGet/Packages/OpenAI.Codex_Source_8wekyb3d8bbwe");
    let codex = stage(&sandbox, &package, CODEX, "codex-cli 0.180.0");
    let heard = binaries_changed(&mut events).await;
    let (_, state) = states(&mut j, &client).await;
    j.guard(
        "the server hears of it and finds codex",
        heard && state == "ok",
        json!({ "heard": heard, "codex": state }),
    );

    j.step("sign in to codex from the app's terminal box");
    let (_, _, _stream) = client
        .spawn_shell_terminal_stream("codex login".into(), 80, 24)
        .await
        .expect("spawn_shell_terminal");
    let ran = codex.with_extension("ran");
    let signed_in = eventually(RAN, || {
        sandbox.read(&ran).is_some_and(|r| r.contains("login"))
    })
    .await;
    j.guard(
        "it runs the codex that was found",
        signed_in,
        json!({ "ran": signed_in }),
    );

    j.finish();
}

fn quiet_login_shell(sandbox: &Sandbox) -> PathBuf {
    let shell = sandbox.root.join("login-shell").join("sh");
    std::fs::create_dir_all(shell.parent().expect("its dir")).expect("create the shell's dir");
    let script = "#!/bin/sh\n[ \"$1\" = -lic ] && exit 1\nexec /bin/sh -c \"$2\"\n";
    hyprlayer_core::process::write_executable(&shell, script).expect("write the login shell");
    shell
}

fn stage(sandbox: &Sandbox, dir: &Path, name: &str, version: &str) -> PathBuf {
    std::fs::create_dir_all(dir).expect("create an install folder");
    let ran = dir.join(name).with_extension("ran");
    let script = format!(
        "#!/bin/sh\n[ \"$1\" = --version ] && {{ echo '{version}'; exit 0; }}\necho \"$1\" >> '{}'\n",
        ran.display()
    );
    sandbox.write_script(&dir.join(name), &script)
}

async fn binaries_changed(events: &mut Receiver<RuntimeEvent>) -> bool {
    let changed = |event: &RuntimeEvent| matches!(event, RuntimeEvent::BinariesChanged);
    events_until(events, FOUND, changed)
        .await
        .iter()
        .any(changed)
}

async fn states(j: &mut Journey, client: &RpcClient) -> (String, String) {
    let bootstrap = j
        .call(client, Request::GetBootstrap {})
        .await
        .expect("get_bootstrap");
    let state = |name: &str| {
        bootstrap["binaries"]
            .as_array()
            .and_then(|all| all.iter().find(|s| text(s, "/name") == name))
            .map(|s| text(s, "/state/state"))
            .unwrap_or_default()
    };
    (state("hyprlayer"), state("codex"))
}
