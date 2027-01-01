mod child_notices;
mod goal_runners;
mod lead_handoff;
mod lead_threads;
mod merge_line;
mod native_chat;
mod pr_follow;
mod pty_hook_fold;
mod server_switch_over;
mod skill_installs;
mod wire_protocol;
mod workstream_archive;

use crate::Area;

pub const AREAS: &[Area] = &[
    Area {
        name: "child-notices",
        separator: ".",
        checks: child_notices::checks,
    },
    Area {
        name: "goal-runners",
        separator: " ",
        checks: goal_runners::checks,
    },
    Area {
        name: "lead-handoff",
        separator: " ",
        checks: lead_handoff::checks,
    },
    Area {
        name: "lead-threads",
        separator: " ",
        checks: lead_threads::checks,
    },
    Area {
        name: "merge-line",
        separator: " ",
        checks: merge_line::checks,
    },
    Area {
        name: "native-chat",
        separator: ".",
        checks: native_chat::checks,
    },
    Area {
        name: "pr-follow",
        separator: " ",
        checks: pr_follow::checks,
    },
    Area {
        name: "pty-hook-fold",
        separator: ".",
        checks: pty_hook_fold::checks,
    },
    Area {
        name: "server-switch-over",
        separator: " ",
        checks: server_switch_over::checks,
    },
    Area {
        name: "skill-installs",
        separator: " ",
        checks: skill_installs::checks,
    },
    Area {
        name: "wire-protocol",
        separator: ".",
        checks: wire_protocol::checks,
    },
    Area {
        name: "workstream-archive",
        separator: " ",
        checks: workstream_archive::checks,
    },
];
