//! A host's server, started when the host boots: a systemd user unit with lingering on Linux,
//! a LaunchAgent on macOS. Set up over ssh, one round trip after each connect.
//!
//! As on this machine, the service runs a launcher, `~/.hyprlayer/server/autostart/start`,
//! which runs the version slot named in `autostart/target`. The host's version slots never
//! move, so `target` holds a version. `provision::stop_script` points it at an update's target
//! before the stop and puts it back if the stop is refused, and `mark_failed_script` points it
//! at the version a failed target replaced, so the service starts what the next relay would.

use hyprlayer_server::APP_IDENTIFIER;

use super::{render_launchd_plist, render_systemd_unit, sh_quote, Status};
use crate::hosts::Host;
use crate::ssh::Ssh;
use crate::supervisor;

const LAUNCHER: &str = "#!/bin/sh\n\
    # Written by Hyprlayer. It starts the server version named in target, which Hyprlayer\n\
    # rewrites at each server update. Turn it off in Hyprlayer's Settings, Servers.\n\
    r=\"$HOME/.hyprlayer/server\"\n\
    exec \"$r/$(cat \"$r/autostart/target\")/hyprlayer-server\" serve\n";

const MARK: &str = "@autostart";

fn name() -> String {
    format!("{APP_IDENTIFIER}.server")
}

/// The shell that, before an update's stop, points an installed launcher at `version` and
/// keeps the version it named for `RESTORE_LAUNCHER`.
pub(crate) fn point_before_stop(version: &str) -> String {
    format!(
        "a=\"$r/autostart\"; if [ -f \"$a/start\" ]; then \
         cp \"$a/target\" \"$a/target.prev\" 2>/dev/null; printf '%s' '{version}' > \"$a/target\"; fi; "
    )
}

/// Puts the launcher back on the version it named before a stop that did not happen.
pub(crate) const RESTORE_LAUNCHER: &str =
    "if [ -f \"$r/autostart/target.prev\" ]; then mv \"$r/autostart/target.prev\" \"$r/autostart/target\"; fi";

/// After a target failed, points an installed launcher at the version it replaced.
pub(crate) const POINT_AT_REPLACED: &str = "p=\"$(sed -n 's/^replaced=//p' \"$r/swap\")\"; \
    if [ -f \"$r/autostart/start\" ] && [ -n \"$p\" ] && [ -x \"$r/$p/hyprlayer-server\" ]; then \
    printf '%s' \"$p\" > \"$r/autostart/target\"; fi";

/// Installs or removes the host's service. `running` is the version the server there
/// reported, which the launcher starts; it must already be shell-safe.
pub fn script(on: bool, running: Option<&str>) -> String {
    let n = name();
    let unit_dir = "u=\"${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user\"";
    if !on {
        return format!(
            "r=\"$HOME/.hyprlayer/server\"; n='{n}'; {unit_dir}; \
             rm -f \"$HOME/Library/LaunchAgents/$n.plist\" \"$u/default.target.wants/$n.service\" \"$u/$n.service\"; \
             command -v systemctl >/dev/null 2>&1 && systemctl --user daemon-reload >/dev/null 2>&1; \
             rm -rf \"$r/autostart\"; echo '{MARK} off'"
        );
    }
    let unit = render_systemd_unit(
        "Hyprlayer server, started at boot",
        "\"%h/.hyprlayer/server/autostart/start\"",
    )
    .expect("a fixed unit has no line breaks");
    let plist = render_launchd_plist(
        &n,
        &[
            "/bin/sh",
            "-c",
            "exec \"$HOME/.hyprlayer/server/autostart/start\"",
        ],
        &["Aqua", "Background"],
    );
    let point = running
        .map(|v| {
            format!(
                "if [ -x \"$r/{v}/hyprlayer-server\" ]; then printf '%s' '{v}' > \"$a/target\"; fi; "
            )
        })
        .unwrap_or_default();
    format!(
        "r=\"$HOME/.hyprlayer/server\"; a=\"$r/autostart\"; n='{n}'; \
         put() {{ printf '%s' \"$2\" > \"$1.part\" && if cmp -s \"$1.part\" \"$1\"; then rm -f \"$1.part\"; \
         else mv \"$1.part\" \"$1\" && echo changed; fi; }}; \
         mkdir -p \"$a\" || exit 1; put \"$a/start\" {launcher} >/dev/null || exit 1; chmod 755 \"$a/start\"; \
         {point}\
         [ -s \"$a/target\" ] || {{ echo '{MARK} none'; exit 0; }}; \
         case \"$(uname -s)\" in \
         Darwin) d=\"$HOME/Library/LaunchAgents\"; mkdir -p \"$d\" || exit 1; \
         put \"$d/$n.plist\" {plist} >/dev/null || exit 1; echo '{MARK} login';; \
         *) [ -d /run/systemd/system ] || {{ echo '{MARK} no-systemd'; exit 0; }}; \
         {unit_dir}; mkdir -p \"$u/default.target.wants\" || exit 1; \
         c=\"$(put \"$u/$n.service\" {unit})\" || exit 1; \
         ln -sf \"../$n.service\" \"$u/default.target.wants/$n.service\" || exit 1; \
         [ -n \"$c\" ] && systemctl --user daemon-reload >/dev/null 2>&1; \
         if [ -e \"/var/lib/systemd/linger/$(id -un)\" ] || loginctl enable-linger >/dev/null 2>&1; \
         then echo '{MARK} boot'; else echo \"{MARK} login $(id -un)\"; fi;; \
         esac",
        launcher = sh_quote(LAUNCHER),
        plist = sh_quote(&plist),
        unit = sh_quote(&unit),
    )
}

/// What `script` printed.
pub fn parse(stdout: &str) -> Status {
    let said = stdout
        .lines()
        .find_map(|line| line.trim().strip_prefix(MARK))
        .map(str::trim);
    match said.map(|s| s.split_once(' ').unwrap_or((s, ""))) {
        Some(("boot", _)) => Status::On,
        Some(("off", _)) => Status::Off,
        Some(("login", "")) => Status::AtLogin { remedy: None },
        Some(("login", user)) => Status::AtLogin {
            remedy: Some(format!("sudo loginctl enable-linger {user}")),
        },
        Some(("none", _)) => Status::Unavailable("there is no server to start there yet".into()),
        Some(("no-systemd", _)) => Status::Unavailable("it doesn't run systemd".into()),
        _ => Status::Unavailable("the setup over ssh didn't finish".into()),
    }
}

/// Installs or removes `host`'s service to match `on`, pointed at `running`. Never starts or
/// stops the host's server.
pub async fn apply(host: &Host, ssh: &Ssh, on: bool, running: Option<&str>) -> Status {
    let running = running.filter(|v| crate::provision::shell_safe(v));
    match supervisor::ssh_capture(host, &script(on, running), ssh).await {
        Ok(stdout) => parse(&stdout),
        Err(e) => {
            log::warn!("autostart on {}: {}", host.destination, e.message);
            match on {
                true => Status::Unavailable(e.message),
                false => Status::Off,
            }
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt as _;
    use std::path::Path;

    fn exe(path: &Path, body: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// Runs `script` as a host would, with stand-ins for every system command it may call, so
    /// nothing reaches this machine's own service manager.
    fn run(home: &Path, uname: &str, linger: bool, script: &str) -> (String, String) {
        let bin = home.join("stub-bin");
        let calls = home.join("calls");
        for tool in ["systemctl", "loginctl"] {
            let exit = if tool == "loginctl" && !linger { 1 } else { 0 };
            exe(
                &bin.join(tool),
                &format!("echo \"{tool} $*\" >> '{}'; exit {exit}", calls.display()),
            );
        }
        exe(&bin.join("uname"), &format!("echo {uname}"));
        exe(&bin.join("id"), "echo dev");
        let out = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(script)
            .env_clear()
            .env("HOME", home)
            .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        (
            String::from_utf8_lossy(&out.stdout).into_owned(),
            std::fs::read_to_string(calls).unwrap_or_default(),
        )
    }

    fn host_with_slot(version: &str) -> tempfile::TempDir {
        let home = tempfile::tempdir().unwrap();
        exe(
            &home
                .path()
                .join(format!(".hyprlayer/server/{version}/hyprlayer-server")),
            "echo \"$@\" > \"$HOME/served\"",
        );
        home
    }

    #[test]
    fn a_linux_host_gets_a_lingering_user_unit_that_starts_the_running_version() {
        if !Path::new("/run/systemd/system").is_dir() {
            return;
        }
        let home = host_with_slot("0.9.9");
        let (out, calls) = run(home.path(), "Linux", true, &script(true, Some("0.9.9")));
        assert_eq!(parse(&out), Status::On);
        let units = home.path().join(".config/systemd/user");
        let unit = std::fs::read_to_string(units.join(format!("{}.service", name()))).unwrap();
        assert!(unit.contains("ExecStart=\"%h/.hyprlayer/server/autostart/start\"\n"));
        assert!(unit.contains("Restart=on-abnormal\n"));
        assert!(units
            .join(format!("default.target.wants/{}.service", name()))
            .exists());
        assert!(calls.contains("systemctl --user daemon-reload"));
        assert!(calls.contains("loginctl enable-linger"));

        let launcher = home.path().join(".hyprlayer/server/autostart/start");
        let ran = std::process::Command::new(&launcher)
            .env("HOME", home.path())
            .status()
            .unwrap();
        assert!(ran.success());
        assert_eq!(
            std::fs::read_to_string(home.path().join("served")).unwrap(),
            "serve\n",
            "the launcher runs the version slot it names"
        );

        std::fs::remove_file(home.path().join("calls")).unwrap();
        let (_, calls) = run(home.path(), "Linux", true, &script(true, Some("0.9.9")));
        assert!(
            !calls.contains("daemon-reload"),
            "an unchanged unit reloads nothing"
        );
    }

    #[test]
    fn a_host_that_cannot_linger_starts_at_login_and_says_what_would_fix_it() {
        if !Path::new("/run/systemd/system").is_dir() {
            return;
        }
        let home = host_with_slot("0.9.9");
        let (out, _) = run(home.path(), "Linux", false, &script(true, Some("0.9.9")));
        assert_eq!(
            parse(&out),
            Status::AtLogin {
                remedy: Some("sudo loginctl enable-linger dev".into())
            }
        );
    }

    #[test]
    fn a_mac_host_gets_a_launch_agent_for_both_session_types() {
        let home = host_with_slot("0.9.9");
        let (out, calls) = run(home.path(), "Darwin", true, &script(true, Some("0.9.9")));
        assert_eq!(parse(&out), Status::AtLogin { remedy: None });
        let plist = std::fs::read_to_string(
            home.path()
                .join(format!("Library/LaunchAgents/{}.plist", name())),
        )
        .unwrap();
        assert!(plist.contains("<string>Background</string>"));
        assert!(plist.contains("<key>Crashed</key>"));
        assert!(!calls.contains("launchctl"));
    }

    #[test]
    fn a_host_with_no_slot_for_the_running_version_installs_nothing() {
        let home = tempfile::tempdir().unwrap();
        let (out, _) = run(home.path(), "Darwin", true, &script(true, Some("0.9.9")));
        assert!(matches!(parse(&out), Status::Unavailable(_)));
        assert!(!home.path().join("Library/LaunchAgents").exists());
    }

    #[test]
    fn turning_it_off_removes_the_service_and_the_launcher() {
        let home = host_with_slot("0.9.9");
        run(home.path(), "Darwin", true, &script(true, Some("0.9.9")));
        let (out, _) = run(home.path(), "Darwin", true, &script(false, None));
        assert_eq!(parse(&out), Status::Off);
        assert!(!home
            .path()
            .join(format!("Library/LaunchAgents/{}.plist", name()))
            .exists());
        assert!(!home.path().join(".hyprlayer/server/autostart").exists());
    }

    #[test]
    fn an_unfinished_setup_reads_as_unavailable() {
        assert!(matches!(parse(""), Status::Unavailable(_)));
        assert_eq!(parse("noise\n@autostart boot\n"), Status::On);
    }
}
