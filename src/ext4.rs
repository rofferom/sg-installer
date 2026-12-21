use crate::{Result, RunError, manifest::SECTOR, tools};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom};
use std::os::unix::fs::DirBuilderExt;
use std::path::Path;

#[derive(Clone, Copy)]
pub struct Filesystem {
    blocks: u64,
    block_size: u64,
    uuid: [u8; 16],
}

impl Filesystem {
    pub fn read(file: &mut File, offset: u64) -> Result<Self> {
        let mut data = [0; 1024];
        file.seek(SeekFrom::Start(offset + 1024))?;
        file.read_exact(&mut data)?;
        let word = |at| u32::from_le_bytes(data[at..at + 4].try_into().unwrap());
        if data[56..58] != [0x53, 0xef] || word(24) > 2 {
            return Err("expected an ext4 superblock with blocks up to 4 KiB".into());
        }
        let incompat = word(96);
        // The on-device bootloader cannot read inline data, encryption or case folding.
        if incompat & (0x8000 | 0x10000 | 0x20000) != 0 {
            return Err("ext4 uses features unsupported by the on-device bootloader".into());
        }
        let high = if incompat & 0x80 != 0 { word(336) } else { 0 };
        let blocks = u64::from(word(4)) | (u64::from(high) << 32);
        let block_size = 1024 << word(24);
        let uuid = data[104..120].try_into().unwrap();
        if blocks == 0 || blocks.checked_mul(block_size).is_none() || uuid == [0; 16] {
            return Err("invalid ext4 size or UUID".into());
        }
        Ok(Self {
            blocks,
            block_size,
            uuid,
        })
    }

    pub fn size(self) -> u64 {
        self.blocks * self.block_size
    }

    pub fn check_grown(self, grown: Self, sectors: u64) -> Result<()> {
        if self.uuid != grown.uuid || self.block_size != grown.block_size {
            return Err("ext4 UUID or block size changed during resize".into());
        }
        if grown.blocks != sectors * SECTOR / self.block_size {
            return Err("ext4 did not grow to the end of entry 3".into());
        }
        Ok(())
    }
}

pub fn grow(path: &Path) -> std::result::Result<(), RunError> {
    let path = tools::text_path(path)?;
    RunError::write(
        "check ext4 before resize",
        (|| {
            let output = tools::run("e2fsck", &["-f", "-p", path], None)?;
            // e2fsck returns 1 when it corrects filesystem errors.
            if output.status.code() != Some(1) {
                tools::check_status("e2fsck", &output)?;
            }
            Ok(())
        })(),
    )?;
    RunError::write("grow ext4", tools::checked("resize2fs", &[path], None))?;
    RunError::verify(
        "check grown ext4",
        tools::checked("e2fsck", &["-f", "-n", path], None),
    )?;
    Ok(())
}

pub fn grow_simulated(
    disk: &mut File,
    start: u64,
    sectors: u64,
    filesystem: Filesystem,
) -> std::result::Result<(), RunError> {
    let path = tools::fd_path(disk);
    let target = fs::read_link(&path).map_err(Box::<dyn std::error::Error>::from)?;
    let dir = target
        .parent()
        .ok_or_else(|| RunError::refused("disk image has no parent directory"))?
        .join(format!(".sg-installer-resize-{}", std::process::id()));
    RunError::write(
        "create ext4 simulation directory",
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&dir)
            .map_err(Into::into),
    )?;
    let result = (|| {
        let scratch = dir.join("rootfs.ext4");
        let mut file = RunError::write(
            "stage ext4 for simulation",
            (|| {
                let mut file = OpenOptions::new()
                    .read(true)
                    .write(true)
                    .create_new(true)
                    .open(&scratch)?;
                disk.seek(SeekFrom::Start(start * SECTOR))?;
                if io::copy(&mut disk.take(filesystem.size()), &mut file)? != filesystem.size() {
                    return Err("short read from the simulated entry 3".into());
                }
                file.set_len(sectors * SECTOR)?;
                file.sync_all()?;
                Ok(file)
            })(),
        )?;
        grow(&scratch)?;
        RunError::verify(
            "verify simulated ext4 size",
            (|| filesystem.check_grown(Filesystem::read(&mut file, 0)?, sectors))(),
        )?;
        RunError::write(
            "write grown ext4 to simulation",
            (|| {
                tools::checked(
                    "fallocate",
                    &[
                        "--punch-hole",
                        "--keep-size",
                        "--offset",
                        &(start * SECTOR).to_string(),
                        "--length",
                        &(sectors * SECTOR).to_string(),
                        tools::text_path(&path)?,
                    ],
                    None,
                )?;
                tools::checked(
                    "dd",
                    &[
                        &format!("if={}", tools::text_path(&scratch)?),
                        &format!("of={}", tools::text_path(&path)?),
                        "bs=4M",
                        "oflag=seek_bytes",
                        &format!("seek={}", start * SECTOR),
                        "conv=notrunc,sparse,fsync",
                        "status=none",
                    ],
                    None,
                )?;
                Ok(())
            })(),
        )?;
        Ok(())
    })();
    let cleanup = fs::remove_dir_all(dir);
    result.and(RunError::write(
        "remove ext4 simulation staging",
        cleanup.map_err(Into::into),
    ))
}
