mod announcements;
mod atom;
mod client;
mod query;
mod ranking;

pub use self::atom::{FeedError, parse_feed};
pub use self::client::{Client, Completion, FeedResults, Request};
pub use self::query::{Feed, PublicationWindow, Query};
