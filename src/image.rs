//! [`Image`], its operations, and the formats it encodes to.

use std::fmt;
use std::io::{Cursor, Read as _};
use std::path::Path;
use std::str::FromStr;

use fast_image_resize::{ResizeOptions, Resizer};
use image::codecs::avif::AvifEncoder;
use image::codecs::gif::GifEncoder;
use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use image::error::ImageError;
use image::metadata::Orientation;
use image::{
    DynamicImage, ExtendedColorType, ImageDecoder, ImageEncoder, ImageFormat, ImageReader, Limits, RgbImage, RgbaImage,
    imageops,
};

use crate::Error;

/// The most pixels an image may have before it's decoded, when the application's
/// [`ImageConfig`](crate::ImageConfig) doesn't say: 40 million, a 7,750 by 5,160 photo.
pub const DEFAULT_MAX_PIXELS: u64 = 40_000_000;

/// AVIF encoder speed from 1, slowest and smallest, to 10. 8 keeps a large image well within a
/// request's time.
const AVIF_SPEED: u8 = 8;

/// What a decoder may allocate besides the pixels, such as an ICC profile: 16 MiB.
const DECODER_OVERHEAD_BYTES: u64 = 16 * 1024 * 1024;

/// The largest ICC profile or EXIF chunk a WebP may have and still be read: 4 MiB.
const MAX_WEBP_METADATA_BYTES: u64 = 4 * 1024 * 1024;

/// The reach of the resizer's default Lanczos3 filter, in source pixels at a scale of 1.
const LANCZOS3_SUPPORT: f64 = 3.0;

/// The bytes the resizer keeps per filter coefficient: an `f64` and an `i16`.
const COEFFICIENT_BYTES: f64 = 10.0;

/// The bytes the resizer keeps per target pixel of a side besides its coefficients.
const BOUND_BYTES: f64 = 48.0;

/// What tables built from an image may take besides 4 bytes a pixel of the limit: 1 MiB.
const TABLE_ALLOWANCE: u64 = 1024 * 1024;

/// A format an [`Image`] encodes to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Format {
    /// JPEG, lossy. Transparent pixels get a white background.
    Jpeg,
    /// PNG, lossless.
    Png,
    /// WebP. Lossless, unless the `webp-lossy` feature is on.
    Webp,
    /// AVIF, lossy. The smallest files, and the slowest to encode.
    Avif,
    /// GIF, with 256 colours and the first frame only.
    Gif,
}

impl Format {
    /// The media type, such as `image/webp`.
    #[must_use]
    pub fn mime_type(self) -> &'static str {
        match self {
            Self::Jpeg => "image/jpeg",
            Self::Png => "image/png",
            Self::Webp => "image/webp",
            Self::Avif => "image/avif",
            Self::Gif => "image/gif",
        }
    }

    /// The file extension, and the name the `fm` URL parameter takes: `jpg`, `png`, `webp`,
    /// `avif` or `gif`.
    #[must_use]
    pub fn extension(self) -> &'static str {
        match self {
            Self::Jpeg => "jpg",
            Self::Png => "png",
            Self::Webp => "webp",
            Self::Avif => "avif",
            Self::Gif => "gif",
        }
    }

    /// Whether the quality changes the output. PNG and GIF are lossless, and WebP is too
    /// without the `webp-lossy` feature.
    #[must_use]
    pub fn is_lossy(self) -> bool {
        match self {
            Self::Jpeg | Self::Avif => true,
            Self::Webp => cfg!(feature = "webp-lossy"),
            Self::Png | Self::Gif => false,
        }
    }

    /// The format a file's extension names, such as `Jpeg` for `photo.JPEG`.
    #[must_use]
    pub fn from_path(path: &str) -> Option<Self> {
        Path::new(path).extension()?.to_str()?.parse().ok()
    }

    fn from_image_format(format: ImageFormat) -> Option<Self> {
        match format {
            ImageFormat::Jpeg => Some(Self::Jpeg),
            ImageFormat::Png => Some(Self::Png),
            ImageFormat::WebP => Some(Self::Webp),
            ImageFormat::Avif => Some(Self::Avif),
            ImageFormat::Gif => Some(Self::Gif),
            _ => None,
        }
    }
}

impl FromStr for Format {
    type Err = Error;

    /// Reads `jpg`, `jpeg`, `png`, `webp`, `avif` or `gif`, in either case.
    fn from_str(name: &str) -> Result<Self, Error> {
        match name.to_ascii_lowercase().as_str() {
            "jpg" | "jpeg" => Ok(Self::Jpeg),
            "png" => Ok(Self::Png),
            "webp" => Ok(Self::Webp),
            "avif" => Ok(Self::Avif),
            "gif" => Ok(Self::Gif),
            _ => Err(Error::UnsupportedFormat(name.to_owned())),
        }
    }
}

impl fmt::Display for Format {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.extension())
    }
}

/// Where [`Image::place`] puts an image on another.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Position {
    /// The top left corner.
    TopLeft,
    /// The middle of the top edge.
    Top,
    /// The top right corner.
    TopRight,
    /// The middle of the left edge.
    Left,
    /// The center.
    #[default]
    Center,
    /// The middle of the right edge.
    Right,
    /// The bottom left corner.
    BottomLeft,
    /// The middle of the bottom edge.
    Bottom,
    /// The bottom right corner.
    BottomRight,
}

/// An image in memory, ready to resize, crop, adjust and encode.
///
/// Every operation takes the image and returns it, so they chain:
///
/// ```
/// use laravel_image::Image;
///
/// let thumbnail = Image::create(1200, 800).cover(300, 300).greyscale().to_webp(80)?;
/// # Ok::<(), laravel_image::Error>(())
/// ```
///
/// [`read`](Self::read) turns the image upright from its EXIF orientation, and keeps its colour
/// profile. Encoding writes no EXIF, so the output carries no camera details or location.
///
/// Only reading checks its input. [`open`](Self::open) reads a whole file into memory,
/// [`create`](Self::create) makes an image of any size, and the operations make results of the
/// sizes they're given. For sizes or files from users, read with
/// [`read_with_limit`](Self::read_with_limit) or [`open_with_limit`](Self::open_with_limit), and
/// check sizes with [`Transform::validate`](crate::Transform::validate).
#[derive(Clone)]
pub struct Image {
    pixels: DynamicImage,
    icc_profile: Option<Vec<u8>>,
    source_format: Option<Format>,
}

impl Image {
    /// Reads a JPEG, PNG, GIF, WebP or BMP image from its bytes.
    ///
    /// The image is refused before it's decoded when its header claims more pixels than the
    /// application's `IMAGE_MAX_PIXELS`, or [`DEFAULT_MAX_PIXELS`] outside an application. A GIF
    /// keeps its first frame. An animated WebP is refused. A WebP whose ICC profile or EXIF is
    /// over 4 MiB is read without them, so it keeps neither its colour profile nor its
    /// orientation.
    ///
    /// # Errors
    ///
    /// Fails when the bytes aren't an image in a format it reads, the image is too large, or a
    /// WebP is animated, has a frame that isn't its canvas's size, has an ICC profile or EXIF
    /// that claims more bytes than the file holds, or is lossless with Huffman codes whose tables
    /// would take more than 4 bytes a pixel of the limit and 1 MiB.
    pub fn read(bytes: &[u8]) -> Result<Self, Error> {
        Self::read_with_limit(bytes, crate::max_pixels())
    }

    /// Like [`read`](Self::read), with a limit of `max_pixels` pixels.
    ///
    /// # Errors
    ///
    /// Fails when the bytes aren't an image in a format it reads, the image has more than
    /// `max_pixels` pixels, or the WebP checks of [`read`](Self::read) fail.
    pub fn read_with_limit(bytes: &[u8], max_pixels: u64) -> Result<Self, Error> {
        // Only these decoders run, whatever other `image` features the application turns on.
        let format = match image::guess_format(bytes) {
            Ok(
                format @ (ImageFormat::Jpeg
                | ImageFormat::Png
                | ImageFormat::Gif
                | ImageFormat::WebP
                | ImageFormat::Bmp),
            ) => format,
            Ok(format) => {
                return Err(Error::UnsupportedFormat(
                    format.extensions_str().first().unwrap_or(&"unknown").to_string(),
                ));
            }
            Err(_) => return Err(Error::UnsupportedFormat("unknown".to_owned())),
        };
        let read_metadata = format != ImageFormat::WebP || check_webp(bytes, max_pixels)?;

        let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
        // A backstop for decoders whose header doesn't tell the whole story: room for the largest
        // allowed image at 16-bit RGBA, and a little for what the decoder keeps besides.
        let mut limits = Limits::default();
        limits.max_alloc = Some(max_pixels.saturating_mul(8).saturating_add(DECODER_OVERHEAD_BYTES));
        reader.limits(limits);

        let mut decoder = reader.into_decoder().map_err(decode_error)?;

        // The header holds the size, so a small file that claims to be huge stops here.
        let (width, height) = decoder.dimensions();
        if u64::from(width) * u64::from(height) > max_pixels {
            return Err(Error::TooLarge {
                width,
                height,
                max_pixels,
            });
        }

        let (icc_profile, orientation) = if read_metadata {
            (
                decoder
                    .icc_profile()
                    .ok()
                    .flatten()
                    .filter(|profile| is_rgb_profile(profile)),
                decoder.orientation().unwrap_or(Orientation::NoTransforms),
            )
        } else {
            (None, Orientation::NoTransforms)
        };
        let mut pixels = DynamicImage::from_decoder(decoder).map_err(decode_error)?;
        pixels.apply_orientation(orientation);

        Ok(Self {
            pixels: normalize(pixels),
            icc_profile,
            source_format: Format::from_image_format(format),
        })
    }

    /// Reads an image from a file, as [`read`](Self::read) does. The whole file is read into
    /// memory first, so use [`open_with_limit`](Self::open_with_limit) for a file from a user.
    ///
    /// # Errors
    ///
    /// Fails when the file can't be read, isn't an image in a format it reads, or is too large.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, Error> {
        let bytes = std::fs::read(path).map_err(|error| Error::Decode(error.to_string()))?;

        Self::read(&bytes)
    }

    /// Like [`open`](Self::open), refusing a file over `max_bytes` before it's all read, and an
    /// image over `max_pixels`.
    ///
    /// # Errors
    ///
    /// Fails when the file can't be read or is over `max_bytes`, or as
    /// [`read_with_limit`](Self::read_with_limit) does.
    pub fn open_with_limit(path: impl AsRef<Path>, max_bytes: u64, max_pixels: u64) -> Result<Self, Error> {
        let file = std::fs::File::open(path).map_err(|error| Error::Decode(error.to_string()))?;
        let mut bytes = Vec::new();
        file.take(max_bytes.saturating_add(1))
            .read_to_end(&mut bytes)
            .map_err(|error| Error::Decode(error.to_string()))?;
        if bytes.len() as u64 > max_bytes {
            return Err(Error::FileTooLarge { max_size: max_bytes });
        }

        Self::read_with_limit(&bytes, max_pixels)
    }

    /// A new, fully transparent image. It has the size it's given, so check a size from a user
    /// first.
    #[must_use]
    pub fn create(width: u32, height: u32) -> Self {
        Self {
            pixels: DynamicImage::ImageRgba8(RgbaImage::new(width.max(1), height.max(1))),
            icc_profile: None,
            source_format: None,
        }
    }

    /// The width in pixels.
    #[must_use]
    pub fn width(&self) -> u32 {
        self.pixels.width()
    }

    /// The height in pixels.
    #[must_use]
    pub fn height(&self) -> u32 {
        self.pixels.height()
    }

    /// Whether the image has an alpha channel.
    #[must_use]
    pub fn has_alpha(&self) -> bool {
        self.pixels.has_alpha()
    }

    /// The format the image was read from, when it's one it also encodes to.
    #[must_use]
    pub fn source_format(&self) -> Option<Format> {
        self.source_format
    }

    /// Resizes to exactly `width` by `height`, stretching the image if the aspect ratio differs.
    /// A side that's `None` keeps its size.
    #[must_use]
    pub fn resize(self, width: impl Into<Option<u32>>, height: impl Into<Option<u32>>) -> Self {
        let size = (
            width.into().unwrap_or(self.width()).max(1),
            height.into().unwrap_or(self.height()).max(1),
        );

        self.resample(size, &ResizeOptions::new())
    }

    /// Resizes to fit inside `width` by `height`, keeping the aspect ratio. A side that's `None`
    /// follows the other. Small images get larger.
    #[must_use]
    pub fn scale(self, width: impl Into<Option<u32>>, height: impl Into<Option<u32>>) -> Self {
        let size = scaled_size(self.size(), width.into(), height.into(), true);

        self.resample(size, &ResizeOptions::new())
    }

    /// Like [`scale`](Self::scale), but never makes the image larger.
    #[must_use]
    pub fn scale_down(self, width: impl Into<Option<u32>>, height: impl Into<Option<u32>>) -> Self {
        let size = scaled_size(self.size(), width.into(), height.into(), false);

        self.resample(size, &ResizeOptions::new())
    }

    /// Resizes and crops to fill exactly `width` by `height`, keeping the aspect ratio and the
    /// center of the image.
    #[must_use]
    pub fn cover(self, width: u32, height: u32) -> Self {
        self.resample(
            (width.max(1), height.max(1)),
            &ResizeOptions::new().fit_into_destination(Some((0.5, 0.5))),
        )
    }

    /// Resizes to fit inside `width` by `height`, keeping the aspect ratio, and pads the rest
    /// with transparent pixels to make it exactly that size. JPEG fills the padding with white.
    #[must_use]
    pub fn contain(self, width: u32, height: u32) -> Self {
        let (width, height) = (width.max(1), height.max(1));
        let size = scaled_size(self.size(), Some(width), Some(height), true);
        let scaled = self.resample(size, &ResizeOptions::new());

        if size == (width, height) {
            return scaled;
        }

        let mut canvas = RgbaImage::new(width, height);
        let (x, y) = Position::Center.offset((width, height), size);
        imageops::replace(&mut canvas, &scaled.pixels.to_rgba8(), x, y);

        Self {
            pixels: DynamicImage::ImageRgba8(canvas),
            ..scaled
        }
    }

    /// Cuts out `width` by `height` pixels, starting `x` pixels from the left and `y` from the
    /// top. The cut stops at the image's edges.
    #[must_use]
    pub fn crop(mut self, width: u32, height: u32, x: u32, y: u32) -> Self {
        let x = x.min(self.width() - 1);
        let y = y.min(self.height() - 1);
        let width = width.clamp(1, self.width() - x);
        let height = height.clamp(1, self.height() - y);

        self.pixels = self.pixels.crop_imm(x, y, width, height);
        self
    }

    /// Rotates clockwise by `degrees`, which may be negative. The angle rounds to the nearest
    /// quarter turn: 90, 180 or 270 degrees.
    #[must_use]
    pub fn rotate(mut self, degrees: i32) -> Self {
        self.pixels = match (degrees.rem_euclid(360) + 45) / 90 % 4 {
            1 => self.pixels.rotate90(),
            2 => self.pixels.rotate180(),
            3 => self.pixels.rotate270(),
            _ => self.pixels,
        };
        self
    }

    /// Mirrors left to right.
    #[must_use]
    pub fn flip_horizontal(mut self) -> Self {
        self.pixels = self.pixels.fliph();
        self
    }

    /// Mirrors top to bottom.
    #[must_use]
    pub fn flip_vertical(mut self) -> Self {
        self.pixels = self.pixels.flipv();
        self
    }

    /// Blurs with a Gaussian of `sigma` pixels. Transparent edges stay clean.
    #[must_use]
    pub fn blur(mut self, sigma: f32) -> Self {
        if sigma <= 0.0 {
            return self;
        }

        self.pixels = match self.pixels {
            DynamicImage::ImageRgba8(mut pixels) => {
                // Blur premultiplied colour, so transparent pixels don't bleed their hidden colour.
                premultiply(&mut pixels);
                let DynamicImage::ImageRgba8(mut blurred) = DynamicImage::ImageRgba8(pixels).fast_blur(sigma) else {
                    unreachable!("a blur keeps the pixel type");
                };
                unpremultiply(&mut blurred);
                DynamicImage::ImageRgba8(blurred)
            }
            pixels => pixels.fast_blur(sigma),
        };
        self
    }

    /// Sharpens with an unsharp mask of `sigma` pixels.
    #[must_use]
    pub fn sharpen(mut self, sigma: f32) -> Self {
        if sigma > 0.0 {
            self.pixels = self.pixels.unsharpen(sigma, 1);
        }
        self
    }

    /// Turns the image grey, keeping its transparency.
    #[must_use]
    pub fn greyscale(mut self) -> Self {
        self.pixels = normalize(self.pixels.grayscale());
        self
    }

    /// Lightens by `level`, or darkens when it's negative, from -255 to 255.
    #[must_use]
    pub fn brightness(mut self, level: i32) -> Self {
        self.pixels = self.pixels.brighten(level.clamp(-255, 255));
        self
    }

    /// Raises the contrast by `level` percent, or lowers it when negative. Transparency stays as
    /// it is.
    #[must_use]
    pub fn contrast(mut self, level: f32) -> Self {
        let alpha: Option<Vec<u8>> = self
            .pixels
            .as_rgba8()
            .map(|pixels| pixels.pixels().map(|pixel| pixel[3]).collect());
        self.pixels = self.pixels.adjust_contrast(level);
        if let (Some(alpha), DynamicImage::ImageRgba8(pixels)) = (alpha, &mut self.pixels) {
            for (pixel, alpha) in pixels.pixels_mut().zip(alpha) {
                pixel[3] = alpha;
            }
        }
        self
    }

    /// Draws `element` on top, such as a watermark, at `position`. The offsets move it in from
    /// the edge it's anchored to, and `opacity` runs from 0 to 100.
    #[must_use]
    pub fn place(mut self, element: &Image, position: Position, offset_x: i64, offset_y: i64, opacity: u8) -> Self {
        let mut top = element.pixels.to_rgba8();
        let opacity = u16::from(opacity.min(100));
        if opacity < 100 {
            for pixel in top.pixels_mut() {
                pixel[3] = u8::try_from(u16::from(pixel[3]) * opacity / 100).unwrap_or(u8::MAX);
            }
        }

        let (x, y) = position.offset(self.size(), (top.width(), top.height()));
        let (x, y) = position.inward(x, y, offset_x, offset_y);

        let mut bottom = self.pixels.to_rgba8();
        imageops::overlay(&mut bottom, &top, x, y);
        self.pixels = if self.pixels.has_alpha() {
            DynamicImage::ImageRgba8(bottom)
        } else {
            DynamicImage::ImageRgb8(DynamicImage::ImageRgba8(bottom).to_rgb8())
        };
        self
    }

    /// Encodes to `format`, at `quality` from 1 to 100 for lossy formats. The colour profile is
    /// kept in JPEG, PNG and lossless WebP.
    ///
    /// # Errors
    ///
    /// Fails when the encoder does.
    pub fn encode(&self, format: Format, quality: u8) -> Result<Vec<u8>, Error> {
        let quality = quality.clamp(1, 100);
        let (width, height) = self.size();
        let mut bytes = Vec::new();
        let pixels = Pixels::of(&self.pixels, format == Format::Jpeg);

        match format {
            Format::Jpeg => {
                let mut encoder = JpegEncoder::new_with_quality(&mut bytes, quality);
                self.embed_profile(&mut encoder);
                encoder.write_image(pixels.data(), width, height, pixels.color())
            }
            Format::Png => {
                let mut encoder =
                    PngEncoder::new_with_quality(&mut bytes, CompressionType::Default, FilterType::Adaptive);
                self.embed_profile(&mut encoder);
                encoder.write_image(pixels.data(), width, height, pixels.color())
            }
            Format::Webp => return encode_webp(self, &pixels, quality),
            Format::Avif => AvifEncoder::new_with_speed_quality(&mut bytes, AVIF_SPEED, quality).write_image(
                pixels.data(),
                width,
                height,
                pixels.color(),
            ),
            Format::Gif => {
                GifEncoder::new_with_speed(&mut bytes, 10).write_image(pixels.data(), width, height, pixels.color())
            }
        }
        .map_err(|error| Error::Encode(error.to_string()))?;

        Ok(bytes)
    }

    /// Encodes to JPEG at `quality`, from 1 to 100.
    ///
    /// # Errors
    ///
    /// Fails when the encoder does.
    pub fn to_jpeg(&self, quality: u8) -> Result<Vec<u8>, Error> {
        self.encode(Format::Jpeg, quality)
    }

    /// Encodes to PNG.
    ///
    /// # Errors
    ///
    /// Fails when the encoder does.
    pub fn to_png(&self) -> Result<Vec<u8>, Error> {
        self.encode(Format::Png, 100)
    }

    /// Encodes to WebP at `quality`, from 1 to 100. Without the `webp-lossy` feature, WebP is
    /// lossless and the quality changes nothing.
    ///
    /// # Errors
    ///
    /// Fails when the encoder does.
    pub fn to_webp(&self, quality: u8) -> Result<Vec<u8>, Error> {
        self.encode(Format::Webp, quality)
    }

    /// Encodes to AVIF at `quality`, from 1 to 100.
    ///
    /// # Errors
    ///
    /// Fails when the encoder does.
    pub fn to_avif(&self, quality: u8) -> Result<Vec<u8>, Error> {
        self.encode(Format::Avif, quality)
    }

    /// Encodes to GIF.
    ///
    /// # Errors
    ///
    /// Fails when the encoder does.
    pub fn to_gif(&self) -> Result<Vec<u8>, Error> {
        self.encode(Format::Gif, 100)
    }

    pub(crate) fn size(&self) -> (u32, u32) {
        (self.width(), self.height())
    }

    fn resample(mut self, size: (u32, u32), options: &ResizeOptions) -> Self {
        if size == self.size() {
            return self;
        }

        let mut resized = DynamicImage::new(size.0, size.1, self.pixels.color());
        Resizer::new()
            .resize(&self.pixels, &mut resized, options)
            .expect("both images hold 8-bit RGB or RGBA pixels");
        self.pixels = resized;
        self
    }

    fn embed_profile(&self, encoder: &mut impl ImageEncoder) {
        if let Some(profile) = &self.icc_profile {
            // An encoder that can't hold a profile writes the image without it.
            let _ = encoder.set_icc_profile(profile.clone());
        }
    }
}

impl fmt::Debug for Image {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Image")
            .field("width", &self.width())
            .field("height", &self.height())
            .field("has_alpha", &self.has_alpha())
            .field("source_format", &self.source_format)
            .finish_non_exhaustive()
    }
}

impl Position {
    /// Where an `inner` image goes inside `outer` at this position, before offsets.
    fn offset(self, outer: (u32, u32), inner: (u32, u32)) -> (i64, i64) {
        let free_x = i64::from(outer.0) - i64::from(inner.0);
        let free_y = i64::from(outer.1) - i64::from(inner.1);
        let x = match self {
            Self::TopLeft | Self::Left | Self::BottomLeft => 0,
            Self::Top | Self::Center | Self::Bottom => free_x / 2,
            Self::TopRight | Self::Right | Self::BottomRight => free_x,
        };
        let y = match self {
            Self::TopLeft | Self::Top | Self::TopRight => 0,
            Self::Left | Self::Center | Self::Right => free_y / 2,
            Self::BottomLeft | Self::Bottom | Self::BottomRight => free_y,
        };

        (x, y)
    }

    /// Moves a position in from the edges it's anchored to.
    fn inward(self, x: i64, y: i64, offset_x: i64, offset_y: i64) -> (i64, i64) {
        let x = match self {
            Self::TopRight | Self::Right | Self::BottomRight => x.saturating_sub(offset_x),
            _ => x.saturating_add(offset_x),
        };
        let y = match self {
            Self::BottomLeft | Self::Bottom | Self::BottomRight => y.saturating_sub(offset_y),
            _ => y.saturating_add(offset_y),
        };

        (x, y)
    }
}

/// The size an image of `source` size takes when it's scaled to fit inside `width` by `height`.
/// Each side is at least 1 pixel.
pub(crate) fn scaled_size(source: (u32, u32), width: Option<u32>, height: Option<u32>, upscale: bool) -> (u32, u32) {
    let (source_width, source_height) = (f64::from(source.0), f64::from(source.1));
    let ratio = match (width, height) {
        (Some(width), Some(height)) => (f64::from(width) / source_width).min(f64::from(height) / source_height),
        (Some(width), None) => f64::from(width) / source_width,
        (None, Some(height)) => f64::from(height) / source_height,
        (None, None) => 1.0,
    };
    let ratio = if upscale { ratio } else { ratio.min(1.0) };

    (side(source_width * ratio), side(source_height * ratio))
}

/// The part of a `source` image that [`Image::cover`] resizes to `target`: the largest with the
/// target's aspect ratio.
pub(crate) fn cover_crop(source: (u32, u32), target: (u32, u32)) -> (f64, f64) {
    let (width, height) = (f64::from(source.0), f64::from(source.1));
    let ratio = f64::from(target.0) / f64::from(target.1);

    if width / height >= ratio {
        ((ratio * height).min(width), height)
    } else {
        (width, (width / ratio).min(height))
    }
}

/// What a resize of the `crop` of a `source` image to `target` holds besides the two images: the
/// pixels of the image between its two passes, and the bytes of its filter tables.
///
/// Only a side that changes gets a pass. For each, the resizer keeps a table of `window`
/// coefficients for every target pixel, as `f64` and again as `i16`, where the window grows with
/// how much the side shrinks. A long thin source shrunk along its length needs a large table,
/// though neither image is large. With both passes, the resizer runs the vertical one first, into
/// an image as wide as the source pixels the horizontal one reads and as tall as the target.
pub(crate) fn resize_cost(source: (u32, u32), crop: (f64, f64), target: (u32, u32)) -> (u64, u64) {
    // Per side, when it changes: the source pixels the filter reads, and the table's bytes.
    let side = |source: u32, crop: f64, target: u32| {
        // Whole numbers, so they're equal or at least 1 apart.
        if (crop - f64::from(target)).abs() < 0.5 && (crop - f64::from(source)).abs() < 0.5 {
            return None;
        }
        let radius = LANCZOS3_SUPPORT * (crop / f64::from(target)).max(1.0);
        let span = (crop + 2.0 * radius).ceil().min(f64::from(source));
        let window = radius.ceil() * 2.0 + 1.0;
        let table = f64::from(target) * (window * COEFFICIENT_BYTES + BOUND_BYTES);

        Some((whole(span), whole(table)))
    };
    let horizontal = side(source.0, crop.0, target.0);
    let vertical = side(source.1, crop.1, target.1);

    let working = match (horizontal, vertical) {
        (Some((span, _)), Some(_)) => span.saturating_mul(u64::from(target.1)),
        _ => 0,
    };
    let tables = [horizontal, vertical]
        .into_iter()
        .flatten()
        .fold(0u64, |sum, (_, table)| sum.saturating_add(table));

    (working, tables)
}

/// The bytes tables built for an image may take: 4 bytes a pixel of the limit, and 1 MiB.
pub(crate) fn table_budget(max_pixels: u64) -> u64 {
    max_pixels.saturating_mul(4).saturating_add(TABLE_ALLOWANCE)
}

/// A float as a whole number, rounded up. A float cast saturates, so a huge one stays huge.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn whole(value: f64) -> u64 {
    value.ceil() as u64
}

pub(crate) fn pixels((width, height): (u32, u32)) -> u64 {
    u64::from(width) * u64::from(height)
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn side(length: f64) -> u32 {
    length.round().clamp(1.0, f64::from(u32::MAX)) as u32
}

/// Keeps 8-bit RGB or RGBA pixels only, which every operation and encoder takes.
fn normalize(pixels: DynamicImage) -> DynamicImage {
    match pixels {
        DynamicImage::ImageRgb8(_) | DynamicImage::ImageRgba8(_) => pixels,
        pixels if pixels.has_alpha() => DynamicImage::ImageRgba8(pixels.to_rgba8()),
        pixels => DynamicImage::ImageRgb8(pixels.to_rgb8()),
    }
}

/// Whether an ICC profile describes RGB colour. A grey or CMYK profile would be wrong on the RGB
/// pixels this crate writes.
fn is_rgb_profile(profile: &[u8]) -> bool {
    profile.get(16..20) == Some(b"RGB ")
}

/// Checks a WebP's layout before the decoder sees it, and returns whether its ICC profile and
/// EXIF are small enough to read. It also refuses a lossless stream whose Huffman codes would take
/// more than [`table_budget`] allows.
///
/// The decoder allocates what a chunk's header claims before it reads the chunk, and decodes a
/// frame before it compares the frame's size with the canvas. So this refuses an animation, a
/// frame that isn't the canvas's size or is over `max_pixels`, and an ICC profile or EXIF that
/// claims more bytes than the file holds.
fn check_webp(bytes: &[u8], max_pixels: u64) -> Result<bool, Error> {
    let cut_short = || Error::Decode("the WebP is cut short".to_owned());
    // Chunks start after `RIFF`, the file's size and `WEBP`.
    let (fourcc, data) = webp_chunk(bytes, 12).ok_or_else(cut_short)?;

    // The lossless streams: the image's, and that of its alpha when a lossy image has one.
    let mut lossless = (fourcc == *b"VP8L").then_some(data);
    let mut alpha = None;
    let (canvas, frame, metadata_fits) = if fourcc == *b"VP8X" {
        let canvas = (
            read_u24(data, 4).ok_or_else(cut_short)? + 1,
            read_u24(data, 7).ok_or_else(cut_short)? + 1,
        );
        let mut frame = None;
        let mut metadata_fits = true;
        let mut position = 12;
        while let Some((fourcc, data)) = webp_chunk(bytes, position) {
            let size = u32::from_le_bytes(bytes[position + 4..position + 8].try_into().expect("4 bytes"));
            match &fourcc {
                b"ANIM" | b"ANMF" => return Err(Error::UnsupportedFormat("animated WebP".to_owned())),
                b"ICCP" | b"EXIF" => {
                    if u64::from(size) > data.len() as u64 {
                        return Err(Error::Decode(format!(
                            "the WebP's {} chunk claims more bytes than the file holds",
                            String::from_utf8_lossy(&fourcc)
                        )));
                    }
                    metadata_fits &= u64::from(size) <= MAX_WEBP_METADATA_BYTES;
                }
                b"VP8 " | b"VP8L" if frame.is_none() => {
                    frame = Some(webp_frame_size(fourcc, data).ok_or_else(cut_short)?);
                    lossless = (fourcc == *b"VP8L").then_some(data);
                }
                b"ALPH" if alpha.is_none() => alpha = Some(data),
                _ => {}
            }
            let size = usize::try_from(size).unwrap_or(usize::MAX);
            position = position.saturating_add(8).saturating_add(size).saturating_add(size & 1);
        }
        let frame = frame.ok_or_else(|| Error::Decode("the WebP has no image data".to_owned()))?;

        (canvas, frame, metadata_fits)
    } else {
        let frame = webp_frame_size(fourcc, data).ok_or_else(cut_short)?;

        (frame, frame, true)
    };

    if frame != canvas {
        return Err(Error::Decode(format!(
            "the WebP's frame is {} by {} pixels, but its canvas is {} by {}",
            frame.0, frame.1, canvas.0, canvas.1
        )));
    }
    if pixels(canvas) > max_pixels {
        return Err(Error::TooLarge {
            width: canvas.0,
            height: canvas.1,
            max_pixels,
        });
    }

    // A lossless stream says how many Huffman codes the decoder builds, and the decoder builds
    // them outside its allocation limit. An alpha chunk whose first byte's low bits are 1 holds a
    // lossless stream without its header, which a lossy image's decoder reads.
    let mut huffman = 0;
    if let Some(stream) = lossless {
        huffman += crate::webp::huffman_bytes(stream, canvas, true)?;
    } else if let Some(alpha) = alpha.filter(|alpha| alpha.first().is_some_and(|info| info & 0b11 == 1)) {
        huffman += crate::webp::huffman_bytes(&alpha[1..], canvas, false)?;
    }
    let max_bytes = table_budget(max_pixels);
    if huffman > max_bytes {
        return Err(Error::WorkingMemory {
            bytes: huffman,
            max_bytes,
        });
    }

    Ok(metadata_fits)
}

/// The fourcc of the WebP chunk at `position`, and its data: as many bytes as its header claims,
/// or as the file holds when that's fewer.
fn webp_chunk(bytes: &[u8], position: usize) -> Option<([u8; 4], &[u8])> {
    let fourcc = bytes.get(position..position.checked_add(4)?)?;
    let size = u32::from_le_bytes(bytes.get(position + 4..position.checked_add(8)?)?.try_into().ok()?);
    let data = bytes.get(position + 8..)?;
    let data = &data[..usize::try_from(size).map_or(data.len(), |size| size.min(data.len()))];

    Some((fourcc.try_into().ok()?, data))
}

/// The width and height a `VP8 ` or `VP8L` bitstream's header claims.
fn webp_frame_size(fourcc: [u8; 4], data: &[u8]) -> Option<(u32, u32)> {
    match &fourcc {
        b"VP8 " => {
            if data.get(3..6)? != [0x9d, 0x01, 0x2a] {
                return None;
            }
            let side = |at: usize| {
                Some(u32::from(
                    u16::from_le_bytes(data.get(at..at + 2)?.try_into().ok()?) & 0x3FFF,
                ))
            };

            Some((side(6)?, side(8)?))
        }
        b"VP8L" => {
            if *data.first()? != 0x2f {
                return None;
            }
            let header = u32::from_le_bytes(data.get(1..5)?.try_into().ok()?);

            Some(((header & 0x3FFF) + 1, ((header >> 14) & 0x3FFF) + 1))
        }
        _ => None,
    }
}

fn read_u24(data: &[u8], at: usize) -> Option<u32> {
    let bytes = data.get(at..at + 3)?;

    Some(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], 0]))
}

fn decode_error(error: ImageError) -> Error {
    match error {
        ImageError::Unsupported(error) => Error::UnsupportedFormat(error.to_string()),
        error => Error::Decode(error.to_string()),
    }
}

fn premultiply(pixels: &mut RgbaImage) {
    for pixel in pixels.pixels_mut() {
        let alpha = u16::from(pixel[3]);
        for channel in &mut pixel.0[..3] {
            *channel = u8::try_from((u16::from(*channel) * alpha + 127) / 255).unwrap_or(u8::MAX);
        }
    }
}

fn unpremultiply(pixels: &mut RgbaImage) {
    for pixel in pixels.pixels_mut() {
        let alpha = u16::from(pixel[3]);
        if alpha == 0 {
            continue;
        }
        for channel in &mut pixel.0[..3] {
            *channel = u8::try_from((u16::from(*channel) * 255 + alpha / 2) / alpha).unwrap_or(u8::MAX);
        }
    }
}

/// The pixels an encoder gets: RGB when nothing is transparent, RGBA otherwise.
enum Pixels {
    Rgb(RgbImage),
    Rgba(RgbaImage),
}

impl Pixels {
    /// `flatten` puts transparent pixels on white, for formats without transparency.
    fn of(image: &DynamicImage, flatten: bool) -> Self {
        let DynamicImage::ImageRgba8(rgba) = image else {
            return Self::Rgb(image.to_rgb8());
        };

        if rgba.pixels().all(|pixel| pixel[3] == u8::MAX) {
            return Self::Rgb(image.to_rgb8());
        }
        if !flatten {
            return Self::Rgba(rgba.clone());
        }

        let mut rgb = RgbImage::new(rgba.width(), rgba.height());
        for (target, source) in rgb.pixels_mut().zip(rgba.pixels()) {
            let alpha = u16::from(source[3]);
            for channel in 0..3 {
                let blended = (u16::from(source[channel]) * alpha + 255 * (255 - alpha) + 127) / 255;
                target[channel] = u8::try_from(blended).unwrap_or(u8::MAX);
            }
        }

        Self::Rgb(rgb)
    }

    fn data(&self) -> &[u8] {
        match self {
            Self::Rgb(pixels) => pixels.as_raw(),
            Self::Rgba(pixels) => pixels.as_raw(),
        }
    }

    fn color(&self) -> ExtendedColorType {
        match self {
            Self::Rgb(_) => ExtendedColorType::Rgb8,
            Self::Rgba(_) => ExtendedColorType::Rgba8,
        }
    }
}

#[cfg(not(feature = "webp-lossy"))]
fn encode_webp(image: &Image, pixels: &Pixels, _quality: u8) -> Result<Vec<u8>, Error> {
    let mut bytes = Vec::new();
    let mut encoder = image::codecs::webp::WebPEncoder::new_lossless(&mut bytes);
    image.embed_profile(&mut encoder);
    encoder
        .write_image(pixels.data(), image.width(), image.height(), pixels.color())
        .map_err(|error| Error::Encode(error.to_string()))?;

    Ok(bytes)
}

#[cfg(feature = "webp-lossy")]
fn encode_webp(image: &Image, pixels: &Pixels, quality: u8) -> Result<Vec<u8>, Error> {
    let encoder = match pixels {
        Pixels::Rgb(_) => webp::Encoder::from_rgb(pixels.data(), image.width(), image.height()),
        Pixels::Rgba(_) => webp::Encoder::from_rgba(pixels.data(), image.width(), image.height()),
    };

    encoder
        .encode_simple(false, f32::from(quality))
        .map(|memory| memory.to_vec())
        .map_err(|error| Error::Encode(format!("{error:?}")))
}
