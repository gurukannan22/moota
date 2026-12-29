//! Opens an encrypted chat backup with the user's key and exports private, readable pages.

mod chats;
mod crypt;
mod export;
mod names;

pub use crypt::{clear_leftovers, Key};
pub use export::{export, Exported, Progress};

pub(crate) use crypt::clear_leftovers_and_empty_dir;
