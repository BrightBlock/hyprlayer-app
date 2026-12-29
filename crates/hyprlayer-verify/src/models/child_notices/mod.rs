mod child_relays;
mod child_turn_ends;

use crate::check::Check;

pub fn checks() -> Vec<Box<dyn Check>> {
    child_turn_ends::checks()
        .into_iter()
        .chain(child_relays::checks())
        .collect()
}
