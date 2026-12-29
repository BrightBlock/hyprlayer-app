mod pty_ask_fold;
mod pty_reopen;
mod pty_session_row;

use crate::check::Check;

pub fn checks() -> Vec<Box<dyn Check>> {
    [
        pty_ask_fold::checks(),
        pty_session_row::checks(),
        pty_reopen::checks(),
    ]
    .into_iter()
    .flatten()
    .collect()
}
