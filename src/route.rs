//! The image route, its signed URLs, and [`ImageResponse`].

use std::fmt::Write as _;
use std::sync::{Arc, OnceLock};
use std::time::UNIX_EPOCH;

use laravel::axum::body::Body;
use laravel::http::{HeaderValue, IntoResponse, Request, Response, StatusCode, header};
use laravel::routing::Params;
use laravel::storage::{self, Disk, InvalidPath, NotFound};
use sha2::{Digest, Sha256};
use tokio::sync::Semaphore;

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
            response = response.header(header::CACHE_CONTROL, format!("public, max-age={seconds}"));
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
/// signature, `404` for a missing file, and `422` for a file that isn't an image or is over
/// `IMAGE_MAX_PIXELS`. The result is cached on `IMAGE_CACHE_DISK`, and a request with a
/// matching `If-None-Match` gets a `304`.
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

    let source = disk(config.source_disk.as_deref())?;
    let metadata = source.metadata(&path).await.map_err(not_found)?;
    let format = transform
        .output_format()
        .or(config.format)
        .or_else(|| Format::from_path(&path))
        .unwrap_or(Format::Jpeg);

    // The source's size and time make a new key when the file changes.
    let modified = metadata
        .last_modified
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |since| since.as_nanos());
    let key = hex(&Sha256::digest(format!(
        "{path}?{}&fm={format}&q={}&size={}&modified={modified}",
        transform.query(),
        if format.is_lossy() {
            transform.output_quality().unwrap_or(config.quality)
        } else {
            0
        },
        metadata.size,
    ))[..16]);

    if fresh(&request, &key) {
        let mut response = Response::new(Body::empty()).with_status(StatusCode::NOT_MODIFIED);
        response.headers_mut().insert(header::ETAG, etag_header(&key));
        response
            .headers_mut()
            .insert(header::CACHE_CONTROL, cache_control(config.max_age));
        return Ok(response);
    }

    let cache = disk(config.cache_disk.as_deref())?;
    let cache_file = format!(
        "{}/{}/{key}.{}",
        config.cache_path.trim_matches('/'),
        path.trim_start_matches('/'),
        format.extension()
    );

    let max_age = config.max_age;
    let bytes = match cache.get_with_limit(&cache_file, MAX_SOURCE_BYTES).await {
        Ok(bytes) => bytes.to_vec(),
        // The work runs in a task of its own, holding its CPU slot until the result is cached, so
        // a client that disconnects can't free the slot early or throw the result away.
        Err(error) if error.is::<NotFound>() => {
            laravel::task::spawn(async move {
                let bytes = generate(&source, &path, transform, format, &config).await?;
                if let Err(error) = cache.put(&cache_file, bytes.as_slice()).await {
                    laravel::report(error);
                }
                Ok::<_, laravel::Error>(bytes)
            })
            .await??
        }
        Err(error) => return Err(error),
    };

    Ok(ImageResponse::new(bytes, format)
        .with_etag(key)
        .max_age(max_age)
        .into_response())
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

/// Reads, transforms and encodes the image, on the blocking pool, a few at a time.
async fn generate(
    source: &Disk,
    path: &str,
    transform: Transform,
    format: Format,
    config: &ImageConfig,
) -> laravel::Result<Vec<u8>> {
    // The slot is taken before the source is read, so waiting requests hold no image in memory.
    let permit = Arc::clone(permits())
        .acquire_owned()
        .await
        .expect("the semaphore stays open");
    let bytes = source.get_with_limit(path, MAX_SOURCE_BYTES).await.map_err(not_found)?;
    let quality = transform.output_quality().unwrap_or(config.quality);
    let max_pixels = config.max_pixels;

    let image = laravel::task::spawn_blocking(move || -> Result<Vec<u8>, Error> {
        let _permit = permit;
        let image = Image::read_with_limit(&bytes, max_pixels)?;
        let (width, height) = transform.output_size(image.size());
        if u64::from(width) * u64::from(height) > max_pixels {
            return Err(Error::TooLarge {
                width,
                height,
                max_pixels,
            });
        }

        transform.apply(image).encode(format, quality)
    })
    .await??;

    Ok(image)
}

/// One image at a time per CPU core, so a burst of new sizes can't starve the server.
fn permits() -> &'static Arc<Semaphore> {
    static PERMITS: OnceLock<Arc<Semaphore>> = OnceLock::new();

    PERMITS.get_or_init(|| {
        Arc::new(Semaphore::new(
            std::thread::available_parallelism().map_or(4, usize::from),
        ))
    })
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

fn not_found(error: laravel::Error) -> laravel::Error {
    if error.is::<NotFound>() || error.is::<InvalidPath>() {
        laravel::abort(404)
    } else {
        error
    }
}

fn fresh(request: &Request, key: &str) -> bool {
    request.header(header::IF_NONE_MATCH).is_some_and(|value| {
        value
            .split(',')
            .any(|tag| tag.trim().trim_start_matches("W/").trim_matches('"') == key)
    })
}

fn etag_header(key: &str) -> HeaderValue {
    HeaderValue::from_str(&format!("\"{key}\"")).expect("hex is a valid header")
}

fn cache_control(max_age: u32) -> HeaderValue {
    HeaderValue::from_str(&format!("public, max-age={max_age}")).expect("a number is a valid header")
}

fn hex(bytes: &[u8]) -> String {
    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut hex, byte| {
            let _ = write!(hex, "{byte:02x}");
            hex
        })
}
