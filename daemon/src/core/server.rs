//! Listening on the Unix socket.

use std::io;
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::path::Path;

use axum::Router;
use tokio::net::{UnixListener, UnixStream};

/// Permissions of the socket: owner and group may connect, nobody else.
const SOCKET_MODE: u32 = 0o660;
/// Permissions of the socket folder if `travelpid` has to create it itself. On the device
/// systemd creates it (`RuntimeDirectory`, `RuntimeDirectoryMode=0750`).
const FOLDER_MODE: u32 = 0o750;

/// Serves `app` on the socket at `path` until a stop signal arrives, then removes the
/// socket file.
pub async fn serve(app: Router, path: &Path) -> io::Result<()> {
    create_folder(path)?;
    remove_stale_socket(path).await?;
    let listener = UnixListener::bind(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(SOCKET_MODE))?;
    tracing::info!(socket = %path.display(), "listening");

    // No graceful shutdown: open event streams never end by themselves.
    let result = tokio::select! {
        result = axum::serve(listener, app) => result,
        () = stop_signal() => {
            tracing::info!("stopping");
            Ok(())
        }
    };
    let _ = std::fs::remove_file(path);
    result
}

/// Creates the folder of the socket if it is missing, for example when `travelpid` is
/// started by hand instead of by systemd.
fn create_folder(path: &Path) -> io::Result<()> {
    let Some(folder) = path.parent().filter(|f| !f.as_os_str().is_empty()) else {
        return Ok(());
    };
    if folder.exists() {
        return Ok(());
    }
    std::fs::create_dir_all(folder)?;
    std::fs::set_permissions(folder, std::fs::Permissions::from_mode(FOLDER_MODE))
}

/// A socket file left over from a crashed run would make `bind` fail. Remove it, but
/// refuse to start if another `travelpid` is still listening on it.
async fn remove_stale_socket(path: &Path) -> io::Result<()> {
    let Ok(metadata) = std::fs::symlink_metadata(path) else {
        return Ok(());
    };
    if !metadata.file_type().is_socket() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("{} exists and is not a socket", path.display()),
        ));
    }
    if UnixStream::connect(path).await.is_ok() {
        return Err(io::Error::new(
            io::ErrorKind::AddrInUse,
            format!("another travelpid is listening on {}", path.display()),
        ));
    }
    std::fs::remove_file(path)
}

/// Waits for Ctrl+C or SIGTERM (sent by systemd on stop).
async fn stop_signal() {
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .expect("can listen for SIGTERM");
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = terminate.recv() => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::Duration;

    /// A socket path in a new folder below the temporary folder.
    fn socket_path(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("travelpid-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        folder.join("api.sock")
    }

    async fn wait_until_listening(path: &Path) {
        for _ in 0..100 {
            // The permissions are set right after the socket appears.
            if mode(path) == Some(SOCKET_MODE) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the server does not listen with the right permissions");
    }

    fn mode(path: &Path) -> Option<u32> {
        let metadata = std::fs::metadata(path).ok()?;
        Some(metadata.permissions().mode() & 0o777)
    }

    #[tokio::test]
    async fn only_owner_and_group_may_connect() {
        let path = socket_path("mode");
        let server = tokio::spawn({
            let path = path.clone();
            async move { serve(Router::new(), &path).await }
        });
        wait_until_listening(&path).await;
        assert_eq!(mode(path.parent().unwrap()), Some(FOLDER_MODE));

        // A second daemon must not take over the socket.
        let second = serve(Router::new(), &path).await;
        assert_eq!(second.unwrap_err().kind(), io::ErrorKind::AddrInUse);

        server.abort();
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[tokio::test]
    async fn other_files_are_not_replaced() {
        let path = socket_path("file");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "important").unwrap();

        let result = serve(Router::new(), &path).await;
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "important");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }
}
