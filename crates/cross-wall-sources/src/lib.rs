//! Photo sources behind one search call. No UI and no engine dependency.
mod providers;

use std::fmt;
use std::io::Read;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// Generous for an original photo, while refusing a response that is plainly not one.
const MAX_BYTES: u64 = 128 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Source {
    #[default]
    Wallhaven,
    Openverse,
    Commons,
    Picsum,
    Nasa,
}

impl Source {
    pub const ALL: [Source; 5] = [
        Source::Wallhaven,
        Source::Openverse,
        Source::Commons,
        Source::Picsum,
        Source::Nasa,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Source::Wallhaven => "Wallhaven",
            Source::Openverse => "Openverse",
            Source::Commons => "Wikimedia Commons",
            Source::Picsum => "Lorem Picsum",
            Source::Nasa => "NASA Images",
        }
    }

    pub fn home(self) -> &'static str {
        match self {
            Source::Wallhaven => "https://wallhaven.cc",
            Source::Openverse => "https://openverse.org",
            Source::Commons => "https://commons.wikimedia.org",
            Source::Picsum => "https://picsum.photos",
            Source::Nasa => "https://images.nasa.gov",
        }
    }

    pub fn has_search(self) -> bool {
        self != Source::Picsum
    }
}

/// Where to fetch a photo at each size.
#[derive(Debug, Clone, PartialEq)]
pub struct Sources {
    /// The full image, which is what gets downloaded and applied.
    pub original: String,
    /// A small image for the gallery.
    pub thumbnail: String,
    /// A screen-sized image for the preview, when the source offers one smaller than the original.
    pub preview: Option<String>,
}

impl Sources {
    /// What the preview opens: the screen-sized image, or the original.
    pub fn preview_url(&self) -> &str {
        self.preview.as_deref().unwrap_or(&self.original)
    }
}

/// A photo as a source describes it. The wallpaper folder keeps its own record of
/// the credit, so this type can follow the sources without touching saved files.
#[derive(Debug, Clone, PartialEq)]
pub struct Photo {
    /// Prefixed by the source and safe as a file name.
    pub id: String,
    pub width: u32,
    pub height: u32,
    pub url: String,
    pub photographer: String,
    pub photographer_url: String,
    pub src: Sources,
    pub license: String,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Page {
    pub photos: Vec<Photo>,
    pub has_more: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Orientation {
    #[default]
    Any,
    Landscape,
    Portrait,
    Square,
}

impl Orientation {
    /// For sources that cannot filter by shape. An unknown size is kept.
    pub fn accepts(self, width: u32, height: u32) -> bool {
        if width == 0 || height == 0 {
            return true;
        }
        match self {
            Orientation::Any => true,
            Orientation::Landscape => width > height,
            Orientation::Portrait => height > width,
            Orientation::Square => width.abs_diff(height) * 10 <= width.max(height),
        }
    }
}

/// The smallest photo to show. Zero means any size.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MinSize {
    pub width: u32,
    pub height: u32,
}

impl MinSize {
    pub const ANY: MinSize = MinSize {
        width: 0,
        height: 0,
    };

    /// A portrait search for a landscape screen's size wants the same size turned.
    pub fn turned_for(self, orientation: Orientation) -> MinSize {
        if orientation == Orientation::Portrait {
            MinSize {
                width: self.width.min(self.height),
                height: self.width.max(self.height),
            }
        } else {
            self
        }
    }

    /// An unknown size is kept: some sources do not report one.
    pub fn accepts(self, width: u32, height: u32) -> bool {
        width == 0 || height == 0 || (width >= self.width && height >= self.height)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Error {
    Refused,
    RateLimited,
    Network(String),
    Status(u16),
    Malformed(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Error::Refused => write!(f, "The photo source refused the request."),
            Error::RateLimited => write!(f, "The photo source's rate limit was reached. Try again later or pick another source."),
            Error::Network(e) => write!(f, "Could not reach the photo source: {e}"),
            Error::Status(code) => write!(f, "The photo source answered with HTTP {code}."),
            Error::Malformed(e) => write!(f, "The photo source sent an unexpected answer: {e}"),
        }
    }
}

impl std::error::Error for Error {}

/// How far one download has come. Shared between the worker and the screens.
#[derive(Debug, Default)]
pub struct Progress {
    done: AtomicU64,
    total: AtomicU64,
}

impl Progress {
    pub fn set_total(&self, total: u64) {
        self.total.store(total, Ordering::Relaxed);
    }

    pub fn advance(&self, bytes: u64) {
        self.done.fetch_add(bytes, Ordering::Relaxed);
    }

    /// Bytes received, and the full size when the server stated one.
    pub fn read(&self) -> (u64, Option<u64>) {
        let total = self.total.load(Ordering::Relaxed);
        (
            self.done.load(Ordering::Relaxed),
            (total > 0).then_some(total),
        )
    }
}

/// One HTTP GET. A seam so tests run with no network.
pub trait Transport: Send + Sync {
    /// Answers the status and body; an `Err` means no answer at all.
    fn get(&self, url: &str, progress: &Progress) -> Result<(u16, Vec<u8>), String>;
}

/// HTTPS through one agent, so requests to a host reuse its connection.
pub struct Https {
    agent: Result<ureq::Agent, String>,
}

impl Https {
    pub fn new() -> Self {
        let agent = native_tls::TlsConnector::new()
            .map_err(|e| e.to_string())
            .map(|connector| {
                ureq::builder()
                    .tls_connector(Arc::new(connector))
                    .timeout_connect(Duration::from_secs(15))
                    .timeout_read(Duration::from_secs(60))
                    // Wikimedia refuses requests with no descriptive client name.
                    .user_agent(concat!(
                        "cross-wall/",
                        env!("CARGO_PKG_VERSION"),
                        " (https://github.com/an-dr/cross-wall)"
                    ))
                    .build()
            });
        Self { agent }
    }
}

impl Default for Https {
    fn default() -> Self {
        Self::new()
    }
}

impl Transport for Https {
    fn get(&self, url: &str, progress: &Progress) -> Result<(u16, Vec<u8>), String> {
        if !url.starts_with("https://") {
            return Err("only https URLs may be fetched".into());
        }
        let agent = self.agent.as_ref().map_err(Clone::clone)?;
        let response = match agent.get(url).call() {
            Ok(response) => response,
            Err(ureq::Error::Status(code, _)) => return Ok((code, Vec::new())),
            Err(error) => return Err(error.to_string()),
        };
        let status = response.status();
        if let Some(total) = response
            .header("Content-Length")
            .and_then(|v| v.parse().ok())
        {
            progress.set_total(total);
        }
        let mut body = Vec::new();
        let mut reader = response.into_reader();
        let mut chunk = vec![0; 64 * 1024];
        loop {
            let read = reader.read(&mut chunk).map_err(|e| e.to_string())?;
            if read == 0 {
                break;
            }
            body.extend_from_slice(&chunk[..read]);
            progress.advance(read as u64);
            if body.len() as u64 > MAX_BYTES {
                return Err("response too large".into());
            }
        }
        Ok((status, body))
    }
}

impl Default for Client {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone)]
pub struct Client {
    transport: Arc<dyn Transport>,
}

impl Client {
    pub fn new() -> Self {
        Self::with_transport(Arc::new(Https::new()))
    }

    pub fn with_transport(transport: Arc<dyn Transport>) -> Self {
        Self { transport }
    }

    /// One page of results. An empty query means the source's own selection.
    pub fn search(
        &self,
        source: Source,
        query: &str,
        orientation: Orientation,
        min: MinSize,
        page: u32,
    ) -> Result<Page, Error> {
        let min = min.turned_for(orientation);
        let url = providers::url(source, query, orientation, min, page);
        let body = check(self.transport.get(&url, &Progress::default()))?;
        let mut result = providers::parse(source, &body, page)?;
        // Several sources cannot filter by size or shape, so every answer is checked here.
        result
            .photos
            .retain(|p| orientation.accepts(p.width, p.height) && min.accepts(p.width, p.height));
        Ok(result)
    }

    /// A small version of the photo. Thumbnail services can fail for images that
    /// still exist, as Openverse's proxy does, so this falls back to the original.
    pub fn download_thumbnail(&self, photo: &Photo) -> Result<Vec<u8>, Error> {
        self.download(&photo.src.thumbnail)
            .or_else(|_| self.download(&photo.src.original))
    }

    /// Downloads an image from a URL a source gave.
    pub fn download(&self, url: &str) -> Result<Vec<u8>, Error> {
        self.download_tracked(url, &Progress::default())
    }

    /// As `download`, reporting bytes received as they arrive.
    pub fn download_tracked(&self, url: &str, progress: &Progress) -> Result<Vec<u8>, Error> {
        check(self.transport.get(url, progress))
    }
}

fn check(answer: Result<(u16, Vec<u8>), String>) -> Result<Vec<u8>, Error> {
    match answer.map_err(Error::Network)? {
        (200, body) => Ok(body),
        (401 | 403, _) => Err(Error::Refused),
        (429, _) => Err(Error::RateLimited),
        (code, _) => Err(Error::Status(code)),
    }
}

#[cfg(test)]
mod tests;
