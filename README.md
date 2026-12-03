# Laravel Image for Rust

[![crates.io](https://img.shields.io/crates/v/laravel-image-rust.svg?style=flat-square)](https://crates.io/crates/laravel-image-rust)
[![docs.rs](https://img.shields.io/docsrs/laravel-image-rust?style=flat-square)](https://docs.rs/laravel-image-rust)

Laravel Image for Rust resizes, crops and encodes images in a [Laravel for Rust](https://laravel.com/rust) app, with a signed URL route that resizes images from a disk and caches the result. The codecs are pure Rust.

Try it live on [mischa.sigtermans.me](https://mischa.sigtermans.me/project/laravel-image-rust#demo).

## Installation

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

The sizes are `resize`, `scale`, `scale_down`, `cover`, `contain` and `crop`. The changes are `rotate`, `flip_horizontal`, `flip_vertical`, `blur`, `sharpen`, `greyscale`, `brightness`, `contrast` and `place`. Photos are turned upright from their EXIF orientation, and the output carries no EXIF.

For files or sizes from users, read with `Image::open_with_limit` and resize with `Transform::apply_with_limit`, which make the route's checks.

### The image route

The service provider serves images from a disk at `/img/{path}`:

```text
/img/photos/beach.jpg?w=400&h=300&fit=cover&fm=webp&q=80&dpr=2&s=3f9a...
```

`fit` is `scale-down` (the default), `scale`, `cover`, `contain` or `resize`. `fm` is `jpg`, `png`, `webp`, `avif` or `gif`. Build signed URLs with `url`:

```rust
use laravel_image::{Fit, Format, Transform};

async fn show_beach() -> laravel::Result<String> {
    let transform = Transform::new().width(400).height(300).fit(Fit::Cover).format(Format::Webp);

    laravel_image::url("photos/beach.jpg", transform)
}
```

Results are cached on a disk and served with a weak `ETag`. To replace an image browsers have seen, store it under a new path. Clear cached results with `laravel image:clear`, or `laravel image:clear photos/beach.jpg` for one source or folder.

### Lossy WebP

Pure Rust writes lossless WebP only. For lossy WebP, turn on `webp-lossy`, which builds libwebp and needs a C compiler:

```sh
cargo add laravel-image-rust --features webp-lossy
```

## Configuration

| Variable | Default | Means |
| --- | --- | --- |
| `IMAGE_MAX_PIXELS` | `40000000` | The most pixels a source or a result may have |
| `IMAGE_MAX_DIMENSION` | `4000` | The largest width or height a URL may ask for, after `dpr` |
| `IMAGE_QUALITY` | `80` | Quality when the URL has no `q` |
| `IMAGE_FORMAT` | the path's extension, then JPEG | Format when the URL has no `fm` |
| `IMAGE_SIGN_KEY` | `APP_KEY` | The key URLs are signed with |
| `IMAGE_SOURCE_DISK` | default disk | The disk images are read from |
| `IMAGE_CACHE_DISK` | default disk | The disk results are cached on |
| `IMAGE_CACHE_PATH` | `.image-cache` | The directory on the cache disk |
| `IMAGE_MAX_AGE` | `31536000` | Seconds in `Cache-Control` |
| `IMAGE_PRIVATE` | `false` | Send `Cache-Control: private`, for a route behind auth |
| `IMAGE_ROUTE` | `/img` | Where the route is served. Empty registers none |

Or change them in `with_config` with `config.section_mut::<ImageConfig>()`. The application won't start with a config that can't work.

## Limits

- Every route URL needs a valid signature. Unknown or repeated parameters are a `400`.
- An image over `IMAGE_MAX_PIXELS` is refused from its header, before it's decoded. So is a result over it, or a resize that would need more memory.
- The route reads sources up to 64 MiB.
- Lossless, animated and malformed WebP sources are refused. Lossy WebP is read.
- The route makes as many images at once as the server has cores, and makes each new image once.

## License

MIT
