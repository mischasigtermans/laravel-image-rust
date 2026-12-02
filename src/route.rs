//! The image route, its signed URLs, and [`ImageResponse`].

use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};
use std::time::UNIX_EPOCH;

use laravel::axum::body::Body;
use laravel::http::{HeaderValue, IntoResponse, Request, Response, StatusCode, header};
use laravel::routing::Params;
use laravel::storage::{self, Disk, InvalidPath, NotFound, TooLarge};
use sha2::{Digest, Sha256};
use tokio::sync::{Mutex as AsyncMutex, OwnedSemaphorePermit, Semaphore};

use crate::image::{Format, Image};
use crate::transform::{Transform, constant_time_eq, sign};
use crate::{Error, ImageConfig};

/// The largest source file the route reads: 64 MiB.
const MAX_SOURCE_BYTES: u64 = 64 * 1024 * 1024;

/// An encoded image as a response, with its `Content-Type`, `Content-Length` and an `ETag` of
/// its contents.
///
/// ```
/// use laravel::http::IntoResponse;
/// use laravel_image::{Format, Image, ImageResponse};
///
/// async fn avatar() -> laravel::Result<ImageResponse> {
///     let image = Image::create(512, 512).cover(128, 128);
///
///     Ok(ImageResponse::new(image.to_png()?, Format::Png).max_age(3600))
/// }
/// ```
#[derive(Clone, Debug)]
pub struct ImageResponse {
    bytes: Vec<u8>,
    format: Format,
    etag: Option<String>,
    max_age: Option<u32>,
    private: bool,
}

impl ImageResponse {
    /// A response with `bytes` encoded in `format`.
    #[must_use]
    pub fn new(bytes: Vec<u8>, format: Format) -> Self {
        Self {
            bytes,
            format,
            etag: None,
            max_age: None,
            private: false,
        }
    }

    /// Lets browsers and CDNs keep the image for `seconds`, with
    /// `Cache-Control: public, max-age=...`.
    #[must_use]
    pub fn max_age(mut self, seconds: u32) -> Self {
        self.max_age = Some(seconds);
        self
    }

    /// The encoded image.
    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// The format the image is encoded in.
    #[must_use]
    pub fn format(&self) -> Format {
        self.format
    }

    fn with_etag(mut self, etag: String) -> Self {
        self.etag = Some(etag);
        self
    }

    fn private(mut self, private: bool) -> Self {
        self.private = private;
        self
    }
}

impl IntoResponse for ImageResponse {
    fn into_response(self) -> Response {
        let etag = self.etag.unwrap_or_else(|| hex(&Sha256::digest(&self.bytes)[..16]));
        let mut response = laravel::axum::http::Response::builder()
            .header(header::CONTENT_TYPE, self.format.mime_type())
            .header(header::CONTENT_LENGTH, self.bytes.len())
            .header(header::ETAG, format!("\"{etag}\""))
            .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff");
        if let Some(seconds) = self.max_age {
            response = response.header(header::CACHE_CONTROL, cache_control(seconds, self.private));
        }

        Response::from_http(response.body(Body::from(self.bytes)).expect("the headers are valid"))
    }
}

/// `GET /img/{*path}`: the image at `path` on `IMAGE_SOURCE_DISK`, transformed by the signed
/// query string, such as `?w=400&h=300&fit=cover&fm=webp&s=...`.
///
/// Build its URLs with [`url`]. The service provider registers the route at `IMAGE_ROUTE`. To
/// mount it yourself, set the route to an empty string in `with_config` and register this
/// handler on a URI that ends in `{*path}`.
///
/// It answers `400` for an unknown or invalid parameter, `403` for a missing or wrong
/// signature, `404` for a missing file, and `422` for a file that isn't an image, is over 64 MiB,
/// or is over `IMAGE_MAX_PIXELS` or would need more to resize. The result is cached on
/// `IMAGE_CACHE_DISK`, and a request with a matching `If-None-Match`, or `*`, gets a `304`.
/// Requests for a result that's being made wait for it instead of making it again.
///
/// # Errors
///
/// Fails as above, and when a disk fails.
pub async fn show(Params(path): Params<String>, request: Request) -> laravel::Result<Response> {
    let config = laravel::config().section::<ImageConfig>().clone();

    let (transform, signature) = Transform::parse(request.uri().query().unwrap_or(""))?;
    let expected = sign(&signing_key(&config)?, &path, &transform);
    if !signature.is_some_and(|signature| constant_time_eq(signature.as_bytes(), expected.as_bytes())) {
        return Err(Error::InvalidSignature.into());
    }
    transform.validate(&config)?;

    let source_disk = config
        .source_disk
        .clone()
        .unwrap_or_else(|| laravel::config().filesystems.default.clone());
    let source = storage::disk(&source_disk)?;
    let metadata = source.metadata(&path).await.map_err(not_found)?;
    if metadata.size > MAX_SOURCE_BYTES {
        return Err(Error::FileTooLarge {
            max_size: MAX_SOURCE_BYTES,
        }
        .into());
    }
    let modified = metadata
        .last_modified
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |since| since.as_nanos());
    let format = transform
        .output_format()
        .or(config.format)
        .or_else(|| Format::from_path(&path))
        .unwrap_or(Format::Jpeg);
    let quality = transform.output_quality().unwrap_or(config.quality);
    let key = cache_key(
        &source_disk,
        &path,
        &transform,
        format,
        quality,
        config.max_pixels,
        (metadata.size, modified),
    );

    if fresh(&request, &key) {
        let mut response = Response::new(Body::empty()).with_status(StatusCode::NOT_MODIFIED);
        response.headers_mut().insert(header::ETAG, etag_header(&key));
        response
            .headers_mut()
            .insert(header::CACHE_CONTROL, cache_control(config.max_age, config.private));
        return Ok(response);
    }

    let cache = disk(config.cache_disk.as_deref())?;
    let cache_file = format!(
        "{}/{}/{key}.{}",
        config.cache_path.trim_matches('/'),
        path.trim_start_matches('/'),
        format.extension()
    );
    let respond = |bytes| {
        ImageResponse::new(bytes, format)
            .with_etag(key.clone())
            .max_age(config.max_age)
            .private(config.private)
            .into_response()
    };

    let max_cached = max_cached_bytes(config.max_pixels);
    if let Some(bytes) = read_cache(&cache, &cache_file, max_cached).await? {
        return Ok(respond(bytes));
    }

    // One request makes the image while the others for it wait, then read it from the cache.
    let making = in_flight(&cache_file).lock_owned().await;
    if let Some(bytes) = read_cache(&cache, &cache_file, max_cached).await? {
        return Ok(respond(bytes));
    }

    // The CPU slot is taken before the task starts, so a full queue holds no tasks. The task holds
    // the slot and the lock until the result is cached, so a client that disconnects can't free
    // them early or throw the result away.
    let permit = permit().await;
    let max_pixels = config.max_pixels;
    let bytes = laravel::task::spawn(async move {
        let bytes = generate(&source, &path, transform, format, quality, max_pixels).await?;
        if bytes.len() as u64 <= max_cached
            && let Err(error) = cache.put(&cache_file, bytes.as_slice()).await
        {
            laravel::report(error);
        }
        drop((permit, making));
        Ok::<_, laravel::Error>(bytes)
    })
    .await??;

    Ok(respond(bytes))
}

/// The signed URL of the image route for the image at `path` on `IMAGE_SOURCE_DISK`.
///
/// ```no_run
/// use laravel_image::{Fit, Format, Transform};
///
/// # fn example() -> laravel::Result<()> {
/// // http://localhost/img/photos/beach.jpg?w=400&h=300&fit=cover&fm=webp&s=...
/// let url = laravel_image::url("photos/beach.jpg", Transform::new().width(400).height(300).fit(Fit::Cover).format(Format::Webp))?;
/// # Ok(())
/// # }
/// ```
///
/// # Errors
///
/// Fails when the parameters don't [validate](Transform::validate), when [`show`] isn't on a
/// route, or when there's no signing key.
///
/// # Panics
///
/// Panics outside an application.
pub fn url(path: &str, transform: Transform) -> laravel::Result<String> {
    let config = laravel::config().section::<ImageConfig>().clone();
    transform.validate(&config)?;

    let path = path.trim_start_matches('/');
    let base = laravel::url::route(show, path.to_owned())?;
    let signature = sign(&signing_key(&config)?, path, &transform);
    let query = transform.query();

    Ok(if query.is_empty() {
        format!("{base}?s={signature}")
    } else {
        format!("{base}?{query}&s={signature}")
    })
}

/// Reads, transforms and encodes the image on the blocking pool.
async fn generate(
    source: &Disk,
    path: &str,
    transform: Transform,
    format: Format,
    quality: u8,
    max_pixels: u64,
) -> laravel::Result<Vec<u8>> {
    #[cfg(test)]
    tests::GENERATED.fetch_add(1, std::sync::atomic::Ordering::SeqCst);

    let bytes = source
        .get_with_limit(path, MAX_SOURCE_BYTES)
        .await
        .map_err(|error| source_error(error, MAX_SOURCE_BYTES))?;

    let image = laravel::task::spawn_blocking(move || -> Result<Vec<u8>, Error> {
        let image = Image::read_with_limit(&bytes, max_pixels)?;
        transform.check_size(image.size(), max_pixels)?;

        transform.apply(image).encode(format, quality)
    })
    .await??;

    Ok(image)
}

/// The cache file's name and the `ETag`: a hash of everything the result depends on. The
/// source's size and time make a new key when the file changes, and the crate's version and the
/// pixel limit when they change.
fn cache_key(
    source_disk: &str,
    path: &str,
    transform: &Transform,
    format: Format,
    quality: u8,
    max_pixels: u64,
    (size, modified): (u64, u128),
) -> String {
    let quality = if format.is_lossy() { quality } else { 0 };

    hex(&Sha256::digest(format!(
        "{}\0{max_pixels}\0{source_disk}\0{path}?{}&fm={format}&q={quality}\0{size}\0{modified}",
        env!("CARGO_PKG_VERSION"),
        transform.query(),
    ))[..16])
}

/// The largest result the route caches, and reads back from the cache: the largest image's
/// pixels at 4 bytes each, and room for a colour profile and the format's overhead.
fn max_cached_bytes(max_pixels: u64) -> u64 {
    max_pixels.saturating_mul(4).saturating_add(16 * 1024 * 1024)
}

/// The cached result, or `None` when there's none yet.
async fn read_cache(cache: &Disk, file: &str, limit: u64) -> laravel::Result<Option<Vec<u8>>> {
    match cache.get_with_limit(file, limit).await {
        Ok(bytes) => Ok(Some(bytes.to_vec())),
        Err(error) if error.is::<NotFound>() => Ok(None),
        Err(error) => Err(error),
    }
}

/// The lock of a cache file being made. Requests for the same file share it, so one makes the
/// image and the others wait for it.
fn in_flight(file: &str) -> Arc<AsyncMutex<()>> {
    static LOCKS: OnceLock<Mutex<HashMap<String, Weak<AsyncMutex<()>>>>> = OnceLock::new();

    let mut locks = LOCKS
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if let Some(lock) = locks.get(file).and_then(Weak::upgrade) {
        return lock;
    }

    locks.retain(|_, lock| lock.strong_count() > 0);
    let lock = Arc::new(AsyncMutex::new(()));
    locks.insert(file.to_owned(), Arc::downgrade(&lock));
    lock
}

/// A slot to make an image in. There's one per CPU core, so a burst of new sizes can't starve
/// the server.
async fn permit() -> OwnedSemaphorePermit {
    static PERMITS: OnceLock<Arc<Semaphore>> = OnceLock::new();

    let permits = PERMITS.get_or_init(|| {
        Arc::new(Semaphore::new(
            std::thread::available_parallelism().map_or(4, usize::from),
        ))
    });

    Arc::clone(permits)
        .acquire_owned()
        .await
        .expect("the semaphore stays open")
}

fn signing_key(config: &ImageConfig) -> Result<Vec<u8>, Error> {
    config
        .sign_key
        .clone()
        .or_else(|| laravel::config().app.key.clone())
        .filter(|key| !key.is_empty())
        .map(String::into_bytes)
        .ok_or(Error::InvalidConfig("set IMAGE_SIGN_KEY or APP_KEY to sign image URLs"))
}

pub(crate) fn disk(name: Option<&str>) -> laravel::Result<Disk> {
    match name {
        Some(name) => storage::disk(name),
        None => storage::default_disk(),
    }
}

/// A missing source is a `404`, and one over the size limit a `422`.
fn source_error(error: laravel::Error, max_size: u64) -> laravel::Error {
    if error.is::<TooLarge>() {
        Error::FileTooLarge { max_size }.into()
    } else {
        not_found(error)
    }
}

fn not_found(error: laravel::Error) -> laravel::Error {
    if error.is::<NotFound>() || error.is::<InvalidPath>() {
        laravel::abort(404)
    } else {
        error
    }
}

fn fresh(request: &Request, key: &str) -> bool {
    request.header(header::IF_NONE_MATCH).is_some_and(|value| {
        value.split(',').map(str::trim).any(|tag| {
            tag == "*"
                || tag
                    .trim_start_matches("W/")
                    .strip_prefix('"')
                    .and_then(|tag| tag.strip_suffix('"'))
                    == Some(key)
        })
    })
}

fn etag_header(key: &str) -> HeaderValue {
    HeaderValue::from_str(&format!("\"{key}\"")).expect("hex is a valid header")
}

fn cache_control(max_age: u32, private: bool) -> HeaderValue {
    let visibility = if private { "private" } else { "public" };
    HeaderValue::from_str(&format!("{visibility}, max-age={max_age}")).expect("a number is a valid header")
}

fn hex(bytes: &[u8]) -> String {
    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut hex, byte| {
            let _ = write!(hex, "{byte:02x}");
            hex
        })
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use laravel::stream::{self, StreamExt};
    use laravel::testing::prelude::*;

    use super::*;
    use crate::ImageServiceProvider;

    /// How many times the route has started making an image.
    pub(super) static GENERATED: AtomicUsize = AtomicUsize::new(0);

    #[laravel::test]
    async fn a_burst_of_requests_for_a_new_image_makes_it_once() {
        let app = Application::configure()
            .for_testing(env!("CARGO_MANIFEST_DIR"))
            .with_providers(|providers| {
                providers.add(ImageServiceProvider);
            })
            .create();
        let url = app
            .scope(async || {
                let disk = storage::fake("local").unwrap();
                disk.put("photo.png", Image::create(1500, 1000).to_png().unwrap())
                    .await
                    .unwrap();
                crate::url("photo.png", Transform::new().width(300)).unwrap()
            })
            .await;

        let statuses: Vec<u16> = stream::iter(0..12)
            .map(|_| {
                let request = app.get(&url);
                async move { request.await.status().as_u16() }
            })
            .buffer_unordered(12)
            .collect()
            .await;

        assert_eq!(statuses, [200; 12]);
        assert_eq!(GENERATED.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn the_cache_key_changes_with_the_disk_and_the_pixel_limit() {
        let key = |disk, max_pixels| {
            cache_key(
                disk,
                "photo.png",
                &Transform::new().width(300),
                Format::Png,
                80,
                max_pixels,
                (100, 1),
            )
        };

        assert_eq!(key("local", 1000), key("local", 1000));
        assert_ne!(key("local", 1000), key("s3", 1000));
        assert_ne!(key("local", 1000), key("local", 2000));
    }

    #[test]
    fn if_none_match_takes_a_star_weak_tags_and_lists() {
        let fresh = |value: &str| {
            let request = Request::from_http(
                laravel::axum::http::Request::builder()
                    .header(header::IF_NONE_MATCH, value)
                    .body(Body::empty())
                    .unwrap(),
            );
            fresh(&request, "abc")
        };

        assert!(fresh("\"abc\""));
        assert!(fresh("W/\"abc\""));
        assert!(fresh("\"x\", W/\"abc\""));
        assert!(fresh("*"));
        assert!(!fresh("\"abcd\""));
        assert!(!fresh("abc"));
    }
}
