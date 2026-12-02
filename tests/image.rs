//! `Image` on its own: sizes, orientation, transparency, limits and formats.

use std::time::Instant;

use image::{ImageFormat, Rgb, RgbImage, Rgba, RgbaImage};
use laravel_image::{Error, Fit, Format, Image, Position, Transform};

/// A PNG of `width` by `height`, its left third red, middle green and right blue.
fn thirds(width: u32, height: u32) -> Vec<u8> {
    let pixels = RgbImage::from_fn(width, height, |x, _| match x * 3 / width {
        0 => Rgb([255, 0, 0]),
        1 => Rgb([0, 255, 0]),
        _ => Rgb([0, 0, 255]),
    });

    encode(&image::DynamicImage::ImageRgb8(pixels), ImageFormat::Png)
}

fn encode(pixels: &image::DynamicImage, format: ImageFormat) -> Vec<u8> {
    let mut bytes = std::io::Cursor::new(Vec::new());
    pixels.write_to(&mut bytes, format).unwrap();
    bytes.into_inner()
}

fn landscape() -> Image {
    Image::read(&thirds(400, 200)).unwrap()
}

fn portrait() -> Image {
    Image::read(&thirds(200, 400)).unwrap()
}

fn size(image: &Image) -> (u32, u32) {
    (image.width(), image.height())
}

fn decode(bytes: &[u8]) -> image::DynamicImage {
    image::load_from_memory(bytes).unwrap()
}

#[test]
fn resize_stretches_to_the_exact_size() {
    assert_eq!(size(&landscape().resize(100, 100)), (100, 100));
    assert_eq!(size(&portrait().resize(30, 70)), (30, 70));
    assert_eq!(size(&landscape().resize(100, None)), (100, 200));
}

#[test]
fn scale_keeps_the_aspect_ratio_on_both_sides_of_it() {
    assert_eq!(size(&landscape().scale(100, 100)), (100, 50));
    assert_eq!(size(&portrait().scale(100, 100)), (50, 100));
    assert_eq!(size(&landscape().scale(300, 50)), (100, 50));
    assert_eq!(size(&portrait().scale(None, 100)), (50, 100));
    assert_eq!(size(&landscape().scale(1000, None)), (1000, 500));
}

#[test]
fn scale_down_never_makes_an_image_larger() {
    assert_eq!(size(&landscape().scale_down(1000, 1000)), (400, 200));
    assert_eq!(size(&portrait().scale_down(1000, None)), (200, 400));
    assert_eq!(size(&landscape().scale_down(100, None)), (100, 50));
    assert_eq!(size(&portrait().scale_down(100, 100)), (50, 100));
}

#[test]
fn cover_fills_the_exact_size_from_the_center() {
    assert_eq!(size(&landscape().cover(50, 100)), (50, 100));
    assert_eq!(size(&landscape().cover(100, 50)), (100, 50));
    assert_eq!(size(&portrait().cover(100, 50)), (100, 50));
    assert_eq!(size(&portrait().cover(50, 100)), (50, 100));
    assert_eq!(size(&landscape().cover(800, 800)), (800, 800));

    // A square from a 3:1 image keeps the middle third, which is green.
    let square = decode(&Image::read(&thirds(300, 100)).unwrap().cover(30, 30).to_png().unwrap()).to_rgb8();
    for pixel in [
        square.get_pixel(0, 15),
        square.get_pixel(29, 15),
        square.get_pixel(15, 15),
    ] {
        assert!(pixel[1] > 200 && pixel[0] < 40 && pixel[2] < 40, "{pixel:?}");
    }
}

#[test]
fn contain_pads_to_the_exact_size_with_transparency() {
    let image = landscape().contain(100, 100);
    assert_eq!(size(&image), (100, 100));

    let pixels = decode(&image.to_png().unwrap()).to_rgba8();
    assert_eq!(pixels.get_pixel(50, 10)[3], 0);
    assert_eq!(pixels.get_pixel(50, 50)[3], 255);
    assert_eq!(pixels.get_pixel(50, 90)[3], 0);

    let portrait = portrait().contain(100, 100);
    let pixels = decode(&portrait.to_png().unwrap()).to_rgba8();
    assert_eq!((pixels.get_pixel(10, 50)[3], pixels.get_pixel(50, 50)[3]), (0, 255));

    // JPEG puts the padding on white.
    let jpeg = decode(&landscape().contain(100, 100).to_jpeg(90).unwrap()).to_rgb8();
    assert!(jpeg.get_pixel(50, 5).0.iter().all(|channel| *channel > 245));
}

#[test]
fn crop_stops_at_the_edges() {
    assert_eq!(size(&landscape().crop(100, 50, 10, 10)), (100, 50));
    assert_eq!(size(&landscape().crop(1000, 1000, 350, 150)), (50, 50));
    assert_eq!(size(&landscape().crop(10, 10, 5000, 5000)), (1, 1));
}

#[test]
fn rotate_turns_by_quarter_turns() {
    assert_eq!(size(&landscape().rotate(90)), (200, 400));
    assert_eq!(size(&landscape().rotate(-90)), (200, 400));
    assert_eq!(size(&landscape().rotate(180)), (400, 200));
    assert_eq!(size(&landscape().rotate(360)), (400, 200));

    // Clockwise: the left third, red, ends up on top.
    let turned = decode(&landscape().rotate(90).to_png().unwrap()).to_rgb8();
    assert_eq!(turned.get_pixel(100, 5), &Rgb([255, 0, 0]));
    assert_eq!(turned.get_pixel(100, 395), &Rgb([0, 0, 255]));
}

#[test]
fn flips_mirror_the_image() {
    let flipped = decode(&landscape().flip_horizontal().to_png().unwrap()).to_rgb8();
    assert_eq!(flipped.get_pixel(5, 100), &Rgb([0, 0, 255]));

    // Turned, red is on top. Flipped, blue is.
    let flipped = decode(&landscape().rotate(90).flip_vertical().to_png().unwrap()).to_rgb8();
    assert_eq!(flipped.get_pixel(100, 5), &Rgb([0, 0, 255]));
}

/// A JPEG whose EXIF says to turn it clockwise: orientation 6.
fn jpeg_with_orientation(orientation: u8) -> Vec<u8> {
    let jpeg = encode(&image::load_from_memory(&thirds(60, 30)).unwrap(), ImageFormat::Jpeg);

    let mut exif = b"Exif\0\0MM\0\x2a\0\0\0\x08\0\x01".to_vec();
    exif.extend_from_slice(&[0x01, 0x12, 0x00, 0x03, 0, 0, 0, 1, 0, orientation, 0, 0]);
    exif.extend_from_slice(&[0, 0, 0, 0]);

    let mut bytes = vec![0xFF, 0xD8, 0xFF, 0xE1];
    bytes.extend_from_slice(&u16::try_from(exif.len() + 2).unwrap().to_be_bytes());
    bytes.extend_from_slice(&exif);
    bytes.extend_from_slice(&jpeg[2..]);
    bytes
}

#[test]
fn read_turns_an_image_upright_from_its_exif_orientation() {
    let image = Image::read(&jpeg_with_orientation(6)).unwrap();
    assert_eq!(size(&image), (30, 60));

    // Turned clockwise, the red left third is on top and the blue right third at the bottom.
    let pixels = decode(&image.to_png().unwrap()).to_rgb8();
    let (top, bottom) = (pixels.get_pixel(15, 3), pixels.get_pixel(15, 56));
    assert!(top[0] > 200 && top[2] < 60, "{top:?}");
    assert!(bottom[2] > 200 && bottom[0] < 60, "{bottom:?}");

    assert_eq!(size(&Image::read(&jpeg_with_orientation(1)).unwrap()), (60, 30));
    assert_eq!(size(&Image::read(&jpeg_with_orientation(8)).unwrap()), (30, 60));
}

#[test]
fn transparency_gets_a_white_background_in_jpeg() {
    let half = RgbaImage::from_fn(20, 10, |x, _| {
        if x < 10 {
            Rgba([0, 0, 0, 0])
        } else {
            Rgba([0, 0, 255, 255])
        }
    });
    let image = Image::read(&encode(&image::DynamicImage::ImageRgba8(half), ImageFormat::Png)).unwrap();
    assert!(image.has_alpha());

    let jpeg = decode(&image.to_jpeg(95).unwrap()).to_rgb8();
    assert!(
        jpeg.get_pixel(2, 5).0.iter().all(|channel| *channel > 245),
        "{:?}",
        jpeg.get_pixel(2, 5)
    );
    assert!(jpeg.get_pixel(17, 5)[2] > 200);

    // PNG and WebP keep it.
    assert_eq!(decode(&image.to_png().unwrap()).to_rgba8().get_pixel(2, 5)[3], 0);
    assert_eq!(decode(&image.to_webp(80).unwrap()).to_rgba8().get_pixel(2, 5)[3], 0);
}

/// A complete PNG of only a header, an empty data chunk and an end, that claims `width` by
/// `height` pixels.
fn png_header_only(width: u32, height: u32) -> Vec<u8> {
    let mut ihdr = width.to_be_bytes().to_vec();
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);

    let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
    for (kind, data) in [(b"IHDR", ihdr.as_slice()), (b"IDAT", &[]), (b"IEND", &[])] {
        bytes.extend_from_slice(&u32::try_from(data.len()).unwrap().to_be_bytes());
        let start = bytes.len();
        bytes.extend_from_slice(kind);
        bytes.extend_from_slice(data);
        let crc = crc32(&bytes[start..]);
        bytes.extend_from_slice(&crc.to_be_bytes());
    }
    bytes
}

fn crc32(bytes: &[u8]) -> u32 {
    !bytes.iter().fold(u32::MAX, |crc, byte| {
        (0..8).fold(crc ^ u32::from(*byte), |crc, _| {
            if crc & 1 == 1 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            }
        })
    })
}

#[test]
fn an_image_over_the_pixel_limit_is_refused_from_its_header() {
    let bomb = png_header_only(30_000, 30_000);
    assert!(bomb.len() < 100);

    let started = Instant::now();
    let error = Image::read(&bomb).unwrap_err();
    assert!(started.elapsed().as_millis() < 500, "took {:?}", started.elapsed());
    assert_eq!(
        error,
        Error::TooLarge {
            width: 30_000,
            height: 30_000,
            max_pixels: laravel_image::DEFAULT_MAX_PIXELS,
        }
    );

    assert!(matches!(
        Image::read_with_limit(&thirds(400, 200), 79_999),
        Err(Error::TooLarge {
            width: 400,
            height: 200,
            ..
        })
    ));
    assert!(Image::read_with_limit(&thirds(400, 200), 80_000).is_ok());
}

#[test]
fn bytes_that_arent_an_image_fail() {
    assert!(matches!(Image::read(b"not an image"), Err(Error::UnsupportedFormat(_))));
    assert!(matches!(Image::read(&thirds(30, 30)[..40]), Err(Error::Decode(_))));
}

#[test]
fn every_format_encodes_and_reads_back() {
    let image = landscape().scale(80, None);

    for format in [Format::Jpeg, Format::Png, Format::Webp, Format::Avif, Format::Gif] {
        let bytes = image.encode(format, 70).unwrap();
        assert_eq!(image::guess_format(&bytes).unwrap().to_mime_type(), format.mime_type());
        if format != Format::Avif {
            let read = Image::read(&bytes).unwrap();
            assert_eq!((size(&read), read.source_format()), ((80, 40), Some(format)));
        }
    }
}

#[test]
fn quality_changes_lossy_formats_only() {
    let image = Image::read(&thirds(300, 300)).unwrap().blur(4.0);

    assert!(image.to_jpeg(20).unwrap().len() < image.to_jpeg(95).unwrap().len());
    assert!(Format::Jpeg.is_lossy() && Format::Avif.is_lossy());
    assert!(!Format::Png.is_lossy() && !Format::Gif.is_lossy());
    assert_eq!(Format::Webp.is_lossy(), cfg!(feature = "webp-lossy"));
}

#[test]
fn greyscale_keeps_size_and_transparency() {
    let image = Image::create(10, 10).greyscale();
    assert!(image.has_alpha());

    let grey = decode(&landscape().greyscale().to_png().unwrap()).to_rgb8();
    let pixel = grey.get_pixel(5, 5);
    assert_eq!((pixel[0], pixel[0]), (pixel[1], pixel[2]));
}

#[test]
fn blur_keeps_transparent_pixels_from_darkening_the_edges() {
    let dot = RgbaImage::from_fn(40, 40, |x, y| {
        if (15..25).contains(&x) && (15..25).contains(&y) {
            Rgba([255, 255, 255, 255])
        } else {
            Rgba([0, 0, 0, 0])
        }
    });
    let image = Image::read(&encode(&image::DynamicImage::ImageRgba8(dot), ImageFormat::Png)).unwrap();
    let blurred = decode(&image.blur(3.0).to_png().unwrap()).to_rgba8();

    let edge = blurred.get_pixel(13, 20);
    assert!(edge[3] > 0 && edge[3] < 255);
    assert!(edge[0] > 240, "the edge went dark: {edge:?}");
}

#[test]
fn place_draws_a_watermark_in_a_corner() {
    let mark = Image::read(&encode(
        &image::DynamicImage::ImageRgb8(RgbImage::from_pixel(10, 10, Rgb([0, 0, 0]))),
        ImageFormat::Png,
    ))
    .unwrap();

    let placed = landscape().place(&mark, Position::BottomRight, 5, 5, 100);
    let pixels = decode(&placed.to_png().unwrap()).to_rgb8();
    assert_eq!(pixels.get_pixel(390, 190), &Rgb([0, 0, 0]));
    assert_eq!(pixels.get_pixel(396, 196), &Rgb([0, 0, 255]));

    let faint = decode(&landscape().place(&mark, Position::TopLeft, 0, 0, 50).to_png().unwrap()).to_rgb8();
    assert!((120..=135).contains(&faint.get_pixel(2, 2)[0]));
}

#[test]
fn transform_sizes_match_the_image_operations() {
    let cases = [
        (
            Transform::new().width(100).height(100).fit(Fit::Cover),
            (100, 100),
            (100, 100),
        ),
        (
            Transform::new().width(100).height(100).fit(Fit::Contain),
            (100, 100),
            (100, 100),
        ),
        (Transform::new().width(100).height(100), (100, 50), (50, 100)),
        (Transform::new().width(1000), (400, 200), (200, 400)),
        (Transform::new().width(1000).fit(Fit::Scale), (1000, 500), (1000, 2000)),
        (
            Transform::new().width(50).height(60).fit(Fit::Resize),
            (50, 60),
            (50, 60),
        ),
        (Transform::new().width(50).dpr(2), (100, 50), (100, 200)),
        (Transform::new(), (400, 200), (200, 400)),
    ];

    for (transform, wide, tall) in cases {
        assert_eq!(size(&transform.apply(landscape())), wide, "{}", transform.query());
        assert_eq!(size(&transform.apply(portrait())), tall, "{}", transform.query());
        assert_eq!(transform.output_size((400, 200)), wide);
    }
}

#[test]
fn transform_queries_come_out_in_one_order() {
    let transform = Transform::new()
        .quality(70)
        .format(Format::Avif)
        .dpr(2)
        .fit(Fit::Cover)
        .height(30)
        .width(40);

    assert_eq!(transform.query(), "w=40&h=30&fit=cover&fm=avif&q=70&dpr=2");
    assert_eq!(Transform::new().dpr(1).query(), "");
}

#[test]
fn transform_validation_holds_the_limits() {
    let config = laravel_image::ImageConfig::default();

    assert!(Transform::new().width(4000).validate(&config).is_ok());
    assert!(Transform::new().width(4001).validate(&config).is_err());
    assert!(Transform::new().width(2001).dpr(2).validate(&config).is_err());
    assert!(Transform::new().width(0).validate(&config).is_err());
    assert!(Transform::new().quality(0).validate(&config).is_err());
    assert!(Transform::new().dpr(5).validate(&config).is_err());
    assert!(Transform::new().width(10).fit(Fit::Cover).validate(&config).is_err());
}

#[test]
fn config_validation_keeps_the_cache_below_the_disk_root() {
    let with_cache_path = |cache_path: &str| laravel_image::ImageConfig {
        cache_path: cache_path.to_owned(),
        ..laravel_image::ImageConfig::default()
    };

    assert!(with_cache_path(".image-cache").validate().is_ok());
    assert!(with_cache_path("/cache/images/").validate().is_ok());
    for cache_path in [
        "",
        "/",
        "//",
        "..",
        "cache/../..",
        "./cache",
        "cache//images",
        "cache\\images",
    ] {
        assert!(with_cache_path(cache_path).validate().is_err(), "{cache_path:?} passed");
    }
}

/// A 2 by 2 WebP in the extended format, with an ICC profile chunk that claims `icc_size`
/// bytes but holds 4.
fn webp_with_icc_chunk(icc_size: u32) -> Vec<u8> {
    let simple = encode(
        &image::DynamicImage::ImageRgb8(RgbImage::from_pixel(2, 2, Rgb([10, 20, 30]))),
        ImageFormat::WebP,
    );
    assert_eq!(&simple[12..16], b"VP8L");

    let mut chunks = Vec::new();
    chunks.extend_from_slice(b"VP8X");
    chunks.extend_from_slice(&10u32.to_le_bytes());
    // The ICC flag, three reserved bytes, then the width and height less one, in 3 bytes each.
    chunks.extend_from_slice(&[0x20, 0, 0, 0, 1, 0, 0, 1, 0, 0]);
    chunks.extend_from_slice(&simple[12..]);
    chunks.extend_from_slice(b"ICCP");
    chunks.extend_from_slice(&icc_size.to_le_bytes());
    chunks.extend_from_slice(&[0; 4]);

    let mut bytes = b"RIFF".to_vec();
    bytes.extend_from_slice(&u32::try_from(chunks.len() + 4).unwrap().to_le_bytes());
    bytes.extend_from_slice(b"WEBP");
    bytes.extend_from_slice(&chunks);
    bytes
}

#[test]
fn a_webp_whose_metadata_claims_more_than_the_file_holds_is_refused() {
    assert_eq!(size(&Image::read(&webp_with_icc_chunk(4)).unwrap()), (2, 2));

    // The decoder would allocate the 4 GiB the chunk claims before finding it isn't there.
    let error = Image::read(&webp_with_icc_chunk(0xFFFF_FFF0)).unwrap_err();
    assert!(
        matches!(error, Error::Decode(ref message) if message.contains("ICCP")),
        "{error}"
    );
}

/// The 2 by 2 red lossy WebP of the `image-webp` crate's tests, in the simple format.
const RED_VP8: [u8; 68] = [
    0x52, 0x49, 0x46, 0x46, 0x3c, 0x00, 0x00, 0x00, 0x57, 0x45, 0x42, 0x50, 0x56, 0x50, 0x38, 0x20, 0x30, 0x00, 0x00,
    0x00, 0xd0, 0x01, 0x00, 0x9d, 0x01, 0x2a, 0x02, 0x00, 0x02, 0x00, 0x02, 0x00, 0x34, 0x25, 0xa0, 0x02, 0x74, 0xba,
    0x01, 0xf8, 0x00, 0x03, 0xb0, 0x00, 0xfe, 0xf0, 0xc4, 0x0b, 0xff, 0x20, 0xb9, 0x61, 0x75, 0xc8, 0xd7, 0xff, 0x20,
    0x3f, 0xe4, 0x07, 0xfc, 0x80, 0xff, 0xf8, 0xf2, 0x00, 0x00, 0x00,
];

/// A WebP in the extended format: a `VP8X` chunk with `flags` and a 2 by 2 canvas, then
/// `chunks`.
fn extended_webp(flags: u8, chunks: &[u8]) -> Vec<u8> {
    let mut body = b"WEBPVP8X".to_vec();
    body.extend_from_slice(&10u32.to_le_bytes());
    body.extend_from_slice(&[flags, 0, 0, 0, 1, 0, 0, 1, 0, 0]);
    body.extend_from_slice(chunks);

    let mut bytes = b"RIFF".to_vec();
    bytes.extend_from_slice(&u32::try_from(body.len()).unwrap().to_le_bytes());
    bytes.extend_from_slice(&body);
    bytes
}

#[test]
fn a_webp_frame_that_isnt_its_canvas_size_is_refused() {
    let frame = &RED_VP8[12..];
    assert_eq!(size(&Image::read(&extended_webp(0, frame)).unwrap()), (2, 2));

    // The frame's header claims 1,000 by 1,000 pixels on the 2 by 2 canvas, and the decoder
    // would decode it before comparing.
    let mut large = frame.to_vec();
    large[14..18].copy_from_slice(&[0xe8, 0x03, 0xe8, 0x03]);
    let error = Image::read(&extended_webp(0, &large)).unwrap_err();
    assert!(
        matches!(error, Error::Decode(ref message) if message.contains("1000 by 1000") && message.contains("canvas")),
        "{error}"
    );
}

#[test]
fn an_animated_webp_is_refused() {
    let frame = &RED_VP8[12..];
    let mut anmf = vec![0; 6];
    // The frame's width and height less one, its duration and its flags.
    anmf.extend_from_slice(&[1, 0, 0, 1, 0, 0, 100, 0, 0, 0]);
    anmf.extend_from_slice(frame);

    let mut chunks = b"ANIM".to_vec();
    chunks.extend_from_slice(&6u32.to_le_bytes());
    chunks.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
    chunks.extend_from_slice(b"ANMF");
    chunks.extend_from_slice(&u32::try_from(anmf.len()).unwrap().to_le_bytes());
    chunks.extend_from_slice(&anmf);

    let error = Image::read(&extended_webp(0x02, &chunks)).unwrap_err();
    assert!(matches!(error, Error::UnsupportedFormat(_)), "{error}");
}

/// Writes bits from the lowest of each byte up, as a lossless WebP stream holds them.
#[derive(Default)]
struct Bits {
    bytes: Vec<u8>,
    count: usize,
}

impl Bits {
    fn put(&mut self, value: u32, count: u32) {
        for bit in 0..count {
            if self.count.is_multiple_of(8) {
                self.bytes.push(0);
            }
            *self.bytes.last_mut().unwrap() |= u8::from(value >> bit & 1 == 1) << (self.count % 8);
            self.count += 1;
        }
    }

    /// A Huffman code with one symbol, which takes no bits to read.
    fn single(&mut self, symbol: u32) {
        self.put(1, 1);
        self.put(0, 1);
        if symbol < 2 {
            self.put(0, 1);
            self.put(symbol, 1);
        } else {
            self.put(1, 1);
            self.put(symbol, 8);
        }
    }
}

/// A lossless stream of `size` whose entropy image names group `last_group`, so the decoder
/// builds `last_group + 1` groups of five codes. Every code has one symbol, so the stream is
/// small however many groups it names, and every pixel is transparent black.
fn lossless_stream(size: (u32, u32), header: bool, last_group: u32) -> Vec<u8> {
    let mut bits = Bits::default();
    if header {
        bits.put(0x2f, 8);
        bits.put(size.0 - 1, 14);
        bits.put(size.1 - 1, 14);
        bits.put(0, 4);
    }
    // No transforms, no colour cache, then an entropy image of 4 by 4 blocks.
    bits.put(0, 2);
    bits.put(1, 1);
    bits.put(0, 3);
    // The entropy image: no colour cache, and green and red that name the group.
    bits.put(0, 1);
    for symbol in [last_group & 0xff, last_group >> 8, 0, 0, 0] {
        bits.single(symbol);
    }
    for _ in 0..=last_group * 5 + 4 {
        bits.single(0);
    }
    bits.bytes
}

fn riff(chunks: &[(&[u8; 4], &[u8])]) -> Vec<u8> {
    let mut body = b"WEBP".to_vec();
    for (fourcc, data) in chunks {
        body.extend_from_slice(*fourcc);
        body.extend_from_slice(&u32::try_from(data.len()).unwrap().to_le_bytes());
        body.extend_from_slice(data);
        if data.len() % 2 == 1 {
            body.push(0);
        }
    }

    let mut bytes = b"RIFF".to_vec();
    bytes.extend_from_slice(&u32::try_from(body.len()).unwrap().to_le_bytes());
    bytes.extend_from_slice(&body);
    bytes
}

#[test]
fn a_lossless_webp_whose_huffman_codes_are_over_the_limit_is_refused() {
    let one_group = riff(&[(b"VP8L", &lossless_stream((8, 8), true, 0))]);
    assert_eq!(size(&Image::read_with_limit(&one_group, 64).unwrap()), (8, 8));
    let encoded = encode(
        &image::DynamicImage::ImageRgb8(RgbImage::from_pixel(8, 8, Rgb([10, 20, 30]))),
        ImageFormat::WebP,
    );
    assert_eq!(size(&Image::read_with_limit(&encoded, 64).unwrap()), (8, 8));

    // 65,536 groups in a 164 KiB file: the decoder takes them, and builds every code.
    let many_groups = riff(&[(b"VP8L", &lossless_stream((8, 8), true, 0xffff))]);
    assert!(many_groups.len() < 200_000);
    assert_eq!(decode(&many_groups).width(), 8);

    let error = Image::read_with_limit(&many_groups, 64).unwrap_err();
    assert!(matches!(error, Error::WorkingMemory { .. }), "{error}");
    // With room for the codes, it's read.
    assert_eq!(size(&Image::read_with_limit(&many_groups, 40_000_000).unwrap()), (8, 8));
}

#[test]
fn a_lossy_webp_whose_lossless_alpha_has_too_many_codes_is_refused() {
    let with_alpha = |last_group| {
        let mut alpha = vec![1];
        alpha.extend_from_slice(&lossless_stream((2, 2), false, last_group));
        let header = [0x10, 0, 0, 0, 1, 0, 0, 1, 0, 0];
        riff(&[(b"VP8X", &header), (b"ALPH", &alpha), (b"VP8 ", &RED_VP8[20..])])
    };

    assert!(Image::read_with_limit(&with_alpha(0), 4).unwrap().has_alpha());
    let error = Image::read_with_limit(&with_alpha(0xffff), 4).unwrap_err();
    assert!(matches!(error, Error::WorkingMemory { .. }), "{error}");
}

#[test]
fn open_with_limit_refuses_a_file_over_the_byte_limit() {
    let path = std::env::temp_dir().join(format!("laravel-image-{}.png", std::process::id()));
    std::fs::write(&path, thirds(40, 20)).unwrap();

    let opened = Image::open_with_limit(&path, 1024 * 1024, 1000).map(|image| size(&image));
    let too_many_bytes = Image::open_with_limit(&path, 10, 1000).unwrap_err();
    let too_many_pixels = Image::open_with_limit(&path, 1024 * 1024, 100).unwrap_err();
    std::fs::remove_file(&path).unwrap();

    assert_eq!(opened, Ok((40, 20)));
    assert_eq!(too_many_bytes, Error::FileTooLarge { max_size: 10 });
    assert!(matches!(too_many_pixels, Error::TooLarge { .. }), "{too_many_pixels}");
}

#[test]
fn contrast_keeps_transparency() {
    let image = Image::create(1, 1).contrast(-100.0);

    assert_eq!(decode(&image.to_png().unwrap()).to_rgba8().get_pixel(0, 0)[3], 0);
}

#[test]
fn place_takes_any_offset() {
    let mark = Image::create(2, 2);

    for (position, offset) in [(Position::TopRight, i64::MIN), (Position::TopLeft, i64::MAX)] {
        assert_eq!(
            size(&landscape().place(&mark, position, offset, offset, 100)),
            (400, 200)
        );
    }
}

#[test]
fn config_debug_hides_the_signing_key() {
    let config = laravel_image::ImageConfig {
        sign_key: Some("very-secret-key".to_owned()),
        ..laravel_image::ImageConfig::default()
    };

    let debug = format!("{config:?}");
    assert!(!debug.contains("very-secret-key"), "{debug}");
    assert!(debug.contains("sign_key: Some(\"[redacted]\")"), "{debug}");
}

#[test]
#[ignore = "a timing note, not a check: cargo test --release -- --ignored --nocapture"]
fn timing() {
    let photo = Image::read(&thirds(4000, 3000)).unwrap();

    for (name, run) in [
        (
            "cover 4000x3000 to 400x300",
            Box::new(|image: Image| image.cover(400, 300)) as Box<dyn Fn(Image) -> Image>,
        ),
        (
            "scale 4000x3000 to 1600 wide",
            Box::new(|image: Image| image.scale(1600, None)),
        ),
    ] {
        let started = Instant::now();
        let image = run(photo.clone());
        println!("{name}: {:?}", started.elapsed());

        for format in [Format::Jpeg, Format::Webp, Format::Avif] {
            let started = Instant::now();
            let bytes = image.encode(format, 80).unwrap();
            println!("  {format}: {:?}, {} bytes", started.elapsed(), bytes.len());
        }
    }
}
