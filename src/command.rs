use laravel::console::{Console, command};

use crate::{Error, ImageConfig};

/// Delete cached images: every one, or those made from a source path or folder.
///
/// # Errors
///
/// Fails when the path is empty or has an empty, `.` or `..` part, or when the cache disk can't
/// delete the directory.
#[command("image:clear")]
pub async fn clear(
    /// Only the images made from this source path, such as `photos/beach.jpg`, or from every
    /// source below this folder, such as `photos`.
    path: Option<String>,
    console: &mut Console,
) -> laravel::Result<()> {
    let config = laravel::config().section::<ImageConfig>().clone();
    let root = config.cache_path.trim_matches('/');
    let directory = match &path {
        Some(path) if path.contains('\\') || path.split('/').any(|part| matches!(part, "" | "." | "..")) => {
            return Err(Error::InvalidParameter(format!(
                "`{path}` isn't a source image's path, such as `photos/beach.jpg`"
            ))
            .into());
        }
        Some(path) => format!("{root}/{path}"),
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
