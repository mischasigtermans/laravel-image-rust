# Changelog

All notable changes to this project are documented in this file.

## Unreleased

Image resizing, cropping and encoding for Laravel for Rust.

**Added**
- `Image`, which reads JPEG, PNG, GIF, WebP and BMP, and writes JPEG, PNG, WebP, AVIF and GIF.
- `resize`, `scale`, `scale_down`, `cover`, `contain` and `crop`, with SIMD resizing.
- `rotate`, `flip_horizontal`, `flip_vertical`, `blur`, `sharpen`, `greyscale`, `brightness`, `contrast` and `place` for watermarks.
- Photos turn upright from their EXIF orientation when read. Output carries no EXIF.
- Colour profiles stay in JPEG, PNG and lossless WebP.
- Transparent pixels go on white in JPEG.
- A pixel limit, checked from the header before an image is decoded.
- `ImageResponse`, which sends an image with its `Content-Type` and `ETag`.
- The image route at `/img/{path}`, with `w`, `h`, `fit`, `fm`, `q` and `dpr`, signed URLs from `url`, a cache on a disk, and `304` responses.
- `image:clear`, which deletes cached results, for every image or for one source.
- `ImageServiceProvider` and `ImageConfig`, read from `IMAGE_*` variables. The application won't start with a config that can't work, or without a key to sign URLs.
- The `webp-lossy` feature, for lossy WebP through libwebp.
