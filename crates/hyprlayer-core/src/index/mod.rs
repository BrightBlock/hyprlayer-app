pub mod counts;
pub mod indexer;
pub mod related;
pub mod respell;
pub mod roots;
pub mod search;
mod spelling;
pub mod watcher;

pub use counts::*;
pub use indexer::*;
pub use roots::*;
pub(crate) use spelling::fold;
