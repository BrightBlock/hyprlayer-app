//! A host's server, started when the host boots: a systemd user unit with lingering on Linux,
//! a LaunchAgent on macOS. Set up over ssh, one round trip after each connect.
//!
//! As on this machine, the service runs a launcher, `~/.hyprlayer/server/autostart/start`,
//! which runs the version slot named in `autostart/target`. The host's version slots never
//! move, so `target` holds a version. `provision::stop_script` points it at an update's target
//! before the stop and puts it back if the stop is refused, and `mark_failed_script` points it
//! at the version a failed target replaced, so the service starts what the next relay would.

use hyprlayer_server::APP_IDENTIFIER;

use super::{render_launchd_plist, render_systemd_unit, sh_quote, Status, LAUNCHD_EXIT};
use crate::hosts::Host;
use crate::ssh::{RemoteScript, Ssh};
use crate::supervisor;

/// systemd gets the server in the shell's place; launchd gets the shell's mapped exit.
fn launcher() -> String {
    format!(
        "#!/bin/sh\n\
         # Written by Hyprlayer. It starts the server version named in target, which Hyprlayer\n\
         # rewrites at each server update. Turn it off in Hyprlayer's Settings, Servers.\n\
         r=\"$HOME/.hyprlayer/server\"\n\
         b=\"$r/$(cat \"$r/autostart/target\")/hyprlayer-server\"\n\
         [ \"$(uname -s)\" = Darwin ] || exec \"$b\" serve\n\
         \"$b\" serve\n\
         {LAUNCHD_EXIT}"
    )
}

const MARK: &str = "@autostart";
/// After `off`: the server the service started still runs.
const LEFT: &str = "left";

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
        // Never `bootout` a job that runs, nor `disable --now`: either would stop a server
        // mid-turn. A job left loaded is unloaded by a later run, once its server has exited.
        return format!(
            "r=\"$HOME/.hyprlayer/server\"; n='{n}'; {unit_dir}; s=''; \
             if [ \"$(uname -s)\" = Darwin ]; then for d in gui user; do j=\"$d/$(id -u)/$n\"; \
             if p=\"$(launchctl print \"$j\" 2>/dev/null)\"; then \
             if printf '%s\\n' \"$p\" | grep -Eq '^[[:space:]]*pid = '; then s=' {LEFT}'; \
             else launchctl bootout \"$j\" >/dev/null 2>&1; fi; fi; done; \
             elif command -v systemctl >/dev/null 2>&1; then \
             systemctl --user disable \"$n.service\" >/dev/null 2>&1; \
             systemctl --user is-active --quiet \"$n.service\" && s=' {LEFT}'; fi; \
             rm -f \"$HOME/Library/LaunchAgents/$n.plist\" \"$u/default.target.wants/$n.service\" \"$u/$n.service\"; \
             command -v systemctl >/dev/null 2>&1 && systemctl --user daemon-reload >/dev/null 2>&1; \
             rm -rf \"$r/autostart\"; echo \"{MARK} off$s\""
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
        launcher = sh_quote(&launcher()),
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
        Some(("off", left)) => Status::Off {
            server_left: left == LEFT,
        },
        Some(("login", "")) => Status::AtLogin { remedy: None },
        Some(("login", user)) => Status::AtLogin {
            remedy: Some(format!("sudo loginctl enable-linger {user}")),
        },
        Some(("none", _)) => Status::Unavailable("there is no server to start there yet".into()),
        Some(("no-systemd", _)) => Status::Unavailable("it doesn't run systemd".into()),
        _ => Status::Unavailable("the setup over ssh didn't finish".into()),
    }
}

/// Installs or removes `host`'s service to match `on`, pointed at `running`. Neither starts or
/// stops a server: as on this machine, a server the service started is left running.
pub async fn apply(host: &Host, ssh: &Ssh, on: bool, running: Option<&str>) -> Status {
    let running = running.filter(|v| crate::provision::shell_safe(v));
    match supervisor::ssh_capture(host, &RemoteScript::sh(&script(on, running)), ssh).await {
        Ok(stdout) => parse(&stdout),
        Err(e) => {
            log::warn!("autostart on {}: {}", host.destination, e.message);
            match on {
                true => Status::Unavailable(e.message),
                false => Status::Off { server_left: false },
            }
        }
    }
}
