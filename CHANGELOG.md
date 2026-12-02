# Changelog

All notable changes to this project are documented in this file.

## Unreleased

Image resizing, cropping and encoding for Laravel for Rust.

**Added**
- `Image`, which reads JPEG, PNG, GIF, still WebP and BMP, and writes JPEG, PNG, WebP, AVIF and GIF.
- `Image::open_with_limit`, which refuses a file over a byte limit before it's all read.
- `resize`, `scale`, `scale_down`, `cover`, `contain` and `crop`, with SIMD resizing.
- `rotate`, `flip_horizontal`, `flip_vertical`, `blur`, `sharpen`, `greyscale`, `brightness`, `contrast` and `place` for watermarks.
- Photos turn upright from their EXIF orientation when read. Output carries no EXIF.
- RGB colour profiles stay in JPEG, PNG and lossless WebP. Grey and CMYK profiles are dropped.
- Transparent pixels go on white in JPEG.
- A pixel limit, checked from the header before an image is decoded. It also caps what the decoder may allocate for the pixels. The route refuses a result over it, and a resize whose working image or filter tables would be over it, plus 1 MiB for the tables.
- Only the JPEG, PNG, GIF, WebP and BMP decoders run, picked from the file's first bytes. An animated WebP, a WebP frame that isn't its canvas's size, and a WebP ICC profile or EXIF that claims more than the file holds are refused.
- A lossless WebP, or lossless WebP alpha, whose Huffman codes would take more memory than the pixel limit allows is refused before it's decoded, with `Error::WorkingMemory`.
- `Transform::apply_with_limit`, which makes the route's size and working memory checks before it resizes. A resize is charged only for the sides that change, in the order its passes run.
- `ImageResponse`, which sends an image with its `Content-Type` and `ETag`.
- The image route at `/img/{path}`, with `w`, `h`, `fit`, `fm`, `q` and `dpr`, signed URLs from `url`, a cache on a disk, and `304` responses with a weak `ETag`. Many requests for one new image make it once. A source over 64 MiB is a `422`.
- `IMAGE_PRIVATE`, which sends `Cache-Control: private` for a route behind auth middleware.
- `image:clear`, which deletes cached results, for every image, or for a source path or folder and everything below it. An empty path, or one with an empty, `.` or `..` part, is refused.
- `ImageServiceProvider` and `ImageConfig`, read from `IMAGE_*` variables. Its `Debug` output hides the signing key. The application won't start with a config that can't work, or, with the route registered, without a key to sign URLs.
- The `webp-lossy` feature, for lossy WebP through libwebp.
