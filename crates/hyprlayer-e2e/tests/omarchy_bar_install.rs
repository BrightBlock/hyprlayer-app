#![cfg(unix)] // windows: Omarchy is a Linux-only desktop shell whose CLI and plugin layout exist only on Unix

use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use hyprlayer_client::omarchy_bar::{
    MARKER_FILE, ManagerConfig, PluginAssets, RecordState, load_record, refresh_status,
    set_enabled, sync_on_startup,
};
use hyprlayer_e2e::{Journey, Sandbox, json};

const FAKE_OMARCHY: &str = r#"#!/bin/sh
set -eu
STATE_DIR="@STATE_DIR@"
LOG="$STATE_DIR/calls.log"
printf '%s\n' "$*" >> "$LOG"

if [ -f "$STATE_DIR/hang" ]; then
  sleep 5
fi

if [ -f "$STATE_DIR/shell_down" ]; then
  echo "omarchy-shell is not running" >&2
  exit 1
fi

case "$1 ${2:-}" in
  "plugin list")
    if [ -f "$STATE_DIR/enabled" ]; then
      printf '[{"id":"hyprlayer.status","enabled":true}]\n'
    else
      printf '[{"id":"hyprlayer.status","enabled":false}]\n'
    fi
    ;;
  "plugin validate")
    if [ -f "$STATE_DIR/fail_validate" ]; then
      echo "omarchy-plugin-validate: rejected" >&2
      exit 1
    fi
    dir="${3:-}"
    [ -d "$dir" ] || exit 1
    [ -f "$dir/manifest.json" ] || exit 1
    link="$(find "$dir" -type l -print -quit 2>/dev/null || true)"
    [ -z "$link" ] || { echo "symlinks are not allowed" >&2; exit 1; }
    ;;
  "shell shell")
    ;;
  "bar put")
    if [ -f "$STATE_DIR/fail_put_silent" ]; then
      echo "omarchy-shell is not running; hyprlayer.status was not put on the bar" >&2
      exit 0
    fi
    touch "$STATE_DIR/enabled"
    echo "hyprlayer.status is on the bar"
    ;;
  "plugin disable")
    rm -f "$STATE_DIR/enabled"
    echo "Disabled hyprlayer.status"
    ;;
  *)
    echo "unexpected command: $*" >&2
    exit 1
    ;;
esac
"#;

fn write_fake_omarchy(dir: &Path, state_dir: &Path) -> PathBuf {
    std::fs::create_dir_all(dir).expect("create fake bin dir");
    std::fs::create_dir_all(state_dir).expect("create fake state dir");
    let script = FAKE_OMARCHY.replace("@STATE_DIR@", &state_dir.display().to_string());
    let path = dir.join("omarchy");
    std::fs::write(&path, script).expect("write fake omarchy");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
        .expect("chmod fake omarchy");
    path
}

fn read_calls(state_dir: &Path) -> Vec<String> {
    std::fs::read_to_string(state_dir.join("calls.log"))
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

fn clear_calls(state_dir: &Path) {
    let _ = std::fs::remove_file(state_dir.join("calls.log"));
}

#[tokio::test]
async fn omarchy_bar_install() {
    let sandbox = Sandbox::new();
    let mut j = Journey::new("omarchy_bar_install", &sandbox);

    let omarchy_dir = sandbox.root.join("home with spaces/.config/omarchy");
    let app_data = sandbox.root.join("app data");
    let bin_dir = sandbox.root.join("bin with spaces");
    let state_dir = sandbox.root.join("fake-state");
    std::fs::create_dir_all(&omarchy_dir).expect("create omarchy config dir");
    std::fs::create_dir_all(&app_data).expect("create app data dir");
    let omarchy_bin = write_fake_omarchy(&bin_dir, &state_dir);

    let mut cfg = ManagerConfig::new(omarchy_dir.clone(), app_data.clone(), omarchy_bin, "0.11.0");
    cfg.command_timeout = Duration::from_millis(400);
    cfg.put_timeout = Duration::from_millis(600);

    j.step("first run installs and places widget with no shell.json");
    let first = sync_on_startup(&cfg).await;
    let calls_first = read_calls(&state_dir);
    let plugin_dir = cfg.plugin_dir();
    let has_marker = plugin_dir.join(MARKER_FILE).is_file();
    let has_panel = plugin_dir.join("Panel.qml").is_file();
    let put_once = calls_first
        .iter()
        .filter(|c| c.starts_with("bar put "))
        .count();
    let validated = calls_first
        .iter()
        .any(|c| c.starts_with("plugin validate "));
    let rescanned = calls_first.iter().any(|c| c == "shell shell rescanPlugins");
    j.guard(
        "first_run_places_with_no_shell_json",
        first.on
            && first.can_toggle
            && first.record == RecordState::Placed
            && first.note.is_none()
            && has_marker
            && has_panel
            && put_once == 1
            && validated
            && rescanned
            && load_record(&app_data) == Ok(RecordState::Placed),
        json!({
            "status": first,
            "hasMarker": has_marker,
            "hasPanel": has_panel,
            "putCount": put_once,
            "validated": validated,
            "rescanned": rescanned,
        }),
    );

    j.step("upgrade while placed refreshes files without calling bar put");
    clear_calls(&state_dir);
    let mut cfg_v2 = cfg.clone();
    cfg_v2.assets = PluginAssets::bundled("0.11.1");
    let upgraded = sync_on_startup(&cfg_v2).await;
    let calls_upgrade = read_calls(&state_dir);
    let upgrade_puts = calls_upgrade
        .iter()
        .filter(|c| c.starts_with("bar put "))
        .count();
    let upgrade_rescans = calls_upgrade
        .iter()
        .filter(|c| *c == "shell shell rescanPlugins")
        .count();
    let marker_v2 = std::fs::read_to_string(plugin_dir.join(MARKER_FILE)).unwrap_or_default();
    j.guard(
        "upgrade_while_placed_refreshes_without_put",
        upgraded.on
            && upgraded.record == RecordState::Placed
            && upgraded.note.is_none()
            && upgrade_puts == 0
            && upgrade_rescans == 1
            && marker_v2.contains("0.11.1"),
        json!({
            "status": upgraded,
            "putCount": upgrade_puts,
            "rescanCount": upgrade_rescans,
        }),
    );

    j.step("user removal flips record off and stays off");
    clear_calls(&state_dir);
    let _ = std::fs::remove_file(state_dir.join("enabled"));
    let removed_by_hand = sync_on_startup(&cfg_v2).await;
    let calls_after_remove = read_calls(&state_dir);
    let puts_after_remove = calls_after_remove
        .iter()
        .filter(|c| c.starts_with("bar put "))
        .count();
    j.guard(
        "removed_by_hand_flips_record_off_and_never_reputs",
        !removed_by_hand.on
            && removed_by_hand.can_toggle
            && removed_by_hand.record == RecordState::Off
            && puts_after_remove == 0
            && load_record(&app_data) == Ok(RecordState::Off),
        json!({
            "status": removed_by_hand,
            "putCount": puts_after_remove,
        }),
    );

    j.step("upgrade while off leaves files and bar untouched");
    clear_calls(&state_dir);
    let mut cfg_v3 = cfg_v2.clone();
    cfg_v3.assets = PluginAssets::bundled("0.11.2");
    let off_upgrade = sync_on_startup(&cfg_v3).await;
    let calls_off_upgrade = read_calls(&state_dir);
    let marker_still_v2 = std::fs::read_to_string(plugin_dir.join(MARKER_FILE)).unwrap_or_default();
    j.guard(
        "upgrade_while_off_leaves_files_and_bar_alone",
        !off_upgrade.on
            && off_upgrade.record == RecordState::Off
            && !calls_off_upgrade
                .iter()
                .any(|c| c.starts_with("bar put ") || c.starts_with("plugin validate "))
            && marker_still_v2.contains("0.11.1"),
        json!({
            "status": off_upgrade,
            "calls": calls_off_upgrade,
        }),
    );

    j.step("toggle on restores and refreshes");
    clear_calls(&state_dir);
    let reenabled = set_enabled(&cfg_v3, true).await;
    let marker_v3 = std::fs::read_to_string(plugin_dir.join(MARKER_FILE)).unwrap_or_default();
    j.guard(
        "toggle_on_restores_and_refreshes",
        reenabled.on
            && reenabled.can_toggle
            && reenabled.record == RecordState::Placed
            && marker_v3.contains("0.11.2"),
        json!({ "status": reenabled }),
    );

    j.step("toggle off removes unmodified folder");
    clear_calls(&state_dir);
    let turned_off = set_enabled(&cfg_v3, false).await;
    j.guard(
        "toggle_off_disables_and_removes_unmodified_folder",
        !turned_off.on
            && turned_off.can_toggle
            && turned_off.record == RecordState::Off
            && turned_off.note.is_none()
            && !plugin_dir.exists(),
        json!({
            "status": turned_off,
            "folderExists": plugin_dir.exists(),
        }),
    );

    j.step("user-edited files are never overwritten or deleted");
    let back_on = set_enabled(&cfg_v3, true).await;
    std::fs::write(plugin_dir.join("Panel.qml"), "// user edit\n").expect("edit Panel.qml");
    let mut cfg_v4 = cfg_v3.clone();
    cfg_v4.assets = PluginAssets::bundled("0.11.3");
    let edited_sync = sync_on_startup(&cfg_v4).await;
    let edited_content = std::fs::read_to_string(plugin_dir.join("Panel.qml")).unwrap_or_default();
    let edited_off = set_enabled(&cfg_v4, false).await;
    let kept_after_off = plugin_dir.join("Panel.qml").is_file();
    j.guard(
        "user_edited_files_never_overwritten_or_deleted",
        back_on.on
            && edited_sync.on
            && edited_sync.note.is_some()
            && !edited_sync.note_is_error
            && edited_content == "// user edit\n"
            && !edited_off.on
            && kept_after_off,
        json!({
            "editedSync": edited_sync,
            "editedOff": edited_off,
            "keptAfterOff": kept_after_off,
        }),
    );

    j.step("foreign folder is left alone");
    std::fs::remove_dir_all(&plugin_dir).expect("clear edited folder");
    std::fs::create_dir_all(&plugin_dir).expect("create foreign folder");
    std::fs::write(
        plugin_dir.join("manifest.json"),
        "{\"id\":\"hyprlayer.status\"}\n",
    )
    .expect("write foreign manifest");
    let foreign_sync = sync_on_startup(&cfg_v4).await;
    let foreign_toggle = set_enabled(&cfg_v4, true).await;
    let foreign_untouched = !plugin_dir.join(MARKER_FILE).exists()
        && std::fs::read_to_string(plugin_dir.join("manifest.json")).unwrap_or_default()
            == "{\"id\":\"hyprlayer.status\"}\n";
    j.guard(
        "foreign_folder_left_alone",
        !foreign_sync.can_toggle
            && foreign_sync.note_is_error
            && !foreign_toggle.can_toggle
            && foreign_untouched,
        json!({
            "foreignSync": foreign_sync,
            "foreignUntouched": foreign_untouched,
        }),
    );
    std::fs::remove_dir_all(&plugin_dir).expect("clear foreign folder");

    j.step("broken shell.json is refused without editing it");
    let shell_json = cfg_v4.shell_json_path();
    std::fs::write(&shell_json, "{not json").expect("write broken shell.json");
    let broken_json = refresh_status(&cfg_v4).await;
    std::fs::write(&shell_json, r#"{"version":2,"bar":{"layout":{}}}"#)
        .expect("write wrong version shell.json");
    let wrong_version = refresh_status(&cfg_v4).await;
    std::fs::write(&shell_json, r#"{"version":1,"bar":{"layout":[]}}"#)
        .expect("write bad layout shell.json");
    let bad_layout = refresh_status(&cfg_v4).await;
    let shell_json_preserved = std::fs::read_to_string(&shell_json).unwrap_or_default()
        == r#"{"version":1,"bar":{"layout":[]}}"#;
    j.guard(
        "broken_shell_json_refused_and_never_edited",
        !broken_json.can_toggle
            && broken_json.note_is_error
            && !wrong_version.can_toggle
            && wrong_version.note_is_error
            && !bad_layout.can_toggle
            && bad_layout.note_is_error
            && shell_json_preserved,
        json!({
            "broken": broken_json.note,
            "wrongVersion": wrong_version.note,
            "badLayout": bad_layout.note,
        }),
    );
    std::fs::write(
        &shell_json,
        r#"{"version":1,"bar":{"layout":{"right":[]}}}"#,
    )
    .expect("write valid shell.json");

    j.step("shell not running, timeout, missing binary, validation, read-only, and silent put failures");
    std::fs::write(state_dir.join("shell_down"), "1").expect("mark shell down");
    let shell_down = refresh_status(&cfg_v4).await;
    std::fs::remove_file(state_dir.join("shell_down")).expect("clear shell down");
    j.guard(
        "shell_not_running_blocked",
        !shell_down.can_toggle && shell_down.note_is_error,
        json!({ "status": shell_down }),
    );

    std::fs::write(state_dir.join("hang"), "1").expect("mark hang");
    let started = std::time::Instant::now();
    let timed_out = refresh_status(&cfg_v4).await;
    let elapsed = started.elapsed();
    std::fs::remove_file(state_dir.join("hang")).expect("clear hang");
    j.guard(
        "hanging_omarchy_times_out_and_kills_child",
        !timed_out.can_toggle && timed_out.note_is_error && elapsed < Duration::from_secs(3),
        json!({
            "status": timed_out,
            "withinBudget": elapsed < Duration::from_secs(3),
        }),
    );

    let mut cfg_missing = cfg_v4.clone();
    cfg_missing.omarchy_bin = sandbox.root.join("no-such-omarchy-bin");
    let missing_bin = refresh_status(&cfg_missing).await;
    j.guard(
        "missing_omarchy_command_reported",
        !missing_bin.can_toggle && missing_bin.note_is_error,
        json!({ "status": missing_bin }),
    );

    std::fs::write(state_dir.join("fail_validate"), "1").expect("mark validate fail");
    let validate_fail = set_enabled(&cfg_v4, true).await;
    std::fs::remove_file(state_dir.join("fail_validate")).expect("clear validate fail");
    let leftover_tmp = std::fs::read_dir(cfg_v4.plugins_dir())
        .into_iter()
        .flatten()
        .flatten()
        .any(|e| e.file_name().to_string_lossy().contains(".tmp."));
    j.guard(
        "validation_failure_cleans_staging_dir",
        !validate_fail.can_toggle
            && validate_fail.note_is_error
            && !plugin_dir.exists()
            && !leftover_tmp,
        json!({
            "status": validate_fail,
            "leftoverTmp": leftover_tmp,
        }),
    );

    let plugins_dir = cfg_v4.plugins_dir();
    std::fs::create_dir_all(&plugins_dir).expect("ensure plugins dir");
    std::fs::set_permissions(&plugins_dir, std::fs::Permissions::from_mode(0o555))
        .expect("chmod plugins dir read-only");
    let ro_result = set_enabled(&cfg_v4, true).await;
    std::fs::set_permissions(&plugins_dir, std::fs::Permissions::from_mode(0o755))
        .expect("restore plugins dir permissions");
    j.guard(
        "read_only_plugins_dir_fails_cleanly",
        !ro_result.can_toggle && ro_result.note_is_error && !plugin_dir.exists(),
        json!({ "status": ro_result }),
    );

    std::fs::write(state_dir.join("fail_put_silent"), "1").expect("mark silent put failure");
    let silent_put = set_enabled(&cfg_v4, true).await;
    std::fs::remove_file(state_dir.join("fail_put_silent")).expect("clear silent put failure");
    j.guard(
        "silent_exit_zero_put_failure_detected",
        !silent_put.on && !silent_put.can_toggle && silent_put.note_is_error,
        json!({ "status": silent_put }),
    );

    j.finish();
}
