//! The daemon's listeners: its Unix socket and, when a port is configured, TCP on `127.0.0.1`.
//! A lock file, held from bind until exit, keeps each endpoint to one daemon and tells clients
//! one owns it.

use std::fs::{self, File, OpenOptions, TryLockError};
use std::net::SocketAddr;
use std::path::Path;
#[cfg(unix)]
use std::path::PathBuf;

use anyhow::{Context, bail};
use tokio::net::TcpListener;

use crate::config::Config;

pub struct Listeners {
    /// Released only after the listeners are closed and the socket file is removed.
    pub lock: File,
    #[cfg(unix)]
    pub unix: (tokio::net::UnixListener, Socket),
    pub tcp: Option<(TcpListener, SocketAddr)>,
}

impl Listeners {
    /// Binds every listener `config` asks for. Fails when another daemon owns the endpoint.
    pub async fn bind(config: &Config) -> anyhow::Result<Self> {
        let lock = lock(&config.lock_path(), &config.endpoint().to_string())?;
        #[cfg(unix)]
        let unix = Socket::bind(config.socket_path())?;
        let tcp = match config.tcp_port() {
            Some(port) => {
                let addr = SocketAddr::from(([127, 0, 0, 1], port));
                let l = TcpListener::bind(addr)
                    .await
                    .with_context(|| format!("cannot listen on {addr}"))?;
                Some((l, addr))
            }
            None => None,
        };
        Ok(Self {
            lock,
            #[cfg(unix)]
            unix,
            tcp,
        })
    }

    pub fn describe(&self) -> String {
        let mut at = Vec::new();
        #[cfg(unix)]
        at.push(format!("unix:{}", self.unix.1.path.display()));
        if let Some((_, addr)) = &self.tcp {
            at.push(format!("http://{addr}"));
        }
        at.join(" and ")
    }
}

/// Takes the exclusive lock at `path` that makes this daemon the owner of `endpoint`.
fn lock(path: &Path, endpoint: &str) -> anyhow::Result<File> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    let lock = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(path)
        .with_context(|| format!("opening {}", path.display()))?;
    match lock.try_lock() {
        Ok(()) => Ok(lock),
        Err(TryLockError::WouldBlock) => {
            bail!("another lodestone daemon is listening on {endpoint}")
        }
        Err(TryLockError::Error(e)) => {
            Err(e).with_context(|| format!("locking {}", path.display()))
        }
    }
}

/// The daemon's socket file, removed when dropped. Bound only under the endpoint's lock.
#[cfg(unix)]
pub struct Socket {
    path: PathBuf,
}

#[cfg(unix)]
impl Socket {
    fn bind(path: PathBuf) -> anyhow::Result<(tokio::net::UnixListener, Self)> {
        use std::fs::Permissions;
        use std::os::unix::fs::{FileTypeExt, PermissionsExt};

        // Left behind by a daemon that did not exit cleanly.
        if fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_socket()) {
            fs::remove_file(&path).with_context(|| format!("removing {}", path.display()))?;
        }
        let listener = tokio::net::UnixListener::bind(&path)
            .with_context(|| format!("cannot listen on {}", path.display()))?;
        fs::set_permissions(&path, Permissions::from_mode(0o600))?;
        Ok((listener, Self { path }))
    }
}

#[cfg(unix)]
impl Drop for Socket {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}
