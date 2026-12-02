//! The image route inside a Laravel for Rust application.

use image::{ImageFormat, Rgb, RgbImage};
use laravel::foundation::ApplicationBuilder;
use laravel::storage::{self, FakeDisk};
use laravel::stream::TryStreamExt;
use laravel::testing::prelude::*;
use laravel_image::{Fit, Format, ImageConfig, ImageServiceProvider, Transform};

fn configure() -> ApplicationBuilder {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_providers(|providers| {
            providers.add(ImageServiceProvider);
        })
}

fn photo(width: u32, height: u32) -> Vec<u8> {
    let pixels = RgbImage::from_fn(width, height, |x, _| Rgb([u8::try_from(x % 256).unwrap(), 120, 200]));
    let mut bytes = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(pixels)
        .write_to(&mut bytes, ImageFormat::Png)
        .unwrap();
    bytes.into_inner()
}

/// The app with a fake default disk that holds `photos/beach.png`, 400 by 200.
async fn app_with_photo(builder: ApplicationBuilder) -> (Application, FakeDisk) {
    let app = builder.create();
    let disk = app
        .scope(async || {
            let disk = storage::fake("local").unwrap();
            disk.put("photos/beach.png", photo(400, 200)).await.unwrap();
            disk
        })
        .await;

    (app, disk)
}

async fn url(app: &Application, path: &str, transform: Transform) -> String {
    app.scope(async || laravel_image::url(path, transform).unwrap()).await
}

async fn cached_files(app: &Application, disk: &FakeDisk) -> Vec<String> {
    app.scope(async || disk.all_files(".image-cache").try_collect().await.unwrap())
        .await
}

#[laravel::test]
async fn the_route_serves_a_resized_image_and_caches_it() {
    let (app, disk) = app_with_photo(configure()).await;
    let url = url(
        &app,
        "photos/beach.png",
        Transform::new()
            .width(100)
            .height(100)
            .fit(Fit::Cover)
            .format(Format::Webp),
    )
    .await;
    assert!(
        url.starts_with("http://localhost/img/photos/beach.png?w=100&h=100&fit=cover&fm=webp&s="),
        "{url}"
    );

    let first = app.get(&url).await;
    assert!(
        first.header("etag").unwrap().starts_with("W/\""),
        "{:?}",
        first.header("etag")
    );
    first
        .assert_ok()
        .assert_header("content-type", "image/webp")
        .assert_header("cache-control", "public, max-age=31536000");
    let etag = first.header("etag").unwrap().to_owned();

    // The cached file is the response, and it's the size asked for.
    let files = cached_files(&app, &disk).await;
    assert_eq!(files.len(), 1, "{files:?}");
    let cached = app.scope(async || disk.get(&files[0]).await.unwrap()).await;
    assert_eq!(first.header("content-length"), Some(cached.len().to_string().as_str()));
    let decoded = image::load_from_memory(&cached).unwrap();
    assert_eq!((decoded.width(), decoded.height()), (100, 100));

    // The second request reads the cache instead of making the image again.
    app.scope(async || disk.put(&files[0], "from the cache").await.unwrap())
        .await;
    let second = app.get(&url).await;
    second.assert_ok().assert_header("content-type", "image/webp");
    assert_eq!(second.text(), "from the cache");
    assert_eq!(cached_files(&app, &disk).await.len(), 1);

    // A browser that has it gets a 304.
    app.get(&url)
        .header("if-none-match", &etag)
        .await
        .assert_status(304)
        .assert_header("etag", &etag);
    app.get(&url)
        .header("if-none-match", format!("\"other\", {etag}"))
        .await
        .assert_status(304);
    app.get(&url).header("if-none-match", "*").await.assert_status(304);
}

#[laravel::test]
async fn if_none_match_star_doesnt_hide_a_failure() {
    let (app, disk) = app_with_photo(configure()).await;
    app.scope(async || disk.put("photos/notes.png", "not an image").await.unwrap())
        .await;
    let url = url(&app, "photos/notes.png", Transform::new().width(100)).await;

    app.get(&url).header("if-none-match", "*").await.assert_status(422);
    app.get(&url).await.assert_status(422);
}

#[laravel::test]
async fn an_image_served_at_its_own_size_isnt_charged_for_a_resize() {
    let (app, disk) = app_with_photo(configure().with_envs([("IMAGE_MAX_PIXELS", "12000")])).await;
    app.scope(async || disk.put("photos/line.png", photo(12_000, 1)).await.unwrap())
        .await;

    let url = url(&app, "photos/line.png", Transform::new()).await;
    app.get(&url).await.assert_ok();
}

#[laravel::test]
async fn cover_and_contain_within_the_pixel_limit_are_served() {
    let (app, disk) = app_with_photo(configure().with_envs([("IMAGE_MAX_PIXELS", "2000")])).await;
    app.scope(async || disk.put("photos/wide.png", photo(100, 10)).await.unwrap())
        .await;

    for fit in [Fit::Cover, Fit::Contain] {
        let url = url(&app, "photos/wide.png", Transform::new().width(10).height(100).fit(fit)).await;
        app.get(&url).await.assert_ok();
    }

    let files = cached_files(&app, &disk).await;
    assert_eq!(files.len(), 2, "{files:?}");
    for file in files {
        let cached = app.scope(async || disk.get(&file).await.unwrap()).await;
        let decoded = image::load_from_memory(&cached).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (10, 100), "{file}");
    }
}

#[laravel::test]
async fn image_private_keeps_results_out_of_shared_caches() {
    let (app, _disk) = app_with_photo(configure().with_envs([("IMAGE_PRIVATE", "true")])).await;
    let url = url(&app, "photos/beach.png", Transform::new().width(100)).await;

    let response = app.get(&url).await;
    response
        .assert_ok()
        .assert_header("cache-control", "private, max-age=31536000");
    let etag = response.header("etag").unwrap().to_owned();

    app.get(&url)
        .header("if-none-match", &etag)
        .await
        .assert_status(304)
        .assert_header("cache-control", "private, max-age=31536000");
}

#[laravel::test]
async fn a_source_over_the_size_limit_is_a_422() {
    let (app, disk) = app_with_photo(configure()).await;
    app.scope(async || {
        disk.put("photos/huge.png", vec![0; 64 * 1024 * 1024 + 1])
            .await
            .unwrap();
    })
    .await;

    let url = url(&app, "photos/huge.png", Transform::new().width(100)).await;
    app.get(&url).await.assert_status(422);
}

#[laravel::test]
async fn a_stretch_whose_working_image_is_over_the_pixel_limit_is_a_422() {
    let (app, disk) = app_with_photo(configure().with_envs([("IMAGE_MAX_PIXELS", "50000")])).await;
    app.scope(async || disk.put("photos/strip.png", photo(4000, 10)).await.unwrap())
        .await;

    // 40,000 pixels in and 4,000 out, but 16 million between the resize's two passes.
    let url = url(
        &app,
        "photos/strip.png",
        Transform::new().width(1).height(4000).fit(Fit::Resize),
    )
    .await;
    app.get(&url).await.assert_status(422);
}

#[laravel::test]
async fn the_format_defaults_to_the_source_files() {
    let (app, _disk) = app_with_photo(configure()).await;
    let url = url(&app, "photos/beach.png", Transform::new().width(50)).await;

    app.get(&url)
        .await
        .assert_ok()
        .assert_header("content-type", "image/png");
}

#[laravel::test]
async fn image_format_sets_the_default() {
    let (app, _disk) = app_with_photo(configure().with_envs([("IMAGE_FORMAT", "jpg")])).await;
    let url = url(&app, "photos/beach.png", Transform::new().width(50)).await;

    app.get(&url)
        .await
        .assert_ok()
        .assert_header("content-type", "image/jpeg");
}

#[laravel::test]
async fn a_tampered_or_missing_signature_is_refused() {
    let (app, _disk) = app_with_photo(configure()).await;
    let url = url(&app, "photos/beach.png", Transform::new().width(100)).await;

    app.get(url.replace("w=100", "w=101")).await.assert_status(403);
    app.get(url.replace("photos/beach", "photos/other"))
        .await
        .assert_status(403);
    app.get(&url[..url.rfind("s=").unwrap() - 1]).await.assert_status(403);

    let signature = url.rsplit("s=").next().unwrap();
    let mut flipped = signature.to_owned();
    let last = if flipped.ends_with('0') { "1" } else { "0" };
    flipped.replace_range(flipped.len() - 1.., last);
    app.get(url.replace(signature, &flipped)).await.assert_status(403);

    app.get(&url).await.assert_ok();
}

#[laravel::test]
async fn unknown_or_repeated_parameters_are_refused() {
    let (app, _disk) = app_with_photo(configure()).await;
    let url = url(&app, "photos/beach.png", Transform::new().width(100)).await;

    app.get(format!("{url}&utm=1")).await.assert_status(400);
    app.get(url.replace("w=100", "w=100&w=100")).await.assert_status(400);
    app.get(url.replace("w=100", "w=abc")).await.assert_status(400);
    app.get(url.replace("w=100", "fm=tiff")).await.assert_status(400);
}

#[laravel::test]
async fn sizes_over_the_limit_cant_be_signed() {
    let (app, _disk) = app_with_photo(configure()).await;

    let error = app
        .scope(async || laravel_image::url("photos/beach.png", Transform::new().width(4001)).unwrap_err())
        .await;
    assert!(error.to_string().contains("4000 or less"), "{error}");
}

#[laravel::test]
async fn a_missing_file_is_a_404() {
    let (app, _disk) = app_with_photo(configure()).await;
    let url = url(&app, "photos/missing.png", Transform::new().width(100)).await;

    app.get(&url).await.assert_status(404);
}

#[laravel::test]
async fn an_image_over_the_pixel_limit_is_a_422() {
    let (app, _disk) = app_with_photo(configure().with_envs([("IMAGE_MAX_PIXELS", "50000")])).await;

    let url = url(&app, "photos/beach.png", Transform::new().width(100)).await;
    app.get(&url).await.assert_status(422);
}

#[laravel::test]
async fn the_route_follows_image_route() {
    let (app, _disk) = app_with_photo(configure().with_envs([("IMAGE_ROUTE", "/media")])).await;
    let url = url(&app, "photos/beach.png", Transform::new()).await;

    assert!(url.starts_with("http://localhost/media/photos/beach.png?s="), "{url}");
    app.get(&url).await.assert_ok();
}

#[laravel::test]
async fn the_config_reads_the_environment() {
    let app = configure()
        .with_envs([
            ("IMAGE_QUALITY", "60"),
            ("IMAGE_MAX_DIMENSION", "1200"),
            ("IMAGE_FORMAT", "webp"),
        ])
        .create();

    let config = app
        .scope(async || laravel::config().section::<ImageConfig>().clone())
        .await;
    assert_eq!(
        (config.quality, config.max_dimension, config.format),
        (60, 1200, Some(Format::Webp))
    );
}

#[laravel::test]
async fn a_config_that_cant_work_stops_the_boot() {
    let error = configure()
        .with_envs([("IMAGE_QUALITY", "0")])
        .create()
        .boot()
        .await
        .expect_err("booting should fail")
        .to_string();

    assert!(error.contains("the quality must be 1 to 100"), "{error}");
}

#[laravel::test]
async fn the_route_wont_boot_without_a_signing_key() {
    let error = configure()
        .with_config(|config, _| config.app.key = None)
        .create()
        .boot()
        .await
        .expect_err("booting should fail")
        .to_string();

    assert!(error.contains("set IMAGE_SIGN_KEY or APP_KEY"), "{error}");
}

#[laravel::test]
async fn image_clear_deletes_cached_images() {
    let (app, disk) = app_with_photo(configure()).await;
    app.scope(async || disk.put("photos/dune.png", photo(300, 300)).await.unwrap())
        .await;
    for path in ["photos/beach.png", "photos/dune.png"] {
        let url = url(&app, path, Transform::new().width(50)).await;
        app.get(&url).await.assert_status(200);
    }
    assert_eq!(cached_files(&app, &disk).await.len(), 2);

    // One source's images, leaving the other's and the sources themselves.
    app.command("image:clear photos/beach.png").await.assert_successful();
    let left = cached_files(&app, &disk).await;
    assert_eq!(left.len(), 1);
    assert!(left[0].contains("photos/dune.png/"), "{left:?}");

    // A path that could name more than one source's images is refused.
    for path in [
        "",
        ".",
        "..",
        "photos/",
        "/photos/dune.png",
        "photos/./dune.png",
        "photos//dune.png",
    ] {
        app.command_args(["image:clear", path]).await.assert_failed();
    }
    assert_eq!(cached_files(&app, &disk).await.len(), 1);

    app.command("image:clear").await.assert_successful();
    assert_eq!(cached_files(&app, &disk).await, Vec::<String>::new());
    assert!(app.scope(async || disk.exists("photos/beach.png").await.unwrap()).await);
}
