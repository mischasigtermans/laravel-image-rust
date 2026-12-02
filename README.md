# Laravel Image for Rust

[![crates.io](https://img.shields.io/crates/v/laravel-image-rust.svg?style=flat-square)](https://crates.io/crates/laravel-image-rust)
[![docs.rs](https://img.shields.io/docsrs/laravel-image-rust?style=flat-square)](https://docs.rs/laravel-image-rust)

Fast image resizing, cropping and encoding for [Laravel for Rust](https://laravel.com/rust). Read a JPEG, PNG, GIF, WebP or BMP, resize it with SIMD, and write JPEG, PNG, WebP, AVIF or GIF. A signed URL route resizes images from a disk on request and caches the result.

Everything is pure Rust by default, so it builds on Linux, macOS and Windows without system libraries.

## Installation

Requires Rust 1.99 and `laravel-rust` 0.1.

```sh
cargo add laravel-image-rust
```

The crate is imported as `laravel_image`. Add the service provider:

```rust
use laravel::Application;
use laravel_image::ImageServiceProvider;

Application::configure().with_providers(|providers| {
    providers.add(ImageServiceProvider);
});
```

## Usage

Read an image, chain what you want done, and encode it:

```rust
use laravel_image::{Format, Image, Position};

# let bytes = Image::create(1600, 1200).to_png()?;
let image = Image::read(&bytes)?;

let thumbnail = image.clone().cover(300, 300).to_webp(80)?;
let banner = image.clone().scale_down(1200, None).greyscale().to_jpeg(75)?;
let avif = image.clone().contain(800, 800).encode(Format::Avif, 60)?;

let logo = Image::create(120, 40);
let marked = image.place(&logo, Position::BottomRight, 16, 16, 70).to_png()?;
# Ok::<(), laravel_image::Error>(())
```

`Image::open(path)` reads a file. `width()` and `height()` give the size.

### Sizes

| Method | Result |
| --- | --- |
| `resize(w, h)` | Exactly `w` by `h`, stretched if the aspect ratio differs |
| `scale(w, h)` | Inside `w` by `h`, keeping the aspect ratio. Small images get larger |
| `scale_down(w, h)` | Like `scale`, but never larger than the original |
| `cover(w, h)` | Exactly `w` by `h`, cropped from the center |
| `contain(w, h)` | Inside `w` by `h`, padded to exactly that size with transparency |
| `crop(w, h, x, y)` | `w` by `h` pixels from `x`, `y`, stopping at the edges |

`scale` and `scale_down` take `None` for a side, which then follows the other. In `resize`, a side that's `None` keeps its size.

### Changes

`rotate(degrees)` turns clockwise by quarter turns. `flip_horizontal()` and `flip_vertical()` mirror. `blur(sigma)`, `sharpen(sigma)`, `greyscale()`, `brightness(level)` and `contrast(level)` adjust the pixels, and leave transparency as it is. `place(image, position, x, y, opacity)` draws another image on top, such as a watermark.

### Orientation

Phones store photos sideways and record which way is up in EXIF. `read` turns the image upright, so a portrait photo comes out as a portrait. The output carries no EXIF, so it holds no camera details or location.

### Returning an image

`ImageResponse` sends encoded bytes with their `Content-Type`, `Content-Length` and an `ETag` made from the bytes:

```rust
use laravel_image::{Format, Image, ImageResponse};

async fn avatar() -> laravel::Result<ImageResponse> {
    let image = Image::create(512, 512).cover(128, 128);

    Ok(ImageResponse::new(image.to_png()?, Format::Png).max_age(3600))
}
```

Image work is CPU work. In a handler, run it with `laravel::task::spawn_blocking` so it doesn't hold up other requests.

## The image route

The service provider serves images from a disk at `/img/{path}`, changed by the query string:

```text
/img/photos/beach.jpg?w=400&h=300&fit=cover&fm=webp&q=80&s=3f9a...
```

| Parameter | Means |
| --- | --- |
| `w`, `h` | Width and height in CSS pixels |
| `fit` | `scale-down` (default), `scale`, `cover`, `contain` or `resize`, as the methods above |
| `fm` | `jpg`, `png`, `webp`, `avif` or `gif`. Without it, `IMAGE_FORMAT`, then the path's extension, then `jpg` |
| `q` | Quality from 1 to 100, for lossy formats |
| `dpr` | Device pixel ratio, a whole number from 1 to 4, which multiplies `w` and `h` |
| `s` | The signature |

Each parameter appears once, as `key=value`, and its value holds only letters, digits and `-`. Anything else gets a `400`, such as `w=+100`, `w=1e3` or `fit=Cover%20`.

Build the URLs with `laravel_image::url`, which signs them:

```rust
use laravel_image::{Fit, Format, Transform};

async fn show_beach() -> laravel::Result<String> {
    let transform = Transform::new().width(400).height(300).fit(Fit::Cover).format(Format::Webp);

    laravel_image::url("photos/beach.jpg", transform)
}
```

The first request makes the image and stores it on the cache disk. Requests that arrive while it's being made wait for it, and later requests read it from there. The cache key holds the source disk, the file's size and modified time, the crate's version and `IMAGE_MAX_PIXELS`, so a changed file or config gets new results. Responses carry `Cache-Control: public, max-age=31536000` and an `ETag`, and a browser that has the image gets a `304`. `If-None-Match` takes a list, weak tags and `*`.

When the route is behind auth middleware, set `IMAGE_PRIVATE=true`. Responses then carry `Cache-Control: private`, so a CDN or other shared cache won't keep them and hand them to someone else.

Browsers and CDNs keep a URL for a year. To replace an image they've already seen, store it under a new path, such as `photos/beach-v2.jpg`.

Results stay on the cache disk until you delete them. When a source changes, its old results stay too. Clear them with the `image:clear` command, for every image or for one source:

```sh
laravel image:clear
laravel image:clear photos/beach.jpg
```

The path must name one source, so a path that's empty or has an empty, `.` or `..` part is refused.

To mount the route yourself, such as behind your own middleware, set the route to an empty string in `with_config` and register `laravel_image::show` on a URI that ends in `{*path}`:

```rust
use laravel::Application;
use laravel_image::ImageConfig;

Application::configure().with_config(|config, _| {
    config.section_mut::<ImageConfig>().route = String::new();
});
```

## Configuration

Set any of these in `.env`:

| Variable | Default | Means |
| --- | --- | --- |
| `IMAGE_MAX_PIXELS` | `40000000` | The most pixels a source image or a result may have |
| `IMAGE_MAX_DIMENSION` | `4000` | The largest width or height a URL may ask for, after `dpr` |
| `IMAGE_QUALITY` | `80` | Quality when the URL has no `q` |
| `IMAGE_FORMAT` | the path's extension, then JPEG | Format when the URL has no `fm` |
| `IMAGE_SIGN_KEY` | `APP_KEY` | The key URLs are signed with |
| `IMAGE_SOURCE_DISK` | default disk | The disk images are read from |
| `IMAGE_CACHE_DISK` | default disk | The disk results are cached on |
| `IMAGE_CACHE_PATH` | `.image-cache` | The directory on the cache disk, below its root |
| `IMAGE_MAX_AGE` | `31536000` | Seconds in `Cache-Control` |
| `IMAGE_PRIVATE` | `false` | Send `Cache-Control: private` instead of `public` |
| `IMAGE_ROUTE` | `/img` | Where the route is served |

Or change them in `with_config` with `config.section_mut::<ImageConfig>()`. The application won't start with a config that can't work, such as a quality of 0, a route without a leading `/`, a cache path at the disk's root, or no key to sign URLs with.

## Security

**Signed URLs.** Every route URL needs a valid signature, an HMAC-SHA256 of the path and the parameters. Without it, anyone could ask for thousands of sizes of every image and fill your disk and CPU. The signature covers the parameters in one fixed order, so the same image never caches twice. Unknown or repeated parameters get a `400`, so no one can make new cache entries by adding `&x=1`.

**Pixel limit.** A small file can claim to be 100,000 by 100,000 pixels and take gigabytes to decode. `read` checks the size in the header first, and refuses anything over `IMAGE_MAX_PIXELS` before it decodes a pixel. What a decoder may allocate follows the limit too. The route also refuses a result over the limit, a resize whose working image between its two passes would be over it, such as a wide image stretched tall and narrow, and a source file over 64 MiB.

**Decoders.** `read` looks at the file's first bytes, and runs only the JPEG, PNG, GIF, WebP and BMP decoders, whatever other `image` features your application turns on. A WebP whose ICC profile or EXIF claims more bytes than the file holds is refused, and one whose ICC profile or EXIF is over 4 MiB is read without them.

**CPU.** The route makes as many images at once as the server has cores. More requests wait their turn, and many requests for one new image make it once.

**Errors.** A wrong signature is a `403`, a missing file a `404`, a bad parameter a `400`, and a file that isn't an image or is too large a `422`.

## Formats

| Format | Reads | Writes | Notes |
| --- | --- | --- | --- |
| JPEG | yes | lossy | Transparent pixels go on white |
| PNG | yes | lossless | |
| WebP | yes | lossless | Lossy with the `webp-lossy` feature |
| AVIF | no | lossy | The smallest files, and the slowest to encode |
| GIF | first frame | 256 colours | Animations keep their first frame. Writing reduces the colours to 256, so photos lose some |
| BMP | yes | no | |

The colour profile of the source is kept in JPEG, PNG and lossless WebP, so wide-gamut photos don't come out washed out. Only an RGB profile is kept: a grey or CMYK one is dropped, since the output is RGB. AVIF and lossy WebP drop it too.

### Lossy WebP

Pure Rust only writes lossless WebP, which is small for graphics but large for photos. For lossy WebP, turn on `webp-lossy`:

```sh
cargo add laravel-image-rust --features webp-lossy
```

It builds Google's libwebp from source, so it needs a C compiler. With it on, `q` sets the WebP quality.

## Testing

```sh
cargo test
```

`tests/image.rs` checks the exact size of every fit on portrait and landscape images, EXIF orientation, transparency in JPEG, the pixel limit on an image that only has a header, and every format. `tests/laravel.rs` runs the route in an application on a fake disk: content type, caching, `304`, private responses, size limits, signatures, unknown parameters, the config and `image:clear`. For a timing note on your machine:

```sh
cargo test --release --test image -- --ignored --nocapture
```

## Credits

- [Mischa Sigtermans](https://github.com/mischasigtermans)

## License

MIT
