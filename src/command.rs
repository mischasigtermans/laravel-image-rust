use laravel::console::{Console, command};

use crate::ImageConfig;

/// Delete cached images: every one, or those made from one source image.
///
/// # Errors
///
/// Fails when the cache disk can't delete the directory.
#[command("image:clear")]
pub async fn clear(
    /// Only the images made from this source, such as `photos/beach.jpg`.
    path: Option<String>,
    console: &mut Console,
) -> laravel::Result<()> {
    let config = laravel::config().section::<ImageConfig>().clone();
    let root = config.cache_path.trim_matches('/');
    let directory = match &path {
        Some(path) => format!("{root}/{}", path.trim_start_matches('/')),
        None => root.to_string(),
    };

    crate::route::disk(config.cache_disk.as_deref())?
        .delete_directory(&directory)
        .await?;

    match path {
        Some(path) => console.success(format!("Cleared the cached images of `{path}`.")),
        None => console.success("Cleared the cached images."),
    }

    Ok(())
}
