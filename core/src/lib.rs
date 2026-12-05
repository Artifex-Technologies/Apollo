//! Apollo's core: everything that is not the window. Videos and channels (`model`), the user's library on this device (`library`:
//! subscriptions without an account, the feed, history, saved videos), bringing subscriptions from NewPipe, FreeTube, OpenTubeX and
//! Google Takeout (`import`), and the extractors behind one small interface (`Extractor`).
//!
//! Extractors: `ytdlp` runs yt-dlp (the desktop). The interface is all the app uses, so another one (Invidious's API, or a native
//! one) can take its place without the app changing; iOS cannot run yt-dlp and will need one of those. The subscriptions feed comes
//! first from each channel's RSS feed (`rss`, plain HTTPS, so iOS can use it as it is), with the extractor behind it.
//!
//! Never here: a UI, a desktop-only path, an account, anything sent anywhere but to the extractor's own source.

pub mod import;
pub mod library;
pub mod model;
pub mod rss;
pub mod ytdlp;

use model::{Channel, Details, Video};

#[derive(Debug, Clone, PartialEq)]
pub enum Error {
    /// What is needed is not there (yt-dlp not installed).
    Missing(String),
    Failed(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Missing(s) | Error::Failed(s) => f.write_str(s),
        }
    }
}

/// Where videos come from.
pub trait Extractor: Send + Sync {
    fn search(&self, query: &str, limit: usize) -> Result<Vec<Video>, Error>;
    /// A channel and its latest videos (newest first).
    fn channel(&self, id: &str, limit: usize) -> Result<(Channel, Vec<Video>), Error>;
    /// A video's page: description, chapters, and the streams to play (picture at most `max_height` lines, or sound only).
    fn details(&self, id: &str, max_height: u32, audio_only: bool) -> Result<Details, Error>;
    /// Channels whose name matches `query`, the closest name first (see `channels_first`).
    fn search_channels(&self, _query: &str, _limit: usize) -> Result<Vec<Channel>, Error> {
        Ok(vec![])
    }
}

/// Where the subscriptions feed comes from first: a channel's latest uploads, with their publish times (`rss::Rss`).
pub trait Uploads: Send + Sync {
    /// The channel and its latest `limit` uploads, newest first.
    fn uploads(&self, channel_id: &str, limit: usize) -> Result<(Channel, Vec<Video>), Error>;
}

/// Letters and digits only, lowercase: "Linus Tech Tips" and "linustechtips" are the same name.
fn plain(s: &str) -> String {
    s.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

/// The channel named exactly as searched (ignoring case, spaces and punctuation) goes first, then names that start with it,
/// then the rest in the order the site gave.
pub fn channels_first(query: &str, mut list: Vec<Channel>) -> Vec<Channel> {
    let q = plain(query);
    list.sort_by_key(|c| {
        let n = plain(&c.name);
        if n == q {
            0
        } else if !q.is_empty() && n.starts_with(&q) {
            1
        } else {
            2
        }
    });
    list
}
