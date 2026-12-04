# Changelog

All notable changes to this project are documented in this file.

## [0.2.0] - 2026-12-04

**Changed**
- Requires laravel-rust 0.2.

## [0.1.0] - 2026-12-02

Image resizing, cropping and encoding for Laravel for Rust.

**Added**
- `Image`, which reads JPEG, PNG, GIF, lossy WebP and BMP, and writes JPEG, PNG, WebP, AVIF and GIF.
- `resize`, `scale`, `scale_down`, `cover`, `contain` and `crop`, with SIMD resizing.
- `rotate`, `flip_horizontal`, `flip_vertical`, `blur`, `sharpen`, `greyscale`, `brightness`, `contrast` and `place`.
- EXIF orientation on read, RGB colour profiles kept, and no EXIF in the output.
- A pixel limit, checked from the header before decoding, and on the result and the resize.
- `Image::open_with_limit` and `Transform::apply_with_limit` for files and sizes from users.
- The image route at `/img/{path}`, with signed URLs from `url`, a disk cache and `304` responses.
- `ImageResponse`, `image:clear`, `ImageServiceProvider` and `ImageConfig`.
- The `webp-lossy` feature, for lossy WebP through libwebp.
- Lossless and animated WebP sources are refused, and so are sources over 64 MiB on the route.
