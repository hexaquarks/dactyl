mod atom;
mod client;
mod query;

pub use self::atom::{FeedError, parse_feed};
pub use self::client::{Client, Completion, Request};
pub use self::query::Query;
