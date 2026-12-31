//! The local and the remote file system behind one interface.

use std::cmp::Reverse;
use std::ffi::{OsStr, OsString};
use std::fs::{self, Permissions};
use std::io::ErrorKind;
use std::os::unix::ffi::OsStringExt as _;
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::anyhow;
use futures::stream::{self, StreamExt as _};
use russh::ChannelMsg;
use russh_sftp::client::error::Error as SftpError;
use russh_sftp::client::{Config, SftpSession};
use russh_sftp::protocol::{FileAttributes, FileType, OpenFlags, StatusCode};
use tokio_util::either::Either;
use tokio_util::io::InspectReader;
use tokio_util::sync::CancellationToken;

use crate::core::ssh::{self, Connection, sanitize};

const OPENING_TIMEOUT: Duration = Duration::from_secs(30);
/// Requests sent at once where each costs a round trip.
pub const CONCURRENCY: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Dir,
    File,
    LinkToDir,
    LinkToFile,
    /// A symlink that is broken or leads to something special.
    Link,
    /// Device, socket or pipe.
    Other,
}

impl Kind {
    pub fn is_dir(self) -> bool {
        matches!(self, Self::Dir | Self::LinkToDir)
    }
}

/// Of the target, for symlinks that lead to a file or folder.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Meta {
    pub kind: Kind,
    pub size: u64,
    pub modified: Option<SystemTime>,
    /// The lowest 12 bits of the Unix mode.
    pub mode: u32,
    /// User and group, if the server tells.
    pub owner: Option<(u32, u32)>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    /// Not necessarily UTF-8.
    pub name: OsString,
    pub meta: Meta,
}

impl From<&fs::Metadata> for Meta {
    fn from(meta: &fs::Metadata) -> Self {
        let kind = match meta.file_type() {
            t if t.is_dir() => Kind::Dir,
            t if t.is_file() => Kind::File,
            t if t.is_symlink() => Kind::Link,
            _ => Kind::Other,
        };
        let (size, mode) = (meta.len(), meta.mode() & 0o7777);
        let owner = Some((meta.uid(), meta.gid()));
        Self { kind, size, modified: meta.modified().ok(), mode, owner }
    }
}

impl From<&FileAttributes> for Meta {
    fn from(attrs: &FileAttributes) -> Self {
        let kind = match attrs.file_type() {
            FileType::Dir => Kind::Dir,
            FileType::File => Kind::File,
            FileType::Symlink => Kind::Link,
            FileType::Other => Kind::Other,
        };
        // Some servers do not tell.
        let usual = if kind.is_dir() { 0o755 } else { 0o644 };
        let mode = attrs.permissions.unwrap_or(usual) & 0o7777;
        let owner = attrs.uid.zip(attrs.gid);
        Self { kind, size: attrs.len(), modified: attrs.modified().ok(), mode, owner }
    }
}

impl Meta {
    /// Describes a link by what it leads to.
    fn through_link(self, target: Option<Self>) -> Self {
        match target {
            Some(target) if target.kind == Kind::Dir => Self { kind: Kind::LinkToDir, ..target },
            Some(target) if target.kind == Kind::File => Self { kind: Kind::LinkToFile, ..target },
            _ => self,
        }
    }
}

#[derive(Clone, Debug, thiserror::Error)]
pub enum Error {
    #[error("cancelled")]
    Cancelled,
    /// The connection is gone, so nothing else will work either.
    #[error("connection lost")]
    Lost,
    #[error("{0}")]
    Failed(String),
}

impl Error {
    pub fn failed(text: impl Into<String>) -> Self {
        Self::Failed(text.into())
    }
}

impl From<SftpError> for Error {
    fn from(e: SftpError) -> Self {
        match e {
            SftpError::Status(status) => {
                let message = sanitize(&status.error_message);
                Self::Failed(match message.trim() {
                    "" => status.status_code.to_string(),
                    message => message.into(),
                })
            }
            SftpError::Limited(_) | SftpError::UnexpectedPacket => Self::Failed(e.to_string()),
            SftpError::IO(_) | SftpError::Timeout | SftpError::UnexpectedBehavior(_) => Self::Lost,
        }
    }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        // Remote files wrap their errors in this type.
        match e.get_ref().and_then(|inner| inner.downcast_ref::<SftpError>()) {
            Some(e) => e.clone().into(),
            None => Self::Failed(sanitize(&e.to_string())),
        }
    }
}

/// Whether this can name something inside a folder.
pub fn check_name(name: &OsStr) -> Result<(), String> {
    match name.as_encoded_bytes() {
        b"" => Err("the name is empty".into()),
        b"." | b".." => Err("this name is reserved".into()),
        bytes if bytes.contains(&b'/') => Err("a name cannot contain \"/\"".into()),
        bytes if bytes.contains(&0) => Err("a name cannot contain a zero byte".into()),
        _ => Ok(()),
    }
}

/// An SFTP session and the connection it runs on.
pub struct Remote {
    sftp: SftpSession,
    pub connection: Connection,
}

impl Remote {
    /// Also returns a token that is cancelled when the session ends.
    pub async fn open(connection: Connection) -> Result<(Self, CancellationToken), ssh::Error> {
        tokio::time::timeout(OPENING_TIMEOUT, Self::start(connection)).await.unwrap_or_else(|_| {
            Err(ssh::Error::Unreachable("the SFTP server does not answer".into()))
        })
    }

    async fn start(connection: Connection) -> Result<(Self, CancellationToken), ssh::Error> {
        let mut channel = connection.handle.channel_open_session().await?;
        channel.request_subsystem(true, "sftp").await?;
        loop {
            match channel.wait().await {
                Some(ChannelMsg::Success) => break,
                Some(ChannelMsg::Failure) => {
                    return Err(anyhow!("the server does not offer SFTP").into());
                }
                Some(_) => {}
                None => return Err(ssh::Error::Unreachable("connection lost".into())),
            }
        }
        let gone = CancellationToken::new();
        let guard = gone.clone().drop_guard();
        // Inspects nothing: the stream is dropped when it ends, and the guard with it.
        let stream = InspectReader::new(channel.into_stream(), move |_| {
            let _ = &guard;
        });
        let config = Config {
            // 2 MiB in flight, as much as OpenSSH's channel window lets through.
            max_concurrent_writes: 64,
            // 8 MiB, as much as our own window: `ssh::WIDE`.
            max_concurrent_reads: 32,
            // Answers can queue for long on a slow line; keepalives notice a dead one.
            request_timeout_secs: 3600,
            ..Config::default()
        };
        let sftp = SftpSession::new_with_config(stream, config).await;
        let sftp = sftp.map_err(|e| match e.into() {
            Error::Lost => ssh::Error::Unreachable("connection lost".into()),
            e => anyhow!("cannot start SFTP: {e}").into(),
        })?;
        Ok((Self { sftp, connection }, gone))
    }

    pub async fn home(&self) -> Result<PathBuf, Error> {
        Ok(path_buf(self.sftp.canonicalize(".").await?.into_bytes()))
    }
}

fn path_buf(bytes: Vec<u8>) -> PathBuf {
    OsString::from_vec(bytes).into()
}

fn wire(path: &Path) -> &[u8] {
    path.as_os_str().as_encoded_bytes()
}

#[derive(Clone)]
pub enum Fs {
    Local,
    Remote(Arc<Remote>),
}

pub type File = Either<tokio::fs::File, russh_sftp::client::fs::File>;

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> std::io::Result<T> + Send + 'static,
) -> Result<T, Error> {
    let result = tokio::task::spawn_blocking(work).await;
    Ok(result.map_err(|e| Error::Failed(e.to_string()))??)
}

impl Fs {
    /// Contents in no particular order; links are [`Kind::Link`]. Names that would lead
    /// out of the folder are returned apart.
    pub async fn read_dir(&self, dir: &Path) -> Result<(Vec<Entry>, Vec<OsString>), Error> {
        let entries: Vec<Entry> = match self {
            Self::Local => {
                let dir = dir.to_path_buf();
                blocking(move || {
                    let mut entries = Vec::new();
                    for entry in fs::read_dir(dir)? {
                        let entry = entry?;
                        match entry.metadata() {
                            Ok(meta) => entries
                                .push(Entry { name: entry.file_name(), meta: Meta::from(&meta) }),
                            // Deleted meanwhile.
                            Err(e) if e.kind() == ErrorKind::NotFound => {}
                            Err(e) => return Err(e),
                        }
                    }
                    Ok(entries)
                })
                .await?
            }
            Self::Remote(remote) => remote
                .sftp
                .read_dir(wire(dir))
                .await?
                .map(|entry| Entry {
                    name: OsString::from_vec(entry.file_name().into_bytes()),
                    meta: Meta::from(&entry.metadata()),
                })
                .collect(),
        };
        let (good, bad): (Vec<_>, Vec<_>) =
            entries.into_iter().partition(|e| check_name(&e.name).is_ok());
        Ok((good, bad.into_iter().map(|e| e.name).collect()))
    }

    /// For display: links resolved, folders first, then by name.
    pub async fn list(&self, dir: &Path) -> Result<Vec<Entry>, Error> {
        let (entries, _) = self.read_dir(dir).await?;
        let (links, mut entries): (Vec<_>, Vec<_>) =
            entries.into_iter().partition(|e| e.meta.kind == Kind::Link);
        let resolved = links.into_iter().map(|entry| async move {
            let meta = entry.meta.through_link(self.stat(&dir.join(&entry.name)).await.ok());
            Entry { meta, ..entry }
        });
        let resolved: Vec<_> = stream::iter(resolved).buffer_unordered(CONCURRENCY).collect().await;
        entries.extend(resolved);
        entries.sort_by_cached_key(|e| {
            let name = e.name.to_string_lossy().to_lowercase();
            (Reverse(e.meta.kind.is_dir()), name, e.name.clone())
        });
        Ok(entries)
    }

    /// Follows links.
    pub async fn stat(&self, path: &Path) -> Result<Meta, Error> {
        match self {
            Self::Local => {
                let path = path.to_path_buf();
                blocking(move || Ok(Meta::from(&fs::metadata(path)?))).await
            }
            Self::Remote(remote) => Ok(Meta::from(&remote.sftp.metadata(wire(path)).await?)),
        }
    }

    /// Does not follow links. `None` if there is nothing at `path`.
    pub async fn lstat(&self, path: &Path) -> Result<Option<Meta>, Error> {
        match self {
            Self::Local => {
                let path = path.to_path_buf();
                blocking(move || match fs::symlink_metadata(path) {
                    Ok(meta) => Ok(Some(Meta::from(&meta))),
                    Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
                    Err(e) => Err(e),
                })
                .await
            }
            Self::Remote(remote) => match remote.sftp.symlink_metadata(wire(path)).await {
                Ok(attrs) => Ok(Some(Meta::from(&attrs))),
                Err(SftpError::Status(s)) if s.status_code == StatusCode::NoSuchFile => Ok(None),
                Err(e) => Err(e.into()),
            },
        }
    }

    pub async fn canonicalize(&self, path: &Path) -> Result<PathBuf, Error> {
        match self {
            Self::Local => {
                let path = path.to_path_buf();
                blocking(move || fs::canonicalize(path)).await
            }
            Self::Remote(remote) => {
                Ok(path_buf(remote.sftp.canonicalize(wire(path)).await?.into_bytes()))
            }
        }
    }

    pub async fn open(&self, path: &Path) -> Result<File, Error> {
        Ok(match self {
            Self::Local => Either::Left(tokio::fs::File::open(path).await?),
            Self::Remote(remote) => Either::Right(remote.sftp.open(wire(path)).await?),
        })
    }

    /// Creates a file that only its owner can read. Fails if it exists.
    pub async fn create(&self, path: &Path) -> Result<File, Error> {
        Ok(match self {
            Self::Local => {
                let mut options = tokio::fs::OpenOptions::new();
                options.write(true).create_new(true).mode(0o600);
                Either::Left(options.open(path).await?)
            }
            Self::Remote(remote) => {
                let flags = OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::EXCLUDE;
                let attrs =
                    FileAttributes { permissions: Some(0o600), ..FileAttributes::default() };
                let file =
                    remote.sftp.open_with_flags_and_attributes(wire(path), flags, attrs).await?;
                Either::Right(file)
            }
        })
    }

    pub async fn make_dir(&self, path: &Path) -> Result<(), Error> {
        match self {
            Self::Local => Ok(tokio::fs::create_dir(path).await?),
            Self::Remote(remote) => Ok(remote.sftp.create_dir(wire(path)).await?),
        }
    }

    pub async fn set_attributes(
        &self,
        path: &Path,
        mode: u32,
        modified: Option<SystemTime>,
    ) -> Result<(), Error> {
        match self {
            Self::Local => {
                let path = path.to_path_buf();
                blocking(move || {
                    // Before the mode, which may forbid opening it.
                    if let Some(modified) = modified {
                        fs::File::open(&path)?.set_modified(modified)?;
                    }
                    fs::set_permissions(&path, Permissions::from_mode(mode))
                })
                .await
            }
            Self::Remote(remote) => {
                let seconds = |t: SystemTime| {
                    let seconds = t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
                    u32::try_from(seconds).unwrap_or(u32::MAX)
                };
                let time = modified.map(seconds);
                let attrs = FileAttributes {
                    permissions: Some(mode),
                    atime: time,
                    mtime: time,
                    ..FileAttributes::default()
                };
                Ok(remote.sftp.set_metadata(wire(path), attrs).await?)
            }
        }
    }

    /// Gives a new file on the server the owner of the one it will replace. Matters to root;
    /// others can at most choose among their groups.
    pub async fn keep_owner(&self, path: &Path, owner: (u32, u32)) -> Result<(), Error> {
        let Self::Remote(remote) = self else { return Ok(()) };
        if self.stat(path).await?.owner.is_none_or(|current| current == owner) {
            return Ok(());
        }
        let (uid, gid) = (Some(owner.0), Some(owner.1));
        let attrs = FileAttributes { uid, gid, ..FileAttributes::default() };
        Ok(remote.sftp.set_metadata(wire(path), attrs).await?)
    }

    /// Fails if `to` exists.
    pub async fn rename(&self, from: &Path, to: &Path) -> Result<(), Error> {
        match self {
            Self::Local => {
                let (from, to) = (from.to_path_buf(), to.to_path_buf());
                blocking(move || {
                    if let Ok(existing) = fs::symlink_metadata(&to) {
                        // Both names lead to one file when only the case changes.
                        let id = |m: &fs::Metadata| (m.dev(), m.ino());
                        if id(&fs::symlink_metadata(&from)?) != id(&existing) {
                            return Err(ErrorKind::AlreadyExists.into());
                        }
                    }
                    fs::rename(from, to)
                })
                .await
            }
            Self::Remote(remote) => {
                // Servers should refuse by themselves, but not all do.
                if self.lstat(to).await?.is_some() {
                    return Err(Error::failed("the name is already taken"));
                }
                Ok(remote.sftp.rename(wire(from), wire(to)).await?)
            }
        }
    }

    /// Renames, taking the place of an existing file. `spare` is a free name next to it.
    /// Returns whether the old file is left there.
    pub async fn replace(&self, from: &Path, to: &Path, spare: &Path) -> Result<bool, Error> {
        let remote = match self {
            Self::Local => {
                let (from, to) = (from.to_path_buf(), to.to_path_buf());
                return blocking(move || fs::rename(from, to)).await.map(|()| false);
            }
            Self::Remote(remote) => remote,
        };
        if remote.sftp.posix_rename(wire(from), wire(to)).await? {
            return Ok(false);
        }
        // Not atomic, but at no point is the only copy gone.
        remote.sftp.rename(wire(to), wire(spare)).await?;
        if let Err(e) = remote.sftp.rename(wire(from), wire(to)).await {
            let _ = remote.sftp.rename(wire(spare), wire(to)).await;
            return Err(e.into());
        }
        Ok(remote.sftp.remove_file(wire(spare)).await.is_err())
    }

    /// Removes a file, or a link rather than its target.
    pub async fn remove_file(&self, path: &Path) -> Result<(), Error> {
        match self {
            Self::Local => Ok(tokio::fs::remove_file(path).await?),
            Self::Remote(remote) => Ok(remote.sftp.remove_file(wire(path)).await?),
        }
    }

    pub async fn remove_dir(&self, path: &Path) -> Result<(), Error> {
        match self {
            Self::Local => Ok(tokio::fs::remove_dir(path).await?),
            Self::Remote(remote) => Ok(remote.sftp.remove_dir(wire(path)).await?),
        }
    }
}
