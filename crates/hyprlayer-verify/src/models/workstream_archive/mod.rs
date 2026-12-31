mod archive_move;
mod auto_recheck;
mod link_deletes;

use crate::check::Check;

pub fn checks() -> Vec<Box<dyn Check>> {
    archive_move::checks()
        .into_iter()
        .chain(link_deletes::checks())
        .chain(auto_recheck::checks())
        .collect()
}
