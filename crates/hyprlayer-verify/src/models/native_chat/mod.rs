mod agy_turns;
mod codex_turns;
mod cut_reply;
mod failed_start;
mod held_reads;
mod kept_sends;
mod lead_notices;
mod old_harness;
mod open_code_turns;
mod parked_sends;
mod pty_resume;
mod restart_wake;
mod rewind_owed;
mod session_sync;
mod session_turns;
mod start_crashes;
mod stop_mark;

use crate::check::Check;

pub fn checks() -> Vec<Box<dyn Check>> {
    [
        agy_turns::checks(),
        codex_turns::checks(),
        cut_reply::checks(),
        failed_start::checks(),
        held_reads::checks(),
        kept_sends::checks(),
        lead_notices::checks(),
        old_harness::checks(),
        open_code_turns::checks(),
        parked_sends::checks(),
        pty_resume::checks(),
        restart_wake::checks(),
        rewind_owed::checks(),
        session_sync::checks(),
        session_turns::checks(),
        start_crashes::checks(),
        stop_mark::checks(),
    ]
    .into_iter()
    .flatten()
    .collect()
}
