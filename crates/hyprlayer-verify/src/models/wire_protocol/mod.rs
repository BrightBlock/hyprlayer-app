mod event_gaps;
mod stream_credit;

use crate::check::Check;

pub fn checks() -> Vec<Box<dyn Check>> {
    vec![stream_credit::check(), event_gaps::check()]
}
