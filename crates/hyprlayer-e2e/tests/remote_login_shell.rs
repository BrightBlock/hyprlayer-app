//! A host whose user logs in to fish: the desktop installs, connects to, swaps and stops its
//! server over the real `ssh`, though fish reads none of the sh those scripts are written in.
#![cfg(unix)] // windows: needs ssh and a Docker Linux host running fish

use std::path::{Path, PathBuf};
use std::process::Command;

use hyprlayer_client::autostart::Status;
use hyprlayer_client::hosts::Host;
use hyprlayer_client::provision::{self, StopFor};
use hyprlayer_client::server_version::SERVER_VERSION;
use hyprlayer_client::ssh::{PROMPT_TIMEOUT, Ssh, SshSetup};
use hyprlayer_client::supervisor;
use hyprlayer_e2e::Sandbox;
use hyprlayer_e2e::containers::{HostOptions, Platform, RemoteHost};

const FISH: &str = "/usr/bin/fish";
const TRIPLE: &str = "x86_64-unknown-linux-gnu";

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs Docker: cargo test -p hyprlayer-e2e --test e2e -- remote_login_shell:: --ignored, or the release gate"]
async fn a_fish_login_shell_runs_every_remote_script() {
    let sandbox = Sandbox::new();
    let remote = RemoteHost::start_opts(
        &sandbox,
        HostOptions {
            platform: Platform::Amd64,
            install: false,
            login_shell: Some(FISH),
            ..HostOptions::default()
        },
    );
    assert!(
        remote.exec("getent passwd e2e").trim().ends_with(FISH),
        "e2e logs in to fish"
    );
    let program = ssh_wrapper(&sandbox.root.join("desktop"), &remote);
    let control = sandbox.given.join("cm");
    std::fs::create_dir_all(&control).unwrap();
    let ssh = Ssh::new(SshSetup {
        program: program.clone(),
        askpass: None,
        socket_dir: sandbox.given.clone(),
        control_dir: Some(control),
        prompt_timeout: PROMPT_TIMEOUT,
    })
    .batch();
    let host = Host {
        destination: "e2e-fish".into(),
        label: "Fish host".into(),
    };

    let raw = Command::new(&program)
        .args(["e2e-fish", "r=\"$HOME\"; echo \"$r\""])
        .output()
        .unwrap();
    // fish 3.6 rejects the line yet exits 0, so only the missing output shows it never ran.
    assert!(
        !String::from_utf8_lossy(&raw.stdout).contains("/home/e2e"),
        "fish rejects a bare sh line, so the scripts below would not run unwrapped: {raw:?}"
    );

    let staged = provision::cache_path(&sandbox.app_data, TRIPLE);
    std::fs::create_dir_all(staged.parent().unwrap()).unwrap();
    std::fs::copy(remote.server_binary(), &staged).unwrap();
    let installed = provision::provision(&host, &sandbox.app_data, |_| {}, &ssh).await;
    assert!(installed.is_ok(), "install: {:?}", installed.err());
    let installed_at = remote.exec(&format!(
        "test -x \"$HOME/.hyprlayer/server/{SERVER_VERSION}/hyprlayer-server\" && echo yes"
    ));
    assert_eq!(installed_at.trim(), "yes");

    let ready = provision::readiness(&host, &sandbox.app_data, &ssh).await;
    assert!(
        ready
            .as_ref()
            .is_ok_and(|ready| ready.state == provision::HostServerState::Ready),
        "readiness: {ready:?}"
    );

    let probe = supervisor::probe_remote(&host, &sandbox.app_data, &ssh).await;
    assert!(
        probe.ok && probe.server_version == Some(hyprlayer_proto::PROTOCOL_VERSION),
        "relay: {:?}",
        probe.error
    );

    let swapped = provision::update(
        &host,
        &sandbox.app_data,
        |_| {},
        &ssh,
        StopFor::Update {
            when_idle: true,
            running: Some(SERVER_VERSION.to_string()),
        },
    )
    .await;
    assert!(swapped.is_ok(), "idle stop: {:?}", swapped.err());
    let record = remote.exec("cat \"$HOME/.hyprlayer/server/swap\"");
    assert!(
        record.contains(&format!("target={SERVER_VERSION}")),
        "swap record: {record}"
    );

    let restarted =
        provision::update(&host, &sandbox.app_data, |_| {}, &ssh, StopFor::Restart).await;
    assert!(restarted.is_ok(), "restart: {:?}", restarted.err());

    let autostart =
        hyprlayer_client::autostart::remote::apply(&host, &ssh, true, Some(SERVER_VERSION)).await;
    assert_eq!(
        autostart,
        Status::Unavailable("it doesn't run systemd".into()),
        "the autostart script ran to its own answer"
    );
}

/// `ssh -F` with a config naming the container and its key, so neither the user's agent nor
/// `~/.ssh/config` takes part.
fn ssh_wrapper(dir: &Path, remote: &RemoteHost) -> PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    let config = dir.join("config");
    std::fs::write(
        &config,
        format!(
            "Host e2e-fish\n  HostName 127.0.0.1\n  Port {port}\n  User e2e\n  IdentityFile {key}\n  \
             IdentitiesOnly yes\n  IdentityAgent none\n  StrictHostKeyChecking no\n  \
             UserKnownHostsFile {known}\n  LogLevel ERROR\n  ConnectTimeout 10\n",
            port = remote.port(),
            key = remote.identity().display(),
            known = dir.join("known_hosts").display(),
        ),
    )
    .unwrap();
    let program = dir.join("ssh");
    hyprlayer_core::process::write_executable(
        &program,
        format!(
            "#!/bin/sh\nexec /usr/bin/ssh -F '{}' \"$@\"\n",
            config.display()
        ),
    )
    .unwrap();
    program
}
