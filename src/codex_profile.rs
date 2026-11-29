use std::fs::{DirBuilder, File, OpenOptions};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use async_process::Command;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum CodexProfile {
    #[default]
    Normal,
    Isolated,
}

impl CodexProfile {
    pub fn apply(self, command: &mut Command, app_data: &Path) {
        if self == Self::Isolated {
            command
                .args(["-c", "cli_auth_credentials_store=\"file\""])
                .current_dir(app_data)
                .env("CODEX_HOME", app_data)
                .env("CODEX_SQLITE_HOME", app_data);
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Normal => "Normal Codex profile",
            Self::Isolated => "Isolated Promptato profile",
        }
    }
}

pub fn app_data() -> Result<PathBuf> {
    let directory = dirs::data_local_dir()
        .context("Could not locate the local application data directory")?
        .join("promptato")
        .join("codex");
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&directory)
        .context("Could not create the Promptato Codex profile")?;
    let metadata = directory.symlink_metadata()?;
    ensure!(
        metadata.is_dir() && metadata.permissions().mode().trailing_zeros() >= 6,
        "The Promptato Codex profile must be a private directory with permissions 0700"
    );

    let canonical = directory.canonicalize()?;
    let desktop_homes = [
        std::env::var_os("CODEX_HOME").map(PathBuf::from),
        dirs::home_dir().map(|home| home.join(".codex")),
    ];
    for home in desktop_homes.into_iter().flatten() {
        if let Ok(home) = home.canonicalize() {
            ensure!(
                !canonical.starts_with(&home) && !home.starts_with(&canonical),
                "The Promptato profile overlaps an existing Codex home"
            );
        }
    }
    Ok(canonical)
}

pub fn lock(profile: &Path) -> Result<File> {
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(profile.join("promptato.lock"))?;
    lock.try_lock()
        .context("Could not lock the Promptato profile. Is another Promptato window running?")?;
    Ok(lock)
}
