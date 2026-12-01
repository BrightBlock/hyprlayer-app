//! The GPUI client's hosts flows against a password-only Linux host over the real `ssh`: adding a
//! host asks to trust its key and for a password in the window, a missing server installs from
//! the row, a server below the minimum blocks launch until Update, and a cancelled sign-in stops
//! the retries until Sign in. ssh runs through a `-F` wrapper, so `~/.ssh` takes no part.
//! Needs `--features gpui` and Docker.
#![cfg(unix)] // windows: needs ssh with askpass and a Docker Linux host

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use hyprlayer_client::hosts::{self, Host, Target};
use hyprlayer_client::provision;
use hyprlayer_client::ssh::{Ssh, SshSetup};
use hyprlayer_desktop::config::Config;
use hyprlayer_desktop::io::Io;
use hyprlayer_e2e::containers::{HostOptions, Platform, RemoteHost};
use hyprlayer_e2e::desktop::{painted, Shell};
use hyprlayer_e2e::{json, Journey, Sandbox, Server, Value};

const PASSWORD: &str = "correct-horse-battery";
const WRONG: &str = "battery-staple-horse";
const TRIPLE: &str = "x86_64-unknown-linux-gnu";
const SETTLE: Duration = Duration::from_secs(120);
/// A version directory whose relay speaks for a server below the minimum.
const OLD_DIR: &str = "99.0.0";
const OLD_RELEASE: &str = "0.8.6";

/// `ssh -F` with a config naming only the test host, its own known_hosts and no agent.
fn ssh_wrapper(dir: &Path, port: &str) -> (PathBuf, PathBuf) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(dir).expect("create the ssh dir");
    let known_hosts = dir.join("known_hosts");
    let config = dir.join("config");
    std::fs::write(
        &config,
        format!(
            "Host e2e-pw\n  HostName 127.0.0.1\n  Port {port}\n  User e2e\n  IdentityAgent none\n  \
             UserKnownHostsFile {}\n  ConnectTimeout 10\n  PubkeyAuthentication no\n  \
             PreferredAuthentications password\n",
            known_hosts.display()
        ),
    )
    .expect("write the ssh config");
    let program = dir.join("ssh");
    std::fs::write(
        &program,
        format!(
            "#!/bin/sh\nexec /usr/bin/ssh -F '{}' \"$@\"\n",
            config.display()
        ),
    )
    .expect("write the ssh wrapper");
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755))
        .expect("make the wrapper executable");
    (program, known_hosts)
}

/// The refusal names what runs there and what this app needs.
fn names_versions(d: &Value) -> bool {
    d["connection"]["message"].as_str().is_some_and(|m| {
        m.contains(OLD_RELEASE) && m.contains(hyprlayer_client::server_version::MIN_SERVER_VERSION)
    })
}

fn host() -> Host {
    Host {
        destination: "e2e-pw".into(),
        label: "Password host".into(),
    }
}

struct Fixture {
    program: PathBuf,
    short: PathBuf,
    binary: PathBuf,
}

impl Fixture {
    /// One desktop's ssh: its own askpass socket and control dir, the shared wrapper.
    fn setup(&self, name: &str, config: Config) -> Config {
        let control = self.short.join(format!("cm-{name}"));
        std::fs::create_dir_all(&control).expect("create the control dir");
        let staged = provision::cache_path(&config.paths.data, TRIPLE);
        std::fs::create_dir_all(staged.parent().expect("a cache dir")).expect("create the cache");
        std::fs::copy(&self.binary, staged).expect("stage the x86_64 server");
        Config {
            ssh: Ssh::new(SshSetup {
                program: self.program.clone(),
                askpass: Some(PathBuf::from(env!("CARGO_BIN_EXE_e2e-askpass"))),
                socket_dir: self.short.join(format!("ask-{name}")),
                control_dir: Some(control),
                prompt_timeout: Duration::from_secs(95),
            }),
            ..config
        }
    }
}

fn model(d: &Value) -> &Value {
    &d["hosts"]["model"]
}

fn prompt(d: &Value) -> Option<&Value> {
    model(d)["prompts"].as_array()?.first()
}

fn check(d: &Value) -> &Value {
    &model(d)["checks"]["e2e-pw"]
}

fn row(d: &Value) -> Option<&Value> {
    d["shell"]["settings"]["page"]["rows"]
        .as_array()?
        .iter()
        .find(|r| r["key"] == json!("e2e-pw"))
}

/// Waits for `done`, answering any password question with `password` on the way.
fn wait_answering(
    shell: &mut Shell,
    password: Option<&str>,
    within: Duration,
    done: impl Fn(&Value) -> bool,
) -> (bool, Value) {
    let deadline = Instant::now() + within;
    loop {
        let (ok, d) = shell.wait(Duration::from_millis(200), &done);
        if ok {
            return (true, d);
        }
        if let (Some(pw), Some(p)) = (password, prompt(&d)) {
            if p["kind"] == json!("secret") && painted(&d, "ssh-prompt-secret") {
                shell.click("ssh-prompt-secret");
                shell.type_text(pw);
                shell.key("enter");
            }
        }
        if Instant::now() >= deadline {
            return (false, d);
        }
    }
}

#[test]
#[ignore = "needs Docker: cargo test -p hyprlayer-e2e --features gpui --test remote_gpui_hosts -- --ignored"]
fn remote_gpui_hosts() {
    let io = Io::start();
    let sandbox = Sandbox::new();
    let mut j = Journey::new("remote_gpui_hosts", &sandbox);
    let remote = RemoteHost::start_opts(
        &sandbox,
        HostOptions {
            platform: Platform::Amd64,
            password: Some(PASSWORD),
            install: false,
            ..HostOptions::default()
        },
    );
    let port = remote.port().to_string();
    let fingerprint =
        remote.exec("ssh-keygen -lf /etc/ssh/ssh_host_ed25519_key.pub | awk '{print $2}'");
    let fingerprint = fingerprint.trim().to_string();
    j.alias(&fingerprint, "$FINGERPRINT");
    j.alias(format!("[127.0.0.1]:{port}"), "[127.0.0.1]:$PORT");
    j.alias(hyprlayer_server::VERSION, "$SERVER_VERSION");
    let (program, known_hosts) = ssh_wrapper(&sandbox.root.join("desktop-ssh"), &port);
    let fixture = Fixture {
        program,
        short: sandbox.given.clone(),
        binary: remote.server_binary().to_path_buf(),
    };
    let known = || std::fs::read_to_string(&known_hosts).is_ok_and(|k| k.contains(&port));
    let _server = io.handle().block_on(Server::start(&sandbox));
    let config_dir = sandbox.root.join("desktop").join("config");
    let mut shell = Shell::open_as(&io, &sandbox, "desktop", |c| fixture.setup("a", c));

    j.step("adding a host asks to trust its key; declining stops there");
    shell.wait(SETTLE, |d| d["connection"]["state"] == json!("connected"));
    // The chord opens quick settings, whose Servers link opens the page.
    shell.chord("nav.settings");
    shell.wait(SETTLE, |d| painted(d, "quick-settings:link:servers"));
    shell.click("quick-settings:link:servers");
    shell.fill("servers-add-destination", "e2e-pw");
    shell.fill("servers-add-label", "Password host");
    shell.click("servers-add");
    let (asked, d) = shell.wait(SETTLE, |d| painted(d, "ssh-prompt-trust"));
    let offered = prompt(&d).cloned().unwrap_or_default();
    j.guard(
        "the window asks to trust the key the host presents, naming it",
        asked
            && offered["kind"] == json!("hostKey")
            && offered["fingerprint"] == json!(fingerprint)
            && painted(&d, "ssh-prompt-fingerprint"),
        json!({ "prompt": offered }),
    );
    shell.click("ssh-prompt-cancel");
    let (ended, d) = shell.wait(SETTLE, |d| check(d)["ok"] == json!(false));
    j.guard(
        "declining fails the test as a cancelled sign-in, trusts nothing, and offers Sign in",
        ended
            && check(&d)["short"] == json!("Sign-in cancelled")
            && !known()
            && row(&d).is_some_and(|r| r["actions"][0] == json!("Sign in")),
        json!({ "check": check(&d), "actions": row(&d).map(|r| &r["actions"]) }),
    );

    j.step("Sign in: trust the key, mistype the password, then type it");
    shell.click("server-retry:e2e-pw");
    shell.wait(SETTLE, |d| painted(d, "ssh-prompt-trust"));
    shell.click("ssh-prompt-trust");
    let (secret, d) = shell.wait(SETTLE, |d| painted(d, "ssh-prompt-secret"));
    let titled = painted(&d, "ssh-prompt-title") && !painted(&d, "ssh-prompt-retry");
    shell.click("ssh-prompt-secret");
    shell.type_text(WRONG);
    let d = shell.dump();
    let masked =
        d["hosts"]["layer"]["secret"]["filled"] == json!(true) && !d.to_string().contains(WRONG);
    shell.key("enter");
    let (retried, d) = shell.wait(SETTLE, |d| painted(d, "ssh-prompt-retry"));
    j.guard(
        "a refused password asks again and says so; the typed text never reaches the dump",
        secret
            && titled
            && masked
            && retried
            && prompt(&d).is_some_and(|p| p["retry"] == json!(true)),
        json!({ "prompt": prompt(&d) }),
    );
    shell.click("ssh-prompt-secret");
    shell.type_text(PASSWORD);
    shell.click("ssh-prompt-continue");
    let (answered, d) = shell.wait(SETTLE, |d| check(d)["code"] == json!("remote_cli_missing"));
    j.guard(
        "signed in, the test finds no server and the row offers Install",
        answered
            && known()
            && check(&d)["short"] == json!("No server")
            && row(&d)
                .is_some_and(|r| r["actions"] == json!(["install", "retry", "edit", "remove"])),
        json!({ "check": check(&d), "actions": row(&d).map(|r| &r["actions"]) }),
    );

    j.step("install the server from the row");
    shell.click("server-install:e2e-pw");
    let (installed, d) = shell.wait(SETTLE, |d| check(d)["ok"] == json!(true));
    let on_host = remote.exec(&format!(
        "test -x \"$HOME/.hyprlayer/server/{}/hyprlayer-server\" && echo yes",
        hyprlayer_server::VERSION
    ));
    j.guard(
        "it lands at the version-keyed path, and the row's test answers with that version",
        installed
            && on_host.trim() == "yes"
            && check(&d)["release"] == json!(hyprlayer_server::VERSION)
            && row(&d).is_some_and(|r| r["state"] == json!("ok")),
        json!({ "check": check(&d), "row": row(&d) }),
    );

    j.step("make it the default");
    shell.click("server-default:e2e-pw");
    let d = shell.dump();
    let confirm = painted(&d, "hosts-switch-title");
    shell.click("hosts-switch");
    let d = shell.dump();
    j.guard(
        "the switch writes it active and relaunches",
        confirm
            && hosts::load(&config_dir).active.as_deref() == Some("e2e-pw")
            && model(&d)["relaunched"] == json!(true),
        json!({ "active": hosts::load(&config_dir).active }),
    );
    shell.quit();

    j.step("a server below the minimum blocks the launch until Update");
    remote.kill("hyprlayer-server serve");
    remote.exec(&format!(
        "r=\"$HOME/.hyprlayer/server\"; rm -rf \"$r/{v}\"; mkdir -p \"$r/{OLD_DIR}\"; \
         printf '%s\\n' '#!/bin/sh' 'case \"$1\" in' \
         '  relay) printf '\"'\"'C{{\"hello\":{{\"protocol_version\":1,\"version\":\"{OLD_RELEASE}\"}}}}\\n'\"'\"'; exec cat >/dev/null ;;' \
         '  status) exit 1 ;;' '  *) exit 0 ;;' 'esac' > \"$r/{OLD_DIR}/hyprlayer-server\"; \
         chmod 755 \"$r/{OLD_DIR}/hyprlayer-server\"",
        v = hyprlayer_server::VERSION
    ));
    let mut b = Shell::open_as(&io, &sandbox, "desktop-b", |c| Config {
        target: Target::Remote(host()),
        ..fixture.setup("b", c)
    });
    let (blocked, d) = wait_answering(&mut b, Some(PASSWORD), SETTLE, |d| {
        model(d)["link"]["code"] == json!("remote_server_outdated")
    });
    j.guard(
        "the dialog names both versions and offers Update server, not Install",
        blocked
            && painted(&d, "hosts-dialog")
            && painted(&d, "hosts-update")
            && !painted(&d, "hosts-install")
            && names_versions(&d),
        json!({ "link": model(&d)["link"], "namesVersions": names_versions(&d) }),
    );
    b.click("hosts-update");
    let d = b.dump();
    let asked = painted(&d, "hosts-update-confirm-title");
    b.click("hosts-update-confirm");
    let (updated, d) = wait_answering(&mut b, Some(PASSWORD), SETTLE, |d| {
        d["connection"]["state"] == json!("connected")
    });
    let release = b.cx.read(|cx| {
        b.desktop
            .read(cx)
            .connection
            .read(cx)
            .client()
            .and_then(|c| c.server_semver().map(str::to_string))
    });
    j.guard(
        "confirming installs this version, connects to it, and says so",
        asked
            && updated
            && release.as_deref() == Some(hyprlayer_server::VERSION)
            && !painted(&d, "hosts-dialog")
            && d["shell"]["toast"]["message"]
                .as_str()
                .is_some_and(|m| m.starts_with("Server updated")),
        json!({ "release": release, "toast": d["shell"]["toast"] }),
    );
    b.quit();

    j.step("a cancelled launch sign-in stops the retries until Sign in");
    let mut c = Shell::open_as(&io, &sandbox, "desktop-c", |c| Config {
        target: Target::Remote(host()),
        ..fixture.setup("c", c)
    });
    let (asked, _) = c.wait(SETTLE, |d| painted(d, "ssh-prompt-secret"));
    c.key("escape");
    let (halted, d) = c.wait(SETTLE, |d| model(d)["halted"] == json!("signIn"));
    std::thread::sleep(Duration::from_secs(3));
    let d2 = c.dump();
    j.guard(
        "the launch asks once it could not; Escape cancels, which halts with Sign in offered",
        asked
            && halted
            && painted(&d, "hosts-sign-in")
            && model(&d)["link"]["code"] == json!("remote_sign_in_cancelled")
            && prompt(&d2).is_none(),
        json!({ "link": model(&d)["link"], "halted": model(&d)["halted"] }),
    );
    c.click("hosts-sign-in");
    let (connected, d) = wait_answering(&mut c, Some(PASSWORD), SETTLE, |d| {
        d["connection"]["state"] == json!("connected")
    });
    j.guard(
        "Sign in asks again and connects",
        connected && model(&d)["halted"].is_null() && !painted(&d, "hosts-dialog"),
        json!({ "state": d["connection"]["state"] }),
    );
    c.quit();
    remote.save_server_logs();
    j.finish();
}
