use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Hard per-request upload ceiling (4 GiB).
pub const MAX_UPLOAD_BYTES: u64 = 4 * 1024 * 1024 * 1024;
/// Total bytes committed or reserved by active uploads (8 GiB).
pub const TOTAL_QUOTA_BYTES: u64 = 8 * 1024 * 1024 * 1024;
pub const MAX_CONCURRENT_UPLOADS: usize = 4;
pub const MAX_STORED_FILES: usize = 64;
pub const UPLOAD_TTL: Duration = Duration::from_secs(3600);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UploadError {
    TooManyUploads,
    TooManyFiles,
    QuotaExceeded,
    Io,
}

struct StoredFile {
    path: PathBuf,
    display_name: String,
    size: u64,
    expires_at: Instant,
}

#[derive(Default)]
struct Inner {
    dir: Option<PathBuf>,
    files: HashMap<String, StoredFile>,
    total_bytes: u64,
    active_uploads: usize,
}

pub struct UploadStore {
    inner: Mutex<Inner>,
}

impl Default for UploadStore {
    fn default() -> Self {
        UploadStore {
            inner: Mutex::new(Inner::default()),
        }
    }
}

pub struct OpenedUpload {
    pub file: File,
    pub display_name: String,
}

pub struct UploadSession {
    store: Arc<UploadStore>,
    id: String,
    path: PathBuf,
    display_name: String,
    file: Option<File>,
    reserved: u64,
    finished: bool,
}

impl UploadStore {
    pub fn new() -> UploadStore {
        UploadStore::default()
    }

    pub fn begin_upload(
        self: &Arc<Self>,
        display_name: String,
    ) -> Result<UploadSession, UploadError> {
        let mut inner = lock_inner(&self.inner);
        let now = Instant::now();
        sweep_expired_locked(&mut inner, now);

        if inner.active_uploads >= MAX_CONCURRENT_UPLOADS {
            return Err(UploadError::TooManyUploads);
        }
        if inner.files.len() >= MAX_STORED_FILES {
            return Err(UploadError::TooManyFiles);
        }
        if inner.total_bytes >= TOTAL_QUOTA_BYTES {
            return Err(UploadError::QuotaExceeded);
        }

        let dir = ensure_private_dir(&mut inner).map_err(|_| UploadError::Io)?;
        let (id, path, file) =
            create_unique_file(&dir, &inner.files).map_err(|_| UploadError::Io)?;
        inner.active_uploads += 1;
        Ok(UploadSession {
            store: Arc::clone(self),
            id,
            path,
            display_name,
            file: Some(file),
            reserved: 0,
            finished: false,
        })
    }

    pub fn is_active(&self, id: &str) -> bool {
        let mut inner = lock_inner(&self.inner);
        let expired = match inner.files.get(id) {
            Some(f) => f.expires_at <= Instant::now(),
            None => return false,
        };
        if expired {
            if let Some(f) = inner.files.remove(id) {
                inner.total_bytes = inner.total_bytes.saturating_sub(f.size);
                let dir = maybe_take_empty_dir(&mut inner);
                let path = f.path;
                drop(inner);
                let _ = fs::remove_file(path);
                if let Some(dir) = dir {
                    let _ = fs::remove_dir(dir);
                }
            }
        }
        !expired
    }

    pub fn open_for_query(&self, id: &str) -> Option<OpenedUpload> {
        let mut inner = lock_inner(&self.inner);
        let expired = match inner.files.get(id) {
            Some(f) => f.expires_at <= Instant::now(),
            None => return None,
        };
        if expired {
            if let Some(f) = inner.files.remove(id) {
                inner.total_bytes = inner.total_bytes.saturating_sub(f.size);
                let dir = maybe_take_empty_dir(&mut inner);
                let path = f.path;
                drop(inner);
                let _ = fs::remove_file(path);
                if let Some(dir) = dir {
                    let _ = fs::remove_dir(dir);
                }
            }
            return None;
        }
        let entry = inner.files.get(id)?;
        let display_name = entry.display_name.clone();
        let path = entry.path.clone();
        // Keep the mutex held while opening so TTL cleanup cannot unlink the
        // path between lookup and open, and never follow a symlink.
        match open_private_file(&path) {
            Ok(file) => Some(OpenedUpload { file, display_name }),
            Err(_) => {
                if let Some(f) = inner.files.remove(id) {
                    inner.total_bytes = inner.total_bytes.saturating_sub(f.size);
                    drop(inner);
                    let _ = fs::remove_file(path);
                }
                None
            }
        }
    }

    /// Remove expired uploads, returning their IDs so the caller can drop cache entries.
    pub fn cleanup_expired(&self) -> Vec<String> {
        let mut inner = lock_inner(&self.inner);
        sweep_expired_locked(&mut inner, Instant::now())
    }

    fn abort(&self, reserved: u64, path: &Path) {
        let mut inner = lock_inner(&self.inner);
        inner.total_bytes = inner.total_bytes.saturating_sub(reserved);
        inner.active_uploads = inner.active_uploads.saturating_sub(1);
        let dir = maybe_take_empty_dir(&mut inner);
        drop(inner);
        let _ = fs::remove_file(path);
        if let Some(dir) = dir {
            let _ = fs::remove_dir(dir);
        }
    }

    fn finalize(
        &self,
        id: String,
        path: PathBuf,
        display_name: String,
        size: u64,
    ) -> Result<String, UploadError> {
        let mut inner = lock_inner(&self.inner);
        inner.active_uploads = inner.active_uploads.saturating_sub(1);
        if inner.files.contains_key(&id) {
            inner.total_bytes = inner.total_bytes.saturating_sub(size);
            drop(inner);
            let _ = fs::remove_file(path);
            return Err(UploadError::Io);
        }
        inner.files.insert(
            id.clone(),
            StoredFile {
                path,
                display_name,
                size,
                expires_at: Instant::now() + UPLOAD_TTL,
            },
        );
        Ok(id)
    }
}

impl Drop for UploadStore {
    fn drop(&mut self) {
        let mut inner = lock_inner(&self.inner);
        let dir = inner.dir.take();
        let files: Vec<StoredFile> = inner.files.drain().map(|(_, v)| v).collect();
        inner.total_bytes = 0;
        for f in files {
            let _ = fs::remove_file(&f.path);
        }
        if let Some(dir) = dir {
            let _ = fs::remove_dir(&dir);
        }
    }
}

impl UploadSession {
    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn take_file(&mut self) -> Option<File> {
        self.file.take()
    }

    pub fn reserve(&mut self, bytes: u64) -> Result<(), UploadError> {
        let mut inner = lock_inner(&self.store.inner);
        let next = inner
            .total_bytes
            .checked_add(bytes)
            .ok_or(UploadError::QuotaExceeded)?;
        if next > TOTAL_QUOTA_BYTES {
            return Err(UploadError::QuotaExceeded);
        }
        inner.total_bytes = next;
        self.reserved += bytes;
        Ok(())
    }

    pub fn finalize(mut self) -> Result<String, UploadError> {
        // Drop our own handle first so cleanup/removal works on every platform.
        self.file.take();
        let id = self.id.clone();
        let path = self.path.clone();
        let display_name = self.display_name.clone();
        let size = self.reserved;
        let result = self.store.finalize(id, path, display_name, size);
        match result {
            Ok(id) => {
                self.finished = true;
                Ok(id)
            }
            Err(e) => {
                // Store already released our reservation/active slot.
                self.reserved = 0;
                self.finished = true;
                Err(e)
            }
        }
    }
}

impl Drop for UploadSession {
    fn drop(&mut self) {
        if !self.finished {
            self.file.take();
            self.store.abort(self.reserved, &self.path);
            self.finished = true;
        }
    }
}

fn lock_inner(m: &Mutex<Inner>) -> std::sync::MutexGuard<'_, Inner> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn sweep_expired_locked(inner: &mut Inner, now: Instant) -> Vec<String> {
    let expired_ids: Vec<String> = inner
        .files
        .iter()
        .filter(|(_, f)| f.expires_at <= now)
        .map(|(id, _)| id.clone())
        .collect();
    for id in &expired_ids {
        if let Some(f) = inner.files.remove(id) {
            inner.total_bytes = inner.total_bytes.saturating_sub(f.size);
            let _ = fs::remove_file(&f.path);
        }
    }
    if let Some(dir) = maybe_take_empty_dir(inner) {
        let _ = fs::remove_dir(dir);
    }
    expired_ids
}

fn maybe_take_empty_dir(inner: &mut Inner) -> Option<PathBuf> {
    if inner.files.is_empty() && inner.active_uploads == 0 && inner.total_bytes == 0 {
        inner.dir.take()
    } else {
        None
    }
}

fn ensure_private_dir(inner: &mut Inner) -> io::Result<PathBuf> {
    if let Some(dir) = &inner.dir {
        return Ok(dir.clone());
    }
    let base = std::env::temp_dir();
    for _ in 0..16 {
        let suffix = random_hex(16)?;
        let dir = base.join(format!("potatolog-{suffix}"));
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        match builder.create(&dir) {
            Ok(()) => {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
                }
                let meta = fs::symlink_metadata(&dir)?;
                if meta.file_type().is_dir() && !meta.file_type().is_symlink() {
                    inner.dir = Some(dir.clone());
                    return Ok(dir);
                }
                let _ = fs::remove_dir(&dir);
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "unable to allocate private upload directory",
    ))
}

fn create_unique_file(
    dir: &Path,
    existing: &HashMap<String, StoredFile>,
) -> io::Result<(String, PathBuf, File)> {
    for _ in 0..16 {
        let id = random_hex(16)?;
        if existing.contains_key(&id) {
            continue;
        }
        let path = dir.join(format!("{id}.dat"));
        let mut opts = OpenOptions::new();
        opts.read(true).write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
            opts.custom_flags(libc::O_NOFOLLOW);
        }
        match opts.open(&path) {
            Ok(file) => {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
                }
                return Ok((id, path, file));
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "unable to allocate upload file",
    ))
}

fn open_private_file(path: &Path) -> io::Result<File> {
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    let file = opts.open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let euid = unsafe { libc::geteuid() };
        if meta.uid() != euid {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "unexpected file owner",
            ));
        }
    }
    Ok(file)
}

fn random_hex(bytes: usize) -> io::Result<String> {
    let mut buf = vec![0u8; bytes];
    getrandom::getrandom(&mut buf).map_err(|_| io::Error::other("entropy unavailable"))?;
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes * 2);
    for b in buf {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    Ok(out)
}

/// Sanitize a user-supplied label for view selection only. Never used as a path.
pub fn sanitize_display_name(raw: Option<&str>) -> String {
    let base = raw
        .unwrap_or("upload.log")
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("upload.log");
    let cleaned: String = base
        .chars()
        .filter(|c| !c.is_control() && *c != '\0')
        .take(200)
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        "upload.log".to_owned()
    } else {
        trimmed.to_owned()
    }
}
