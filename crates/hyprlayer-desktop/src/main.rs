#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use hyprlayer_client::hosts::Target;
use hyprlayer_desktop::config::{Config, DiskAccess, Editors, Launch, USAGE};
use hyprlayer_desktop::io::Io;
use hyprlayer_desktop::single_instance::{self, Instance};
use hyprlayer_desktop::{logging, shell, update};

#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn unmap_large_frees() {
    // SAFETY: runs first in main, before any other thread exists; mallopt only sets glibc's allocation policy.
    unsafe {
        libc::mallopt(libc::M_MMAP_THRESHOLD, LARGE_ALLOCATION);
    }
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
const LARGE_ALLOCATION: libc::c_int = 1 << 20;

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
fn unmap_large_frees() {}

fn main() {
    unmap_large_frees();
    // ssh runs this binary as its SSH_ASKPASS; that must answer before anything else starts.
    if let Some(code) = hyprlayer_client::ssh::askpass_helper() {
        std::process::exit(code);
    }
    if let Some(result) = Launch::parse_watch(std::env::args().skip(1)) {
        let launch = result.unwrap_or_else(|e| {
            eprintln!("{e}\n{USAGE}");
            std::process::exit(2);
        });
        let identifier = launch.identifier();
        let Some(paths) = launch.paths() else {
            eprintln!("cannot resolve this platform's app dirs for {identifier}");
            std::process::exit(1);
        };
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap_or_else(|e| {
                eprintln!("cannot start watch runtime: {e}");
                std::process::exit(1);
            });
        std::process::exit(rt.block_on(hyprlayer_client::watch::run(&paths)));
    }
    let launch = Launch::parse(std::env::args().skip(1)).unwrap_or_else(|e| {
        eprintln!("{e}\n{USAGE}");
        std::process::exit(2);
    });
    let identifier = launch.identifier();
    let relaunch_args = launch.relaunch_args();
    let Some(paths) = launch.paths() else {
        eprintln!("cannot resolve this platform's app dirs for {identifier}");
        std::process::exit(1);
    };
    if let Err(e) = std::fs::create_dir_all(&paths.log) {
        eprintln!("cannot create {}: {e}", paths.log.display());
        std::process::exit(1);
    }
    logging::init(&paths.log);
    let cli_auto_update = launch.cli_auto_update_enabled(
        cfg!(feature = "packaged"),
        std::env::var("HYPRLAYER_AUTO_UPDATE_CLI").ok().as_deref(),
    );
    let mut config = Config::new(identifier, paths, launch.attach.map(Target::LocalProfile))
        .unwrap_or_else(|e| {
            log::error!("cannot prepare the profile dirs: {e}");
            std::process::exit(1);
        });
    config.omarchy = hyprlayer_desktop::omarchy::current_dir();
    config.editors = Editors::for_launch("HYPRLAYER_EDITORS");
    config.browsers = Editors::for_launch("HYPRLAYER_BROWSERS");
    config.home = std::env::home_dir();
    config.disk_access = DiskAccess::for_launch();
    config.updates = update::config_for_launch();
    config.autostart = hyprlayer_client::autostart::Autostart::for_launch(
        &config.identifier,
        launch.profile_dir.as_deref(),
    );
    config.cli_auto_update = cli_auto_update;
    log::info!(
        "hyprlayer-native starting: pid {}, {}, {} build, {}/{}, protocol {}, server: {}, data {}, logs {}",
        std::process::id(),
        config.identifier,
        if cfg!(debug_assertions) {
            "debug"
        } else {
            "release"
        },
        std::env::consts::OS,
        std::env::consts::ARCH,
        hyprlayer_proto::PROTOCOL_VERSION,
        config.target.name(),
        config.paths.data.display(),
        config.paths.log.display(),
    );
    let guard = match single_instance::acquire(&config.paths.data) {
        Ok(Instance::First(guard)) => guard,
        Ok(Instance::Second) => {
            log::info!("another client holds this profile; asked it to come forward");
            return;
        }
        Err(e) => {
            log::error!("cannot take this profile's instance lock: {e}");
            std::process::exit(1);
        }
    };
    update::recover(&config.updates);
    hyprlayer_desktop::notify::listen();
    shell::run(config, Io::start(), guard, relaunch_args);
}
