//! Fast image resizing, cropping and encoding, with a signed image URL route, for
//! [Laravel for Rust](https://laravel.com/rust).
//!
//! Read an image, change it, and encode it:
//!
//! ```
//! use laravel_image::Image;
//!
//! let image = Image::create(1200, 800);
//!
//! let thumbnail = image.cover(300, 300).to_jpeg(80)?;
//! # Ok::<(), laravel_image::Error>(())
//! ```
//!
//! Inside the application, [`ImageServiceProvider`] serves the [`show`] route at `/img/{*path}`,
//! which resizes images from a disk on request and caches the result. [`url`] builds its signed
//! URLs.

mod command;
mod image;
mod route;
mod transform;
mod webp;

#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct ReadmeDoctests;

use std::fmt;

use laravel::config::{Config, Env, Section};
use laravel::container::{Container, Registrar};
use laravel::context::Context;
use laravel::errors::Status;
use laravel::foundation::ServiceProvider;

pub use crate::command::clear;
pub use crate::image::{DEFAULT_MAX_PIXELS, Format, Image, Position};
pub use crate::route::{ImageResponse, show, url};
pub use crate::transform::{Fit, Transform};

/// How images are read, encoded, served and cached.
///
/// The service provider reads each field from its `IMAGE_*` environment variable, and refuses to
/// boot the application with values that can't work. Change them in `.env`, or in `with_config`:
///
/// ```
/// use laravel_image::ImageConfig;
///
/// let config = ImageConfig {
///     max_dimension: 2000,
///     ..ImageConfig::default()
/// };
/// ```
///
/// Its `Debug` output hides the signing key.
#[derive(Clone, PartialEq, Eq, Section)]
pub struct ImageConfig {
    /// The most pixels an image may have. A larger one is refused from its header, before it's
    /// decoded, and so is a result that would be larger.
    #[env("IMAGE_MAX_PIXELS", default = 40_000_000)]
    pub max_pixels: u64,
    /// The quality from 1 to 100 for lossy formats, when the URL doesn't set `q`.
    #[env("IMAGE_QUALITY", default = 80)]
    pub quality: u8,
    /// The format the route encodes to when the URL doesn't set `fm`. `None` uses the format the
    /// path's extension names, or JPEG.
    #[env("IMAGE_FORMAT")]
    pub format: Option<Format>,
    /// The key image URLs are signed with. `None` uses `APP_KEY`.
    #[env("IMAGE_SIGN_KEY")]
    pub sign_key: Option<String>,
    /// The disk the route reads images from. `None` uses the default disk.
    #[env("IMAGE_SOURCE_DISK")]
    pub source_disk: Option<String>,
    /// The disk the route caches its results on. `None` uses the default disk.
    #[env("IMAGE_CACHE_DISK")]
    pub cache_disk: Option<String>,
    /// The directory on the cache disk that holds the results.
    #[env("IMAGE_CACHE_PATH", default = ".image-cache")]
    pub cache_path: String,
    /// The largest width or height the URL may ask for, in pixels, after the `dpr`.
    #[env("IMAGE_MAX_DIMENSION", default = 4000)]
    pub max_dimension: u32,
    /// Seconds browsers and CDNs may keep a result, in `Cache-Control`.
    #[env("IMAGE_MAX_AGE", default = 31_536_000)]
    pub max_age: u32,
    /// Whether only the browser may keep a result, with `Cache-Control: private`, and not a CDN
    /// or other shared cache. Turn it on when the route is behind auth middleware.
    #[env("IMAGE_PRIVATE", default = false)]
    pub private: bool,
    /// The URI prefix the route is served at. An empty string, set in `with_config`, registers no
    /// route, for an application that mounts [`show`] itself.
    #[env("IMAGE_ROUTE", default = "/img")]
    pub route: String,
}

impl fmt::Debug for ImageConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ImageConfig")
            .field("max_pixels", &self.max_pixels)
            .field("quality", &self.quality)
            .field("format", &self.format)
            .field("sign_key", &self.sign_key.as_ref().map(|_| "[redacted]"))
            .field("source_disk", &self.source_disk)
            .field("cache_disk", &self.cache_disk)
            .field("cache_path", &self.cache_path)
            .field("max_dimension", &self.max_dimension)
            .field("max_age", &self.max_age)
            .field("private", &self.private)
            .field("route", &self.route)
            .finish()
    }
}

impl ImageConfig {
    /// Checks that the config can work.
    ///
    /// # Errors
    ///
    /// Fails when `max_pixels`, `max_dimension` or `quality` is 0, `quality` is over 100, `route`
    /// doesn't start with `/`, or `cache_path` is the disk's root or has a `.`, `..` or `\\` in it.
    pub fn validate(&self) -> Result<(), Error> {
        if self.max_pixels == 0 {
            return Err(Error::InvalidConfig("the pixel limit must be at least 1"));
        }
        if self.max_dimension == 0 {
            return Err(Error::InvalidConfig("the largest width or height must be at least 1"));
        }
        if !(1..=100).contains(&self.quality) {
            return Err(Error::InvalidConfig("the quality must be 1 to 100"));
        }
        if !self.route.is_empty() && !self.route.starts_with('/') {
            return Err(Error::InvalidConfig("the route must start with /"));
        }
        // `image:clear` deletes this directory, so it may never be the disk's root or outside it.
        let cache_path = self.cache_path.trim_matches('/');
        if cache_path.is_empty()
            || cache_path.contains('\\')
            || cache_path.split('/').any(|part| matches!(part, "" | "." | ".."))
        {
            return Err(Error::InvalidConfig(
                "the cache path must be a directory below the disk's root",
            ));
        }

        Ok(())
    }
}

/// What can go wrong with an image, a URL or a config. As a handler's error, each has its own
/// status.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error, Status)]
#[non_exhaustive]
pub enum Error {
    /// The image has more pixels than the limit, from its header or as a result.
    #[error("the image is {width} by {height} pixels, over the limit of {max_pixels}")]
    #[status(422)]
    TooLarge {
        /// The width in pixels.
        width: u32,
        /// The height in pixels.
        height: u32,
        /// The limit.
        max_pixels: u64,
    },
    /// Decoding or resizing the image would take more working memory than the pixel limit allows:
    /// 4 bytes a pixel of it, and 1 MiB more for tables.
    #[error("the image needs {bytes} bytes of working memory, over the limit of {max_bytes}")]
    #[status(422)]
    WorkingMemory {
        /// The bytes it would take.
        bytes: u64,
        /// The limit in bytes.
        max_bytes: u64,
    },
    /// The source file is larger than the route reads.
    #[error("the file is over the limit of {max_size} bytes")]
    #[status(422)]
    FileTooLarge {
        /// The limit in bytes.
        max_size: u64,
    },
    /// The bytes are in a format this crate doesn't read or write.
    #[error("unsupported image format: {0}")]
    #[status(422)]
    UnsupportedFormat(String),
    /// The bytes aren't a valid image.
    #[error("the image couldn't be read: {0}")]
    #[status(422)]
    Decode(String),
    /// The encoder failed.
    #[error("the image couldn't be encoded: {0}")]
    Encode(String),
    /// A URL parameter is unknown, repeated or out of range.
    #[error("invalid image parameter: {0}")]
    #[status(400)]
    InvalidParameter(String),
    /// The URL's signature is missing or doesn't match.
    #[error("the image URL's signature is missing or wrong")]
    #[status(403)]
    InvalidSignature,
    /// An [`ImageConfig`] value that can't work.
    #[error("invalid image config: {0}")]
    InvalidConfig(&'static str),
}

/// Sets the default [`ImageConfig`] and registers the [`show`] route at `IMAGE_ROUTE`, without
/// sessions or CSRF. Change the config in `with_config`:
///
/// ```
/// use laravel::Application;
/// use laravel_image::{ImageConfig, ImageServiceProvider};
///
/// Application::configure()
///     .with_providers(|providers| {
///         providers.add(ImageServiceProvider);
///     })
///     .with_config(|config, _| {
///         config.section_mut::<ImageConfig>().max_dimension = 2000;
///     });
/// ```
#[derive(Clone, Copy, Debug, Default)]
pub struct ImageServiceProvider;

impl ServiceProvider for ImageServiceProvider {
    fn config(&self, config: &mut Config, env: &Env) {
        config.discover(env!("CARGO_CRATE_NAME"), env);
    }

    fn register(&self, app: &mut Registrar) {
        app.discover(env!("CARGO_CRATE_NAME"));

        let prefix = app
            .config()
            .section::<ImageConfig>()
            .route
            .trim_end_matches('/')
            .to_owned();
        if prefix.is_empty() {
            return;
        }

        app.routing().routes(move |route| {
            route.get(&format!("{prefix}/{{*path}}"), show);
        });
    }

    /// Stops the application from starting with a config that can't work.
    async fn boot(&self, app: &Container) -> laravel::Result<()> {
        let config = app.config().section::<ImageConfig>();
        config.validate()?;
        let has_key = config
            .sign_key
            .as_deref()
            .or(app.config().app.key.as_deref())
            .is_some_and(|key| !key.is_empty());
        if !config.route.is_empty() && !has_key {
            return Err(Error::InvalidConfig("set IMAGE_SIGN_KEY or APP_KEY to sign image URLs").into());
        }

        Ok(())
    }
}

/// The application's pixel limit, or [`DEFAULT_MAX_PIXELS`] outside an application.
fn max_pixels() -> u64 {
    Context::current()
        .and_then(|_| laravel::config().get::<ImageConfig>().map(|config| config.max_pixels))
        .unwrap_or(DEFAULT_MAX_PIXELS)
}
