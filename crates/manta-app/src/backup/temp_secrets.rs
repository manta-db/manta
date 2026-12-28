//! RAII temporary directory (`0700`) and secret files (`0600`) for ephemeral MySQL
//! `--defaults-extra-file` and mTLS client key PEMs.

use crate::trf;
use std::io::Write;
use std::path::{Path, PathBuf};

/// Ephemeral private directory that overwrites its created files with zeros and deletes the
/// directory on [`Drop`].
pub struct TempSecretDir {
    dir: PathBuf,
    files: Vec<PathBuf>,
}

impl TempSecretDir {
    /// Creates `<base_dir>/tmp-backup-<uuid>` with mode `0700` on Unix.
    pub fn new(base_dir: &Path) -> Result<Self, String> {
        std::fs::create_dir_all(base_dir)
            .map_err(|e| trf!("cannot create data dir {path}: {err}", path = base_dir.display(), err = e))?;
        let dir = base_dir.join(format!("tmp-backup-{}", uuid::Uuid::new_v4()));
        #[cfg(unix)]
        {
            use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
            std::fs::DirBuilder::new()
                .mode(0o700)
                .create(&dir)
                .map_err(|e| trf!("cannot create private temp dir: {err}", err = e))?;
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))
                .map_err(|e| trf!("cannot secure private temp dir: {err}", err = e))?;
        }
        #[cfg(not(unix))]
        {
            std::fs::create_dir(&dir)
                .map_err(|e| trf!("cannot create temp dir: {err}", err = e))?;
        }
        Ok(Self {
            dir,
            files: Vec::new(),
        })
    }

    /// Writes `contents` into a brand-new `0600` file named `name` inside this directory.
    pub fn write_secret_file(&mut self, name: &str, contents: &[u8]) -> Result<PathBuf, String> {
        let path = self.dir.join(name);
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts
            .open(&path)
            .map_err(|e| trf!("cannot create secret temp file: {err}", err = e))?;
        // Register immediately after creation so even partial writes are zero-wiped on Drop.
        self.files.push(path.clone());
        file.write_all(contents)
            .map_err(|e| trf!("cannot write secret temp file: {err}", err = e))?;
        file.sync_all()
            .map_err(|e| trf!("cannot sync secret temp file: {err}", err = e))?;
        Ok(path)
    }

    pub fn path(&self) -> &Path {
        &self.dir
    }
}

impl Drop for TempSecretDir {
    fn drop(&mut self) {
        for file in &self.files {
            if let Ok(meta) = std::fs::metadata(file) {
                let len = meta.len().min(64 * 1024) as usize;
                if let Ok(mut f) = std::fs::OpenOptions::new().write(true).open(file) {
                    let _ = f.write_all(&vec![0u8; len]);
                    let _ = f.sync_all();
                }
            }
            let _ = std::fs::remove_file(file);
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn temp_secret_dir_sets_private_permissions_and_cleans_up_on_drop() {
        let base = tempfile::tempdir().unwrap();
        let (dir_path, file_path) = {
            let mut tmp = TempSecretDir::new(base.path()).unwrap();
            let f = tmp.write_secret_file("client.key", b"PRIVATE KEY").unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let dir_mode = std::fs::metadata(tmp.path()).unwrap().permissions().mode() & 0o777;
                let file_mode = std::fs::metadata(&f).unwrap().permissions().mode() & 0o777;
                assert_eq!(dir_mode, 0o700);
                assert_eq!(file_mode, 0o600);
            }
            (tmp.path().to_path_buf(), f)
        };
        assert!(!file_path.exists());
        assert!(!dir_path.exists());
    }
}
