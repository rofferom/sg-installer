//! Shared core of the Shadow Ghost installer and SSH updater:
//! manifest parsing, image verification, slot writing with read-back, and
//! U-Boot environment handling.

pub mod disk;
mod ext4;
pub mod manifest;
pub mod media;
pub mod tools;
pub mod uboot;
pub mod update;

use manifest::{Payload, System};
use std::error::Error;
use std::fs::{File, OpenOptions};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

pub type Result<T> = std::result::Result<T, Box<dyn Error>>;

/// A failed run, with the exit status that names its outcome: 1 refused
/// before any write, 2 write failed, 3 verification failed, 4 report not
/// saved (installer dry run).
pub struct RunError {
    pub code: u8,
    pub phase: &'static str,
    pub step: &'static str,
    pub cause: Box<dyn Error>,
}

impl RunError {
    pub fn refused(cause: impl Into<Box<dyn Error>>) -> Self {
        Self {
            code: 1,
            phase: "checks",
            step: "preflight",
            cause: cause.into(),
        }
    }

    pub fn check<T>(step: &'static str, result: Result<T>) -> std::result::Result<T, Self> {
        result.map_err(|cause| Self {
            step,
            ..Self::refused(cause)
        })
    }

    pub fn write<T>(step: &'static str, result: Result<T>) -> std::result::Result<T, Self> {
        result.map_err(|cause| Self {
            code: 2,
            phase: "write",
            step,
            cause,
        })
    }

    pub fn report(result: Result<()>) -> std::result::Result<(), Self> {
        result.map_err(|cause| Self {
            code: 4,
            phase: "dry run",
            step: "save report",
            cause,
        })
    }

    pub fn verify<T>(step: &'static str, result: Result<T>) -> std::result::Result<T, Self> {
        result.map_err(|cause| Self {
            code: 3,
            phase: "verification",
            step,
            cause,
        })
    }
}

impl From<Box<dyn Error>> for RunError {
    fn from(cause: Box<dyn Error>) -> Self {
        Self::refused(cause)
    }
}

pub fn open_regular(path: &Path, write: bool) -> Result<File> {
    // Refuse special files before opening, then check the descriptor too.
    if !path.symlink_metadata()?.is_file() {
        return Err(format!("{} must be a regular file", path.display()).into());
    }
    let file = OpenOptions::new()
        .read(true)
        .write(write)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(format!("{} must be a regular file", path.display()).into());
    }
    Ok(file)
}

pub fn payload_summary(payload: &Payload) -> String {
    use std::fmt::Write as _;
    let mut summary = format!(
        "Verified {} {} ({})\n",
        payload.system.description(),
        payload.version,
        payload.provenance
    );
    let boot = match &payload.system {
        System::ShadowSlots { boot } => Some(boot),
        System::Armbian { .. } => None,
    };
    for image in boot.into_iter().chain(std::iter::once(&payload.root)) {
        writeln!(
            summary,
            "  {}: {} bytes, SHA-256 {}",
            image.name, image.size, image.sha256
        )
        .unwrap();
    }
    writeln!(
        summary,
        "  {}: {} bytes, SHA-256 {}",
        payload.system.environment_filename(),
        uboot::SIZE,
        payload.environment_sha256
    )
    .unwrap();
    summary
}
