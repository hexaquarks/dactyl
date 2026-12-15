mod announcements;
mod atom;
mod client;
mod coverage;
mod query;
mod ranking;

pub use self::atom::{FeedError, SearchPage, parse_feed, parse_search_page};
pub use self::client::{Client, Completion, FeedResults, Request};
pub use self::coverage::{CoverageCompletion, CoverageRequest, CoverageResult};
pub use self::query::{Feed, PublicationWindow, Query};
pub(crate) use self::query::{MAX_RESULTS, RANKING_SAMPLE_SIZE};
