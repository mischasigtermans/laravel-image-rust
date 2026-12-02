//! [`Transform`], the URL parameters of the image route, and their signature.

use std::fmt::{self, Write as _};
use std::str::FromStr;

use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;

use crate::image::{Format, Image, cover_crop, pixels, resize_cost, scaled_size, table_budget};
use crate::{Error, ImageConfig};

/// How [`Transform`] fits an image to its width and height: the `fit` URL parameter.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Fit {
    /// `resize`: exactly the width and height, stretched. See [`Image::resize`].
    Resize,
    /// `scale`: inside the width and height, keeping the aspect ratio. See [`Image::scale`].
    Scale,
    /// `scale-down`, the default: like `scale`, but never larger. See [`Image::scale_down`].
    #[default]
    ScaleDown,
    /// `cover`: fills the width and height, cropping the rest. See [`Image::cover`].
    Cover,
    /// `contain`: inside the width and height, padded to fill them. See [`Image::contain`].
    Contain,
}

impl Fit {
    /// The name the `fit` URL parameter takes.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Resize => "resize",
            Self::Scale => "scale",
            Self::ScaleDown => "scale-down",
            Self::Cover => "cover",
            Self::Contain => "contain",
        }
    }
}

impl FromStr for Fit {
    type Err = Error;

    fn from_str(name: &str) -> Result<Self, Error> {
        match name {
            "resize" => Ok(Self::Resize),
            "scale" => Ok(Self::Scale),
            "scale-down" => Ok(Self::ScaleDown),
            "cover" => Ok(Self::Cover),
            "contain" => Ok(Self::Contain),
            _ => Err(Error::InvalidParameter(format!(
                "fit must be resize, scale, scale-down, cover or contain, not `{name}`"
            ))),
        }
    }
}

/// What the image route does to an image: its size, fit, format and quality.
///
/// ```
/// use laravel_image::{Fit, Format, Image, Transform};
///
/// let transform = Transform::new().width(400).height(300).fit(Fit::Cover).format(Format::Webp);
/// let image = transform.apply(Image::create(1200, 800));
///
/// assert_eq!((image.width(), image.height()), (400, 300));
/// assert_eq!(transform.query(), "w=400&h=300&fit=cover&fm=webp");
/// ```
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Transform {
    width: Option<u32>,
    height: Option<u32>,
    fit: Fit,
    format: Option<Format>,
    quality: Option<u8>,
    dpr: Option<u8>,
}

impl Transform {
    /// No change: the image at its own size, in the default format and quality.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The width in CSS pixels: `w`.
    #[must_use]
    pub fn width(mut self, width: u32) -> Self {
        self.width = Some(width);
        self
    }

    /// The height in CSS pixels: `h`.
    #[must_use]
    pub fn height(mut self, height: u32) -> Self {
        self.height = Some(height);
        self
    }

    /// How the image fits the width and height: `fit`.
    #[must_use]
    pub fn fit(mut self, fit: Fit) -> Self {
        self.fit = fit;
        self
    }

    /// The output format: `fm`. Without it, the route uses `IMAGE_FORMAT`, then the format the
    /// path's extension names, then JPEG.
    #[must_use]
    pub fn format(mut self, format: Format) -> Self {
        self.format = Some(format);
        self
    }

    /// The quality from 1 to 100 for lossy formats: `q`. Without it, the route uses
    /// `IMAGE_QUALITY`.
    #[must_use]
    pub fn quality(mut self, quality: u8) -> Self {
        self.quality = Some(quality);
        self
    }

    /// The device pixel ratio from 1 to 4, which multiplies the width and height: `dpr`.
    #[must_use]
    pub fn dpr(mut self, dpr: u8) -> Self {
        self.dpr = (dpr != 1).then_some(dpr);
        self
    }

    /// The parameters as a query string, always in the same order and without defaults, such as
    /// `w=400&fit=cover&fm=webp`. The signature covers this string, so two URLs with the same
    /// parameters in another order sign and cache the same.
    #[must_use]
    pub fn query(&self) -> String {
        let mut query = String::new();
        let mut pair = |key: &str, value: &dyn fmt::Display| {
            let separator = if query.is_empty() { "" } else { "&" };
            let _ = write!(query, "{separator}{key}={value}");
        };

        if let Some(width) = self.width {
            pair("w", &width);
        }
        if let Some(height) = self.height {
            pair("h", &height);
        }
        if self.fit != Fit::ScaleDown {
            pair("fit", &self.fit.as_str());
        }
        if let Some(format) = self.format {
            pair("fm", &format);
        }
        if let Some(quality) = self.quality {
            pair("q", &quality);
        }
        if let Some(dpr) = self.dpr {
            pair("dpr", &dpr);
        }

        query
    }

    /// The width and height an image of `source` size comes out at.
    #[must_use]
    pub fn output_size(&self, source: (u32, u32)) -> (u32, u32) {
        let dpr = u32::from(self.dpr.unwrap_or(1));
        let width = self.width.map(|width| width.saturating_mul(dpr).max(1));
        let height = self.height.map(|height| height.saturating_mul(dpr).max(1));

        match (self.fit, width, height) {
            (Fit::Resize, ..) => (width.unwrap_or(source.0), height.unwrap_or(source.1)),
            (Fit::Cover | Fit::Contain, Some(width), Some(height)) => (width, height),
            (Fit::Scale | Fit::Cover | Fit::Contain, ..) => scaled_size(source, width, height, true),
            (Fit::ScaleDown, ..) => scaled_size(source, width, height, false),
        }
    }

    /// Applies the size and fit to `image`. A `cover` or `contain` without both a width and a
    /// height scales instead. It checks nothing, so for sizes from users use
    /// [`apply_with_limit`](Self::apply_with_limit).
    #[must_use]
    pub fn apply(&self, image: Image) -> Image {
        let (width, height) = self.output_size(image.size());

        match (self.fit, self.width.is_some() && self.height.is_some()) {
            (Fit::Cover, true) => image.cover(width, height),
            (Fit::Contain, true) => image.contain(width, height),
            _ => image.resize(width, height),
        }
    }

    /// Like [`apply`](Self::apply), after the checks the route makes on the decoded image:
    /// refuses a result over `max_pixels`, and a resize whose working memory is over what that
    /// limit allows. Use it with [`validate`](Self::validate) for sizes from users outside the
    /// route, since `validate` doesn't know the image.
    ///
    /// # Errors
    ///
    /// Fails with [`Error::TooLarge`] for a result over `max_pixels`, and
    /// [`Error::WorkingMemory`] for a resize that would need too much memory.
    pub fn apply_with_limit(&self, image: Image, max_pixels: u64) -> Result<Image, Error> {
        self.check_size(image.size(), max_pixels)?;

        Ok(self.apply(image))
    }

    /// Checks the parameters against `config`, as the route does before it reads an image.
    ///
    /// # Errors
    ///
    /// Fails when the width or height times the `dpr` is over `IMAGE_MAX_DIMENSION`, when the
    /// quality isn't 1 to 100, the `dpr` isn't 1 to 4, or `cover` or `contain` miss a side.
    pub fn validate(&self, config: &ImageConfig) -> Result<(), Error> {
        let dpr = u32::from(self.dpr.unwrap_or(1));
        if !(1..=4).contains(&dpr) {
            return Err(Error::InvalidParameter("dpr must be 1 to 4".to_owned()));
        }
        for (name, side) in [("w", self.width), ("h", self.height)] {
            match side {
                Some(0) => return Err(Error::InvalidParameter(format!("{name} must be at least 1"))),
                Some(side) if side.saturating_mul(dpr) > config.max_dimension => {
                    return Err(Error::InvalidParameter(format!(
                        "{name} times dpr must be {} or less",
                        config.max_dimension
                    )));
                }
                _ => {}
            }
        }
        if self.quality.is_some_and(|quality| !(1..=100).contains(&quality)) {
            return Err(Error::InvalidParameter("q must be 1 to 100".to_owned()));
        }
        if matches!(self.fit, Fit::Cover | Fit::Contain) && (self.width.is_none() || self.height.is_none()) {
            return Err(Error::InvalidParameter(format!(
                "fit={} needs both w and h",
                self.fit.as_str()
            )));
        }

        Ok(())
    }

    /// Refuses a result over `max_pixels`, and a resize whose working memory is over what the
    /// limit allows: an image between its two passes over `max_pixels`, such as a wide image
    /// stretched tall and narrow, or filter tables over 4 bytes a pixel of it and 1 MiB, such as
    /// a long thin image shrunk along its length. Each fit is measured on what it resizes: the
    /// cropped part for `cover`, and the scaled image inside the padding for `contain`. A side
    /// that doesn't change costs nothing.
    pub(crate) fn check_size(&self, source: (u32, u32), max_pixels: u64) -> Result<(), Error> {
        let output = self.output_size(source);
        let whole = (f64::from(source.0), f64::from(source.1));
        let (crop, resized) = match (self.fit, self.width.is_some() && self.height.is_some()) {
            (Fit::Cover, true) => (cover_crop(source, output), output),
            (Fit::Contain, true) => (whole, scaled_size(source, Some(output.0), Some(output.1), true)),
            _ => (whole, output),
        };

        if pixels(output) > max_pixels {
            return Err(Error::TooLarge {
                width: output.0,
                height: output.1,
                max_pixels,
            });
        }
        let (working, tables) = resize_cost(source, crop, resized);
        if working > max_pixels {
            return Err(Error::WorkingMemory {
                bytes: working.saturating_mul(4),
                max_bytes: max_pixels.saturating_mul(4),
            });
        }
        let max_bytes = table_budget(max_pixels);
        if tables > max_bytes {
            return Err(Error::WorkingMemory {
                bytes: tables,
                max_bytes,
            });
        }

        Ok(())
    }

    pub(crate) fn output_format(&self) -> Option<Format> {
        self.format
    }

    pub(crate) fn output_quality(&self) -> Option<u8> {
        self.quality
    }

    pub(crate) fn without_quality(self) -> Self {
        Self { quality: None, ..self }
    }

    /// Reads a query string as the route gets it, and returns the parameters and the signature.
    /// Unknown, repeated or malformed parameters fail, so they can't make new cache entries.
    pub(crate) fn parse(query: &str) -> Result<(Self, Option<String>), Error> {
        let mut transform = Self::new();
        let mut signature = None;
        let mut seen = Vec::new();

        for pair in query.split('&').filter(|pair| !pair.is_empty()) {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            if seen.contains(&key) {
                return Err(Error::InvalidParameter(format!("`{key}` appears twice")));
            }
            seen.push(key);

            if !value.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-') {
                return Err(Error::InvalidParameter(format!("`{key}` has an invalid value")));
            }

            match key {
                "w" => transform.width = Some(number(key, value)?),
                "h" => transform.height = Some(number(key, value)?),
                "fit" => transform.fit = value.parse()?,
                "fm" => {
                    transform.format = Some(value.parse().map_err(|_| {
                        Error::InvalidParameter(format!("fm must be jpg, png, webp, avif or gif, not `{value}`"))
                    })?);
                }
                "q" => transform.quality = Some(number(key, value)?),
                "dpr" => transform = transform.dpr(number(key, value)?),
                "s" => signature = Some(value.to_owned()),
                _ => return Err(Error::InvalidParameter(format!("`{key}` isn't a parameter"))),
            }
        }

        Ok((transform, signature))
    }
}

fn number<T: FromStr>(key: &str, value: &str) -> Result<T, Error> {
    value
        .parse()
        .map_err(|_| Error::InvalidParameter(format!("`{key}` must be a whole number")))
}

/// The signature of `path` with `transform`: 32 hex characters of HMAC-SHA256.
pub(crate) fn sign(key: &[u8], path: &str, transform: &Transform) -> String {
    let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(key).expect("HMAC takes a key of any length");
    mac.update(path.trim_start_matches('/').as_bytes());
    mac.update(b"?");
    mac.update(transform.query().as_bytes());

    mac.finalize().into_bytes()[..16]
        .iter()
        .fold(String::with_capacity(32), |mut hex, byte| {
            let _ = write!(hex, "{byte:02x}");
            hex
        })
}

/// Whether `signature` is the one [`sign`] makes: 32 lowercase hex characters, compared by the
/// HMAC in constant time.
pub(crate) fn verify(key: &[u8], path: &str, transform: &Transform, signature: &str) -> bool {
    let digit = |byte: u8| match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        _ => None,
    };
    if signature.len() != 32 {
        return false;
    }
    let mut tag = [0u8; 16];
    for (byte, &[high, low]) in tag.iter_mut().zip(signature.as_bytes().as_chunks::<2>().0) {
        let (Some(high), Some(low)) = (digit(high), digit(low)) else {
            return false;
        };
        *byte = high << 4 | low;
    }

    let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(key).expect("HMAC takes a key of any length");
    mac.update(path.trim_start_matches('/').as_bytes());
    mac.update(b"?");
    mac.update(transform.query().as_bytes());

    mac.verify_truncated_left(&tag).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_resize_is_refused_when_its_working_image_is_over_the_limit() {
        // 40,000 pixels in and 4,000 out, but 16 million between the passes.
        let stretch = Transform::new().width(1).height(4000).fit(Fit::Resize);
        assert_eq!(
            stretch.check_size((4000, 10), 50_000),
            Err(Error::WorkingMemory {
                bytes: 4000 * 4000 * 4,
                max_bytes: 200_000
            })
        );
        assert_eq!(stretch.check_size((4000, 10), 16_000_000), Ok(()));
        assert!(stretch.apply_with_limit(Image::create(4000, 10), 50_000).is_err());

        // A plain thumbnail stays well within it.
        let thumbnail = Transform::new().width(400).height(300).fit(Fit::Cover);
        assert_eq!(thumbnail.check_size((7750, 5160), 40_000_000), Ok(()));
    }

    #[test]
    fn a_resize_is_refused_when_its_filter_tables_are_over_the_limit() {
        // A 25,000 by 1 strip to 1 by 1: both images are tiny, but the filter reads 150,001
        // source pixels for the one target pixel, at 10 bytes each. The height doesn't change, so
        // it has no pass.
        let (working, tables) = resize_cost((25_000, 1), (25_000.0, 1.0), (1, 1));
        assert_eq!((working, tables), (0, 150_001 * 10 + 48));

        let shrink = Transform::new().width(1).height(1).fit(Fit::Resize);
        assert_eq!(
            shrink.check_size((25_000, 1), 50_000),
            Err(Error::WorkingMemory {
                bytes: 150_001 * 10 + 48,
                max_bytes: 200_000 + 1024 * 1024
            })
        );
        assert_eq!(shrink.check_size((25_000, 1), 1_000_000), Ok(()));
    }

    #[test]
    fn an_image_that_keeps_its_size_costs_nothing_to_resize() {
        // No pass runs, so no table is built, however long the image.
        assert_eq!(resize_cost((12_000, 1), (12_000.0, 1.0), (12_000, 1)), (0, 0));
        assert_eq!(Transform::new().check_size((12_000, 1), 12_000), Ok(()));
        assert_eq!(
            Transform::new()
                .apply_with_limit(Image::create(12_000, 1), 12_000)
                .map(|image| image.size()),
            Ok((12_000, 1))
        );
    }

    #[test]
    fn the_working_image_is_charged_in_the_order_the_passes_run() {
        // 10 by 150 to 150 by 10: the vertical pass runs first, into a 10 by 10 image, not the
        // 150 by 150 the other order would take.
        let (working, _) = resize_cost((10, 150), (10.0, 150.0), (150, 10));
        assert_eq!(working, 100);
        let resize = Transform::new().width(150).height(10).fit(Fit::Resize);
        assert_eq!(resize.check_size((10, 150), 1500), Ok(()));
    }

    #[test]
    fn verify_takes_only_the_signature_sign_makes() {
        let transform = Transform::new().width(100);
        let signature = sign(b"key", "photo.png", &transform);

        assert!(verify(b"key", "photo.png", &transform, &signature));
        assert!(verify(b"key", "/photo.png", &transform, &signature));
        for wrong in [
            String::new(),
            signature[..2].to_owned(),
            signature[..30].to_owned(),
            format!("{signature}00"),
            signature.to_uppercase(),
            format!("{}\u{e9}", &signature[..30]),
        ] {
            assert!(!verify(b"key", "photo.png", &transform, &wrong), "{wrong:?}");
        }
        assert!(!verify(b"other", "photo.png", &transform, &signature));
        assert!(!verify(b"key", "photo.png", &transform.height(5), &signature));
    }

    #[test]
    fn cover_and_contain_are_measured_on_what_they_resize() {
        // 100 by 10 to 10 by 100: cover resizes a 1 by 10 crop, and contain a 10 by 1 image in
        // the padding, so neither holds more than the 1,000 pixel result.
        for fit in [Fit::Cover, Fit::Contain] {
            let transform = Transform::new().width(10).height(100).fit(fit);
            assert_eq!(transform.check_size((100, 10), 2_000), Ok(()), "{fit:?}");
            assert_eq!((transform.apply(Image::create(100, 10)).size()), (10, 100), "{fit:?}");
        }

        // The same stretch as a resize goes through a 100 by 100 image.
        let resize = Transform::new().width(10).height(100).fit(Fit::Resize);
        assert!(resize.check_size((100, 10), 2_000).is_err());
    }
}
